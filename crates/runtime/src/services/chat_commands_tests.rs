use super::*;

async fn say(root: &Path, workspace: Option<&Path>, mcp: Option<&McpServerManager>, line: &str) -> Result<String> {
    let (command, arg) = line.split_once(' ').unwrap_or((line, ""));
    run(root, workspace, mcp, command, arg).await
}

#[tokio::test]
async fn skills_and_tools_are_listed_searched_and_set() {
    let root = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let (root, work) = (root.path(), Some(work.path()));
    let first = say(root, work, None, "skills").await.unwrap();
    assert!(first.contains("/skills page 2"), "{first}");
    let second = say(root, work, None, "skills page 2").await.unwrap();
    assert_ne!(first, second);
    let set = say(root, work, None, "skills docx off").await.unwrap();
    assert_eq!(set, "✅ docx: off");
    assert_eq!(skill_states::get(root, "docx"), SkillState::Off);
    assert!(say(root, work, None, "skills state DOCX").await.unwrap().contains("docx: off"));
    assert!(say(root, work, None, "skills docx sometimes").await.is_err());
    assert!(say(root, work, None, "skills no-such-skill").await.is_err());

    let set = say(root, work, None, "tools webfetch On_Demand").await.unwrap();
    assert_eq!(set, "✅ WebFetch: on-demand");
    let off = say(root, work, None, "tools FileEdit off").await.unwrap();
    assert_eq!(off, "✅ FileEdit: off");
    let saved = customization::load(root).unwrap();
    assert_eq!(tool_state(saved.loading("WebFetch")), "on-demand");
    assert_eq!(tool_state(saved.file_edit_loading()), "off");
    assert!(say(root, work, None, "tools WebFetch maybe").await.is_err());
}

#[tokio::test]
async fn a_mode_belongs_to_its_workspace_and_limits_what_is_shown() {
    let root = tempfile::tempdir().unwrap();
    let (one, two) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (root, one, two) = (root.path(), Some(one.path()), Some(two.path()));
    assert!(say(root, one, None, "mode").await.unwrap().contains("code (Code)"));
    say(root, one, None, "mode pi").await.unwrap();
    assert_eq!(modes::active_mode_for_workspace(root, one).id, "pi");
    assert_eq!(modes::active_mode_for_workspace(root, two).id, "code");
    // pi has no skills: the setting is saved and the reply says why it does not show.
    let set = say(root, one, None, "skills docx always").await.unwrap();
    assert!(set.starts_with("✅ docx: off\n") && set.contains("pi"), "{set}");
    assert_eq!(say(root, two, None, "skills docx always").await.unwrap(), "✅ docx: always");

    let permission = say(root, one, None, "mode bypass").await.unwrap();
    assert!(permission.contains("/permissions bypass"), "{permission}");
    assert!(say(root, one, None, "mode nothing-like-it").await.is_err());
    assert!(say(root, None, None, "mode pi").await.is_err(), "no workspace to set it for");
}

#[tokio::test]
async fn mcp_servers_are_listed_and_switched() {
    let root = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let config = root.path().join("mcp-servers.json");
    let servers = serde_json::json!({"mcpServers":{
        "broken":{"command":"/no/such/program","args":["--token","hidden-value"],"enabled":false},
    }});
    std::fs::write(&config, servers.to_string()).unwrap();
    let manager = McpServerManager::new(config);
    let (root, work) = (root.path(), Some(work.path()));
    assert!(say(root, work, None, "mcp").await.is_err());
    let list = say(root, work, Some(&manager), "mcp").await.unwrap();
    assert!(list.contains("broken: off") && !list.contains("hidden-value"), "{list}");
    let started = say(root, work, Some(&manager), "mcp broken on-demand").await.unwrap();
    assert!(started.starts_with("⚠️ broken: on-demand"), "{started}");
    assert_eq!(mcp_states::load(root).get("broken"), Some(&McpState::OnDemand));
    assert_eq!(say(root, work, Some(&manager), "mcp broken off").await.unwrap(), "✅ broken: off");
    assert!(say(root, work, Some(&manager), "mcp broken loud").await.is_err());
    assert!(say(root, work, Some(&manager), "mcp missing off").await.is_err());
}

#[test]
fn a_permission_mode_is_set_for_one_session_and_kept() {
    let root = tempfile::tempdir().unwrap();
    let db = crate::db::DbManager::new(root.path().join("modes.sqlite")).unwrap();
    db.init().unwrap();
    let host = crate::runtime::default_permissions();
    host.keep_mode_per_conversation();
    host.set_mode(crate::permissions::PermissionMode::Auto);
    let mode = |session, change| permission_mode(&db, &host, session, change);
    assert_eq!(mode("a", Some("accept-edits")).unwrap(), ("accept-edits", false));
    assert_eq!(mode("a", None).unwrap().0, "accept-edits");
    assert_eq!(mode("b", None).unwrap().0, "auto");
    assert!(mode("a", Some("bypass")).is_err(), "only where the host offers it");
    assert!(mode("a", Some("everything")).is_err());
    host.set_plan_launch_permissions(true, false);
    assert_eq!(mode("a", Some("bypass")).unwrap(), ("bypass", true));
    assert_eq!(mode("b", None).unwrap().0, "auto");
}

#[tokio::test]
async fn a_project_switches_single_items_over_its_mode() {
    let root = tempfile::tempdir().unwrap();
    let (one, two) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (root, one, two) = (root.path(), Some(one.path()), Some(two.path()));
    std::fs::write(
        root.join("mcp-servers.json"),
        serde_json::json!({"mcpServers":{"my-gh":{"command":"/no/such/program","enabled":false}}}).to_string(),
    )
    .unwrap();
    say(root, one, None, "mode pi").await.unwrap();
    say(root, two, None, "mode pi").await.unwrap();
    assert!(say(root, one, None, "mode project").await.unwrap().contains("follows its mode"));
    for (line, reply) in [
        ("mode project tool grep on", "✅ tool Grep: on in this project"),
        ("mode project tool write off", "✅ tool FileEdit: off in this project"),
        ("mode project mcp My-GH on", "✅ mcp my-gh: on in this project"),
        ("mode project skill docx on", "✅ skill docx: on in this project"),
    ] {
        assert_eq!(say(root, one, None, line).await.unwrap(), reply);
    }
    let list = say(root, one, None, "mode project").await.unwrap();
    for line in ["tool FileEdit: off", "tool Grep: on", "mcp my-gh: on", "skill docx: on"] {
        assert!(list.contains(line), "{list}");
    }
    assert!(say(root, one, None, "tools Grep").await.unwrap().contains("Grep: on"));
    assert!(say(root, one, None, "tools FileEdit").await.unwrap().contains("FileEdit: off"));
    assert!(say(root, two, None, "tools Grep").await.unwrap().contains("Grep: off"));
    assert!(say(root, two, None, "tools FileEdit").await.unwrap().contains("FileEdit: "));
    // A setting for all sessions is saved, and the reply names what wins here.
    let set = say(root, one, None, "tools FileEdit on").await.unwrap();
    assert!(set.contains("/mode project tool FileEdit inherit"), "{set}");
    for wrong in ["tool NoSuchTool on", "tool Grep", "tool Grep maybe", "thing Grep on", "mcp nothing on", "tool on"] {
        assert!(say(root, one, None, &format!("mode project {wrong}")).await.is_err(), "{wrong}");
    }
    assert!(say(root, None, None, "mode project").await.is_err());
    std::fs::remove_file(root.join("mcp-servers.json")).unwrap();
    say(root, one, None, "mode project mcp my-gh inherit").await.unwrap();
    say(root, one, None, "mode project tool Grep inherit").await.unwrap();
    assert!(say(root, one, None, "tools Grep").await.unwrap().contains("Grep: off"));
}

#[tokio::test]
async fn a_mode_keeps_its_own_instructions_for_a_tool() {
    let root = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let (root, work) = (root.path(), Some(work.path()));
    let phone = say(root, work, None, "mode instructions phone").await.unwrap();
    assert!(phone.contains("WebSearch: ") && phone.contains("spoken sentences"), "{phone}");
    let set = say(root, work, None, "mode instructions code websearch Cite every source.").await.unwrap();
    assert_eq!(set, "✅ code: WebSearch: Cite every source.");
    let tools = crate::native_engine::tool_loop::builtin_tool_catalog();
    let described = |mode: &str| {
        let store = modes::load(root);
        let settings = customization::load(root).unwrap().with_mode(store.get(mode).unwrap());
        settings.described(tools.clone()).into_iter().find(|tool| tool.name == "WebSearch").unwrap().description
    };
    assert!(described("code").ends_with("\n\nCite every source."));
    assert!(described("phone").contains("spoken sentences") && !described("phone").contains("Cite every"));
    assert!(!described("pi").contains("Cite every"));
    say(root, work, None, "mode instructions code WebSearch none").await.unwrap();
    assert!(!described("code").contains("Cite every"));
    say(root, work, None, "mode instructions phone WebSearch default").await.unwrap();
    for wrong in ["", " nothing", " code NoSuchTool text"] {
        assert!(say(root, work, None, &format!("mode instructions{wrong}")).await.is_err(), "{wrong}");
    }
}
