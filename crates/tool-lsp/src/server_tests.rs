use super::*;

#[tokio::test]
async fn installer_errors_do_not_echo_secrets() {
    let error = run(
        Path::new("node"),
        &[
            "-e",
            "console.log('permission denied private-marker'); process.exitCode=1",
        ],
        &[],
        &|_| {},
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(
        error.contains("Permission denied") && !error.contains("private-marker"),
        "{error}"
    );
}

#[test]
fn extensions_map_to_languages_and_ids_accept_aliases() {
    assert_eq!(
        for_extension("JAVA").map(|(language, id)| (language.id, id)),
        Some(("java", "java"))
    );
    assert_eq!(
        for_extension("tsx").map(|(_, id)| id),
        Some("typescriptreact")
    );
    assert!(for_extension("txt").is_none());
    assert_eq!(by_id("js").map(|language| language.id), Some("typescript"));
    assert_eq!(by_id("c++").map(|language| language.id), Some("cpp"));
    assert_eq!(
        by_id("C#").map(|language| language.command),
        Some("csharp-ls")
    );
    assert_eq!(
        for_extension("scss").map(|(language, id)| (language.id, id)),
        Some(("css", "scss"))
    );
    assert_eq!(
        for_extension("vue").map(|(language, _)| language.command),
        Some("vue-language-server")
    );
    assert!(initialization_options(by_id("html").unwrap()).is_none());
}

#[test]
fn rust_indexing_and_cargo_have_separate_concurrency_limits() {
    let options = initialization_options(by_id("rust").unwrap()).unwrap();
    assert_eq!(options["numThreads"], 2);
    assert_eq!(options["cachePriming"]["numThreads"], 1);
    assert_eq!(options["cargo"]["extraEnv"]["CARGO_BUILD_JOBS"], "1");
    assert!(initialization_options(by_id("python").unwrap()).is_none());
}

#[test]
fn missing_servers_explain_how_to_install() {
    let java = by_id("java").unwrap();
    let message = missing_message(java);
    assert!(
        message.contains("jdtls") && message.contains("`dcl lsp install java --yes`"),
        "{message}"
    );
    let cpp = by_id("cpp").unwrap();
    assert!(!missing_message(cpp).contains("lsp install"));
}

fn environment(path: PathBuf) -> PathBuf {
    std::fs::create_dir_all(&path).unwrap();
    std::fs::write(path.join("pyvenv.cfg"), "").unwrap();
    path
}

#[test]
fn python_environment_is_the_nearest_and_never_guessed() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path().canonicalize().unwrap();
    let project = root.join("app");
    std::fs::create_dir_all(project.join("src")).unwrap();
    let file = project.join("src/main.py");
    assert!(python_environments(&file, &root).is_empty());
    // Above the workspace is another project's business.
    environment(root.join(".venv"));
    assert!(python_environments(&file, &project).is_empty());
    assert_eq!(python_environments(&file, &root), [root.join(".venv")]);
    let named = environment(project.join("moomoo-test-venv"));
    assert_eq!(python_environments(&file, &root), [named.clone()]);
    let library = named.join("lib/python3/site-packages/pkg/mod.py");
    assert_eq!(python_environments(&library, &root), [named.clone()]);
    let second = environment(project.join("other-venv"));
    assert_eq!(python_environments(&file, &root), [named, second]);
    let conventional = environment(project.join(".venv"));
    assert_eq!(python_environments(&file, &root), [conventional.clone()]);
    // Outside the workspace the file's own project decides.
    std::fs::write(project.join("pyproject.toml"), "").unwrap();
    let elsewhere = root.join("elsewhere");
    assert_eq!(
        python_environments(&file, &elsewhere),
        [conventional.clone()]
    );
    std::fs::remove_dir_all(&conventional).unwrap();
    assert_eq!(python_environments(&file, &elsewhere).len(), 2);
}

#[test]
fn project_summary_names_only_languages_in_use_and_respects_plugins() {
    let root = tempfile::tempdir().unwrap();
    assert!(project_summary(root.path(), &[]).is_none());
    for file in ["a.py", "b.py", "main.cs", "notes.md"] {
        std::fs::write(root.path().join(file), "").unwrap();
    }
    let plugin = json!({"command":"no-such-csharp-server", "extensionToLanguage":{".cs":"csharp"}});
    let text = project_summary(root.path(), &[plugin]).unwrap();
    assert!(text.contains("Python"), "{text}");
    assert!(
        text.contains("missing, install no-such-csharp-server"),
        "{text}"
    );
    assert!(text.find("Python") < text.find("C#"), "{text}");
    assert!(!text.contains("Go ") && !text.contains("Rust"), "{text}");
}
