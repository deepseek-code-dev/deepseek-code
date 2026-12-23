"""Local, offline regression checks: python3 test_inspect_dcl.py -v."""
import json
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile
import unittest

import inspect_dcl as inspect


RESPONSES = {
    "instructions": "guide",
    "tools": [{"type": "function", "name": "lookup"}],
    "input": [
        {"role": "developer", "content": [{"type": "input_text", "text": "extra"}]},
        {"role": "user", "content": "start"},
        {"type": "reasoning", "summary": [{"type": "summary_text", "text": "abc"}],
         "content": [{"type": "reasoning_text", "text": "秘密"}], "encrypted_content": "abcd"},
        {"type": "function_call", "call_id": "a"},
        {"type": "function_call", "call_id": "b"},
        {"type": "function_call_output", "call_id": "a", "output": "one"},
        {"type": "function_call_output", "call_id": "b", "output": "two"},
        {"type": "message", "role": "user", "content": "again"},
        {"type": "message", "role": "assistant", "content": "ok"},
    ],
}

CHAT = {
    "tools": [{"type": "function", "function": {"name": "lookup"}}],
    "messages": [
        {"role": "system", "content": "guide"},
        {"role": "user", "content": "start"},
        {"role": "assistant", "content": "ok"},
        {"role": "user", "content": "again"},
        {"role": "assistant", "reasoning_content": "秘密", "tool_calls": [{"id": "a"}]},
        {"role": "tool", "tool_call_id": "a", "content": "ok"},
        {"role": "assistant", "content": "done"},
    ],
}

ANTHROPIC = {
    "system": [{"type": "text", "text": "guide"}],
    "tools": [{"name": "lookup", "input_schema": {"type": "object"}}],
    "messages": [
        {"role": "user", "content": "start"},
        {"role": "assistant", "content": [{"type": "text", "text": "ok"}]},
        {"role": "user", "content": [{"type": "text", "text": "again"}]},
        {"role": "assistant", "content": [{"type": "thinking", "thinking": "秘密", "signature": "abcd"},
                                          {"type": "tool_use", "id": "a"}]},
        {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "a"},
                                     {"type": "text", "text": "<system-reminder>status</system-reminder>"}]},
        {"role": "assistant", "content": [{"type": "redacted_thinking", "data": "abc"}]},
    ],
}


def run_cli(*args):
    return subprocess.run([sys.executable, inspect.__file__, *map(str, args)],
                          capture_output=True, text=True)


class ReplayTests(unittest.TestCase):
    def check_replay(self, body, protocol, labels, boundary, before, after):
        replay = inspect.reasoning_report(body)
        self.assertEqual(replay["protocol"], protocol)
        self.assertEqual([inspect.entry_label(e, protocol) for e in replay["sequence"]], labels)
        self.assertEqual(replay["last_user_index"], boundary)
        for side, (with_reasoning, without) in zip(("before_last_user", "after_last_user"), (before, after)):
            self.assertEqual(replay["counts"][side], {"with_reasoning": with_reasoning,
                                                      "without_reasoning": without})
        self.assertEqual(inspect.extract_tool_names(body), ["lookup"])
        self.assertNotIn("秘密", json.dumps(replay, ensure_ascii=False))

    def test_responses(self):
        self.check_replay(RESPONSES, "responses", [
            "message(developer)", "message(user)", "reasoning[summary=3, content=2, encrypted_content=4]",
            "function_call", "function_call", "function_call_output", "function_call_output", "message(user)", "message(assistant)",
        ], 7, (1, 0), (0, 1))
        self.assertEqual(inspect.extract_system_text(RESPONSES), "guide\nextra")
        self.assertEqual(inspect.request_history({"input": "one message"}), [{"role": "user", "content": "one message"}])

    def test_responses_duplicate_lengths_are_item_local_and_private(self):
        body = {"input": [
            {"type": "reasoning", "summary": [{"text": "秘密"}],
             "content": [{"text": "秘"}, {"text": "密"}], "encrypted_content": "opaque"},
            {"type": "reasoning", "summary": [{"text": "秘密"}], "content": [{"text": "不同"}]},
            {"type": "reasoning", "content": [{"text": "秘密"}]},
            {"type": "reasoning", "summary": [], "content": [], "encrypted_content": "opaque"},
            {"type": "reasoning", "summary": [], "content": []},
        ]}
        replay = inspect.reasoning_report(body)
        first, *others = replay["sequence"]
        self.assertEqual(first, {"type": "reasoning", "summary_chars": 2, "content_chars": 2,
                                 "encrypted_content_chars": 6, "duplicate_chars": 2})
        self.assertEqual(inspect.entry_label(first),
                         "reasoning[summary=2, content=2, encrypted_content=6, duplicate=2]")
        self.assertTrue(all("duplicate_chars" not in entry for entry in others))
        self.assertEqual(replay["counts"]["no_user"], {"with_reasoning": 4, "without_reasoning": 1})
        for private in ("秘", "密", "不同", "opaque"):
            self.assertNotIn(private, json.dumps(replay, ensure_ascii=False))

    def test_chat(self):
        self.check_replay(CHAT, "chat", [
            "system", "user", "assistant[reasoning_content=0 chars, tool_calls=0]", "user",
            "assistant[reasoning_content=2 chars, tool_calls=1]", "tool",
            "assistant[reasoning_content=0 chars, tool_calls=0]",
        ], 3, (0, 1), (1, 1))
        self.assertEqual(inspect.extract_system_text(CHAT), "guide")

    def test_anthropic(self):
        self.check_replay(ANTHROPIC, "anthropic", [
            "user", "assistant[text]", "user[text]", "assistant[thinking[2 chars, signature=4], tool_use]",
            "user[tool_result, text]", "assistant[redacted_thinking[3 chars, signature=0]]",
        ], 2, (0, 1), (2, 0))
        self.assertEqual(inspect.extract_system_text(ANTHROPIC), "guide")
        self.assertEqual(inspect.request_protocol({"messages": ANTHROPIC["messages"]}), "anthropic")

    def test_google_contents_tools_and_prefix_are_not_empty(self):
        body = {
            "systemInstruction": {"parts": [{"text": "guide"}]},
            "generationConfig": {"maxOutputTokens": 1024},
            "tools": [{"functionDeclarations": [{"name": "lookup"}, {"name": "read"}]}],
            "contents": [
                {"role": "user", "parts": [{"text": "start"}]},
                {"role": "model", "parts": [{"text": "private", "thought": True},
                                            {"functionCall": {"name": "lookup"}, "thoughtSignature": "opaque"}]},
                {"role": "user", "parts": [{"functionResponse": {"name": "lookup"}}]},
                {"role": "user", "parts": [{"text": "<system-reminder>notice</system-reminder>"}]},
            ],
        }
        replay = inspect.reasoning_report(body)
        self.assertEqual(replay["last_user_index"], 0)
        self.assertEqual(replay["counts"]["after_last_user"]["with_reasoning"], 1)
        self.assertEqual(len(replay["sequence"]), 4)
        with tempfile.TemporaryDirectory() as d:
            changed = dict(body, systemInstruction={"parts": [{"text": "different"}]},
                           contents=[body["contents"][0], {"role": "model", "parts": [{"text": "answer"}]}])
            for seq, request in enumerate((body, changed), 1):
                (Path(d) / f"{seq}.meta.json").write_text(json.dumps({"model": "fixture"}))
                (Path(d) / f"{seq}.request.json").write_text(json.dumps(request))
            info = json.loads(run_cli("requests", d, "--show-tools", 1, "--json").stdout)
            self.assertEqual(info["protocol"], "google-generative-ai")
            self.assertEqual((info["messages"], info["system_chars"], info["max_tokens"]), (4, 5, 1024))
            self.assertEqual(info["tool_names"], ["lookup", "read"])
            self.assertEqual(info["model"], "fixture")
            args = ("requests", d, "--prefix-diff", 1, 2)
            diff = json.loads(run_cli(*args, "--json").stdout)
            self.assertFalse(diff["system_identical"])
            self.assertTrue(diff["tools_identical"])
            self.assertEqual(diff["lengths"], [4, 2])
            self.assertEqual(diff["first_different_item"], 1)
            text = run_cli(*args).stdout
            self.assertIn("functionCall", text)
            for private in ("private", "opaque"):
                self.assertNotIn(private, text + json.dumps(replay))

    def test_chat_with_top_level_thinking(self):
        # DeepSeek Chat requests carry "thinking" next to the Chat markers.
        body = {"model": "m", "thinking": {"type": "enabled"}, "reasoning_effort": "max",
                "stream_options": {"include_usage": True},
                "messages": [{"role": "user", "content": "hi"}]}
        self.assertEqual(inspect.request_protocol(body), "chat")
        self.assertEqual(inspect.request_protocol({"thinking": {"type": "enabled"},
                                                   "messages": []}), "anthropic")

    def test_cli_selection_and_prefix_diff(self):
        with tempfile.TemporaryDirectory() as d:
            for i, body in enumerate((RESPONSES, CHAT, ANTHROPIC), 1):
                base = Path(d) / str(i)
                meta = {"purpose": "main" if i < 3 else "suggestion", "provider": "same", "attempt": 1}
                base.with_suffix(".meta.json").write_text(json.dumps(meta))
                base.with_suffix(".request.json").write_text(json.dumps(body))
                # Change only the final wire item, keeping system and tool definitions.
                key = "input" if "input" in body else "messages"
                changed = dict(body, **{key: body[key][:-1] + [{"role": "user", "content": "different"}]})
                other = Path(d) / str(i + 10)
                other.with_suffix(".meta.json").write_text(json.dumps(dict(meta, purpose="suggestion")))
                other.with_suffix(".request.json").write_text(json.dumps(changed))
                result = run_cli("requests", d, "--prefix-diff", i, i + 10)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertIn("system identical: True", result.stdout)
                self.assertIn("tools identical:  True", result.stdout)
                self.assertIn(f"FIRST MESSAGE DIVERGENCE at index {len(body[key]) - 1}", result.stdout)
            for args, seq in (([], 2), (["1"], 1), (["3"], 3)):
                result = run_cli("requests", d, "--reasoning", *args, "--json")
                self.assertEqual(result.returncode, 0, result.stderr)
                replay = json.loads(result.stdout)
                self.assertEqual(replay["seq"], seq)
                expected = inspect.reasoning_report((RESPONSES, CHAT, ANTHROPIC)[seq - 1])
                self.assertEqual(replay["sequence"], expected["sequence"])

    def test_transport_distinguishes_recorded_and_sent_bytes(self):
        with tempfile.TemporaryDirectory() as d:
            for seq, delta, sent in [(1, True, 32), (2, False, 1024)]:
                meta = {"purpose": "main", "transport": "websocket", "incremental": delta,
                        "full_reason": None if delta else "input_changed", "bytes_sent": sent}
                (Path(d) / f"{seq}.meta.json").write_text(json.dumps(meta))
                (Path(d) / f"{seq}.request.json").write_text(json.dumps(RESPONSES))
            rows = json.loads(run_cli("requests", d, "--json").stdout)["requests"]
            self.assertEqual(rows[0]["req_bytes"], rows[1]["req_bytes"])
            self.assertEqual(rows[0]["bytes_sent"], 32)
            self.assertTrue(rows[0]["incremental"])
            self.assertEqual(rows[1]["full_reason"], "input_changed")
            text = run_cli("requests", d).stdout
            self.assertIn("websocket delta sent=32B", text)
            self.assertIn("websocket full (input_changed) sent=1024B", text)

    def test_websocket_reconnect_and_http_fallback_are_visible_together(self):
        with tempfile.TemporaryDirectory() as d:
            ws = {"id": "socket-2", "open_reason": "server_close", "age_ms": 10,
                  "previous": {"idle_ms": 300, "close_code": 1001}}
            meta = {"transport": "http", "websocket_connection": ws, "websocket_fallback": "first_event_timeout",
                    "sends": [{"transport": "websocket", "websocket_connection": ws, "previous_response_id": "omit"},
                              {"transport": "http"}]}
            (Path(d) / "1.meta.json").write_text(json.dumps(meta))
            (Path(d) / "1.request.json").write_text(json.dumps(RESPONSES))
            row = json.loads(run_cli("requests", d, "--json").stdout)["requests"][0]
            self.assertEqual([s["transport"] for s in row["sends"]], ["websocket", "http"])
            self.assertNotIn("previous_response_id", row["sends"][0])
            text = run_cli("requests", d).stdout
            self.assertIn("open=server_close idle=300ms close=1001 fallback=first_event_timeout", text)

    def test_bodies_in_shared_parts(self):
        with tempfile.TemporaryDirectory() as d:
            text = json.dumps(CHAT, ensure_ascii=False)
            parts = [text[:10], text[10:40], text[40:]]
            conn = sqlite3.connect(str(Path(d) / "requests.sqlite"))
            with conn:
                conn.execute("CREATE TABLE deepseek_code_request_parts(id INTEGER PRIMARY KEY, hash BLOB, body BLOB)")
                conn.execute("CREATE TABLE deepseek_code_recorded_requests(name TEXT PRIMARY KEY, bytes INTEGER, parts TEXT)")
                for number, part in zip((4, 5, 2), parts):
                    conn.execute("INSERT INTO deepseek_code_request_parts VALUES (?, ?, ?)", (number, bytes([number]), part.encode()))
                conn.execute("INSERT INTO deepseek_code_recorded_requests VALUES ('0001-x-a1', ?, '4-5,2')", (len(text.encode()),))
            conn.close()
            (Path(d) / "0001-x-a1.meta.json").write_text(json.dumps({"purpose": "main", "attempt": 1}))
            result = run_cli("requests", d, "--reasoning", "1", "--json")
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(json.loads(result.stdout)["sequence"], inspect.reasoning_report(CHAT)["sequence"])
            listed = json.loads(run_cli("requests", d, "--json").stdout)
            self.assertEqual(listed["requests"][0]["req_bytes"], len(text.encode()))

    def test_missing_optional_tables(self):
        with tempfile.TemporaryDirectory() as d:
            db = Path(d) / "session.db"
            conn = sqlite3.connect(str(db))
            with conn:
                conn.execute("CREATE TABLE tool_calls(id TEXT, name TEXT, input TEXT)")
                conn.execute("INSERT INTO tool_calls VALUES ('1', 'Read', '{}')")
            conn.close()
            result = run_cli("session", db, "--json")
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn("Note: missing tables", result.stderr)
            summary = json.loads(result.stdout)
            self.assertEqual(summary["tool_calls"], 1)
            self.assertIsNone(summary["timing"]["tool_total_s"])
            text = run_cli("session", db)
            self.assertEqual(text.returncode, 0, text.stderr)
            self.assertIn("timing unavailable", text.stdout)
            self.assertEqual(summary["missing_tables"], ["messages", "model_requests", "tool_call_timings"])
    def test_legacy_model_request_columns(self):
        with tempfile.TemporaryDirectory() as d:
            db = Path(d) / "session.db"
            conn = sqlite3.connect(str(db))
            with conn:
                conn.execute("CREATE TABLE messages(id TEXT, role TEXT, content TEXT, created_at TEXT)")
                conn.execute("INSERT INTO messages VALUES ('m1', 'user', 'hi', '2026-01-01')")
                conn.execute(
                    "CREATE TABLE model_requests(request_number INTEGER, started_at_ms INTEGER, "
                    "ended_at_ms INTEGER, total_duration_ms INTEGER, ttft_ms INTEGER, "
                    "generation_ms INTEGER, input_tokens INTEGER, cache_read_tokens INTEGER, "
                    "output_tokens INTEGER, reasoning_tokens INTEGER, response_blocks_json TEXT)"
                )
                conn.execute(
                    "INSERT INTO model_requests VALUES (1, 1, 2, 10, 5, 5, 12000, 3000, 500, 100, '[]')"
                )
            conn.close()
            result = run_cli("session", db, "--json")
            self.assertEqual(result.returncode, 0, result.stderr)
            summary = json.loads(result.stdout)
            self.assertEqual(summary["model_requests"], 1)
            self.assertEqual(summary["tokens"]["input"], 12000)
            self.assertEqual(summary["tokens"]["cache_read"], 3000)
            self.assertEqual(summary["tokens"]["output"], 500)
            self.assertEqual(summary["tokens"]["reasoning"], 100)
            self.assertEqual(summary["tokens"]["cache_miss_spikes"], 1)

    def test_prefixed_deepseek_code_tables(self):
        with tempfile.TemporaryDirectory() as d:
            db = Path(d) / "session.db"
            conn = sqlite3.connect(str(db))
            with conn:
                conn.execute("CREATE TABLE deepseek_code_messages(id TEXT, role TEXT, content TEXT, created_at TEXT)")
                conn.execute("INSERT INTO deepseek_code_messages VALUES ('m1', 'user', 'hello', '2026-01-01')")
                conn.execute(
                    "CREATE TABLE deepseek_code_model_requests(request_number INTEGER, started_at_ms INTEGER, "
                    "ended_at_ms INTEGER, total_duration_ms INTEGER, ttft_ms INTEGER, "
                    "generation_ms INTEGER, input_tokens INTEGER, cache_read_tokens INTEGER, "
                    "output_tokens INTEGER, reasoning_tokens INTEGER, response_blocks_json TEXT, origin_session TEXT)"
                )
                conn.execute(
                    "INSERT INTO deepseek_code_model_requests VALUES (1, 1, 2, 10, 5, 5, 12000, 9000, 500, 100, '[]', NULL)"
                )
                conn.execute("CREATE TABLE deepseek_code_tool_calls(id TEXT, name TEXT, input TEXT)")
                conn.execute("INSERT INTO deepseek_code_tool_calls VALUES ('t1', 'Read', '{}')")
                conn.execute("CREATE TABLE deepseek_code_tool_call_timings(tool_call_id TEXT, duration_ms INTEGER)")
                conn.execute("INSERT INTO deepseek_code_tool_call_timings VALUES ('t1', 1200)")
            conn.close()
            result = run_cli("session", db, "--json")
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(result.stderr, "")
            summary = json.loads(result.stdout)
            self.assertEqual(summary["model_requests"], 1)
            self.assertEqual(summary["tool_calls"], 1)
            self.assertNotIn("missing_tables", summary)
            self.assertAlmostEqual(summary["timing"]["tool_total_s"], 1.2, places=1)

    def test_session_gaps_cancelled_request_and_nested_tools(self):
        with tempfile.TemporaryDirectory() as d:
            db = Path(d) / "session.db"
            conn = sqlite3.connect(str(db))
            with conn:
                conn.executescript('''
                    CREATE TABLE execution_turns(status TEXT, elapsed_ms INTEGER, source_turn_id TEXT);
                    INSERT INTO execution_turns VALUES ('completed', 2000, NULL), ('cancelled', 300, NULL),
                        ('completed', 9999, 'inherited'), ('running', NULL, NULL);
                    CREATE TABLE model_requests(id TEXT, status TEXT, started_at_ms INTEGER, ended_at_ms INTEGER,
                        total_duration_ms INTEGER, ttft_ms INTEGER, generation_ms INTEGER);
                    INSERT INTO model_requests VALUES ('one','completed',0,1000,1000,200,800),
                        ('two','interrupted',60000,60300,NULL,NULL,NULL), ('side','completed',0,2000,2000,500,1500);
                    CREATE TABLE request_metadata(request_id TEXT, value TEXT);
                    INSERT INTO request_metadata VALUES ('side','{"kind":"suggestion"}');
                    CREATE TABLE tool_calls(id TEXT, name TEXT, input TEXT, output TEXT, is_error INTEGER);
                    INSERT INTO tool_calls VALUES ('a','Bash','{"cwd":"app"}','{}',1),
                        ('b','Bash','{}','cwd: app',0), ('c','ToolScript','{}','{}',0),
                        ('d','Python','{}','{}',1);
                    CREATE TABLE tool_call_timings(tool_call_id TEXT, duration_ms INTEGER);
                    INSERT INTO tool_call_timings VALUES ('c',800),('d',600);
                    CREATE TABLE tool_call_origins(tool_call_id TEXT, parent_tool_call_id TEXT);
                    INSERT INTO tool_call_origins VALUES ('d','c');
                ''')
            conn.close()
            summary = json.loads(run_cli("session", db, "--json").stdout)
            self.assertEqual(summary["turn_statuses"], {"completed": 1, "cancelled": 1, "running": 1})
            self.assertEqual(summary["request_statuses"], {"completed": 1, "interrupted": 1})
            self.assertEqual(summary["timing"], {
                "wall_clock_s": 60.3, "timed_turns": 2, "turn_total_s": 2.3, "timed_requests": 1,
                "model_total_s": 1.0, "avg_model_s": 1.0, "ttft_total_s": 0.2,
                "generation_total_s": 0.8, "tool_total_s": 0.8,
                "main_wall_clock_s": 60.3, "ttft_requests": 1, "generation_requests": 1,
                "post_first_content_requests": 1, "post_first_content_s": 0.8,
                "post_without_generation_s": None,
            })
            self.assertEqual(summary["nested_tool_calls"], 1)
            self.assertEqual(summary["bash"]["with_cwd"], 1)
            self.assertEqual(summary["tools"]["Python"]["errors"], 1)
            text = run_cli("session", db, "--top", 0).stdout
            self.assertIn("execution=2.3s", text)
            self.assertIn("1 nested", text)

    def test_session_missing_generation_is_not_zero_or_a_streaming_estimate(self):
        with tempfile.TemporaryDirectory() as d:
            db = Path(d) / "session.db"
            with sqlite3.connect(str(db)) as conn:
                conn.executescript('''
                    CREATE TABLE model_requests(id TEXT, started_at_ms INTEGER, ended_at_ms INTEGER,
                        total_duration_ms INTEGER, ttft_ms INTEGER, generation_ms INTEGER, cache_read_tokens INTEGER);
                    INSERT INTO model_requests VALUES ('a',0,1255,1255,200,NULL,0),('b',1300,1400,100,0,100,0),
                        ('side',1400,3120,1720,100,1620,800);
                    CREATE TABLE request_metadata(request_id TEXT, value TEXT);
                    INSERT INTO request_metadata VALUES ('side','{"kind":"suggestion"}');
                ''')
            report = json.loads(run_cli("session", db, "--json").stdout)
            t = report["timing"]
            self.assertEqual((t["main_wall_clock_s"], t["wall_clock_s"]), (1.4, 3.12))
            self.assertEqual((t["ttft_requests"], t["generation_requests"]), (2, 1))
            self.assertEqual((t["post_first_content_s"], t["post_without_generation_s"]), (1.155, 1.055))
            self.assertEqual(report["side_requests"]["suggestion"]["cache_read"], 800)
            self.assertIn("gen=0.1s (1/2)", run_cli("session", db).stdout)

    def test_managed_bash_outcomes_are_separate_from_launch_and_scoped_by_turn(self):
        with tempfile.TemporaryDirectory() as d:
            db = Path(d) / "data/sessions/session-id/session.db"
            db.parent.mkdir(parents=True)
            conn = sqlite3.connect(str(db))
            with conn:
                conn.executescript('''
                    CREATE TABLE execution_turns(id TEXT, started_at TEXT);
                    INSERT INTO execution_turns VALUES ('a','2026-01-01'), ('b','2026-01-02');
                    CREATE TABLE message_turns(message_id TEXT, turn_id TEXT);
                    INSERT INTO message_turns VALUES ('m1','a'), ('m2','b');
                    CREATE TABLE tool_calls(id TEXT, message_id TEXT, name TEXT, input TEXT, output TEXT, is_error INTEGER);
                    CREATE TABLE tool_call_timings(tool_call_id TEXT, duration_ms INTEGER);
                    INSERT INTO tool_call_timings VALUES ('first',20), ('retry',80);
                ''')
                for task, message in [("first", "m1"), ("retry", "m2"), ("stop", "m2"), ("missing", "m2")]:
                    conn.execute("INSERT INTO tool_calls VALUES (?,?,'Bash',?,?,0)",
                                 (task, message, json.dumps({"run_in_background": task != "retry"}),
                                  json.dumps({"status": "running", "task_id": task})))
            conn.close()
            def stats(*args):
                result = run_cli("session", db, "--json", *args)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertNotIn("log-body", result.stdout)
                return json.loads(result.stdout)
            tasks = Path(d) / "data/session-tasks/session-id.sqlite3"
            self.assertEqual(stats()["bash"]["managed_tasks"]["statuses"], {"unknown": 4})
            self.assertFalse(tasks.exists())
            tasks.parent.mkdir()
            conn = sqlite3.connect(str(tasks))
            with conn:
                conn.execute("CREATE TABLE deepseek_code_tasks(id TEXT PRIMARY KEY, body TEXT)")
                for task, status, ms in [("first", "failed", 123), ("retry", "completed", 96661),
                                         ("stop", "cancelled", None), ("unrelated", "failed", 1000)]:
                    body = {"metadata": {"managed_shell": True}, "status": status,
                            "output": json.dumps({"duration_ms": ms, "stderr": "log-body"})}
                    conn.execute("INSERT INTO deepseek_code_tasks VALUES (?,?)", (task, json.dumps(body)))
            conn.close()
            summary = stats()
            self.assertEqual(summary["tools"]["Bash"]["errors"], 0)
            self.assertEqual(summary["timing"]["tool_total_s"], 0.1)
            self.assertEqual(summary["bash"]["managed_tasks"], {
                "statuses": {"failed": 1, "completed": 1, "cancelled": 1, "unknown": 1},
                "total_s": 96.784, "timed_tasks": 2})
            first = stats("--turn", "a")["bash"]["managed_tasks"]
            self.assertEqual(first["statuses"], {"failed": 1})
            self.assertEqual(first["total_s"], 0.123)
            self.assertNotIn("failed", stats("--last-turn")["bash"]["managed_tasks"]["statuses"])
            text = run_cli("session", db, "--show-bash", 4).stdout
            self.assertIn("BG STARTED", text)
            self.assertIn("runtime=96.784s", text)

    def test_turn_selection_limits_every_figure(self):
        with tempfile.TemporaryDirectory() as d:
            db = Path(d) / "session.db"
            conn = sqlite3.connect(str(db))
            with conn:
                conn.executescript('''
                    CREATE TABLE execution_turns(id TEXT, started_at TEXT, status TEXT, elapsed_ms INTEGER, source_turn_id TEXT);
                    INSERT INTO execution_turns VALUES ('aa1','2026-01-01T08:00:00.123456789+00:00','completed',5000,NULL),
                        ('aa2','2026-01-01T09:00:00+00:00','completed',2000,NULL),
                        ('bb1','2026-01-01T10:00:00+00:00','completed',9000,'inherited');
                    CREATE TABLE message_turns(message_id TEXT, turn_id TEXT);
                    INSERT INTO message_turns VALUES ('m1','aa1'),('m2','aa2');
                    CREATE TABLE messages(id TEXT, role TEXT, content TEXT, created_at TEXT);
                    INSERT INTO messages VALUES ('m1','assistant','old',''),('m2','assistant','new','');
                    CREATE TABLE model_requests(id TEXT, message_id TEXT, total_duration_ms INTEGER, input_tokens INTEGER,
                        response_blocks_json TEXT, origin_session TEXT);
                    INSERT INTO model_requests VALUES ('r1','m1',4000,100,'[]',NULL),
                        ('r2','m2',1500,30,'[{"type":"tool_call","name":"TodoWrite"}]',NULL);
                    CREATE TABLE tool_calls(id TEXT, message_id TEXT, name TEXT, input TEXT, output TEXT, is_error INTEGER);
                    INSERT INTO tool_calls VALUES ('a','m1','Bash','{}','{}',1),('b','m2','TodoWrite','{}','{}',0);
                    CREATE TABLE tool_call_timings(tool_call_id TEXT, duration_ms INTEGER);
                    INSERT INTO tool_call_timings VALUES ('a',800),('b',100);
                ''')
            conn.close()
            for scope in (["--last-turn"], ["--turn", "aa2"], ["--since", "2026-01-01T08:30:00Z"]):
                result = run_cli("session", db, "--json", *scope)
                self.assertEqual(result.returncode, 0, result.stderr)
                summary = json.loads(result.stdout)
                self.assertEqual([t["id"] for t in summary["selected_turns"]], ["aa2"])
                self.assertEqual((summary["messages"], summary["model_requests"]), (1, 1))
                self.assertEqual(summary["tokens"]["input"], 30)
                self.assertEqual(summary["timing"]["turn_total_s"], 2.0)
                self.assertEqual(list(summary["tools"]), ["TodoWrite"])
                self.assertEqual(summary["batching"]["single_todo_requests"], 1)
                self.assertEqual(summary["batching"]["single_todo_model_s"], 1.5)
            whole = json.loads(run_cli("session", db, "--json").stdout)
            self.assertEqual((whole["model_requests"], whole["tool_calls"]), (2, 2))
            self.assertNotIn("selected_turns", whole)
            self.assertIn("aa2", run_cli("session", db, "--last-turn").stdout)
            for scope in (["--turn", "aa"], ["--turn", "zz"], ["--since", "soon"], ["--since", "2027-01-01"]):
                self.assertNotEqual(run_cli("session", db, *scope).returncode, 0, scope)

    def test_side_requests_stay_out_of_the_main_figures(self):
        with tempfile.TemporaryDirectory() as d:
            db = Path(d) / "session.db"
            conn = sqlite3.connect(str(db))
            with conn:
                conn.execute("CREATE TABLE deepseek_code_model_requests(id TEXT, request_number INTEGER, "
                             "total_duration_ms INTEGER, input_tokens INTEGER, output_tokens INTEGER, "
                             "response_blocks_json TEXT)")
                conn.execute("INSERT INTO deepseek_code_model_requests VALUES ('main', 1, 1000, 100, 10, '[]')")
                conn.execute("INSERT INTO deepseek_code_model_requests VALUES ('side', NULL, 2000, 50, 5, NULL)")
                conn.execute("CREATE TABLE deepseek_code_request_metadata(request_id TEXT, value TEXT)")
                conn.execute("INSERT INTO deepseek_code_request_metadata VALUES ('side', '{\"kind\":\"title\"}')")
            conn.close()
            summary = json.loads(run_cli("session", db, "--json").stdout)
            self.assertEqual(summary["model_requests"], 1)
            self.assertEqual(summary["tokens"]["input"], 100)
            self.assertEqual(summary["batching"]["tools_per_request"], {"0": 1})
            self.assertEqual(summary["side_requests"],
                             {"title": {"count": 1, "model_s": 2.0, "input": 50, "cache_read": 0, "output": 5}})
            self.assertIn("Side title: 1 requests", run_cli("session", db).stdout)

    def test_stream_legacy_result_usage(self):
        with tempfile.TemporaryDirectory() as d:
            path = Path(d) / "run.jsonl"
            path.write_text(json.dumps({
                "type": "result", "subtype": "success", "duration_ms": 1000,
                "usage": {"prompt_tokens": 1000,
                          "prompt_tokens_details": {"cached_tokens": 250},
                          "completion_tokens": 50},
            }) + "\n")
            result = run_cli("stream", path, "--json")
            self.assertEqual(result.returncode, 0, result.stderr)
            summary = json.loads(result.stdout)
            self.assertEqual(summary["result"]["prompt_tokens"], 1000)
            self.assertEqual(summary["result"]["cached_tokens"], 250)
            self.assertEqual(summary["result"]["completion_tokens"], 50)
            self.assertEqual(summary["result"]["cache_hit_pct"], 25.0)


if __name__ == "__main__":
    unittest.main()
