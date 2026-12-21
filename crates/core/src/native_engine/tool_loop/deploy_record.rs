//! Reminds the model once, before a turn ends, that it changed a service or
//! installed software on a host without updating the deployment records.
use super::*;
use regex::Regex;
use std::sync::LazyLock;

#[derive(Debug, Default)]
pub(super) struct DeployRecord {
    changed: Option<String>,
    reminded: bool,
}

/// Commands that change which services a host runs.
static SERVICE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?m)(?:^|[\s;&|(])(?:",
        r"systemctl\s+(?:-\S+\s+)*(?:enable|disable|mask|unmask)\s",
        r"|/etc/init\.d/\S+\s+(?:enable|disable)\b",
        r"|docker\s+run\b[^\n]*(?:\s-d\b|--detach|--restart)",
        r"|docker(?:\s+|-)compose\s[^\n]*\bup\b[^\n]*(?:\s-\w*d\b|--detach)",
        r"|docker\s+(?:stack\s+deploy|service\s+(?:create|update|rm))\s",
        r"|kubectl\s+(?:apply|set\s+image)\s",
        r"|helm\s+(?:install|upgrade|uninstall|rollback)\s",
        r"|launchctl\s+(?:bootstrap|bootout|load|unload)\s",
        r")",
    ))
    .unwrap()
});

/// A restart is a deployment only together with new files.
static RESTART: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)(?:^|[\s;&|(])(?:systemctl\s+(?:-\S+\s+)*(?:re)?start\s|service\s+\S+\s+(?:re)?start\b|/etc/init\.d/\S+\s+(?:re)?start\b)").unwrap()
});
static NEW_FILES: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)(?:^|[\s;&|(])(?:cp|mv|install|scp|rsync|unzip|tar\s+-?\w*x\w*)\s").unwrap()
});

/// Packages count only on a remote host; locally they are mostly build tools.
static PACKAGES: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?m)(?:^|[\s;&|(])(?:",
        r"(?:apt|apt-get|dnf|yum|zypper|opkg|brew)\s+(?:-\S+\s+)*(?:install|remove|purge)\s",
        r"|apk\s+(?:-\S+\s+)*(?:add|del)\s",
        r"|pacman\s+-[SR]\w*\s",
        r")",
    ))
    .unwrap()
});
static REMOTE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)(?:^|[\s;&|(/])(?:ssh|sshpass)\s").unwrap());

fn lasting_change(name: &str, input: &Value) -> bool {
    let Some(command) = input["command"].as_str() else {
        return false;
    };
    let remote = match name {
        "SSH" => true,
        "Bash" => REMOTE.is_match(command),
        _ => return false,
    };
    // A remote command is usually one quoted argument.
    let text = if remote {
        std::borrow::Cow::Owned(command.replace(['\'', '"'], " "))
    } else {
        std::borrow::Cow::Borrowed(command)
    };
    SERVICE.is_match(&text)
        || (RESTART.is_match(&text) && NEW_FILES.is_match(&text))
        || (remote && PACKAGES.is_match(&text))
}

impl DeployRecord {
    /// Trust the scope resolved by the memory store, not paths in tool arguments.
    pub(super) fn observe_memory_receipt(&mut self, receipt: &Value) {
        if receipt["scope"] == "deploy"
            && receipt["success"] == true
            && receipt["saved"].is_string()
        {
            self.changed = None;
        }
    }

    pub(super) fn observe(&mut self, name: &str, input: &Value, ok: bool) {
        if ok && lasting_change(name, input) {
            let text = input["description"].as_str().or(input["command"].as_str());
            self.changed = text.map(|text| {
                let line = text.lines().next().unwrap_or_default();
                line.chars().filter(|c| !c.is_control()).take(100).collect()
            });
        }
    }

    fn take(&mut self) -> Option<String> {
        let change = self.changed.take().filter(|_| !self.reminded)?;
        self.reminded = true;
        Some(format!(
            "<system-reminder>\nThis turn changed software or a service on a host (last: {change}), and no deployment record was updated. If the change is meant to last, update the record for that host now as described under Deployment memory. If it is not, or the user asked not to record it, change nothing. The user has already seen your answer above: do not repeat it, end with one short sentence.\n</system-reminder>"
        ))
    }
}

impl ToolLoopExecutor {
    pub(super) fn deploy_record_reminder(&mut self) -> Option<String> {
        self.session_reminders.deploy_memory_location.as_ref()?;
        self.deploy_record.take()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_lasting_changes_to_a_host_count() {
        let bash = |command: &str| lasting_change("Bash", &json!({ "command": command }));
        let ssh = |command: &str| lasting_change("SSH", &json!({ "command": command }));
        for command in [
            "systemctl enable --now sshd",
            "cp app.jar /opt/app/ && systemctl restart app",
            "cd /srv/app && docker compose up -d",
            "docker run -d --name redis redis:8",
            "kubectl apply -f api.yaml",
            "ssh root@router 'opkg install openssh-server'",
            "sshpass -e ssh root@h \"apt-get -y install nginx\"",
        ] {
            assert!(bash(command), "{command}");
        }
        assert!(ssh("opkg update && opkg install openssh-server"));
        assert!(ssh("/etc/init.d/sshd enable"));
        for command in [
            "sudo apt-get install -y ripgrep",
            "systemctl status app",
            "systemctl restart app",
            "docker run --rm alpine id",
            "docker compose ps",
            "rg 'systemctl enable' docs",
            "git commit -m \"systemctl enable in the guide\"",
            "cargo build && cp target/release/dcl /usr/local/bin/",
        ] {
            assert!(!bash(command), "{command}");
        }
        assert!(!ssh("opkg list-installed | grep openssh"));
        assert!(!lasting_change(
            "Read",
            &json!({"file_path": "/etc/init.d/sshd"})
        ));
    }

    #[test]
    fn one_reminder_unless_the_record_was_updated_after_the_change() {
        let install =
            json!({"command": "opkg install openssh-server", "description": "Install OpenSSH"});
        let record = json!({"file_path": "/d/data/memory/deploy/router.md", "content": "x"});
        let mut state = DeployRecord::default();
        state.observe("SSH", &install, false);
        assert_eq!(state.take(), None);
        state.observe("SSH", &install, true);
        state.observe("Write", &record, false);
        state.observe("Read", &record, true);
        state.observe(
            "Bash",
            &json!({"command":"cat /d/data/memory/deploy/MEMORY.md"}),
            true,
        );
        state.observe_memory_receipt(&json!({"scope":"deploy","success":true,"content":"index"}));
        state
            .observe_memory_receipt(&json!({"scope":"project","success":true,"saved":"router.md"}));
        state
            .observe_memory_receipt(&json!({"scope":"deploy","success":false,"saved":"router.md"}));
        assert!(state.take().unwrap().contains("(last: Install OpenSSH)"));
        state.observe("SSH", &install, true);
        assert_eq!(state.take(), None);

        let mut state = DeployRecord::default();
        let receipt = json!({"scope":"deploy","success":true,"saved":"router.md"});
        state.observe_memory_receipt(&receipt);
        state.observe("SSH", &install, true);
        assert!(state.changed.is_some());
        state.observe_memory_receipt(&receipt);
        assert_eq!(state.take(), None);
        state.observe("SSH", &install, true);
        assert!(state.take().is_some());
    }
}
