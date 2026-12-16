use deepseek_code_core::{
    db::session_store::DocumentCatalog,
    runtime::RuntimePaths,
    services::{magic_docs, EnvironmentCredentials, ServiceContext},
};
use std::{fs, process::Command, sync::Arc};

#[test]
fn magic_apply_yes_does_not_upgrade_explicit_modes() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let data = root.join("data");
    let file = root.join("sample.md");
    let original = "# MAGIC DOC: Test\n";
    fs::write(&file, original).unwrap();
    let paths = RuntimePaths::new(data.clone()).unwrap();
    let context = ServiceContext::open(paths, Arc::new(EnvironmentCredentials)).unwrap();
    let doc = magic_docs::check(&context, root, &file).unwrap();
    context
        .db
        .save_preview(&magic_docs::Preview {
            id: "preview".into(),
            document_id: doc.id,
            original: original.into(),
            proposed: "changed".into(),
            diff: String::new(),
        })
        .unwrap();
    drop(context);
    let apply = |mode| {
        Command::new(env!("CARGO_BIN_EXE_dcl"))
            .current_dir(root)
            .arg("--data-dir")
            .arg(&data)
            .args([
                "--permission-mode",
                mode,
                "magic-docs",
                "apply",
                "preview",
                "--yes",
            ])
            .output()
            .unwrap()
    };
    for mode in ["ask", "dont-ask", "plan", "auto"] {
        let result = apply(mode);
        assert!(!result.status.success(), "{mode}: {result:?}");
        let error = String::from_utf8_lossy(&result.stderr);
        assert!(
            error.contains(if mode == "auto" {
                "non-auto mode"
            } else {
                "requires edit permission"
            }),
            "{mode}: {error}"
        );
        assert_eq!(fs::read_to_string(&file).unwrap(), original);
    }
    let result = apply("accept-edits");
    assert!(result.status.success(), "{result:?}");
    assert_eq!(fs::read_to_string(file).unwrap(), "changed");
}
