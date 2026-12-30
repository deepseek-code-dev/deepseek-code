"""Local, offline checks: python3 test_tmux_sessions.py -v. No tmux or dcl is used."""
import contextlib
import io
from pathlib import Path
import sqlite3
import tempfile
import unittest
from unittest import mock

import tmux_sessions as tool

ID = "11111111-2222-4333-8444-555555555555"
LINE = "─" * 40


def view(box="", footer="code | bypass | model"):
    return f"● reply\n{LINE}\n❯ {box}\n{LINE}\n{footer}\n"


class Screen(unittest.TestCase):
    def test_send_failure_does_not_echo_child_output(self):
        failed = mock.Mock(returncode=2, stdout="", stderr="unexpected private message")
        with mock.patch.object(tool.subprocess, "run", return_value=failed), self.assertRaises(tool.Refused) as caught:
            tool.run("dcl", "sessions", "send", ID, "--", "private message")
        self.assertNotIn("private message", str(caught.exception))
        self.assertIn("exit 2", str(caught.exception))

    def test_suggestion_is_not_typed_text(self):
        grey = "\x1b[38;2;153;153;153m"
        for styled, expected in [
            (grey + "❯ go on", True),
            ("\x1b[2m❯ go on\x1b[0m", True),
            (grey + "❯\x1b[39m typed", False),
            (grey + "❯ \x1b[39mtyped", False),
            (grey + "❯ a\x1b[39mbc", False),
            ("❯ typed", False),
            (grey + "❯ ", False),
            ("no box", False),
        ]:
            self.assertEqual(tool.is_suggestion(styled), expected, styled)

    def test_input_box(self):
        self.assertEqual(tool.input_box(view()), "")
        self.assertEqual(tool.input_box(view("half a word\n  next line")), "half a word\nnext line")
        dialog = f"❯ old message\n{LINE}\n Allow?\n ❯ 1. Yes\n   2. No\n{LINE}\nEsc to cancel"
        self.assertIsNone(tool.input_box(f"❯ old message\n{LINE}\n Allow?\n ❯ 1. Yes\n footer"))
        self.assertIsNone(tool.input_box(dialog))

    def test_redact(self):
        for secret in ("xoxb-123456789-abcdefgh", "xapp-1-ABCDEFGH-123", "123456789:" + "A" * 35,
                       "sk-abcdefghijklmnop", '"access_token": "abcdefgh1234"', "R2_SECRET_ACCESS_KEY=abcdef123456"):
            hidden = tool.redact(f"x {secret} y")
            self.assertIn("[redacted]", hidden)
            self.assertNotRegex(hidden, "abcdefgh|AAAA|ABCDEFGH|abcdef123")
        self.assertEqual(tool.redact("commit 1890b890, 3.4k tokens"), "commit 1890b890, 3.4k tokens")


class Session(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.data = Path(folder.name)
        path = tool.database(self.data, ID)
        path.parent.mkdir(parents=True)
        self.db = sqlite3.connect(path)
        self.addCleanup(self.db.close)
        self.db.executescript("""
            CREATE TABLE deepseek_code_execution_turns(status, started_at, ended_at);
            CREATE TABLE deepseek_code_messages(role, content, created_at);
            CREATE TABLE deepseek_code_tool_calls(id, name, input, output, is_error);
            CREATE TABLE deepseek_code_tool_call_timings(tool_call_id, started_at_ms);
        """)
        self.item = {"tmux": "work", "pane": "%1", "id": ID, "title": "t", "workspace_path": "/w"}
        self.box, self.keys, self.footer, self.turn_starts = "", [], "code", True
        self.folded = None
        for name, value in (("pick", lambda *_: self.item), ("run", self.tmux)):
            patch = mock.patch.object(tool, name, value)
            patch.start()
            self.addCleanup(patch.stop)
        sleep = mock.patch.object(tool.time, "sleep", lambda _: None)
        sleep.start()
        self.addCleanup(sleep.stop)
        self.turn("completed", "2026-01-01T00:00:00+00:00", "old reply")

    def turn(self, status, start, reply=None):
        self.db.execute("INSERT INTO deepseek_code_execution_turns VALUES(?,?,?)", (status, start, start))
        if reply:
            self.db.execute("INSERT INTO deepseek_code_messages VALUES('assistant',?,?)", (reply, start))
        self.db.commit()

    def tmux(self, *command, check=True):
        if command[1] == "capture-pane":
            return view(self.box, self.footer)
        if command[1] == "display-message":
            return "0\n"
        self.keys.append(command)
        if "-l" in command:
            self.box = self.folded or command[-1]
        elif self.turn_starts:
            self.box = ""
            self.turn("running", "2026-01-01T00:01:00+00:00")
        return ""

    def call(self, *argv):
        out, err = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            code = tool.main(["--data-dir", str(self.data), *argv])
        return code, out.getvalue() + err.getvalue()

    def test_queue_accepts_options_before_between_and_after_positionals(self):
        for argv, text in [
            ((ID, "--dcl", "dcl", "--", "go on"), "go on"),
            ((ID, "--dcl", "dcl", "go on"), "go on"),
            (("--dcl", "dcl", ID, "go on"), "go on"),
            ((ID, "go on", "--dcl", "dcl"), "go on"),
            ((ID, "--dcl=dcl", "--", "--as-user"), "--as-user"),
            ((ID, "--", "--dcl"), "--dcl"),
        ]:
            with self.subTest(argv=argv), mock.patch.object(tool.shutil, "which", return_value="dcl"):
                self.keys.clear()
                code, out = self.call("send", *argv)
                self.assertEqual(code, 0, out)
                self.assertEqual(self.keys, [("dcl", "sessions", "send", ID, "--mode", "steer", "-C", "/w",
                                              "--data-dir", str(self.data), "--", text)])

    def test_file_and_mode(self):
        path = self.data / "message.txt"
        path.write_text("two\nlines", encoding="utf-8")
        code, out = self.call("send", ID, "--dcl", "dcl", "--file", str(path), "--mode", "next-turn")
        self.assertEqual(code, 0, out)
        self.assertEqual(self.keys[0][5], "next-turn")
        self.assertEqual(self.keys[0][-2:], ("--", "two\nlines"))

    def test_invalid_send_never_echoes_message_or_delivers(self):
        body = "private message"
        for argv in [("--dcl", "dcl", "--", body, "extra"), ("text", body), ("--mode", body),
                     ("--unknown", body), ("--file", "file", "--", body), ("--dcl", "dcl", "--")]:
            out = io.StringIO()
            with self.subTest(argv=argv), contextlib.redirect_stderr(out), self.assertRaises(SystemExit) as caught:
                tool.main(["send", ID, *argv])
            self.assertEqual(caught.exception.code, 2)
            self.assertNotIn(body, out.getvalue())
            self.assertEqual(self.keys, [])

    def test_typed_message_is_sent_once(self):
        code, out = self.call("send", "work", "go on", "--as-user")
        self.assertEqual((code, len(self.keys)), (0, 2), out)
        self.assertIn("turn 2 started", out)

    def test_nothing_is_typed_when_it_is_not_safe(self):
        self.box = "the user's draft"
        self.assertEqual(self.call("send", "work", "go on", "--as-user")[0], 1)
        self.box = ""
        for text in ("/restart", "!ls", "two\nlines"):
            self.assertEqual(self.call("send", "work", text, "--as-user")[0], 1)
        self.turn("running", "2026-01-01T00:01:00+00:00")
        code, out = self.call("send", "work", "go on", "--as-user")
        self.assertEqual((code, self.keys), (1, []))
        self.assertIn("not idle", out)

    def test_enter_is_not_pressed_when_the_box_differs(self):
        real = self.tmux

        def other_typing(*command, check=True):
            result = real(*command, check=check)
            if "-l" in command:
                self.box += " more"
            return result
        with mock.patch.object(tool, "run", other_typing):
            self.assertEqual(self.call("send", "work", "go on", "--as-user")[0], 1)
        self.assertEqual(len(self.keys), 1)

    def test_a_folded_long_text_is_checked_by_length(self):
        self.folded = "[Pasted Content 300 chars]"
        self.assertEqual(self.call("send", "work", "字" * 299, "--as-user")[0], 1)
        self.box, self.keys = "", []
        self.assertEqual(self.call("send", "work", "字" * 300, "--as-user")[0], 0)

    def test_no_turn_is_reported_and_not_retried(self):
        self.turn_starts = False
        code, out = self.call("send", "work", "go on", "--as-user", "--start-seconds", "0.01")
        self.assertEqual((code, len(self.keys)), (1, 2))
        self.assertIn("do not send it again", out)

    def test_wait_reports_a_turn_that_already_ended(self):
        self.turn("completed", "2026-01-01T00:02:00+00:00", "short answer")
        code, out = self.call("wait", "work", "--settle", "0")
        self.assertEqual(code, 0)
        self.assertIn("short answer", out)
        self.assertNotIn("old reply", out)

    def test_wait_runs_out_of_time_and_sees_background_tasks(self):
        self.footer = "code | (1k/258k) | 1 shell · ↓ to manage"
        self.assertIn("background tasks", self.call("wait", "work", "--settle", "0")[1])
        self.assertEqual(self.call("wait", "work", "--settle", "0", "--background", "--minutes", "0")[0], 3)
        self.turn("running", "2026-01-01T00:02:00+00:00")
        self.assertEqual(self.call("wait", "work", "--settle", "0", "--minutes", "0")[0], 3)

    def test_report_lists_only_errors_of_the_last_turn(self):
        self.turn("completed", "2026-01-01T00:02:00+00:00", "done")
        for call, output, ms in (("a", "early failure", 1767225600000), ("b", "late token=abcdefgh123", 1767225721000)):
            self.db.execute("INSERT INTO deepseek_code_tool_calls VALUES(?,'Bash','{}',?,1)", (call, output))
            self.db.execute("INSERT INTO deepseek_code_tool_call_timings VALUES(?,?)", (call, ms))
        self.db.commit()
        out = self.call("report", "work")[1]
        self.assertIn("Failed tool calls: 1", out)
        self.assertIn("late token=[redacted]", out)


if __name__ == "__main__":
    unittest.main()
