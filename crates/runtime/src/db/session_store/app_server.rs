//! App Server's editable submissions are not Worker inputs. Store them in the
//! incarnation-bound shard: local settings are exported, but not forked.
use super::{state, SessionDb, SessionRead, SessionWrite};
use anyhow::{ensure, Context, Result};
use rusqlite::Connection;
use serde_json::{json, Value};

const QUEUE: &str = "app-server.queue.v1";
const GIT: &str = "app-server.git.v1";

fn read(c: &Connection, key: &str) -> Result<Option<Value>> {
    state::local(c, key)?
        .map(|raw| Ok(serde_json::from_str(&raw)?))
        .transpose()
}

fn queue(c: &Connection) -> Result<(i64, Value)> {
    let Some(mut data) = read(c, QUEUE)? else {
        return Ok((0, Value::Null));
    };
    let revision = data
        .as_object_mut()
        .and_then(|object| object.remove("revision"))
        .and_then(|v| v.as_i64())
        .context("Missing App Server queue revision")?;
    ensure!(
        revision >= 0 && data["items"].is_array() && data["paused"].is_boolean(),
        "Invalid App Server queue"
    );
    Ok((revision, data))
}

fn store_queue(c: &Connection, revision: i64, mut data: Value) -> Result<()> {
    if data.is_null() {
        data = json!({"items":[], "paused":false});
    }
    ensure!(
        revision >= 0 && data["items"].is_array() && data["paused"].is_boolean(),
        "Invalid App Server queue"
    );
    data["revision"] = json!(revision);
    state::set_local(c, QUEUE, &data.to_string())
}

fn next(revision: i64) -> Result<i64> {
    revision
        .checked_add(1)
        .context("App Server queue revision exhausted")
}

fn save_identity(c: &Connection, message: &str, input: &Value) -> Result<()> {
    ensure!(
        input["turn"].is_string()
            && input["id"].is_string()
            && (input["clientId"].is_null() || input["clientId"].is_string()),
        "Invalid App Server identity"
    );
    let identity = json!({"turn":input["turn"], "id":input["id"], "clientId":input["clientId"]});
    state::set_local(
        c,
        &format!("app-server.input.{message}"),
        &identity.to_string(),
    )
}

impl SessionRead<'_> {
    pub fn app_input(&self, message: &str) -> Result<Option<Value>> {
        read(self.0, &format!("app-server.input.{message}"))
    }
}

impl SessionDb {
    pub fn app_git_info(&self) -> Result<Value> {
        self.read(|r| Ok(read(r.0, GIT)?.unwrap_or_default()))
    }

    pub fn save_app_git_info(&self, git: &Value) -> Result<()> {
        self.write(|w| state::set_local(w.0, GIT, &git.to_string()))
    }

    pub fn app_queue(&self) -> Result<(i64, Value)> {
        self.read(|r| queue(r.0))
    }

    pub fn save_app_queue(&self, revision: i64, data: &Value) -> Result<()> {
        self.write(|w| {
            ensure!(
                queue(w.0)?.0 == revision,
                "queue changed in another app-server; refresh and retry"
            );
            store_queue(w.0, next(revision)?, data.clone())
        })
    }

    /// Merge a failed launch with concurrent edits rather than overwriting
    /// their snapshot or losing the pause to a revision conflict.
    pub fn pause_app_queue(&self, claim: Option<&Value>) -> Result<()> {
        self.write(|w| {
            let (revision, mut data) = queue(w.0)?;
            if data.is_null() {
                data = json!({"items":[]});
            }
            if !data["claim"].is_null() {
                ensure!(
                    Some(&data["claim"]) == claim,
                    "Another App Server owns this queue"
                );
                data.as_object_mut().unwrap().remove("claim");
            }
            data["paused"] = json!(true);
            store_queue(w.0, next(revision)?, data)
        })
    }

    /// For local commands there is no user row. Accept before executing any
    /// command side effects; a dead worker must not run them again on resume.
    pub fn accept_app_command(&self, input: &Value) -> Result<()> {
        self.write(|w| w.accept_app_input(self.incarnation(), input, None))
    }

    /// Record the correspondence before making a steer visible to the native
    /// queue. Its delivery transaction will have the actual storage row ID.
    pub fn prepare_app_steer(&self, request: &str, identity: &Value) -> Result<()> {
        ensure!(
            request.starts_with("app-steer:")
                && identity["incarnation"] == self.incarnation()
                && identity["claim"].is_null(),
            "Invalid App Server steer"
        );
        self.write(|w| {
            state::set_local(
                w.0,
                &format!("app-server.pending.{request}"),
                &identity.to_string(),
            )
        })
    }

    pub fn discard_app_steer(&self, request: &str) -> Result<()> {
        self.write(|w| w.clear_app_steer(request))
    }

    /// Copy a legacy snapshot exactly once. Old sidecars do not have an
    /// incarnation, so never attach a mapping set belonging to another shard.
    pub fn import_app_server(
        &self,
        git: &Value,
        revision: i64,
        data: &Value,
        inputs: &Value,
    ) -> Result<bool> {
        self.write(|w| w.import_app_server(git, revision, data, inputs))
    }
}

impl SessionWrite<'_> {
    pub(super) fn import_app_server(
        &self,
        git: &Value,
        revision: i64,
        data: &Value,
        inputs: &Value,
    ) -> Result<bool> {
        let inputs = inputs
            .as_object()
            .context("Expected App Server input map")?;
        if self
            .0
            .prepare(
                "SELECT 1 FROM deepseek_code_peripheral_settings WHERE key GLOB 'app-server.*'",
            )?
            .exists([])?
        {
            return Ok(false);
        }
        let mut native = self.0.prepare(
            "SELECT 1 FROM deepseek_code_messages WHERE id=?1 AND role='user'
             UNION ALL SELECT 1 FROM deepseek_code_delivery_receipts WHERE delivery_id=?1 AND kind='tool'",
        )?;
        let mut matched = false;
        for (message, identity) in inputs {
            if native.exists([message])? {
                save_identity(self.0, message, identity)?;
                matched = true;
            }
        }
        if !inputs.is_empty() && !matched {
            return Ok(false);
        }
        state::set_local(self.0, GIT, &git.to_string())?;
        store_queue(self.0, revision, data.clone())?;
        Ok(true)
    }

    pub(super) fn accept_app_input(
        &self,
        incarnation: &str,
        input: &Value,
        message: Option<&str>,
    ) -> Result<()> {
        ensure!(
            input["incarnation"] == incarnation,
            "Stale App Server session"
        );
        if !input["claim"].is_null() {
            let (revision, mut data) = queue(self.0)?;
            let claim = &input["claim"];
            ensure!(
                claim["token"].is_string() && data["claim"] == *claim,
                "Stale App Server queue claim"
            );
            let items = data["items"]
                .as_array_mut()
                .context("Invalid App Server queue")?;
            let pos = items
                .iter()
                .position(|i| i["id"] == claim["id"])
                .context("Missing claimed submission")?;
            items.remove(pos);
            data.as_object_mut().unwrap().remove("claim");
            store_queue(self.0, next(revision)?, data)?;
        }
        if let Some(message) = message {
            save_identity(self.0, message, input)?;
        }
        Ok(())
    }

    fn clear_app_steer(&self, request: &str) -> Result<()> {
        self.0.execute(
            "DELETE FROM deepseek_code_peripheral_settings WHERE key=?1",
            [format!("app-server.pending.{request}")],
        )?;
        Ok(())
    }

    pub(super) fn accept_app_steer(&self, request: &str, message: &str) -> Result<()> {
        if request.starts_with("app-steer:") {
            if let Some(input) = read(self.0, &format!("app-server.pending.{request}"))? {
                save_identity(self.0, message, &input)?;
                self.clear_app_steer(request)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::Stores;
    use super::*;

    #[test]
    fn mapping_failure_rolls_back_admission_and_reclaim_fences_old_workers() -> Result<()> {
        let root = tempfile::tempdir()?;
        let stores = Stores::open(root.path())?;
        let session = stores.create("atomic", Default::default())?;
        let claim = json!({"id":"second", "token":"old"});
        let mut data =
            json!({"items":[{"id":"first"},{"id":"second"}],"paused":false,"claim":claim});
        session.save_app_queue(0, &data)?;
        let mut input = json!({"incarnation":session.incarnation(),"turn":"live","id":"live-user","clientId":"phone","claim":claim});
        let failed = session.write(|w| {
            w.0.execute_batch("CREATE TEMP TRIGGER fail_mapping BEFORE INSERT ON deepseek_code_peripheral_settings
                WHEN NEW.key GLOB 'app-server.input.*' BEGIN SELECT RAISE(ABORT, 'identity unavailable'); END;")?;
            let id = w.append("user", "same")?;
            w.accept_app_input(session.incarnation(), &input, Some(&id))
        });
        assert!(format!("{:#}", failed.unwrap_err()).contains("identity unavailable"));
        let reopened = stores.open_session("atomic")?;
        assert!(reopened.read(|r| r.messages())?.is_empty());
        assert_eq!(reopened.app_queue()?, (1, data.clone()));
        data["claim"]["token"] = json!("retry");
        reopened.save_app_queue(1, &data)?;
        let admit = |identity: &Value| {
            reopened.admit_prompt_with_identity("same", None, "typed", None, Some(identity))
        };
        assert!(admit(&input).is_err());
        input["claim"] = data["claim"].clone();
        let message = admit(&input)?;
        // No parent acknowledgement: a retry after reopening must not append again.
        let recovered = stores.open_session("atomic")?;
        assert!(recovered
            .admit_prompt_with_identity("same", None, "typed", None, Some(&input))
            .is_err());
        assert_eq!(recovered.read(|r| r.messages())?.len(), 1);
        assert_eq!(
            recovered.app_queue()?,
            (3, json!({"items":[{"id":"first"}],"paused":false}))
        );
        assert_eq!(
            recovered.read(|r| r.app_input(&message))?,
            Some(json!({"turn":"live", "id":"live-user", "clientId":"phone"}))
        );
        Ok(())
    }
}
