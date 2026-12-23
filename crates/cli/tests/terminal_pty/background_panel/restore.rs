//! Keep one terminal emulator for the whole session, including the original transcript.
use super::*;
use crate::linux_terminal::CURSOR_QUERY;

#[path = "../../support/tool_loading.rs"]
mod tool_loading;

struct Display {
    tty: Terminal,
    vt: vt100::Parser,
    consumed: usize,
}

impl Display {
    // A fixed reply to DSR can hide a bad cursor handoff or move a short transcript.
    fn pump(&mut self) {
        self.tty.pump(false);
        let output = &self.tty.transcript;
        for i in self.consumed..output.len() {
            self.vt.process(&output[i..=i]);
            if output[..=i].ends_with(CURSOR_QUERY) {
                let (row, col) = self.vt.screen().cursor_position();
                self.tty
                    .send(format!("\x1b[{};{}R", row + 1, col + 1).as_bytes());
            }
        }
        self.consumed = output.len();
    }

    async fn wait(&mut self, label: &str, matches: impl Fn(&[String]) -> bool) -> Vec<String> {
        self.wait_screen(label, |rows, _| matches(rows)).await
    }

    async fn wait_screen(
        &mut self,
        label: &str,
        matches: impl Fn(&[String], &vt100::Screen) -> bool,
    ) -> Vec<String> {
        let deadline = Instant::now() + READY_TIMEOUT;
        loop {
            self.pump();
            let screen = self.vt.screen();
            let rows: Vec<_> = screen.rows(0, screen.size().1).collect();
            if frame_complete(&self.tty.transcript) && matches(&rows, screen) {
                return rows;
            }
            assert!(
                Instant::now() < deadline,
                "waiting for {label}\n{}",
                rows.join("\n")
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    async fn see(&mut self, text: &str) {
        self.wait(text, |rows| rows.iter().any(|r| r.contains(text)))
            .await;
    }

    async fn panel_cursor(&mut self, text: &str, visible: bool) {
        let label = format!("{text} with cursor visible={visible}");
        self.wait_screen(&label, |rows, screen| {
            screen.hide_cursor() != visible && rows.iter().any(|r| r.contains(text))
        })
        .await;
    }

    async fn submit(&mut self, text: &str) {
        self.tty
            .send(format!("\x1b[200~{text}\x1b[201~").as_bytes());
        let draft = format!("❯ {text}");
        self.wait(text, |rows| {
            rows.iter().rev().take(5).any(|r| r.trim() == draft)
        })
        .await;
        self.tty.send(b"\r");
    }

    async fn idle(&mut self) -> Vec<String> {
        self.wait("idle editor", |rows| {
            has_footer(rows)
                && rows.iter().rev().take(5).any(|r| r.trim() == "❯")
                && !rows
                    .iter()
                    .any(|r| r.contains("Esc to close") || r.contains("Esc/Enter/Space"))
        })
        .await
    }

    async fn tasks(&mut self) {
        self.submit("/tasks").await;
        self.see("1 active shell").await;
    }

    fn click(&self, text: &str) {
        let screen = self.vt.screen();
        let (row, col) = screen
            .rows(0, screen.size().1)
            .enumerate()
            .find_map(|(i, r)| r.find(text).map(|j| (i + 1, r[..j].chars().count() + 1)))
            .unwrap_or_else(|| panic!("missing {text} in {}", screen.contents()));
        self.tty
            .send(format!("\x1b[<0;{col};{row}M\x1b[<0;{col};{row}m").as_bytes());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn running_node_clicks_and_added_path_use_the_live_terminal() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");
    let work = temp.path().join("work");
    std::fs::create_dir(&work).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    write_provider(&data, &format!("http://{}", listener.local_addr().unwrap()));
    tool_loading::enable(&data, &["ApplyPatch"]);
    let app = Router::new().route(
        "/v1/chat/completions",
        post(|Json(body): Json<Value>| async move {
            if !body["tools"].is_array() {
                return stream(json!({"content":"Code preview"}), "stop");
            }
            let count = body["messages"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|m| m["role"] == "tool")
                .count();
            let (name, input) = match count {
                0 => ("ToolLoad", json!({"names":["Node","ApplyPatch"]})),
                1 => ("ApplyPatch", json!({"patch":"*** Begin Patch\n*** Add File: notes.md\n+fixture\n*** End Patch"})),
                2 => ("Node", json!({"description":"Inspect fixture", "code":"const fs = require('node:fs');\nconst timer = setInterval(() => { if (fs.existsSync('release')) clearInterval(timer); }, 50);\n// END_OF_CODE", "timeout":30000})),
                _ => return stream(json!({"content":"PREVIEW_DONE"}), "stop"),
            };
            stream(
                json!({"tool_calls":[{"index":0,"id":format!("fixture-{count}"),"type":"function",
                    "function":{"name":name,"arguments":input.to_string()}}]}),
                "tool_calls",
            )
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let mut d = Display {
        tty: launch(&temp, &work, &data, 80),
        vt: vt100::Parser::new(40, 80, 0),
        consumed: 0,
    };
    d.see("❯").await;
    d.submit("check the code preview").await;
    let rows = d
        .wait("running Node", |rows| {
            rows.iter().any(|r| {
                r.contains("Node(Inspect fixture") && r.ends_with("...) (click to expand)")
            })
        })
        .await;
    let row = rows
        .iter()
        .position(|r| r.contains("Added notes.md"))
        .unwrap_or_else(|| panic!("missing added path in {}", rows.join("\n")));
    let col = rows[row].split_once("notes.md").unwrap().0.chars().count();
    assert_eq!(
        d.vt.screen()
            .cell(row as u16, col as u16)
            .unwrap()
            .fgcolor(),
        vt100::Color::Default
    );
    d.click("Node(Inspect fixture");
    d.see("END_OF_CODE").await;
    d.click("click to collapse");
    d.wait("collapsed Node", |rows| {
        !rows.iter().any(|r| r.contains("END_OF_CODE"))
    })
    .await;
    std::fs::write(work.join("release"), "").unwrap();
    d.see("PREVIEW_DONE").await;
    d.see("· done").await;
    d.submit("exit").await;
    d.tty.wait_success().await;
    server.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn patch_mismatch_clicks_show_original_context_without_editing() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");
    let work = temp.path().join("work");
    std::fs::create_dir_all(work.join("src/pages")).unwrap();
    let file = work.join("src/pages/vnc_lite.html");
    let original = format!("{}<title>noVNC</title>\n\n<style>\n", "head\n".repeat(16));
    std::fs::write(&file, &original).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    write_provider(&data, &format!("http://{}", listener.local_addr().unwrap()));
    tool_loading::enable(&data, &["ApplyPatch"]);
    let app = Router::new().route(
        "/v1/chat/completions",
        post(|Json(body): Json<Value>| async move {
            if !body["tools"].is_array() {
                return stream(json!({"content":"Patch preview"}), "stop");
            }
            let count = body["messages"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|m| m["role"] == "tool")
                .count();
            let (name, input) = match count {
                0 => ("ToolLoad", json!({"names":["ApplyPatch"]})),
                1 => ("Read", json!({"file_path":"src/pages/vnc_lite.html"})),
                2 => ("ApplyPatch", json!({"patch":"*** Begin Patch\n*** Update File: src/pages/vnc_lite.html\n@@\n <meta>\n+<base>\n \n <style>\n*** End Patch"})),
                _ => return stream(json!({"content":"PATCH_DONE"}), "stop"),
            };
            stream(
                json!({"tool_calls":[{"index":0,"id":format!("patch-{count}"),"type":"function",
                    "function":{"name":name,"arguments":input.to_string()}}]}),
                "tool_calls",
            )
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let mut d = Display {
        tty: launch(&temp, &work, &data, 80),
        vt: vt100::Parser::new(40, 80, 0),
        consumed: 0,
    };
    d.see("❯").await;
    d.submit("try the patch").await;
    d.see("PATCH_DONE").await;
    d.see("· done").await;
    d.see("Context mismatch: vnc_lite.html:17 (hunk 1)").await;
    d.see("Expected: <meta>").await;
    d.see("Actual:   <title>noVNC</title>").await;
    d.click("No files changed. (click to expand)");
    // The transcript is printed before the pinned editor re-queries the cursor.
    // Wait for the new viewport before deriving the footer's click coordinates.
    d.wait("expanded patch and editor", |rows| {
        rows.iter()
            .any(|r| r.contains("src/pages/vnc_lite.html:17"))
            && rows.iter().any(|r| r.contains("click to collapse"))
            && rows.iter().rev().take(5).any(|r| r.trim() == "❯")
    })
    .await;
    d.click("click to collapse");
    d.wait("collapsed patch and editor", |rows| {
        rows.iter()
            .any(|r| r.contains("No files changed. (click to expand)"))
            && !rows
                .iter()
                .any(|r| r.contains("src/pages/vnc_lite.html:17"))
            && rows.iter().rev().take(5).any(|r| r.trim() == "❯")
    })
    .await;
    assert_eq!(std::fs::read_to_string(file).unwrap(), original);
    d.submit("exit").await;
    d.tty.wait_success().await;
    server.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn running_bash_clicks_keep_one_blue_header_per_call() {
    bash_pair(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn running_bash_skips_queued_call_for_output_and_ctrl_b() {
    bash_pair(true).await;
}

async fn bash_pair(serial: bool) {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");
    let work = temp.path().join("work");
    std::fs::create_dir(&work).unwrap();
    // A write forces a scheduling boundary. FIFOs keep the actual processes alive.
    let mut gates = Vec::new();
    let mut calls = Vec::new();
    for (index, id) in ["alpha", "beta"].into_iter().enumerate() {
        std::fs::write(work.join(id), format!("line-from-{id}\n")).unwrap();
        let gate = format!("{}-end-{id}", "gate".repeat(12));
        let path = work.join(&gate);
        assert!(std::process::Command::new("mkfifo")
            .arg(&path)
            .status()
            .unwrap()
            .success());
        gates.push(
            std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(path)
                .unwrap(),
        );
        let suffix = if serial && index == 1 {
            "; echo done > done.txt"
        } else {
            ""
        };
        let args = json!({
            "command":format!("cat {id} {gate}{suffix}"), "description":format!("Inspect {id}"),
            "shell":"bash", "timeout":30000,
        });
        calls.push(json!({
            "index":index, "id":id, "type":"function",
            "function":{"name":"Bash","arguments":args.to_string()},
        }));
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    write_provider(&data, &format!("http://{}", listener.local_addr().unwrap()));
    let app = Router::new().route(
        "/v1/chat/completions",
        post(move |Json(body): Json<Value>| {
            let calls = calls.clone();
            async move {
                // A user-role reminder can follow the tool results.
                let messages = body["messages"].as_array().unwrap();
                if !body["tools"].is_array() {
                    stream(json!({"content":"Inspect logs"}), "stop")
                } else if messages.iter().any(|m| m["role"] == "tool") {
                    stream(json!({"content":"CLICK_FIXTURE_DONE"}), "stop")
                } else {
                    stream(json!({"tool_calls":calls}), "tool_calls")
                }
            }
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let mut d = Display {
        tty: launch(&temp, &work, &data, 80),
        vt: vt100::Parser::new(40, 80, 0),
        consumed: 0,
    };
    d.see("❯").await;
    d.submit("inspect the two logs").await;
    for history in [false, true] {
        if history {
            d.tty.send(b"\x1bm");
            d.see("Compact ·").await;
        }
        let rows = d
            .wait("active command controls", |rows| {
                rows.iter().any(|r| r.contains("click to show output"))
            })
            .await;
        for id in ["alpha", "beta"] {
            let i = rows
                .iter()
                .position(|r| r.contains(&format!("Bash(Inspect {id},cat")))
                .unwrap();
            assert!(rows[i].ends_with("...) (click to expand)"), "{}", rows[i]);
            if serial && id == "beta" {
                assert_eq!(rows[i + 1].trim(), "⎿  Queued…");
                assert!(rows[..i].iter().any(|r| r.contains("Ctrl+B")));
            } else {
                assert!(rows[i + 1].contains("⎿  Running…"));
            }
            let col = rows[i][..rows[i].find("Bash").unwrap()].chars().count();
            assert_eq!(
                d.vt.screen().cell(i as u16, col as u16).unwrap().fgcolor(),
                vt100::Color::Rgb(96, 165, 250)
            );
        }
        assert_eq!(rows.join("\n").matches("Bash(").count(), 2);
        d.click("click to expand");
        d.see("end-alpha)").await;
        d.click("Inspect beta");
        d.see("end-beta").await;
        assert!(!d.vt.screen().contents().contains("end-alpha)"));
        d.click("click to collapse");
        d.wait("collapsed commands", |rows| {
            !rows.iter().any(|r| r.contains("end-beta"))
        })
        .await;
        d.click("click to show output");
        let (active, other) = if serial {
            ("alpha", "beta")
        } else {
            ("beta", "alpha")
        };
        d.see(&format!("line-from-{active}")).await;
        assert!(!d
            .vt
            .screen()
            .contents()
            .contains(&format!("line-from-{other}")));
        d.click("click to hide output");
        d.see("click to show output").await;
    }
    assert!(!String::from_utf8_lossy(&d.tty.transcript).contains("Running Bash("));
    if serial {
        d.tty.send(b"\x02");
        d.wait("second shell after promotion", |rows| {
            // Compact history folds the promoted call. The footer still reports it.
            rows.iter().any(|r| r.contains("1 shell ·"))
                && rows
                    .windows(2)
                    .any(|pair| pair[0].contains("Inspect beta") && pair[1].contains("⎿  Running…"))
        })
        .await;
        d.see("click to show output").await;
        d.click("click to show output");
        d.see("line-from-beta").await;
    }
    // Keep the promoted call alive until the editor is idle. Otherwise its
    // completion can open a notification turn just as we submit `exit`.
    gates.truncate(usize::from(serial));
    d.see("CLICK_FIXTURE_DONE").await;
    d.see("done").await;
    if serial {
        d.idle().await;
        d.tty.send(b"\x1b[B");
        d.see("1 active shell").await;
        d.tty.send(b"x");
        d.see("was stopped").await;
    }
    d.submit("exit").await;
    d.tty.wait_success().await;
    server.abort();
}

#[tokio::test]
async fn cron_only_footer_opens_project_job_and_x_removes_it() {
    use deepseek_code_core::tools::cron_jobs;
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");
    let work = temp.path().join("workspace");
    std::fs::create_dir(&work).unwrap();
    write_provider(&data, "http://127.0.0.1:1");
    let scope = cron_jobs::Scope {
        root: &data,
        session: "creator",
        project: &work,
    };
    cron_jobs::execute(
        "CronCreate",
        &json!({"cron":"0 0 1 1 *","prompt":"fixture check","durable":true,"recurring":false}),
        &scope,
    )
    .unwrap();
    let mut d = Display {
        tty: launch(&temp, &work, &data, 120),
        vt: vt100::Parser::new(40, 120, 0),
        consumed: 0,
    };
    d.see("1 cron · ↓ to manage").await;
    d.tty.send(b"\x1b[B");
    d.see("Cron Jobs (1)").await;
    d.see("Scope: Project").await;
    d.tty.send(b"\r");
    d.see("Cron job details").await;
    d.see("fixture check").await;
    d.tty.send(b"x");
    d.wait("idle after deleting the last cron", |rows| {
        rows.iter().rev().take(5).any(|r| r.trim() == "❯")
            && !rows
                .iter()
                .any(|r| r.contains("1 cron") || r.contains("Cron job details"))
    })
    .await;
    assert!(cron_jobs::list(&scope).unwrap().is_empty());
    d.submit("exit").await;
    d.tty.wait_success().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn project_panel_cursor_only_follows_text_input() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");
    let work = temp.path().join("workspace");
    std::fs::create_dir_all(work.join("目录")).unwrap();
    write_provider(&data, "http://127.0.0.1:1");
    let mut d = Display {
        tty: launch(&temp, &work, &data, 120),
        vt: vt100::Parser::new(40, 120, 0),
        consumed: 0,
    };
    d.panel_cursor("❯", true).await;
    d.submit("/project").await;
    d.panel_cursor("[Overview]", false).await;
    for tab in [
        "[Directories]",
        "[Session]",
        "[Instructions]",
        "[Overview]",
        "[Directories]",
    ] {
        d.tty.send(b"\t");
        d.panel_cursor(tab, false).await;
    }
    d.tty.send(b"a");
    d.panel_cursor("Directory path", true).await;
    let (row, col) = d.vt.screen().cursor_position();
    assert_eq!(col, 2);
    d.tty.send(b"\r");
    d.panel_cursor("Enter a directory", true).await;
    d.tty.send("\x1b[200~目录\x1b[201~".as_bytes());
    d.panel_cursor("│ 目录", true).await;
    assert_eq!(d.vt.screen().cursor_position(), (row, col + 4));
    d.tty.send(b"\r");
    d.panel_cursor("Enter confirm", false).await;
    d.tty.send(b"\x1b");
    d.panel_cursor("> [Primary]", false).await;
    d.tty.send(b"\x1b");
    d.panel_cursor("❯", true).await;
    d.submit("/project").await;
    d.panel_cursor("[Overview]", false).await;
    d.tty.send(b"\x03");
    d.panel_cursor("❯", true).await;
    d.submit("exit").await;
    d.tty.wait_success().await;
}

async fn round_trip(long: bool, rounds: usize) {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");
    let work = temp.path().join("workspace");
    std::fs::create_dir(&work).unwrap();
    let (release, gate) = watch::channel(false);
    let server = serve_shell(&data, gate, SCRIPT).await;
    // The model picker reads saved accounts, not just the worker's providers.json.
    let mut providers: serde_json::Value =
        serde_json::from_slice(&std::fs::read(data.join("config/providers.json")).unwrap())
            .unwrap();
    providers[0]["provider_type"] = json!("openai");
    providers[0]["is_default"] = json!(true);
    providers[0]["supports_web_search"] = json!(false);
    providers[0]["settings"] = json!({});
    providers[0]["models"][0]["supports_streaming"] = json!(true);
    providers[0]["models"][0]["supports_tools"] = json!(true);
    if long {
        let models = providers[0]["models"].as_array_mut().unwrap();
        for n in 1..50 {
            let mut model = models[0].clone();
            model["id"] = json!(format!("example-{n:02}"));
            models.push(model);
        }
    }
    deepseek_code_core::data_layout::write_config_file(
        data.join("config/config.json"),
        json!({"providers": providers}).to_string(),
    )
    .unwrap();
    deepseek_code_core::data_layout::write_config_file(
        data.join("mcp-servers.json"),
        json!({"mcpServers":{"panel-test":{"command":"false","enabled":false}}}).to_string(),
    )
    .unwrap();
    let mut d = Display {
        tty: launch(&temp, &work, &data, 120),
        vt: vt100::Parser::new(40, 120, 0),
        consumed: 0,
    };
    d.see("❯").await;
    let prompt = if long {
        format!("{PROMPT} long transcript")
    } else {
        PROMPT.into()
    };
    d.submit(&prompt).await;
    d.wait("live status", has_footer).await;
    if long {
        d.tasks().await;
        d.tty.send(b"\x1b");
        d.wait("back to the running turn", |rows| {
            has_footer(rows) && rows.iter().any(|r| r.contains("sending"))
        })
        .await;
    }
    release.send(true).unwrap();
    d.see("PANEL_FIXTURE_READY").await;
    d.see("done").await;
    // The live handoff also has a footer. Wait for the idle editor's first paint.
    let before = d
        .wait("idle footer with updated session title", |rows| {
            has_footer(rows) && rows.iter().rev().take(2).any(|r| r.contains(PROMPT))
        })
        .await;
    assert!(before.iter().any(|r| r.contains("PANEL_FIXTURE_READY")));
    assert!(before.iter().any(|r| r.contains("done")));
    assert_eq!(before.iter().any(|r| r.contains("row 60")), long);
    for n in 0..rounds {
        d.tasks().await;
        if n % 3 != 2 {
            d.tty.send(b"\r");
            d.see("Shell details").await;
            if n % 3 == 0 {
                d.tty.send(b"\x1b[D");
                d.see("1 active shell").await;
            }
        }
        d.tty.send(b"\x1b");
        let after = d.idle().await;
        assert_eq!(after, before, "complete viewport after {} visits", n + 1);
    }
    if long {
        for (cmd, heading) in [
            ("/mcp", "Manage MCP servers"),
            ("/config", "[Config]"),
            ("/skills", "Skills  [Installed]"),
            ("/plugins", "Plugins  [Installed]"),
            ("/tools", "Tools  [Built-in]"),
            ("/provider", "provider    Accounts"),
            ("/agents", "Agent command center"),
            ("/mode", "+ Add new mode"),
            ("/alias", "No aliases in this project"),
            // The slash completion already contains "SSH connections".
            // Wait for the list before sending a key to the panel.
            ("/db-config", "No saved connections. Press ^a"),
            ("/ssh-config", "No saved connections. Press ^a"),
            ("/orchestration", "orchestration    active:"),
            ("/status", "Status · ↑/↓ scroll"),
            ("/usage", "[Usage]"),
            ("/help", "Commands (type / to discover"),
            ("/model", "Select model"),
            ("/hooks", "All events"),
            ("/permissions", "Recently denied  [Allow]"),
        ] {
            d.submit(cmd).await;
            match cmd {
                "/mcp" | "/orchestration" => d.panel_cursor(heading, false).await,
                "/provider" | "/model" | "/mode" | "/alias" | "/db-config" | "/ssh-config" => {
                    d.panel_cursor(heading, true).await;
                }
                _ => d.see(heading).await,
            }
            if cmd == "/db-config" {
                d.tty.send(b"\x01");
                d.panel_cursor("> type", false).await;
                d.tty.send(b"\t");
                d.panel_cursor("> name", true).await;
                d.tty.send(b"\x1b");
                d.panel_cursor("No saved connections", true).await;
            }
            if cmd == "/provider" {
                d.tty.send(b"\x01");
                d.panel_cursor("> name", true).await;
                d.tty.send(b"\t");
                d.panel_cursor("> api", false).await;
                d.tty.send(b"\t");
                d.panel_cursor("> protocol", false).await;
                d.tty.send(b"\t");
                d.panel_cursor("> address", true).await;
                d.tty.send(b"\x1b");
                d.panel_cursor("add a connection", true).await;
                d.tty.send(b"\t");
                d.panel_cursor("Anthropic OAuth:", false).await;
            }
            if cmd == "/model" {
                let full = d
                    .wait("models down to last row", |rows| {
                        rows[39].contains("adjust effort")
                    })
                    .await;
                assert_eq!(full.iter().filter(|r| r.contains("fixture:")).count(), 33);
                d.tty.send(b"\x1b[200~example-49\x1b[201~");
                let short = d
                    .wait("filtered models", |rows| {
                        rows[5].contains("fixture:example-49") && rows[7].contains("adjust effort")
                    })
                    .await;
                assert!(short[8..].iter().all(|row| row.trim().is_empty()));
                d.tty.send(b"\x1b[C");
                d.wait("effort change keeps the filter and hint", |rows| {
                    rows[2].contains("example-49")
                        && rows[5].contains("fixture:example-49")
                        && rows[5] != short[5]
                        && rows[7].contains("adjust effort")
                })
                .await;
            }
            d.tty.send(b"\x1b");
            assert_eq!(d.idle().await, before, "return from {cmd}");
            assert!(!d.vt.screen().hide_cursor(), "cursor after {cmd}");
        }
        d.tty.send(b"keep this draft");
        d.see("❯ keep this draft").await;
        d.tty.send(b"\x13");
        d.idle().await;
        d.tasks().await;
        d.tty.resize(28, 100);
        d.vt.screen_mut().set_size(28, 100);
        d.wait("panel redrawn at the new width", |rows| {
            rows.iter().any(|r| r == &"─".repeat(99))
                && rows.iter().any(|r| r.contains("1 active shell"))
        })
        .await;
        d.tty.send(b"\r");
        d.see("Shell details").await;
        d.tty.send(b"\x1b");
        let resized = d
            .wait("restored draft", |rows| {
                has_footer(rows) && rows.iter().any(|r| r.contains("❯ keep this draft"))
            })
            .await;
        for marker in ["row 60", "PANEL_FIXTURE_READY", "done"] {
            assert!(
                resized.iter().any(|r| r.contains(marker)),
                "{marker}: {resized:?}"
            );
        }
        assert!(!resized
            .iter()
            .any(|r| r.contains("/tasks") || r.contains("Shell details")));
        d.tty.send(b"\x15");
        d.idle().await;
    }
    d.submit("/tasks list").await;
    let output = d
        .wait("lasting command output", |rows| {
            rows.iter().any(|r| r.contains("❯ /tasks list"))
                && has_footer(rows)
                && rows.iter().rev().take(5).any(|r| r.trim() == "❯")
                && rows
                    .iter()
                    .any(|r| r.contains("running") && !r.contains("still running"))
        })
        .await;
    assert_eq!(
        output
            .iter()
            .filter(|r| r.contains("❯ /tasks list"))
            .count(),
        1
    );
    d.idle().await;
    d.tty.send(b"\x1b[B");
    d.see("1 active shell").await;
    d.tty.send(b"x");
    d.see("was stopped").await;
    d.submit("exit").await;
    d.tty.wait_success().await;
    server.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn idle_tasks_restores_the_entire_short_screen() {
    round_trip(false, 1).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ten_idle_tasks_visits_restore_the_entire_long_screen() {
    round_trip(true, 10).await;
}
