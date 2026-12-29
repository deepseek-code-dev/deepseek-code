use super::*;
use crate::tools::{
    brush_shell,
    shell_files::{self, Request, HOST, REMOTE},
};
use std::time::Duration;
use tokio::sync::mpsc;

fn request(args: &[&str]) -> Request {
    Request {
        command: "dc-lsp".into(),
        args: args.iter().map(|arg| arg.to_string()).collect(),
        cwd: std::env::current_dir()
            .unwrap()
            .to_string_lossy()
            .into_owned(),
        stdin: None,
    }
}

#[test]
fn aliases_and_native_names_have_the_same_one_based_input() {
    for (alias, name) in [
        ("definition", "goToDefinition"),
        ("references", "findReferences"),
        ("hover", "hover"),
        ("implementation", "goToImplementation"),
        ("prepare", "prepareCallHierarchy"),
        ("incoming", "incomingCalls"),
        ("outgoing", "outgoingCalls"),
    ] {
        let (tool, input) = request(&[alias, "a.rs", "2", "3"]).parse().unwrap();
        assert_eq!(tool, "LSP");
        assert_eq!(input["operation"], name);
        assert_eq!(input["line"], 2);
        assert_eq!(input["character"], 3);
        assert_eq!(input, request(&[name, "a.rs", "2", "3"]).parse().unwrap().1);
    }
    for (alias, name) in [
        ("symbols", "documentSymbol"),
        ("diagnostics", "diagnostics"),
    ] {
        let (_, input) = request(&[alias, "a.rs"]).parse().unwrap();
        assert_eq!(input["operation"], name);
        assert_eq!(input["line"], 1);
        assert_eq!(input["character"], 1);
    }
    let (_, search) = request(&["search", "a.rs", "a b"]).parse().unwrap();
    assert_eq!(search["operation"], "workspaceSymbol");
    assert_eq!(search["query"], "a b");
    assert_eq!(
        search,
        request(&["search", "a b", "--file", "a.rs"])
            .parse()
            .unwrap()
            .1
    );
}

#[test]
fn native_json_rebases_both_paths_and_rejects_private_options() {
    let mut input = json!({"operation":"hover","filePath":"a.py","line":1,"character":2,"pythonEnv":".venv","raw":true,"timeout_secs":120});
    let (_, parsed) = request(&["--json", &input.to_string()]).parse().unwrap();
    let cwd = std::env::current_dir().unwrap();
    assert_eq!(parsed["filePath"], json!(cwd.join("a.py")));
    assert_eq!(parsed["pythonEnv"], json!(cwd.join(".venv")));
    assert_eq!(parsed["raw"], true);
    assert_eq!(parsed["timeout_secs"], 120);
    for key in [
        "server",
        "env",
        "args",
        "path",
        "action",
        "position_base",
        "reuse",
        "settings",
        "initialization_options",
        "__approved",
    ] {
        input[key] = json!("injected");
        assert!(
            request(&["--json", &input.to_string()]).parse().is_err(),
            "{key}"
        );
        input.as_object_mut().unwrap().remove(key);
    }
    for invalid in [
        request(&["definition", "a.rs"]),
        request(&["hover", "a.rs", "0", "1"]),
        request(&["hover", "a.rs", "2", "-1"]),
        request(&["search", "a.rs"]),
        request(&["unknown", "a.rs"]),
        request(&["symbols", ""]),
        request(&[
            "--json",
            r#"{"operation":"symbols","filePath":"a.rs","timeout_secs":121}"#,
        ]),
        request(&[
            "--json",
            r#"{"operation":"symbols","filePath":"a.rs","raw":{}}"#,
        ]),
    ] {
        assert!(invalid.parse().is_err());
    }
}

#[tokio::test]
async fn brush_pipe_uses_live_cwd_and_only_the_host_response() {
    let dir = tempfile::tempdir().unwrap();
    let pkg = dir.path().join("pkg");
    std::fs::create_dir(&pkg).unwrap();
    let (tx, mut requests) = mpsc::channel(1);
    let run = HOST.scope(
        Some(tx),
        brush_shell::execute(
            "cd pkg && dc-lsp symbols a.rs | cat",
            dir.path(),
            Duration::from_secs(10),
            None,
        ),
    );
    let serve = async {
        let (req, reply) = requests.recv().await.expect("missing host request");
        let (tool, input) = req.parse().unwrap();
        assert_eq!(tool, "LSP");
        assert_eq!(input["filePath"], json!(pkg.join("a.rs")));
        reply.send(Ok(r#"{"result":["host"]}"#.into())).unwrap();
    };
    let (out, ()) = tokio::join!(run, serve);
    let out = out.unwrap();
    assert_eq!(out.exit_code, 0, "{}", out.stderr);
    assert_eq!(
        serde_json::from_str::<Value>(&out.stdout).unwrap(),
        json!({"result":["host"]})
    );
}

#[tokio::test]
async fn help_is_local_but_queries_require_host_and_propagate_denials() {
    let req = request(&["symbols", "a.rs"]);
    let run = || shell_files::run("dc-lsp", &req.args, &req.cwd, std::io::empty());
    let help = shell_files::run("dc-lsp", &["--help".into()], &req.cwd, std::io::empty())
        .await
        .unwrap();
    assert!(help.contains("dc-lsp search"));
    assert!(run().await.unwrap_err().to_string().contains("foreground"));
    let (tx, mut requests) = mpsc::channel(1);
    let bridge = HOST
        .scope(Some(tx), crate::tools::brush_mcp::start_bridge(None, None))
        .await
        .unwrap();
    let remote = REMOTE.scope(Some((bridge.addr.clone(), bridge.token.clone())), run());
    let deny = async {
        let (req, reply) = requests.recv().await.unwrap();
        assert_eq!(req.parse().unwrap().0, "LSP");
        reply.send(Err(anyhow::anyhow!("LSP disabled"))).unwrap();
    };
    let (answer, ()) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(remote, deny)
    })
    .await
    .unwrap();
    assert!(answer.unwrap_err().to_string().contains("LSP disabled"));
}
