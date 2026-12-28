use super::{binding, bound, classify_failure, failure, script_failure, Backend};
use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use deepseek_code_vault::{valid_name, Zeroizing};
use ring::{aead, agreement, rand::SystemRandom};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{path::Path, time::Duration};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Destination {
    origin: String,
    selector: String,
    name: String,
    field: String,
}

// dsb's sensitive mode suppresses diagnostics, not the script result. Only
// ciphertext crosses that boundary. Each invocation uses a fresh key pair.
fn decrypt(private: agreement::EphemeralPrivateKey, result: &Value) -> Option<Zeroizing<String>> {
    let decode = |field: &str, limit: usize| {
        let text = result[field].as_str()?;
        if text.len() > base64::encoded_len(limit, true)? {
            return None;
        }
        STANDARD.decode(text).ok()
    };
    let peer = agreement::UnparsedPublicKey::new(&agreement::ECDH_P256, decode("key", 65)?);
    let nonce = aead::Nonce::try_assume_unique_for_key(&decode("nonce", 12)?).ok()?;
    let mut data = Zeroizing::new(decode("data", 65536 + aead::AES_256_GCM.tag_len())?);
    let key = agreement::agree_ephemeral(private, &peer, |shared| {
        let key = Zeroizing::new(<[u8; 32]>::from(Sha256::digest(shared)));
        aead::UnboundKey::new(&aead::AES_256_GCM, key.as_slice())
    })
    .ok()?
    .ok()?;
    let plain = aead::LessSafeKey::new(key)
        .open_in_place(nonce, aead::Aad::empty(), &mut data)
        .ok()?;
    Some(Zeroizing::new(std::str::from_utf8(plain).ok()?.to_owned()))
}

/// What the fixed script may say about a field it did not take. The page could
/// put anything in its reply, so only these words are passed on.
fn refusal(code: &str) -> Option<&'static str> {
    Some(match code {
        "origin" => "the page is not at the given HTTPS origin",
        "selector" => "the selector must match exactly one element",
        "hidden" => "the matched element is not visible",
        "masked" => "the value is masked; reveal it on the page first",
        "editable" => {
            "the matched field can be edited; use the read-only field that shows the new value"
        }
        "text" => "the matched element must hold only the value, as one word or in a code block",
        _ => return None,
    })
}

impl Backend {
    pub(super) async fn save_to_vault(
        &self,
        root: &Path,
        session: &str,
        args: Value,
        sent_to: &mut Option<i64>,
    ) -> Result<String> {
        let access = self.vault_access()?;
        let plan = SavePlan::new(args, &access)?;
        let id = binding::saved(root, session, self, None)?
            .context("Vault save requires a bound page")?;
        ensure!(
            self.task_active(id).await?,
            "Vault save requires an active page"
        );
        let params = json!({"code":SAVE_JS, "state":false, "sensitive":true,
            "args":plan.args.clone(),"timeoutMs":10000});
        // Never send the dsb reply (including errors, state and attachments) to the renderer.
        *sent_to = Some(id);
        let reply = self
            .command(id, "run_script", params, Duration::from_secs(15))
            .await
            .map_err(|e| failure(classify_failure(&e), SAVE_FAILED))?;
        if reply["ok"] != true {
            return Err(failure(script_failure(&reply), SAVE_FAILED));
        }
        let saved = plan.finish(&reply["data"]["result"], &self.vault_access()?)?;
        Ok(format!("{saved}\n{}", bound(id)))
    }
}

/// The fixed page script that encrypts a new credential for this host.
pub(super) const SAVE_JS: &str = include_str!("save.js");
pub(super) const SAVE_FAILED: &str =
    "Vault save failed; check the HTTPS origin and unique visible token field";

/// One Vault save: where the value goes and the key that decrypts it.
pub(super) struct SavePlan {
    name: String,
    field: String,
    private: agreement::EphemeralPrivateKey,
    /// The fixed script's arguments: origin, selector and public key.
    pub(super) args: Value,
}

impl SavePlan {
    /// Checks the destination before any page is touched.
    pub(super) fn new(args: Value, access: &deepseek_code_vault::References) -> Result<Self> {
        let Destination {
            origin,
            selector,
            name,
            field,
        } = serde_json::from_value(args)
            .ok()
            .context("Expected origin, selector, name and field")?;
        ensure!(
            valid_name(&name) && valid_name(&field),
            "Invalid Vault name or field"
        );
        ensure!(
            reqwest::Url::parse(&origin)
                .is_ok_and(|u| u.scheme() == "https" && u.origin().ascii_serialization() == origin)
                && !selector.trim().is_empty()
                && selector.len() <= 512,
            "Expected an exact HTTPS origin and a unique CSS selector"
        );
        if let Some(entry) = access.vault().list()?.iter().find(|e| e.name == name) {
            ensure!(
                entry.enabled
                    && !entry.fields.contains(&field)
                    && entry
                        .expires_at
                        .is_none_or(|t| t > chrono::Utc::now().timestamp()),
                "Vault field already exists or credential unavailable"
            );
        }
        let private =
            agreement::EphemeralPrivateKey::generate(&agreement::ECDH_P256, &SystemRandom::new())
                .ok()
                .context("Cannot initialize Vault transfer")?;
        let public = private
            .compute_public_key()
            .ok()
            .context("Cannot initialize Vault transfer")?;
        Ok(Self {
            name,
            field,
            private,
            args: json!({"origin":origin,"selector":selector,"publicKey":STANDARD.encode(public)}),
        })
    }

    /// Decrypts the fixed script's result and stores it.
    pub(super) fn finish(
        self,
        result: &Value,
        access: &deepseek_code_vault::References,
    ) -> Result<String> {
        if let Some(reason) = result["refused"].as_str().and_then(refusal) {
            anyhow::bail!("Vault save failed: {reason}. Nothing was saved");
        }
        let value = decrypt(self.private, result).context(SAVE_FAILED)?;
        access
            .vault()
            .insert_field(&self.name, &self.field, value)
            .map_err(|_| {
                anyhow::anyhow!("Vault insert not confirmed; check field metadata before retrying")
            })?;
        Ok(format!("Saved vault://{}/{}", self.name, self.field))
    }
}
