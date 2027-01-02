//! `/skills`, `/mcp`, `/tools`, `/mode` and the permission mode for hosts that
//! have no panels, such as IM chats. Both IM hosts call this module, and it
//! reads and writes the same settings as the terminal panels and Desktop.
//!
//! Replies are short text in the interface language. The states belong to all
//! sessions, a mode to its workspace, and a permission mode to one session.
use crate::{
    config::ui_language::{is_chinese, text as t},
    db::session_store::SessionAccess,
    mcp::{states as mcp_states, states::McpState, McpServerManager, McpServerStatus},
    modes::{self, project::{self, Kind}, ModeConfig},
    permissions::PermissionManager,
    runtime::RuntimePaths,
    services::{
        customization::{self, ToolLoading},
        session_permission_mode,
    },
    skills::{discovery, states as skill_states, states::SkillState},
};
use anyhow::{ensure, Context, Result};
use std::{collections::BTreeSet, path::Path, sync::Arc};

const PER_PAGE: usize = 20;

/// The permission mode of `session` and whether this host offers bypass. With
/// `change`, sets it first; the other sessions of the host keep theirs.
pub fn permission_mode(
    db: &impl SessionAccess,
    host: &Arc<PermissionManager>,
    session: &str,
    change: Option<&str>,
) -> Result<(&'static str, bool)> {
    use crate::permissions::PermissionMode;
    let own = session_permission_mode::manager(db, session, host)?;
    if let Some(mode) = change {
        let mode = PermissionMode::parse(mode)?;
        ensure!(
            mode != PermissionMode::BypassPermissions || host.bypass_available(),
            t("This host does not offer bypass", "当前程序不允许使用 bypass")
        );
        session_permission_mode::set(db, session, &own, mode)?;
    }
    Ok((session_permission_mode::name(own.get_mode()), host.bypass_available()))
}

/// Starts the MCP servers that `workspace`'s mode needs and that do not run.
/// Servers that other workspaces of this host use keep running; the engine
/// offers each workspace only the servers of its own mode.
pub async fn start_mcp(
    manager: &McpServerManager,
    data_dir: &Path,
    workspace: Option<&Path>,
) -> Vec<(String, String)> {
    let mode = modes::active_mode_for_workspace(data_dir, workspace);
    manager.start_missing_for_mode(&mode).await
}

/// Runs `command` (`skills`, `mcp`, `tools` or `mode`) with the text after it.
/// A mistake in the arguments is an error to show to the person who typed them.
pub async fn run(
    data_dir: &Path,
    workspace: Option<&Path>,
    mcp: Option<&McpServerManager>,
    command: &str,
    arg: &str,
) -> Result<String> {
    let words: Vec<String> = arg.split_whitespace().map(str::to_owned).collect();
    // The terminal's longer forms: `/mcp list`, `/skills state NAME STATE`.
    let skip = words
        .first()
        .is_some_and(|word| matches!(word.as_str(), "list" | "state" | "use"));
    let (words, page) = split_page(&words[usize::from(skip)..]);
    match command {
        "mode" => mode(data_dir, workspace, mcp, words).await,
        "mcp" => {
            let manager = mcp.context(t("This host runs no MCP servers", "当前程序不运行 MCP 服务器"))?;
            mcp_command(data_dir, workspace, manager, words, page).await
        }
        "skills" | "tools" => {
            let (data_dir, workspace) = (data_dir.to_owned(), workspace.map(Path::to_owned));
            let (words, skills) = (words.to_vec(), command == "skills");
            tokio::task::spawn_blocking(move || {
                let run = if skills { self::skills } else { tools };
                run(&data_dir, workspace.as_deref(), &words, page)
            })
            .await?
        }
        _ => anyhow::bail!("Unknown command /{command}"),
    }
}

/// `page 2` at the end selects a page.
fn split_page(words: &[String]) -> (&[String], usize) {
    if let [head @ .., word, number] = words {
        if word.eq_ignore_ascii_case("page") || word == "页" {
            if let Ok(page) = number.parse() {
                return (head, page);
            }
        }
    }
    (words, 1)
}

fn listing(title: String, lines: &[String], command: &str, query: &str, page: usize, usage: &str) -> String {
    let pages = lines.len().div_ceil(PER_PAGE).max(1);
    let page = page.clamp(1, pages);
    let mut out = title;
    out.push('\n');
    for line in lines.iter().skip((page - 1) * PER_PAGE).take(PER_PAGE) {
        out.push('\n');
        out.push_str(line);
    }
    if pages > 1 {
        let total = lines.len();
        let query = if query.is_empty() { String::new() } else { format!("{query} ") };
        out.push_str(&if is_chinese() {
            format!("\n\n第 {page}/{pages} 页，共 {total} 个。")
        } else {
            format!("\n\nPage {page}/{pages}, {total} entries.")
        });
        if page < pages {
            let next = format!("`/{command} {query}page {}`", page + 1);
            out.push_str(&if is_chinese() { format!("下一页：{next}") } else { format!(" Next: {next}") });
        }
    }
    out.push_str("\n\n");
    out.push_str(usage);
    out
}

/// Letters and digits only, so `on-demand`, `OnDemand` and `on_demand` agree.
fn normalized(name: &str) -> String {
    name.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

/// The one entry named `query`, exactly or in another spelling.
fn named<'a>(names: impl Iterator<Item = &'a String> + Clone, query: &str) -> Option<&'a String> {
    if let Some(name) = names.clone().into_iter().find(|name| *name == query) {
        return Some(name);
    }
    let wanted = normalized(query);
    let mut found = names.filter(|name| !wanted.is_empty() && normalized(name) == wanted);
    let first = found.next()?;
    found.next().is_none().then_some(first)
}

/// Says that the workspace's mode or project, not the setting just saved, decides.
fn mode_note(mode: &ModeConfig, kind: Kind, name: &str) -> String {
    if mode.project.get(kind, name).is_some() {
        let command = format!("`/mode project {} {name} inherit`", kind.label());
        return if is_chinese() {
            format!("\n设置已保存，但当前项目单独设置了它；发送 {command} 可恢复跟随模式。")
        } else {
            format!("\nSaved, but this project has its own setting for it; send {command} to follow the mode again.")
        };
    }
    if is_chinese() {
        format!("\n设置已保存，但当前工作区的模式 {} 限制了它；发送 /mode 查看模式。", mode.id)
    } else {
        format!("\nSaved, but this workspace's mode {} limits it; send /mode to see the modes.", mode.id)
    }
}

async fn mode(
    data_dir: &Path,
    workspace: Option<&Path>,
    mcp: Option<&McpServerManager>,
    words: &[String],
) -> Result<String> {
    let store = modes::load(data_dir);
    if words.is_empty() {
        let active = store.active_id_for_workspace(workspace);
        let lines: Vec<String> = store
            .modes
            .iter()
            .map(|mode| {
                let mark = if mode.id == active { " *" } else { "" };
                let about = if mode.description.is_empty() { String::new() } else { format!(" — {}", mode.description) };
                format!("{} ({}){about}{mark}", mode.id, mode.name)
            })
            .collect();
        return Ok(listing(
            t("Modes (tools, MCP servers and skills) of this workspace:", "当前工作区的模式（决定可用的工具、MCP 和技能）：").into(),
            &lines,
            "mode",
            "",
            1,
            t(
                "Switch: `/mode ID`. Single items of this project: `/mode project`. For tool approvals use /permissions.",
                "切换：`/mode ID`。单独设置本项目的某一项：`/mode project`。工具审批权限请用 /permissions。",
            ),
        ));
    }
    if words[0].eq_ignore_ascii_case("instructions") {
        return instructions_command(data_dir, &words[1..]);
    }
    if words[0].eq_ignore_ascii_case("project") {
        let workspace = workspace.context(t(
            "This chat has no workspace; choose one with /workspace first",
            "当前聊天没有工作区，请先用 /workspace 选择",
        ))?;
        let (root, work, words) = (data_dir.to_owned(), workspace.to_owned(), words[1..].to_vec());
        let out = tokio::task::spawn_blocking(move || project_command(&root, &work, &words)).await??;
        if let Some(manager) = mcp {
            start_mcp(manager, data_dir, Some(workspace)).await;
        }
        return Ok(out);
    }
    let query = words.join(" ");
    if store.find(&query).is_none() {
        if let Ok(permission) = session_permission_mode::parse(&query) {
            let name = session_permission_mode::name(permission);
            return Ok(if is_chinese() {
                format!("{query} 是权限模式，请发送 `/permissions {name}`。")
            } else {
                format!("{query} is a permission mode; send `/permissions {name}`.")
            });
        }
        anyhow::bail!(if is_chinese() {
            format!("没有模式 {query}，发送 /mode 查看列表")
        } else {
            format!("There is no mode {query}; send /mode to see the list")
        });
    }
    let workspace = workspace.context(t(
        "This chat has no workspace; choose one with /workspace first",
        "当前聊天没有工作区，请先用 /workspace 选择",
    ))?;
    let chosen = modes::set_workspace_mode(data_dir, workspace, &query)?;
    let mut out = if is_chinese() {
        format!("✅ 工作区 {} 的模式已切换为：{}（{}）", workspace.display(), chosen.id, chosen.name)
    } else {
        format!("✅ Mode of workspace {} is now {} ({})", workspace.display(), chosen.id, chosen.name)
    };
    if let Some(manager) = mcp {
        for (id, _) in manager.start_missing_for_mode(&chosen).await {
            out.push_str(&if is_chinese() {
                format!("\nMCP {id} 启动失败，发送 `/mcp {id}` 查看原因。")
            } else {
                format!("\nMCP {id} did not start; send `/mcp {id}` for the reason.")
            });
        }
    }
    Ok(out)
}

fn skills(data_dir: &Path, workspace: Option<&Path>, words: &[String], page: usize) -> Result<String> {
    let paths = RuntimePaths { data_dir: data_dir.to_owned() };
    crate::skills::SkillsManager::with_path(data_dir.join("skills")).ensure_installed()?;
    let installed = discovery::installed_bundled_skills(data_dir);
    let fallback = paths.layout().workspaces();
    let found = discovery::discover_unfiltered(data_dir, workspace.unwrap_or(&fallback));
    let context = super::ServiceContext::open(paths, Arc::new(super::EnvironmentCredentials))?;
    let mut names: BTreeSet<String> = installed.keys().chain(found.keys()).cloned().collect();
    names.extend(super::plugins::all_skill_commands(&context)?.into_keys());
    let mode = modes::active_mode_for_workspace(data_dir, workspace);
    let state = |name: &str| {
        let bundled = found.get(name).map_or_else(
            || installed.contains_key(name),
            |skill| discovery::is_bundled_path(&skill.path, data_dir),
        );
        modes::effective_skill_state(&mode, &skill_states::load(data_dir), name, bundled)
    };
    const STATES: &str = "off, user, name-only, user-only, always";
    if let [name, wanted] = words {
        if let Some(name) = named(names.iter(), name) {
            let wanted: SkillState = wanted
                .to_lowercase()
                .parse()
                .ok()
                .with_context(|| format!("{}{STATES}", t("The states are: ", "可用状态：")))?;
            skill_states::set(data_dir, name, wanted)?;
            let now = state(name);
            let note = if now == wanted { String::new() } else { mode_note(&mode, Kind::Skill, name) };
            return Ok(format!("✅ {name}: {}{note}", now.label()));
        }
    }
    let query = words.join(" ");
    let shown: Vec<String> = match named(names.iter(), &query) {
        Some(name) => vec![format!("{name}: {}", state(name).label())],
        None => names
            .iter()
            .filter(|name| words.iter().all(|word| name.to_lowercase().contains(&word.to_lowercase())))
            .map(|name| format!("{name}: {}", state(name).label()))
            .collect(),
    };
    ensure!(!shown.is_empty(), no_match(&query, "skills"));
    let usage = format!("{}\n{}{STATES}", t(
        "Find: `/skills KEYWORD`. Set for all sessions: `/skills NAME STATE`",
        "搜索：`/skills 关键字`。设置（所有会话生效）：`/skills 名称 状态`",
    ), t("States: ", "状态："));
    Ok(listing(t("Skills:", "技能：").into(), &shown, "skills", &query, page, &usage))
}

/// `/mode project` and `dcl mode project`: lists what this project switches
/// itself, or with `tool|mcp|skill NAME on|off|inherit` changes one item.
pub fn project_command(data_dir: &Path, workspace: &Path, words: &[String]) -> Result<String> {
    let usage = t(
        "Set: `/mode project tool|mcp|skill NAME on|off|inherit`. An item without a setting here follows the mode.",
        "设置：`/mode project tool|mcp|skill 名称 on|off|inherit`。没有单独设置的项目沿用模式。",
    );
    let current = project::load(data_dir, Some(workspace));
    let label = |on| if on { t("on", "开启") } else { t("off", "关闭") };
    let [kind, name @ .., value] = words else {
        let mut lines: Vec<String> = current
            .iter()
            .map(|(kind, name, on)| format!("{} {name}: {}", kind.label(), label(on)))
            .collect();
        if lines.is_empty() {
            lines.push(t("Nothing: this project follows its mode.", "无：本项目完全沿用模式。").into());
        }
        let title = format!("{} {}", t("Set for this project only:", "仅对本项目生效的设置："), workspace.display());
        return Ok(format!("{title}\n{}\n\n{usage}", lines.join("\n")));
    };
    let kind = match kind.to_lowercase().as_str() {
        "tool" | "tools" => Kind::Tool,
        "mcp" => Kind::Mcp,
        "skill" | "skills" => Kind::Skill,
        _ => anyhow::bail!(usage),
    };
    let value = match value.to_lowercase().as_str() {
        "on" | "enable" | "enabled" => Some(true),
        "off" | "disable" | "disabled" => Some(false),
        "inherit" | "default" => None,
        _ => anyhow::bail!(usage),
    };
    ensure!(!name.is_empty(), usage);
    let query = name.join(" ");
    // An item that no longer exists can still be given back to the mode.
    let known: Vec<String> = current.iter().filter(|(k, ..)| *k == kind).map(|(_, name, _)| name.to_owned()).collect();
    let name = match named(known.iter(), &query).filter(|_| value.is_none()) {
        Some(name) => name.clone(),
        None => project_item(data_dir, workspace, kind, &query)?,
    };
    project::set(data_dir, workspace, kind, &name, value)?;
    Ok(match value {
        Some(on) => format!("✅ {} {name}: {} {}", kind.label(), label(on), t("in this project", "（仅本项目）")),
        None => format!("✅ {} {name}: {}", kind.label(), t("follows the mode", "沿用模式")),
    })
}

/// `/mode instructions` and `dcl mode instructions`: shows or changes how one
/// mode tells the model to use a tool.
pub fn instructions_command(data_dir: &Path, words: &[String]) -> Result<String> {
    let usage = t(
        "Show: `/mode instructions MODE`. Set: `/mode instructions MODE TOOL TEXT`; TEXT `default` restores the built-in text and `none` removes it.",
        "查看：`/mode instructions 模式`。设置：`/mode instructions 模式 工具 说明文字`；说明写 `default` 恢复内置说明，写 `none` 去掉说明。",
    );
    let [mode, rest @ ..] = words else { anyhow::bail!(usage) };
    let store = modes::load(data_dir);
    let mode = store.find(mode).with_context(|| no_match(mode, "mode"))?;
    let show = |mode: &ModeConfig, only: Option<&str>| {
        let lines: Vec<String> = mode
            .instructions()
            .into_iter()
            .filter(|(name, _)| only.is_none_or(|only| only == *name))
            .map(|(name, text)| format!("{name}: {text}"))
            .collect();
        if lines.is_empty() { t("No instructions of its own", "没有单独的说明").to_owned() } else { lines.join("\n\n") }
    };
    let [tool, text @ ..] = rest else {
        return Ok(format!("{} ({})\n{}\n\n{usage}", mode.id, mode.name, show(mode, None)));
    };
    let tool = tool_name(data_dir, tool)?.with_context(|| no_match(tool, "tools"))?;
    if text.is_empty() {
        return Ok(format!("{}: {}", mode.id, show(mode, Some(&tool))));
    }
    let text = text.join(" ");
    ensure!(text.len() <= 4000, t("The text is too long (4000 bytes at most)", "说明过长（最多 4000 字节）"));
    let text = match text.as_str() {
        "default" => None,
        "none" => Some(""),
        text => Some(text),
    };
    let saved = modes::set_tool_instruction(data_dir, &mode.id, &tool, text)?;
    Ok(format!("✅ {}: {}", saved.id, show(&saved, Some(&tool))))
}

/// The saved name of a built-in or custom tool.
fn tool_name(data_dir: &Path, query: &str) -> Result<Option<String>> {
    let mut names: BTreeSet<String> = crate::native_engine::tool_loop::builtin_tool_catalog()
        .into_iter()
        .map(|tool| tool.name)
        .collect();
    names.extend(customization::load(data_dir)?.custom_tools.into_iter().map(|tool| tool.name));
    names.insert(customization::FILE_EDIT_TOOL_NAME.into());
    // The model decides between the edit tools, so they switch together.
    Ok(named(names.iter(), query).map(|name| {
        if customization::is_file_edit_member(name) {
            customization::FILE_EDIT_TOOL_NAME.to_owned()
        } else {
            name.clone()
        }
    }))
}

/// The saved name of a tool, MCP server or skill that exists.
pub fn project_item(data_dir: &Path, workspace: &Path, kind: Kind, query: &str) -> Result<String> {
    let found = match kind {
        Kind::Tool => tool_name(data_dir, query)?,
        Kind::Mcp => {
            let servers = McpServerManager::read_configured_servers(&data_dir.join("mcp-servers.json"))?;
            servers
                .iter()
                .find(|server| server.id == query)
                .or_else(|| servers.iter().find(|server| normalized(&server.name) == normalized(query) || normalized(&server.id) == normalized(query)))
                .map(|server| server.id.clone())
        }
        Kind::Skill => {
            let paths = RuntimePaths { data_dir: data_dir.to_owned() };
            crate::skills::SkillsManager::with_path(data_dir.join("skills")).ensure_installed()?;
            let installed = discovery::installed_bundled_skills(data_dir);
            let found = discovery::discover_unfiltered(data_dir, workspace);
            let context = super::ServiceContext::open(paths, Arc::new(super::EnvironmentCredentials))?;
            let mut names: BTreeSet<String> = installed.keys().chain(found.keys()).cloned().collect();
            names.extend(super::plugins::all_skill_commands(&context)?.into_keys());
            let name = named(names.iter(), query).cloned();
            if let Some(name) = &name {
                let bundled = found.get(name).map_or_else(
                    || installed.contains_key(name),
                    |skill| discovery::is_bundled_path(&skill.path, data_dir),
                );
                ensure!(!skill_states::is_tool_guide(name, bundled), "{name} is a tool guide for all sessions; use `/skills {name} STATE`");
            }
            name
        }
    };
    found.with_context(|| no_match(query, match kind {
        Kind::Tool => "tools",
        Kind::Mcp => "mcp",
        Kind::Skill => "skills",
    }))
}

fn no_match(query: &str, command: &str) -> String {
    if is_chinese() {
        format!("没有匹配 {query} 的条目，发送 /{command} 查看列表")
    } else {
        format!("Nothing matches {query}; send /{command} to see the list")
    }
}

/// The four settings a tool can have, by the word that selects them.
const TOOL_STATES: [(&str, ToolLoading); 4] = [
    ("on", ToolLoading { enabled: true, on_demand: true }),
    ("resident", ToolLoading { enabled: true, on_demand: false }),
    ("on-demand", ToolLoading { enabled: false, on_demand: true }),
    ("off", ToolLoading { enabled: false, on_demand: false }),
];

fn tool_state(loading: ToolLoading) -> &'static str {
    TOOL_STATES.iter().find(|(_, state)| *state == loading).map_or("off", |(name, _)| name)
}

fn tools(data_dir: &Path, workspace: Option<&Path>, words: &[String], page: usize) -> Result<String> {
    let builtin: Vec<String> = crate::native_engine::tool_loop::builtin_tool_catalog()
        .into_iter()
        .map(|tool| tool.name)
        .collect();
    // One entry stands for the edit tools, as in the panels.
    let mut names: BTreeSet<String> = builtin
        .iter()
        .filter(|name| !customization::is_file_edit_member(name))
        .cloned()
        .collect();
    names.insert(customization::FILE_EDIT_TOOL_NAME.into());
    let mode = modes::active_mode_for_workspace(data_dir, workspace);
    if let [name, wanted] = words {
        if let Some(name) = named(names.iter(), name) {
            let wanted = TOOL_STATES
                .iter()
                .find(|(state, _)| normalized(state) == normalized(wanted))
                .context(t(
                    "The states are: on, resident, on-demand, off",
                    "可用状态：on、resident、on-demand、off",
                ))?
                .1;
            let saved = if name == customization::FILE_EDIT_TOOL_NAME {
                customization::save_file_edit(data_dir, wanted, &builtin)?
            } else {
                let mut next = customization::load(data_dir)?;
                next.tool_loading.insert(name.clone(), wanted);
                customization::save_tools(data_dir, &next, &builtin)?
            };
            let now = saved.with_mode(&mode).loading(name);
            let note = if now == wanted { String::new() } else { mode_note(&mode, Kind::Tool, name) };
            return Ok(format!("✅ {name}: {}{note}", tool_state(now)));
        }
    }
    let settings = customization::load(data_dir)?.with_mode(&mode);
    let query = words.join(" ");
    let line = |name: &String| format!("{name}: {}", tool_state(settings.loading(name)));
    let shown: Vec<String> = match named(names.iter(), &query) {
        Some(name) => vec![line(name)],
        None => names
            .iter()
            .filter(|name| words.iter().all(|word| name.to_lowercase().contains(&word.to_lowercase())))
            .map(line)
            .collect(),
    };
    ensure!(!shown.is_empty(), no_match(&query, "tools"));
    Ok(listing(
        t("Built-in tools:", "内置工具：").into(),
        &shown,
        "tools",
        &query,
        page,
        t(
            "Set for all sessions: `/tools NAME STATE`\nStates: on (in every request, or loaded when needed), resident (in every request), on-demand (loaded when needed), off",
            "设置（所有会话生效）：`/tools 名称 状态`\n状态：on（常驻，也可按需加载）、resident（仅常驻）、on-demand（仅按需加载）、off（关闭）",
        ),
    ))
}

async fn mcp_command(
    data_dir: &Path,
    workspace: Option<&Path>,
    manager: &McpServerManager,
    words: &[String],
    page: usize,
) -> Result<String> {
    // Another program may have changed the configuration.
    manager.reconcile_config().await?;
    let mode = modes::active_mode_for_workspace(data_dir, workspace);
    let mut servers = manager.list_servers().await;
    servers.retain(|server| !crate::mcp::is_untouched_preset(server));
    servers.sort_by_key(|server| server.name.to_lowercase());
    let find = |query: &str| {
        servers
            .iter()
            .find(|server| server.id == query)
            .or_else(|| servers.iter().find(|server| normalized(&server.name) == normalized(query)))
    };
    if let [name, wanted] = words {
        if let Some(server) = find(name) {
            return change_mcp(data_dir, workspace, manager, &mode, server, &servers, wanted).await;
        }
    }
    let line = |server: &McpServerStatus| {
        let enabled = modes::effective_mcp_enabled(&mode, &server.id, server.enabled);
        let state = mcp_states::shown(&mcp_states::load(data_dir), &server.id, enabled);
        let running = if server.running {
            if is_chinese() {
                format!("已连接，{} 个工具", server.tools_count)
            } else {
                format!("connected, {} tools", server.tools_count)
            }
        } else if server.error.is_some() {
            t("failed", "启动失败").into()
        } else {
            t("not running", "未运行").into()
        };
        format!("{}: {} · {running}", server.name, state.label())
    };
    let query = words.join(" ");
    let mut shown: Vec<String> = Vec::new();
    if let Some(server) = find(&query) {
        shown.push(line(server));
        if let Some(error) = &server.error {
            shown.push(error.chars().take(300).collect());
        }
    } else {
        let wanted = |server: &&McpServerStatus| {
            words.iter().all(|word| server.name.to_lowercase().contains(&word.to_lowercase()))
        };
        shown.extend(servers.iter().filter(wanted).map(line));
    }
    if servers.is_empty() {
        return Ok(t(
            "No MCP servers are configured. Add one with `dcl mcp add` on the computer.",
            "尚未配置 MCP 服务器，请在电脑上用 `dcl mcp add` 添加。",
        )
        .into());
    }
    ensure!(!shown.is_empty(), no_match(&query, "mcp"));
    Ok(listing(
        t("MCP servers:", "MCP 服务器：").into(),
        &shown,
        "mcp",
        &query,
        page,
        t(
            "Set for all sessions: `/mcp NAME STATE`. Reconnect: `/mcp NAME reconnect`\nStates: off, user, on-demand, user-only",
            "设置（所有会话生效）：`/mcp 名称 状态`。重新连接：`/mcp 名称 reconnect`\n状态：off、user、on-demand、user-only",
        ),
    ))
}

async fn change_mcp(
    data_dir: &Path,
    workspace: Option<&Path>,
    manager: &McpServerManager,
    mode: &ModeConfig,
    server: &McpServerStatus,
    servers: &[McpServerStatus],
    wanted: &str,
) -> Result<String> {
    let name = &server.name;
    if wanted.eq_ignore_ascii_case("reconnect") {
        manager.restart_server(&server.id).await?;
        return Ok(format!("✅ {name}: {}", t("reconnected", "已重新连接")));
    }
    let wanted: McpState = wanted.to_lowercase().parse().ok().context(t(
        "Use one of: off, user, on-demand, user-only, reconnect",
        "可用：off、user、on-demand、user-only、reconnect",
    ))?;
    let own = mode.project.get(Kind::Mcp, &server.id).is_some();
    let failure = match workspace.filter(|_| own || !mode.mcp_servers.is_all()) {
        // The project or the mode lists its servers: change that list only.
        Some(workspace) => {
            let enabled: Vec<String> = servers.iter().filter(|s| s.enabled).map(|s| s.id.clone()).collect();
            let on = wanted != McpState::Off;
            let mode = modes::set_mode_mcp_enabled(data_dir, workspace, &server.id, on, &enabled)?;
            if on {
                mcp_states::set(data_dir, &server.id, wanted)?;
            }
            let failed = manager.start_missing_for_mode(&mode).await;
            failed.into_iter().find(|(id, _)| *id == server.id).map(|(_, error)| error)
        }
        None => {
            let changed = mcp_states::apply_state(manager, data_dir, &server.id, wanted).await;
            changed.err().map(|error| format!("{error:#}"))
        }
    };
    Ok(match failure {
        None => format!("✅ {name}: {}", wanted.label()),
        Some(error) => {
            let error: String = error.chars().take(300).collect();
            format!("⚠️ {name}: {} — {error}", wanted.label())
        }
    })
}

#[cfg(test)]
#[path = "chat_commands_tests.rs"]
mod tests;
