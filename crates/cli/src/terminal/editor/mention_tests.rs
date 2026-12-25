use super::*;

#[test]
fn mentions_complete_project_files_and_skip_build_output() {
    let dir = tempfile::tempdir().unwrap();
    for file in [
        "src/main.rs",
        "src/lib.rs",
        "README.md",
        "node_modules/x/index.js",
        ".git/config",
        "target/debug/app",
    ] {
        let path = dir.path().join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "").unwrap();
    }
    let files = deepseek_code_core::services::project_files::list(dir.path());
    assert_eq!(files, ["README.md", "src/", "src/lib.rs", "src/main.rs"]);
    assert_eq!(mention("explain @src/ma"), Some("src/ma"));
    assert_eq!(mention("no mention here"), None);
    let found = mention_matches(&files, "ma");
    assert_eq!(found[0].0, "@src/main.rs");
    // The directory comes first, then what it holds.
    let names: Vec<String> = mention_matches(&files, "src")
        .into_iter()
        .map(|(name, _)| name)
        .collect();
    assert_eq!(names, ["@src/", "@src/lib.rs", "@src/main.rs"]);
}
