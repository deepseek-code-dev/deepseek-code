//! Per-skill states stored in `<data dir>/config/skill-states.json`.
//!
//! Personal skills follow [`default_state`]. Installed built-ins follow
//! [`bundled_default_state`]: most are off, while `/reframe` is user-only.
//! A stored user choice takes precedence across upgrades and reinstalls.
use crate::skills::discovery::SkillCommand;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

const FILE_NAME: &str = "skill-states.json";
const TEMP_NAME: &str = "skill-states.json.tmp";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SkillState {
    Off,
    #[default]
    User,
    NameOnly,
    UserOnly,
    Always,
}

impl SkillState {
    pub fn enables(self, frontmatter_enabled: bool) -> bool {
        frontmatter_enabled && self != Self::Off
    }

    pub fn label(self) -> &'static str {
        match self {
            SkillState::Off => "off",
            SkillState::User => "user",
            SkillState::NameOnly => "name-only",
            SkillState::UserOnly => "user-only",
            SkillState::Always => "always",
        }
    }
}

impl std::str::FromStr for SkillState {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> Result<Self> {
        match value {
            "off" => Ok(SkillState::Off),
            "user" => Ok(SkillState::User),
            "name-only" => Ok(SkillState::NameOnly),
            "user-only" => Ok(SkillState::UserOnly),
            "always" => Ok(SkillState::Always),
            other => Err(anyhow::anyhow!(
                "Unknown skill state {other:?}; expected one of: off, user, name-only, user-only, always"
            )),
        }
    }
}

/// On-disk shape: `{"skills": {"<skill name>": "<label>"}}`.
#[derive(Debug, Default, Deserialize, Serialize)]
struct SkillStatesFile {
    #[serde(default)]
    skills: BTreeMap<String, String>,
}

/// Read the state of every skill. Missing, unreadable or invalid files mean
/// that every skill stays at its default; an unknown label only skips its own
/// entry.
pub fn load(data_dir: &Path) -> BTreeMap<String, SkillState> {
    let path = crate::data_layout::DataLayout::from_root(data_dir).config_file(FILE_NAME);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return BTreeMap::new(),
        Err(error) => {
            tracing::warn!(path = %path.display(), %error, "Ignoring unreadable skill states");
            return BTreeMap::new();
        }
    };
    let file: SkillStatesFile = match serde_json::from_str(&text) {
        Ok(file) => file,
        Err(error) => {
            tracing::warn!(path = %path.display(), %error, "Ignoring invalid skill states");
            return BTreeMap::new();
        }
    };
    let mut states = BTreeMap::new();
    for (name, label) in file.skills {
        match label.parse::<SkillState>() {
            Ok(state) => {
                states.insert(name, state);
            }
            Err(error) => tracing::warn!(skill = %name, %error, "Skipping unknown skill state"),
        }
    }
    states
}

/// Skills that ship hidden from the model: the user calls them by name.
const USER_ONLY_BY_DEFAULT: [&str; 2] = ["translate-zh-en", "translate-en-zh"];

/// Built-in skills that explain a built-in tool. The tool, its load reminder
/// or the system prompt names them, so they need no line in the skill list,
/// and a mode that leaves them out still lets the model load them.
const TOOL_GUIDES: [&str; 6] = [
    "computer-use",
    "dc-browser-use-docs",
    "dc-lsp-docs",
    "dc-toolscript-docs",
    "dc-vault",
    "paddle-ocr-docs",
];

/// Whether `name` is a tool guide. A mode cannot turn one off, only its stored
/// state can.
pub fn is_tool_guide(name: &str, bundled: bool) -> bool {
    bundled && TOOL_GUIDES.contains(&name)
}

/// The state a skill outside the built-in tree has when the states file does
/// not mention it.
pub fn default_state(name: &str) -> SkillState {
    if USER_ONLY_BY_DEFAULT.contains(&name) {
        SkillState::UserOnly
    } else {
        SkillState::User
    }
}

/// The default for one installed built-in skill.
///
/// Built-ins stay off unless they are part of the always-available toolkit or
/// depend on a tool the user actually installed. A stored state always wins
/// over this function, so a user choice survives upgrades and reinstallation.
pub fn bundled_default_state(name: &str) -> SkillState {
    match name {
        "reframe" => SkillState::UserOnly,
        "skill-creator"
        | "agent-mail"
        | "cft-docs"
        | "computer-use"
        | "dc-browser-use-docs"
        | "dc-docs"
        | "dc-im-dingtalk-docs"
        | "dc-im-discord-docs"
        | "dc-im-feishu-docs"
        | "dc-im-larksuite-docs"
        | "dc-im-qq-docs"
        | "dc-im-slack-docs"
        | "dc-im-telegram-docs"
        | "dc-im-wechat-docs"
        | "dc-lsp-docs"
        | "dc-toolscript-docs"
        | "dc-vault"
        | "llm-proxy-data-troubleshooting"
        | "paddle-ocr-docs"
        | "project-docs" => SkillState::User,
        "codegraph" if codegraph_installed() => SkillState::Always,
        "android-debug" if program_on_path("adb", std::env::var_os("PATH").as_deref()) => {
            SkillState::User
        }
        "model-tool" if program_on_path(name, std::env::var_os("PATH").as_deref()) => {
            SkillState::User
        }
        _ => SkillState::Off,
    }
}

/// Whether a `codegraph` executable is on `PATH`.
pub fn codegraph_installed() -> bool {
    program_on_path("codegraph", std::env::var_os("PATH").as_deref())
}

pub(crate) fn program_on_path(name: &str, paths: Option<&std::ffi::OsStr>) -> bool {
    paths.is_some_and(|paths| std::env::split_paths(paths).any(|dir| {
        let path = dir.join(name);
        executable(&path) || (cfg!(windows) && ["exe", "cmd", "bat", "com"].iter().any(|ext| executable(&path.with_extension(ext))))
    }))
}

fn executable(path: &Path) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// The stored state, or the default for a skill outside the built-in tree.
pub fn effective(states: &BTreeMap<String, SkillState>, name: &str) -> SkillState {
    effective_in(states, name, false)
}

/// The stored state, or the default for a built-in skill when `bundled`.
pub fn effective_in(
    states: &BTreeMap<String, SkillState>,
    name: &str,
    bundled: bool,
) -> SkillState {
    stored_in(states, name, bundled).unwrap_or_else(|| {
        if bundled {
            bundled_default_state(name)
        } else {
            default_state(name)
        }
    })
}

/// Unlike a built-in default of `off`, an explicit `off` binds every mode.
pub fn stored_in(
    states: &BTreeMap<String, SkillState>,
    name: &str,
    bundled: bool,
) -> Option<SkillState> {
    states.get(name).copied().or_else(|| {
        // Honor an existing choice after the rename without registering a second skill.
        if bundled && name == "dc-im-larksuite-docs" {
            states.get("dc-im-larksuite-bot-docs").copied()
        } else {
            None
        }
    })
}

pub fn get(data_dir: &Path, name: &str) -> SkillState {
    effective(&load(data_dir), name)
}

/// Store one skill's state, keeping the other entries. The file is replaced
/// atomically so a concurrent reader never sees a partial document.
pub fn set(data_dir: &Path, name: &str, state: SkillState) -> Result<()> {
    let mut states = load(data_dir);
    states.insert(name.to_owned(), state);
    let layout = crate::data_layout::DataLayout::from_root(data_dir);
    std::fs::create_dir_all(layout.config_root())
        .with_context(|| format!("Creating {}", layout.config_root().display()))?;
    let file = SkillStatesFile {
        skills: states
            .into_iter()
            .map(|(name, state)| (name, state.label().to_owned()))
            .collect(),
    };
    let path = layout.config_file(FILE_NAME);
    let temp = layout.config_file(TEMP_NAME);
    let mut text = serde_json::to_string_pretty(&file)?;
    text.push('\n');
    std::fs::write(&temp, text).with_context(|| format!("Writing {}", temp.display()))?;
    std::fs::rename(&temp, &path).with_context(|| format!("Replacing {}", path.display()))?;
    Ok(())
}

/// Apply stored states to a command map that contains only non-built-in
/// skills. Names the file does not mention still get their default.
pub fn apply(commands: &mut BTreeMap<String, SkillCommand>, states: &BTreeMap<String, SkillState>) {
    apply_in(commands, states, None);
}

/// Apply stored states to the merged command map. A command under
/// `bundled_root` follows [`bundled_default_state`] until the user stores a
/// state for it; every other command keeps the non-built-in defaults.
pub fn apply_in(
    commands: &mut BTreeMap<String, SkillCommand>,
    states: &BTreeMap<String, SkillState>,
    bundled_root: Option<&Path>,
) {
    apply_in_for_mode(
        commands,
        states,
        bundled_root,
        &crate::modes::ModeConfig::default_code(),
    );
}

/// Apply stored states and the active mode's skill filter to the merged command map.
pub fn apply_in_for_mode(
    commands: &mut BTreeMap<String, SkillCommand>,
    states: &BTreeMap<String, SkillState>,
    bundled_root: Option<&Path>,
    mode: &crate::modes::ModeConfig,
) {
    commands.retain(|name, command| {
        let bundled = bundled_root.is_some_and(|root| command.path.starts_with(root));
        // Only a state the user chose puts a tool guide in the list.
        command.unlisted = is_tool_guide(name, bundled) && !states.contains_key(name);
        let state = crate::modes::effective_skill_state(mode, states, name, bundled);
        match state {
            SkillState::User | SkillState::Off => {}
            SkillState::NameOnly => command.listing_name_only = true,
            SkillState::UserOnly => {
                command.disable_model_invocation = true;
                command.user_invocable = true;
            }
            SkillState::Always => command.always_inline = true,
        }
        // Discovery has already excluded definitions disabled in frontmatter.
        state.enables(true)
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn command(name: &str) -> SkillCommand {
        SkillCommand {
            name: name.to_owned(),
            description: "Fixture description".to_owned(),
            path: PathBuf::from(format!("/skills/{name}/SKILL.md")),
            content: "Fixture body".to_owned(),
            user_invocable: true,
            disable_model_invocation: false,
            listing_name_only: false,
            unlisted: false,
            always_inline: false,
            context: None,
            shell: None,
            agent: None,
        }
    }

    #[test]
    fn missing_or_invalid_file_means_every_skill_is_user() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(get(dir.path(), "anything"), SkillState::User);
        let config = crate::data_layout::DataLayout::from_root(dir.path()).config_root();
        std::fs::create_dir_all(&config).unwrap();

        std::fs::write(config.join(FILE_NAME), "not json").unwrap();
        assert_eq!(get(dir.path(), "anything"), SkillState::User);

        std::fs::write(
            config.join(FILE_NAME),
            r#"{"skills":{"known":"name-only","future":"brand-new"}}"#,
        )
        .unwrap();
        assert_eq!(get(dir.path(), "known"), SkillState::NameOnly);
        assert_eq!(get(dir.path(), "future"), SkillState::User);
    }

    #[test]
    fn tool_guides_load_in_every_mode_without_a_listing() {
        let root = PathBuf::from("/data/skills/bundled");
        let mut mode = crate::modes::ModeConfig::default_code();
        mode.skills = crate::modes::SkillFilter::selected(["dc-docs".into()]);
        let apply = |states: &[(&str, SkillState)]| {
            let mut commands: BTreeMap<_, _> = ["dc-docs", "dc-vault", "project-docs"]
                .into_iter()
                .map(|name| {
                    let mut skill = command(name);
                    skill.path = root.join(name).join("SKILL.md");
                    (name.to_owned(), skill)
                })
                .collect();
            let states = states.iter().map(|(n, s)| ((*n).to_owned(), *s)).collect();
            apply_in_for_mode(&mut commands, &states, Some(&root), &mode);
            commands
        };
        let commands = apply(&[]);
        assert_eq!(commands.keys().collect::<Vec<_>>(), ["dc-docs", "dc-vault"]);
        assert!(commands["dc-docs"].listed());
        assert!(commands["dc-vault"].model_invocable() && !commands["dc-vault"].listed());
        assert!(apply(&[("dc-vault", SkillState::User)])["dc-vault"].listed());
        assert!(!apply(&[("dc-vault", SkillState::Off)]).contains_key("dc-vault"));
        // A user's own skill of that name follows the mode as usual.
        let mut own = BTreeMap::from([("dc-vault".to_owned(), command("dc-vault"))]);
        apply_in_for_mode(&mut own, &BTreeMap::new(), Some(&root), &mode);
        assert!(own.is_empty());
    }

    #[test]
    fn set_round_trips_and_is_atomic() {
        let dir = tempfile::tempdir().unwrap();
        set(dir.path(), "a", SkillState::UserOnly).unwrap();
        set(dir.path(), "b", SkillState::Off).unwrap();
        set(dir.path(), "c", SkillState::User).unwrap();

        let states = load(dir.path());
        assert_eq!(states.len(), 3);
        assert_eq!(states.get("a"), Some(&SkillState::UserOnly));
        assert_eq!(states.get("b"), Some(&SkillState::Off));
        assert_eq!(states.get("c"), Some(&SkillState::User));

        let text = std::fs::read_to_string(
            crate::data_layout::DataLayout::from_root(dir.path()).config_file(FILE_NAME),
        )
        .unwrap();
        assert!(text.contains("\"c\": \"user\""), "{text}");
        assert!(!crate::data_layout::DataLayout::from_root(dir.path())
            .config_file(TEMP_NAME)
            .exists());
    }

    #[test]
    fn apply_maps_each_state() {
        let mut commands = ["a", "b", "c", "d"]
            .into_iter()
            .map(|name| (name.to_owned(), command(name)))
            .collect::<BTreeMap<_, _>>();
        let states = BTreeMap::from([
            ("a".to_owned(), SkillState::Off),
            ("b".to_owned(), SkillState::User),
            ("c".to_owned(), SkillState::NameOnly),
            ("d".to_owned(), SkillState::UserOnly),
        ]);

        apply(&mut commands, &states);

        assert!(!commands.contains_key("a"));
        assert_eq!(commands["b"].name, "b");
        assert!(!commands["b"].listing_name_only);
        assert!(commands["b"].model_invocable());
        assert!(commands["c"].listing_name_only);
        assert!(commands["c"].model_invocable());
        assert!(commands["c"].user_invocable);
        assert!(!commands["d"].model_invocable());
        assert!(commands["d"].user_invocable);
        assert!(!commands["d"].listing_name_only);
    }

    #[test]
    fn translation_skills_default_to_user_only() {
        assert_eq!(default_state("translate-zh-en"), SkillState::UserOnly);
        assert_eq!(default_state("translate-en-zh"), SkillState::UserOnly);
        assert_eq!(default_state("simplify"), SkillState::User);

        // No entry: the default hides the skill from the model but keeps the
        // user slash invocation.
        let mut commands = ["translate-en-zh"]
            .into_iter()
            .map(|name| (name.to_owned(), command(name)))
            .collect::<BTreeMap<_, _>>();
        apply(&mut commands, &BTreeMap::new());
        assert!(commands["translate-en-zh"].disable_model_invocation);
        assert!(commands["translate-en-zh"].user_invocable);

        // An explicit `user` state makes it listable and invocable by the model.
        let mut commands = ["translate-en-zh"]
            .into_iter()
            .map(|name| (name.to_owned(), command(name)))
            .collect::<BTreeMap<_, _>>();
        let states = BTreeMap::from([("translate-en-zh".to_owned(), SkillState::User)]);
        apply(&mut commands, &states);
        assert!(!commands["translate-en-zh"].disable_model_invocation);
        assert!(commands["translate-en-zh"].user_invocable);
    }

    #[test]
    fn labels_and_parsing_cover_all_five_states() {
        let expected = [
            (SkillState::Off, "off"),
            (SkillState::User, "user"),
            (SkillState::NameOnly, "name-only"),
            (SkillState::UserOnly, "user-only"),
            (SkillState::Always, "always"),
        ];
        for (state, label) in expected {
            assert_eq!(state.label(), label);
            assert_eq!(label.parse::<SkillState>().unwrap(), state);
        }
        assert_eq!(SkillState::default(), SkillState::User);
        let error = "marketplace".parse::<SkillState>().unwrap_err().to_string();
        for label in ["off", "user", "name-only", "user-only", "always"] {
            assert!(error.contains(label), "{error}");
        }
    }

    #[test]
    fn renamed_larksuite_guide_respects_existing_builtin_choice() {
        let name = "dc-im-larksuite-docs";
        let mut states = BTreeMap::from([("dc-im-larksuite-bot-docs".to_owned(), SkillState::Off)]);
        assert_eq!(effective_in(&states, name, true), SkillState::Off);
        assert_eq!(effective_in(&states, name, false), SkillState::User);
        states.insert(name.to_owned(), SkillState::UserOnly);
        assert_eq!(effective_in(&states, name, true), SkillState::UserOnly);
    }

    #[test]
    fn bundled_defaults_enable_the_always_available_toolkit() {
        let Some(empty) = crate::test_env::temp_dir("PATH") else {
            return;
        };

        for name in [
            "skill-creator",
            "agent-mail",
            "cft-docs",
            "dc-browser-use-docs",
            "dc-docs",
            "dc-im-dingtalk-docs",
            "dc-im-discord-docs",
            "dc-im-feishu-docs",
            "dc-im-larksuite-docs",
            "dc-im-qq-docs",
            "dc-im-slack-docs",
            "dc-im-telegram-docs",
            "dc-im-wechat-docs",
            "dc-lsp-docs",
            "dc-toolscript-docs",
            "dc-vault",
            "llm-proxy-data-troubleshooting",
            "project-docs",
        ] {
            assert_eq!(bundled_default_state(name), SkillState::User, "{name}");
        }
        for name in ["android-debug", "codegraph", "docx", "task-template", "translate-zh-en"] {
            assert_eq!(bundled_default_state(name), SkillState::Off, "{name}");
        }
        // The same names outside the built-in tree keep the old defaults.
        assert_eq!(default_state("docx"), SkillState::User);
        assert_eq!(default_state("translate-zh-en"), SkillState::UserOnly);

        // A non-executable file on PATH is not an installed CodeGraph.
        let codegraph = empty.join(if cfg!(windows) {
            "codegraph.cmd"
        } else {
            "codegraph"
        });
        std::fs::write(&codegraph, b"fixture").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&codegraph, std::fs::Permissions::from_mode(0o644)).unwrap();
            assert_eq!(bundled_default_state("codegraph"), SkillState::Off);
            std::fs::set_permissions(&codegraph, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        assert_eq!(bundled_default_state("codegraph"), SkillState::Always);

        // The Android guide is listed only where adb is installed.
        std::fs::copy(&codegraph, codegraph.with_file_name(if cfg!(windows) { "adb.exe" } else { "adb" })).unwrap();
        assert_eq!(bundled_default_state("android-debug"), SkillState::User);
    }

    #[test]
    fn always_state_round_trips_and_marks_command_for_inline_injection() {
        assert_eq!("always".parse::<SkillState>().unwrap(), SkillState::Always);
        assert_eq!(SkillState::Always.label(), "always");
        let err = "bogus".parse::<SkillState>().unwrap_err().to_string();
        assert!(err.contains("always"), "{err}");

        let dir = tempfile::tempdir().unwrap();
        set(dir.path(), "style-guide", SkillState::Always).unwrap();
        assert_eq!(load(dir.path()).get("style-guide"), Some(&SkillState::Always));

        let mut commands = BTreeMap::from([
            ("style-guide".to_owned(), command("style-guide")),
            ("normal".to_owned(), command("normal")),
        ]);
        apply(&mut commands, &load(dir.path()));
        assert!(commands["style-guide"].always_inline);
        assert!(commands["style-guide"].model_invocable());
        assert!(!commands["normal"].always_inline);
    }

    #[test]
    fn bundled_paths_use_builtin_defaults_and_stored_states_win() {
        let root = PathBuf::from("data").join("skills").join("bundled");
        let mut docx = command("docx");
        docx.path = root.join("docx/SKILL.md");
        let mut creator = command("skill-creator");
        creator.path = root.join("skill-creator/SKILL.md");
        let mut commands = BTreeMap::from([
            ("docx".to_owned(), docx),
            ("skill-creator".to_owned(), creator),
        ]);

        apply_in(&mut commands, &BTreeMap::new(), Some(&root));
        assert!(!commands.contains_key("docx"));
        assert!(commands.contains_key("skill-creator"));

        // A user skill with a built-in name is not forced off.
        let mut user_docx = command("docx");
        user_docx.path = PathBuf::from("data").join("skills").join("docx/SKILL.md");
        let mut commands = BTreeMap::from([("docx".to_owned(), user_docx)]);
        apply_in(&mut commands, &BTreeMap::new(), Some(&root));
        assert!(commands.contains_key("docx"));

        // A stored state always beats the built-in default.
        let mut docx = command("docx");
        docx.path = root.join("docx/SKILL.md");
        let mut creator = command("skill-creator");
        creator.path = root.join("skill-creator/SKILL.md");
        let mut commands = BTreeMap::from([
            ("docx".to_owned(), docx),
            ("skill-creator".to_owned(), creator),
        ]);
        let states = BTreeMap::from([
            ("docx".to_owned(), SkillState::User),
            ("skill-creator".to_owned(), SkillState::Off),
        ]);
        apply_in(&mut commands, &states, Some(&root));
        assert!(commands.contains_key("docx"));
        assert!(!commands.contains_key("skill-creator"));
    }
}
