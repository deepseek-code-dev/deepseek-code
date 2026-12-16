//! Keep one terminal emulator for the whole session, including the original transcript.
use super::*;
use crate::linux_terminal::CURSOR_QUERY;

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
        let deadline = Instant::now() + READY_TIMEOUT;
        loop {
            self.pump();
            let screen = self.vt.screen();
            let rows: Vec<_> = screen.rows(0, screen.size().1).collect();
            if frame_complete(&self.tty.transcript) && matches(&rows) {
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
            ("/status", "Status · ↑/↓ scroll"),
            ("/usage", "[Usage]"),
            ("/help", "Commands (type / to discover"),
            ("/model", "Select model"),
            ("/hooks", "All events"),
            ("/permissions", "Recently denied  [Allow]"),
        ] {
            d.submit(cmd).await;
            d.see(heading).await;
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
