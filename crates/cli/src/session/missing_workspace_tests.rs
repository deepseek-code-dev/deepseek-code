use super::*;

fn fixture_selection() -> Selection {
    Selection {
        providers: vec![serde_json::from_value(json!({
            "id":"fixture","name":"Fixture","base_url":"http://127.0.0.1:1",
            "api_key":"unused","api_format":"openai","enabled":true,
            "models":[{"id":"fixture","name":"Fixture","enabled":true,
                "supports_vision":false,"supports_web_search":false}]
        }))
        .unwrap()],
        provider_id: "fixture".into(),
        model: "fixture".into(),
    }
}

fn fixture_cli() -> Cli {
    Cli::try_parse_with_mode_source(["dcl", "--permission-mode", "ask"]).unwrap()
}

struct Fixture {
    root: tempfile::TempDir,
    paths: RuntimePaths,
    first: String,
    second: String,
    session: Session,
}

async fn fixture() -> Fixture {
    let root = tempfile::tempdir().unwrap();
    let paths = RuntimePaths::new(root.path().join("data")).unwrap();
    let first = root.path().join("first");
    let second = root.path().join("second");
    std::fs::create_dir(&first).unwrap();
    std::fs::create_dir(&second).unwrap();
    let store = SessionStore::new(paths.open_database().unwrap());
    let first_id = store.create(&first, "fixture", "fixture").unwrap();
    let second_id = store.create(&second, "fixture", "fixture").unwrap();
    store.append(&second_id, "user", "history that must survive").unwrap();
    let session = Session::open(&fixture_cli(), &paths, fixture_selection(), Some(&first_id))
        .await
        .unwrap();
    Fixture {
        root,
        paths,
        first: first_id,
        second: second_id,
        session,
    }
}

#[tokio::test]
async fn missing_directory_resumes_read_only_then_restores_writable_mode() {
    let mut fixture = fixture().await;
    // The first valid session owns lifecycle hooks. Missing-directory
    // admission must suspend them without forgetting that ownership.
    fixture.session.host_lifecycle_owned = true;
    fixture.session.lifecycle_owned = true;
    let second_path = fixture.root.path().join("second");
    let original = fixture.root.path().join("offline");
    std::fs::rename(&second_path, &original).unwrap();
    let before = fixture
        .session
        .store
        .db
        .conversation_metadata(&fixture.second)
        .unwrap()
        .unwrap();

    fixture
        .session
        .resume_saved(&fixture.paths, &fixture.second)
        .await
        .unwrap();
    assert!(fixture.session.is_missing_workspace());
    assert!(!fixture.session.lifecycle_owned);
    assert!(fixture.session.host_lifecycle_owned);
    let missing = fixture.session.missing_workspace().unwrap();
    assert!(missing.path.ends_with("second"));
    assert!(missing.missing_path.ends_with("second"));
    assert!(missing.reason.contains("Directory no longer exists"));
    assert_eq!(fixture.session.permission_mode(), "read-only");
    assert_eq!(fixture.session.workspace, missing.path);
    assert_eq!(
        fixture.session.store.history(&fixture.second).unwrap()[0]["content"],
        "history that must survive"
    );
    assert!(fixture
        .session
        .ensure_writable_workspace("test mutation")
        .is_err());
    assert!(fixture.session.clear().await.is_err());
    assert!(fixture
        .session
        .branch_saved(&fixture.paths, "branch")
        .await
        .is_err());
    assert!(fixture.session.set_permission_mode("ask").await.is_err());
    assert!(fixture.session.cycle_permission_mode().await.is_err());
    assert!(fixture.session.start_hooks("resume").await.is_err());
    assert!(fixture
        .session
        .wake_hooks(&fixture_cli(), &mut None)
        .await
        .is_err());
    assert!(fixture
        .session
        .turn_initial_hook(&fixture_cli(), "hook", &mut None, false)
        .await
        .is_err());
    assert!(fixture.session.sync_workspace().is_ok());
    assert!(fixture
        .session
        .store
        .db
        .resume_code(&fixture.second)
        .is_err());
    let session_memory = fixture.session.selected_session().unwrap().memory_directory();
    assert!(!session_memory.exists());
    // Read-only admission never writes the target's permission mode.
    assert_eq!(
        deepseek_code_core::services::session_permission_mode::load(
            &fixture.session.store.db,
            &fixture.second
        )
        .unwrap(),
        None
    );
    let after = fixture
        .session
        .store
        .db
        .conversation_metadata(&fixture.second)
        .unwrap()
        .unwrap();
    assert_eq!(after.updated_at, before.updated_at);
    assert_eq!(after.message_count, before.message_count);

    // An empty replacement must not inherit the original project's trust.
    std::fs::create_dir(&second_path).unwrap();
    let error = fixture
        .session
        .resume_saved(&fixture.paths, &fixture.second)
        .await
        .unwrap_err();
    assert!(format!("{error:#}").contains("Project directory was replaced"));
    assert!(fixture.session.is_missing_workspace());
    std::fs::remove_dir(&second_path).unwrap();
    std::fs::rename(&original, &second_path).unwrap();
    fixture
        .session
        .resume_saved(&fixture.paths, &fixture.second)
        .await
        .unwrap();
    assert!(!fixture.session.is_missing_workspace());
    assert_eq!(fixture.session.id, fixture.second);
    assert_eq!(
        fixture.session.workspace.canonicalize().unwrap(),
        second_path.canonicalize().unwrap()
    );
    assert_ne!(fixture.session.permission_mode(), "read-only");
    assert_eq!(std::fs::read(session_memory.join("MEMORY.md")).unwrap(), b"");
    assert!(fixture.session.lifecycle_owned);
    assert!(fixture.session.set_permission_mode("ask").await.is_ok());

    // A later switch back to the first session stays writable too.
    fixture
        .session
        .resume_saved(&fixture.paths, &fixture.first)
        .await
        .unwrap();
    assert!(!fixture.session.is_missing_workspace());
    assert_eq!(fixture.session.id, fixture.first);
    fixture.session.close().await.unwrap();
}

#[tokio::test]
async fn interactive_startup_opens_a_missing_directory_while_strict_open_fails() {
    let root = tempfile::tempdir().unwrap();
    let paths = RuntimePaths::new(root.path().join("data")).unwrap();
    let project = root.path().join("gone");
    std::fs::create_dir(&project).unwrap();
    let store = SessionStore::new(paths.open_database().unwrap());
    let id = store.create(&project, "fixture", "fixture").unwrap();
    store.append(&id, "user", "saved history").unwrap();
    std::fs::remove_dir_all(&project).unwrap();

    assert!(Session::open(
        &fixture_cli(),
        &paths,
        fixture_selection(),
        Some(&id)
    )
    .await
    .is_err());
    let session = Session::open_interactive(
        &fixture_cli(),
        &paths,
        fixture_selection(),
        Some(&id),
    )
    .await
    .unwrap();
    assert!(session.is_missing_workspace());
    assert_eq!(session.id, id);
    assert_eq!(
        session.store.history(&id).unwrap()[0]["content"],
        "saved history"
    );
    assert_eq!(session.permission_mode(), "read-only");
    session.close().await.unwrap();
}

#[tokio::test]
async fn missing_directory_opens_when_its_saved_provider_is_gone() {
    let root = tempfile::tempdir().unwrap();
    let paths = RuntimePaths::new(root.path().join("data")).unwrap();
    let first = root.path().join("first");
    let second = root.path().join("second");
    std::fs::create_dir(&first).unwrap();
    std::fs::create_dir(&second).unwrap();
    let store = SessionStore::new(paths.open_database().unwrap());
    let first_id = store.create(&first, "fixture", "fixture").unwrap();
    let second_id = store.create(&second, "deleted", "deleted").unwrap();
    store.append(&second_id, "user", "keep me").unwrap();
    let mut session = Session::open(
        &fixture_cli(),
        &paths,
        fixture_selection(),
        Some(&first_id),
    )
    .await
    .unwrap();
    std::fs::remove_dir_all(&second).unwrap();

    session.resume_saved(&paths, &second_id).await.unwrap();
    assert!(session.is_missing_workspace());
    let state = session.binding_state();
    assert_eq!(state.provider_id, "deleted");
    assert_eq!(state.model, "deleted");
    assert!(state.observation_only);
    assert!(session.ensure_writable_workspace("turn").is_err());
    assert!(session.turn(
        &fixture_cli(),
        "hello",
        &mut None,
        TurnOrigin::User("hello")
    )
    .await
    .is_err());
    session.close().await.unwrap();
}

#[tokio::test]
async fn status_and_model_labels_render_missing_directories() {
    let mut fixture = fixture().await;
    std::fs::remove_dir_all(fixture.root.path().join("second")).unwrap();
    fixture
        .session
        .resume_saved(&fixture.paths, &fixture.second)
        .await
        .unwrap();
    let label = crate::session_commands::model_label(&fixture.session).await;
    assert!(label.contains("read-only (directory missing)"), "{label}");
    let status = crate::status_commands::text(&fixture.session, "")
        .await
        .unwrap();
    assert!(status.contains("missing"), "{status}");
    assert!(status.contains("read-only"), "{status}");
    assert!(!status.contains("Language servers"), "{status}");
    let payload = crate::statusline_commands::payload(&fixture.session)
        .await
        .unwrap();
    assert_eq!(payload["model"]["id"], "fixture");
    assert_eq!(
        payload["cwd"],
        fixture.session.workspace.to_string_lossy().as_ref()
    );
    assert!(crate::repl::transcript(&fixture.session).is_ok());
    fixture.session.close().await.unwrap();
}

#[test]
fn read_only_command_allowlist_blocks_mutation_and_turns() {
    for (command, argument) in [
        ("/resume", ""),
        ("/resume", "id"),
        ("/history", ""),
        ("/export", "file.txt"),
        ("/copy", ""),
        ("/copy-session-id", ""),
        ("/context", ""),
        ("/cost", ""),
        ("/status", ""),
        ("/sessions", ""),
        ("/help", ""),
        ("/vim", ""),
        ("/scroll-speed", "5"),
        ("/agents", ""),
        ("/subagents", ""),
        ("/exit", ""),
        ("/quit", ""),
        ("/theme", ""),
        ("/color", ""),
        ("/output-style", ""),
        ("/tasks", ""),
        ("/tasks", "list"),
        ("/tasks", "running"),
        ("/tasks", "show task-1"),
        ("/tasks", "sessions"),
        ("/tasks", "records"),
    ] {
        assert!(
            allowed_in_missing_workspace_readonly(command, argument),
            "{command} {argument}"
        );
    }
    for (command, argument) in [
        ("/clear", ""),
        ("/branch", "x"),
        ("/fork", ""),
        ("/continue", ""),
        ("/btw", "hi"),
        ("/compact", ""),
        ("/plan", ""),
        ("/goal", "do work"),
        ("/loop", "5m hi"),
        ("/model", "other"),
        ("/effort", "high"),
        ("/orchestration", "use super-agent"),
        ("/rename", "x"),
        ("/permissions", ""),
        ("/remote-control", "listen"),
        ("/restart", ""),
        ("/add-dir", "/tmp"),
        ("/memory", ""),
        ("/lsp", ""),
        ("/mcp", ""),
        ("/agent", ""),
        ("/agents", "model general other"),
        ("/subagents", "message other hey"),
        ("/skills", ""),
        ("/plugins", ""),
        ("/tools", ""),
        ("/design", ""),
        ("/worktree", ""),
        ("/batch", ""),
        ("/workflows", ""),
        ("/rewind", ""),
        ("/subtask", ""),
        ("/background", ""),
        ("/config", ""),
        ("/settings", ""),
        ("/search-config", ""),
        ("/stats", ""),
        ("/theme", "dark"),
        ("/color", "red"),
        ("/output-style", "learning"),
        ("/tasks", "records legacy"),
        ("/tasks", "cancel task-1"),
        ("/tasks", "answer task-1 req yes"),
        ("/tasks", "stop-session id"),
        ("/tasks", "attach task-1"),
        ("/mcp__server__tool", ""),
        ("/not-a-command", ""),
        ("/exit", "now"),
        ("/quit", "now"),
    ] {
        assert!(
            !allowed_in_missing_workspace_readonly(command, argument),
            "{command} {argument}"
        );
    }
    assert_eq!(
        missing_workspace_rejected_action("/multiline"),
        Some("`/multiline`".into())
    );
    assert_eq!(
        missing_workspace_rejected_action("foo\\"),
        Some("the prompt".into())
    );
    assert_eq!(
        missing_workspace_rejected_action("/history"),
        None
    );
    assert_eq!(
        missing_workspace_rejected_action("/clear"),
        Some("`/clear`".into())
    );
    assert_eq!(
        missing_workspace_rejected_action("hello there"),
        Some("the prompt".into())
    );
    assert_eq!(
        missing_workspace_rejected_action("!ls"),
        Some("shell commands".into())
    );
    assert_eq!(
        missing_workspace_rejected_action("# remember this"),
        Some("memory notes".into())
    );
    assert_eq!(missing_workspace_rejected_action("exit"), None);
    assert_eq!(missing_workspace_rejected_action("status"), None);
    assert_eq!(
        missing_workspace_rejected_action("exit now"),
        Some("the prompt".into())
    );
}

#[test]
fn read_only_footer_label_is_clean() {
    let (label, _) = crate::terminal::style::mode_indicator("read-only").unwrap();
    assert!(label.contains("read-only"), "{label}");
    assert!(label.contains("directory missing"), "{label}");
    assert!(!label.contains("shift+tab"), "{label}");
    assert_eq!(
        crate::terminal::style::status_mode("read-only"),
        "read-only \u{b7} directory missing"
    );
}

fn write_providers(paths: &RuntimePaths, body: &str) {
    let path = paths.layout().config_file("providers.json");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, body).unwrap();
}

fn fixture_providers(enabled: bool) -> String {
    format!(
        r#"[{{"id":"fixture","name":"Fixture","base_url":"http://127.0.0.1:1","api_key":"unused","api_format":"openai","enabled":{enabled},"models":[{{"id":"fixture","name":"Fixture","enabled":{enabled},"supports_vision":false,"supports_web_search":false}}]}}]"#
    )
}

#[tokio::test]
async fn restoring_a_directory_never_promotes_a_deleted_display_provider() {
    let root = tempfile::tempdir().unwrap();
    let paths = RuntimePaths::new(root.path().join("data")).unwrap();
    write_providers(&paths, &fixture_providers(true));
    let first = root.path().join("first");
    let second = root.path().join("second");
    std::fs::create_dir(&first).unwrap();
    std::fs::create_dir(&second).unwrap();
    let store = SessionStore::new(paths.open_database().unwrap());
    let first_id = store.create(&first, "fixture", "fixture").unwrap();
    let second_id = store.create(&second, "deleted", "deleted").unwrap();
    let mut session = Session::open(
        &fixture_cli(),
        &paths,
        fixture_selection(),
        Some(&first_id),
    )
    .await
    .unwrap();
    let original = root.path().join("offline");
    std::fs::rename(&second, &original).unwrap();

    session.resume_saved(&paths, &second_id).await.unwrap();
    assert!(session.is_missing_workspace());
    assert!(session.binding_state().observation_only);
    let placeholder = session
        .binding_state()
        .providers
        .iter()
        .find(|provider| provider.id == "deleted")
        .expect("display placeholder")
        .clone();
    assert!(placeholder.base_url.is_empty());
    assert!(placeholder.api_key.is_empty());

    // Restoring the folder must not promote the empty-URL placeholder.
    std::fs::rename(&original, &second).unwrap();
    let error = session
        .resume_saved(&paths, &second_id)
        .await
        .err()
        .expect("deleted provider must stay unavailable");
    assert!(
        format!("{error:#}").contains("Saved provider/model is unavailable"),
        "{error:#}"
    );
    assert!(session.is_missing_workspace());
    assert_eq!(session.id, second_id);
    assert!(session.binding_state().observation_only);
    session.close().await.unwrap();
}

#[tokio::test]
async fn restoring_a_directory_never_promotes_a_force_enabled_display_provider() {
    let root = tempfile::tempdir().unwrap();
    let paths = RuntimePaths::new(root.path().join("data")).unwrap();
    write_providers(&paths, &fixture_providers(false));
    let first = root.path().join("first");
    let second = root.path().join("second");
    std::fs::create_dir(&first).unwrap();
    std::fs::create_dir(&second).unwrap();
    let store = SessionStore::new(paths.open_database().unwrap());
    let first_id = store.create(&first, "fixture", "fixture").unwrap();
    let second_id = store.create(&second, "fixture", "fixture").unwrap();
    let mut session = Session::open(
        &fixture_cli(),
        &paths,
        fixture_selection(),
        Some(&first_id),
    )
    .await
    .unwrap();
    let original = root.path().join("offline");
    std::fs::rename(&second, &original).unwrap();

    session.resume_saved(&paths, &second_id).await.unwrap();
    assert!(session.is_missing_workspace());
    let display = session.binding_state();
    assert!(display.observation_only);
    let provider = display
        .providers
        .iter()
        .find(|provider| provider.id == "fixture")
        .expect("display provider");
    assert!(provider.enabled, "display mode force-enables the provider");
    assert!(
        provider.models.iter().any(|model| model.id == "fixture" && model.enabled),
        "display mode force-enables the model"
    );

    std::fs::rename(&original, &second).unwrap();
    let error = session
        .resume_saved(&paths, &second_id)
        .await
        .err()
        .expect("disabled provider must stay unavailable");
    assert!(
        format!("{error:#}").contains("Saved provider/model is unavailable"),
        "{error:#}"
    );
    assert!(session.is_missing_workspace());
    assert_eq!(session.id, second_id);
    session.close().await.unwrap();
}

#[tokio::test]
async fn direct_missing_start_remembers_lifecycle_for_a_later_resume() {
    let root = tempfile::tempdir().unwrap();
    let paths = RuntimePaths::new(root.path().join("data")).unwrap();
    let project = root.path().join("gone");
    std::fs::create_dir(&project).unwrap();
    let store = SessionStore::new(paths.open_database().unwrap());
    let id = store.create(&project, "fixture", "fixture").unwrap();
    let original = root.path().join("offline");
    std::fs::rename(&project, &original).unwrap();

    let mut session = Session::open_interactive(
        &fixture_cli(),
        &paths,
        fixture_selection(),
        Some(&id),
    )
    .await
    .unwrap();
    assert!(session.is_missing_workspace());
    assert!(!session.lifecycle_owned);
    session.remember_lifecycle_host();
    assert!(session.host_lifecycle_owned);
    assert!(!session.lifecycle_owned, "no hook runs against a missing folder");

    std::fs::rename(&original, &project).unwrap();
    session.resume_saved(&paths, &id).await.unwrap();
    assert!(!session.is_missing_workspace());
    assert!(session.lifecycle_owned);
    session.close().await.unwrap();
}

#[tokio::test]
async fn missing_folder_notice_names_the_missing_path_without_duplicating_the_banner() {
    let mut fixture = fixture().await;
    let recorded = fixture.root.path().join("primary");
    let gone = fixture.root.path().join("gone");
    fixture.session.missing_workspace = Some(MissingWorkspace {
        path: recorded.clone(),
        missing_path: gone.clone(),
        reason: format!("Project folder no longer exists: {}", gone.display()),
    });
    let notice = fixture.session.missing_workspace_notice("the prompt");
    assert!(notice.contains(&gone.to_string_lossy().to_string()), "{notice}");
    assert!(
        !notice.contains(&recorded.to_string_lossy().to_string()),
        "{notice}"
    );
    let banner = fixture
        .session
        .missing_workspace_banner_notice()
        .expect("banner");
    assert_eq!(
        banner.to_lowercase().matches("directory no longer exists").count(),
        1,
        "{banner}"
    );
    assert!(banner.contains(&gone.to_string_lossy().to_string()), "{banner}");
    assert!(banner.contains("Project folder no longer exists"), "{banner}");

    // A plain missing directory keeps its single reason.
    fixture.session.missing_workspace = Some(MissingWorkspace {
        path: gone.clone(),
        missing_path: gone.clone(),
        reason: format!("Directory no longer exists: {}", gone.display()),
    });
    let banner = fixture
        .session
        .missing_workspace_banner_notice()
        .expect("banner");
    assert_eq!(
        banner.to_lowercase().matches("directory no longer exists").count(),
        1,
        "{banner}"
    );
    assert!(!banner.contains("Project folder"), "{banner}");
    fixture.session.missing_workspace = None;
    fixture.session.close().await.unwrap();
}
