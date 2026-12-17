//! Task hints use only a new human prompt. Never route on a tool's output,
//! the generated image carrier, a hook, or the text of a restored transcript.
use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Route {
    Ssh,
    Database(&'static str),
    Browser,
    Desktop,
    Lark,
    History,
    Ocr,
}

fn route(text: &str) -> Option<Route> {
    let text = text.to_ascii_lowercase();
    let has = |terms: &[&str]| terms.iter().any(|s| text.contains(s));
    if has(&[
        "源码",
        "实现原理",
        "工具实现",
        "source code",
        "unit test",
        "单元测试",
        "refactor",
    ]) {
        return None;
    }
    if has(&[
        "ssh",
        "路由器",
        "远程服务器",
        "remote host",
        "remote server",
    ]) && has(&[
        "连接", "登录", "执行", "登陆", "连到", "connect", "log in", "run ", " via ssh", "ssh into",
    ]) && !has(&[
        "隧道",
        "转发",
        "端口排查",
        "tunnel",
        "forwarding",
        "ssh -",
        "ssh config",
        "ssh 协议",
        "ssh协议",
    ]) {
        return Some(Route::Ssh);
    }
    if has(&["查询", "查一下", "执行 sql", "query ", "select "]) {
        for (term, name) in [
            ("postgres", "Postgres"),
            ("mysql", "MySQL"),
            ("sqlite", "SQLite"),
        ] {
            if text.contains(term) {
                return Some(Route::Database(name));
            }
        }
    }
    if has(&[
        "浏览器打开",
        "打开网页",
        "使用浏览器",
        "用浏览器",
        "网页操作",
        "use the browser",
        "open in browser",
    ]) {
        Some(Route::Browser)
    } else if has(&["飞书", "feishu.cn/", "larksuite.com/", "lark document"])
        && has(&[
            "文档", "表格", "审批", "云盘", "日历", "document", "sheet", "/docx/", "/base/",
        ])
    {
        Some(Route::Lark)
    } else if has(&[
        "操作桌面",
        "桌面操作",
        "操作窗口",
        "control the desktop",
        "interact with the desktop",
    ]) {
        Some(Route::Desktop)
    } else if has(&[
        "搜索历史会话",
        "查询历史会话",
        "查找历史会话",
        "search past conversations",
    ]) {
        Some(Route::History)
    } else if has(&[
        "识别图片文字",
        "提取图片文字",
        "ocr this image",
        "extract text from this image",
    ]) {
        Some(Route::Ocr)
    } else {
        None
    }
}

fn prompt_route(content: &Value) -> Option<Route> {
    if let Some(text) = content.as_str() {
        return route(text);
    }
    content
        .as_array()?
        .iter()
        .filter(|p| p["type"] == "text")
        .find_map(|p| route(p["text"].as_str()?))
}

impl ToolLoopExecutor {
    pub(super) fn task_route(
        &self,
        iteration: usize,
        queued: &[crate::services::input_queue::DeliveredInput],
    ) -> Option<Route> {
        if let Some(input) = queued
            .iter()
            .rev()
            .find(|m| m.prompt_origin.as_deref() == Some("typed"))
        {
            return prompt_route(&input.content);
        }
        if iteration != 0 || self.delegation_depth != 0 {
            return None;
        }
        let row = self.messages.last()?;
        if row["role"] != "user" || row["origin"] != "typed" {
            return None;
        }
        // An anchored hint already exists when a turn resumes before its first reply.
        if self.turn_start_anchor().is_some_and(|key| {
            crate::services::turn_context::anchored_blocks(&self.turn_context, &key)
                .any(|text| text.contains("Task-specific tool:"))
        }) {
            return None;
        }
        prompt_route(&row["content"])
    }

    pub(super) fn route_hint(
        &self,
        route: Route,
        tools: &[crate::tools::ToolDefinition],
    ) -> Option<String> {
        let (tool, action) = match route {
            Route::Ssh => ("SSH", r#"Check saved profiles first with SSH({"action":"list"}). Reuse a matching profile instead of guessing connection parameters."#.to_owned()),
            Route::Database("SQLite") => ("SQLite", "Query the requested local database by path or saved profile.".into()),
            Route::Database(name) => (name, format!(r#"Check existing connections with {name}({{"action":"list"}}) before connecting."#)),
            Route::Browser => ("Browser", "Send page code directly. Reuse the session binding; no shell startup or service probe is needed.".into()),
            Route::Desktop => ("cua_js", "Inspect the target application and window before acting.".into()),
            Route::Lark => ("Skill", r#"For supported Feishu operations use Skill({"skill":"lark-suite"}). Respect an explicit request to use the web UI."#.into()),
            Route::History => ("ContextSearch", "Search the requested conversation scope before reading raw session files.".into()),
            Route::Ocr => ("OcrImage", "Use local OCR for the requested text extraction if the original image is not directly readable.".into()),
        };
        let offered = |name: &str| tools.iter().any(|t| t.name == name);
        let settings = self.customization().ok()?;
        let loaded = self.loaded_tools.contains(tool);
        let input = match route {
            Route::Ssh | Route::Database(_) => json!({"action":"list"}),
            Route::Lark => json!({"skill":"lark-suite"}),
            _ => json!({}),
        };
        if !self.builtin_names().contains(tool)
            || settings.custom_tool(tool).is_some()
            || !settings.can_offer_builtin(tool, self.allowed_tools.as_deref(), loaded)
            || self
                .permission_hard_denial_for(tool, &input, false)
                .is_some()
            || (route == Route::Lark && !self.model_can_load_skill("lark-suite"))
        {
            return None;
        }
        let load = if offered(tool) {
            String::new()
        } else {
            let args = json!({"names":[tool]});
            if loaded
                || !settings.loading(tool).on_demand
                || !offered(TOOL_LOAD_NAME)
                || self
                    .permission_hard_denial_for(TOOL_LOAD_NAME, &args, false)
                    .is_some()
            {
                return None;
            }
            format!("ToolLoad({args}) first; use the tool on the next request. ")
        };
        Some(format!("{tool}. {load}{action}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task_recommendation_is_specific_and_ignores_non_text_blocks() {
        assert_eq!(route("用 SSH 连接已有服务器"), Some(Route::Ssh));
        assert_eq!(
            route("查询 PostgreSQL 中的记录"),
            Some(Route::Database("Postgres"))
        );
        assert_eq!(route("用浏览器查看飞书文档"), Some(Route::Browser));
        assert_eq!(route("读取飞书表格"), Some(Route::Lark));
        assert_eq!(route("执行 SSH 源码的单元测试"), None);
        assert_eq!(route("connect an SSH tunnel"), None);
        assert_eq!(
            prompt_route(&json!([{"type":"tool_result","text":"用 SSH 连接主机"}])),
            None
        );
    }
}
