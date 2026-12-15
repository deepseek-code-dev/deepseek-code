use crate::{Action, Entry, Kind, Secret};
use anyhow::{anyhow, bail, ensure, Result};
use reqwest::{header::HeaderValue, Client, Method, Request, Url};
use serde_json::{json, Value};
use std::time::Duration;
use zeroize::Zeroizing;

const ACCOUNTS: &str = "https://api.cloudflare.com/client/v4/accounts/";
const MAX_BODY: usize = 1024 * 1024;

fn label(s: &str) -> bool {
    (1..=63).contains(&s.len())
        && !s.starts_with('-')
        && !s.ends_with('-')
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

fn project_name(s: &str) -> bool {
    label(s) && !s.bytes().any(|b| b.is_ascii_uppercase())
}

fn https(target: &str) -> Result<Url> {
    let invalid = "Expected an exact HTTPS URL without credentials, query or fragment";
    ensure!(
        target.starts_with("https://")
            && target.bytes().all(|b| b.is_ascii_graphic())
            && !target.contains(['\\', '%', '@', '?', '#']),
        "{invalid}"
    );
    let url = Url::parse(target).map_err(|_| anyhow!(invalid))?;
    // Reject parser rewrites (including dot segments) except the implicit root path.
    ensure!(
        url.as_str() == target
            || (url.path() == "/" && url.as_str().strip_suffix('/') == Some(target)),
        "{invalid}"
    );
    Ok(url)
}

fn pages_project(target: &str) -> Result<Option<&str>> {
    let invalid = "Invalid Cloudflare Pages target";
    let (account, suffix) = target
        .strip_prefix(ACCOUNTS)
        .and_then(|s| s.split_once("/pages/projects"))
        .ok_or_else(|| anyhow!(invalid))?;
    ensure!(
        account.len() == 32 && account.bytes().all(|b| b.is_ascii_hexdigit()),
        "{invalid}"
    );
    if suffix.is_empty() {
        return Ok(None);
    }
    let name = suffix.strip_prefix('/').filter(|s| project_name(s));
    ensure!(name.is_some(), "{invalid}");
    Ok(name)
}

fn http_method(s: &str) -> bool {
    matches!(s, "GET" | "POST" | "PUT" | "PATCH" | "DELETE")
}

pub(crate) fn validate(entry: &Entry) -> Result<()> {
    let target = &entry.target;
    if entry.operations.is_empty()
        && (target.is_empty() || (target.len() <= 253 && target.split('.').all(label)))
    {
        return Ok(());
    }
    ensure!(
        !matches!(entry.kind, Kind::SshKey | Kind::Database),
        "Storage-only credentials require a hostname or empty target and no operations"
    );
    let url = https(target)?;
    if entry.operations.is_empty() {
        return Ok(());
    }
    if entry.operations.iter().all(|s| http_method(s)) {
        ensure!(
            url.host_str().map(|s| s.trim_end_matches('.')) != Some("api.cloudflare.com")
                || !url.path().contains("/pages/projects"),
            "Use dedicated Pages operations for Cloudflare Pages"
        );
        return Ok(());
    }
    ensure!(
        matches!(entry.kind, Kind::Bearer | Kind::OAuth),
        "Pages requires bearer authentication"
    );
    let project = pages_project(target)?;
    for operation in &entry.operations {
        ensure!(
            matches!(
                (operation.as_str(), project),
                ("pages.list", None) | ("pages.create" | "pages.deploy", Some(_))
            ),
            "Operation not valid for Pages target"
        );
    }
    Ok(())
}

pub(crate) fn authorize(entry: &Entry, action: &Action) -> Result<()> {
    validate(entry)?;
    ensure!(
        entry.operations.iter().any(|s| s == action.operation()),
        "Operation not granted"
    );
    match action {
        Action::Request { method, url, body } => {
            ensure!(
                http_method(method) && url == &entry.target,
                "Request not granted"
            );
            if let Some(body) = body {
                ensure!(method != "GET", "GET does not accept a body");
                ensure!(body.to_string().len() <= MAX_BODY, "Request body too large");
            }
        }
        Action::Exec { operation, project } => ensure!(
            !http_method(operation) && project.as_deref() == pages_project(&entry.target)?,
            "Pages operation or project not granted"
        ),
    }
    Ok(())
}

fn request(client: &Client, entry: &Entry, action: &Action, secret: &Secret) -> Result<Request> {
    authorize(entry, action)?;
    let target = entry.target.as_str();
    let builder = match action {
        Action::Request { method, body, .. } => {
            let method =
                Method::from_bytes(method.as_bytes()).map_err(|_| anyhow!("Bad method"))?;
            let req = client.request(method, target);
            match body {
                Some(value) => req.json(value),
                None => req,
            }
        }
        Action::Exec { operation, project } => match operation.as_str() {
            "pages.list" => client.get(target),
            "pages.create" => {
                let (collection, _) = target
                    .rsplit_once('/')
                    .ok_or_else(|| anyhow!("Bad target"))?;
                client.post(collection).json(&json!({
                    "name": project,
                    "production_branch": "main",
                }))
            }
            // No files, manifest, or branch override: build the connected production branch.
            "pages.deploy" => client
                .post(format!("{target}/deployments"))
                .multipart(reqwest::multipart::Form::new().text("commit_dirty", "false")),
            _ => bail!("Unknown Pages operation"),
        },
    };
    let value = secret.value.as_str();
    let username = secret.username.as_str();
    ensure!(
        !value.is_empty() && !value.chars().any(char::is_control),
        "Invalid credential"
    );
    match entry.kind {
        Kind::Bearer | Kind::OAuth => builder.bearer_auth(value),
        Kind::Basic => {
            ensure!(
                !username.is_empty()
                    && !username.contains(':')
                    && !username.chars().any(char::is_control),
                "Invalid Basic username"
            );
            builder.basic_auth(username, Some(value))
        }
        Kind::ApiKey => {
            let mut key = HeaderValue::from_str(value).map_err(|_| anyhow!("Invalid API key"))?;
            key.set_sensitive(true);
            builder.header("X-API-Key", key)
        }
        _ => bail!("Storage-only credential"),
    }
    .build()
    .map_err(|_| anyhow!("Could not build Vault request"))
}

fn pages_result(operation: &str, bytes: &[u8], secret: &Secret) -> Result<Value> {
    let invalid = "Invalid Pages response";
    let response: Value = serde_json::from_slice(bytes).map_err(|_| anyhow!(invalid))?;
    ensure!(response["success"] == true, "Pages operation failed");
    if operation != "pages.list" {
        return Ok(json!({"success": true}));
    }
    let projects = response["result"]
        .as_array()
        .ok_or_else(|| anyhow!(invalid))?;
    let mut names = Vec::new();
    for project in projects {
        let name = project["name"].as_str().ok_or_else(|| anyhow!(invalid))?;
        ensure!(
            project_name(name)
                && !name.contains(secret.value.as_str())
                && (secret.username.is_empty() || !name.contains(secret.username.as_str())),
            "{invalid}"
        );
        names.push(name);
    }
    let more = response["result_info"]["total_pages"]
        .as_u64()
        .map(|n| n > 1);
    Ok(json!({"projects": names, "has_more": more}))
}

pub(crate) async fn execute(entry: &Entry, action: &Action, secret: &Secret) -> Result<Value> {
    let client = Client::builder()
        .https_only(true)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|_| anyhow!("Could not initialize Vault HTTPS"))?;
    let req = request(&client, entry, action, secret)?;
    let response = client
        .execute(req)
        .await
        .map_err(|_| anyhow!("Vault HTTPS request failed"))?;
    result(response, action, secret).await
}

async fn result(
    mut response: reqwest::Response,
    action: &Action,
    secret: &Secret,
) -> Result<Value> {
    let status = response.status();
    ensure!(
        status.is_success(),
        "Vault HTTPS returned status {}",
        status.as_u16()
    );
    // Arbitrary services can echo credentials under any field name or encoding.
    let Action::Exec { operation, .. } = action else {
        return Ok(json!({"status": status.as_u16()}));
    };
    let mut bytes = Zeroizing::new(Vec::new());
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| anyhow!("Pages response failed"))?
    {
        ensure!(
            chunk.len() <= MAX_BODY - bytes.len(),
            "Pages response too large"
        );
        bytes.extend_from_slice(&chunk);
    }
    pages_result(operation, &bytes, secret)
}

#[cfg(test)]
mod tests;
