import contextlib
import io
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

import drive_dcl


class DriverTest(unittest.TestCase):
    def test_exit_timeout_default_and_override(self):
        with tempfile.TemporaryDirectory() as root:
            argv = ["drive_dcl", "--bin", "unused", "--outdir", root]
            runner = "run_windows" if os.name == "nt" else "run_tmux"
            for options, expected in [([], 30), (["--exit-timeout", "1.5"], 1.5)]:
                with patch.object(sys, "argv", argv + options), patch.object(drive_dcl, runner) as run:
                    drive_dcl.main()
                    self.assertEqual(run.call_args.args[0].exit_timeout, expected)

    def test_exit_diagnosis_limits_processes_to_the_pane(self):
        ps = "11 1 11 Z /bin/sh\n12 1 11 S some child\n13 1 13 R unrelated\n"
        with patch.object(drive_dcl.subprocess, "check_output", return_value=ps):
            members = drive_dcl.pane_processes(11)
        self.assertEqual(members, [dict(pid=11, ppid=1, state="Z", name="sh"),
                                   dict(pid=12, ppid=1, state="S", name="some child")])
        self.assertEqual(drive_dcl.exit_phase(0, 11, members[:1]), "tmux_reap")
        self.assertEqual(drive_dcl.exit_phase(0, 11, members[1:]), "process_group")
        self.assertTrue(drive_dcl.only_dead_wrapper(11, members[:1]))
        self.assertFalse(drive_dcl.only_dead_wrapper(11, members))
        self.assertFalse(drive_dcl.only_dead_wrapper(11, [dict(pid=11, state="T")]))
        self.assertFalse(drive_dcl.only_dead_wrapper(11, [dict(pid=12, state="Z")]))
        self.assertFalse(drive_dcl.only_dead_wrapper(11, None))
        with patch.object(drive_dcl.subprocess, "check_output", side_effect=FileNotFoundError):
            self.assertIsNone(drive_dcl.pane_processes(11))

    def test_wait_ignores_command_echo_and_old_prompt(self):
        hidden = dict(cursor_flag=0, cursor_x=0, cursor_y=0)
        visible = dict(cursor_flag=1, cursor_x=2, cursor_y=1)
        frames = iter([("❯ /project", visible), ("[Overview]", hidden),
                       ("❯\n[Overview]", hidden), ("❯ /project\n❯", visible)])
        with patch.object(drive_dcl.time, "sleep"):
            self.assertEqual(drive_dcl.wait_screen(frames.__next__, "[Overview]", 2, 0)[1], hidden)
            self.assertEqual(drive_dcl.wait_screen(frames.__next__, "@prompt", 2, 0)[1], visible)

    @unittest.skipUnless(sys.platform == "linux", "Linux waitid and zombie process group")
    def test_dead_wrapper_requires_actual_reaping(self):
        with tempfile.TemporaryDirectory() as root, subprocess.Popen(
            ["/bin/sh", "-c", "exit 0"], start_new_session=True,
        ) as shell:
            status = Path(root, "exit")
            status.write_text("0\n", encoding="ascii")
            os.waitid(os.P_PID, shell.pid, os.WEXITED | os.WNOWAIT)
            # Hold the zombie until the driver asks its parent to reap it.
            self.assertFalse(drive_dcl.wait_for_group(shell.pid, status, 0.3, lambda _: None))

            def reap(wrapper):
                self.assertEqual(wrapper["pid"], shell.pid)
                self.assertTrue(wrapper["state"].startswith("Z"))
                self.assertEqual(shell.wait(), 0)

            self.assertTrue(drive_dcl.wait_for_group(shell.pid, status, 2, reap))

    def test_mock_refuses_to_change_existing_data(self):
        with tempfile.TemporaryDirectory() as data:
            original = Path(data, "config", "providers.json")
            original.parent.mkdir()
            original.write_text("existing", encoding="utf-8")
            argv = ["drive_dcl", "--bin", "unused", "--mock-provider", "--data-dir", data, "--outdir", data]
            with patch.object(sys, "argv", argv), contextlib.redirect_stderr(io.StringIO()):
                with self.assertRaises(SystemExit) as result:
                    drive_dcl.main()
            self.assertEqual(result.exception.code, 2)
            self.assertEqual(original.read_text(encoding="utf-8"), "existing")
            self.assertFalse(original.with_name("startup-prompts.json").exists())


@unittest.skipUnless(os.name != "nt" and shutil.which("tmux"), "needs tmux")
class TmuxTest(unittest.TestCase):
    def drive(self, script, steps=(), exit_timeout=2):
        with tempfile.TemporaryDirectory(prefix="driver test ") as root:
            args = SimpleNamespace(rows=16, cols=80, startup_timeout=2, step_timeout=0.4,
                                   exit_timeout=exit_timeout, quiet=0.1, steps=steps, expected={}, outdir=root)
            with contextlib.redirect_stderr(io.StringIO()), contextlib.redirect_stdout(io.StringIO()):
                rc = drive_dcl.run_tmux(args, [sys.executable, "-c", script], root)
            report = json.loads(Path(root, "tmux.json").read_text(encoding="utf-8"))
            self.assertTrue(report["reaped"], report)
            with self.assertRaises(ProcessLookupError):
                os.killpg(report["pane_pid"], 0)
            return rc, report

    def test_early_exit_preserves_status(self):
        rc, report = self.drive("raise SystemExit(17)")
        self.assertEqual(rc, 1)
        self.assertEqual(report["exit_code"], 17)
        self.assertFalse(report["forced"])

    def test_missing_panel_forces_cleanup(self):
        rc, report = self.drive("import signal; print('Type / to browse', flush=True); signal.pause()", ["/project"])
        self.assertEqual(rc, 1)
        self.assertTrue(report["forced"])
        self.assertEqual(report["steps"], [])
        self.assertEqual(report["timeout"]["phase"], "screen")

    READ_EXIT = r'''
import os, tty
tty.setraw(0)
print('❯ Type / to browse\r\x1b[2C', end='', flush=True)
assert os.read(0, 1) == b'\x15'
assert os.read(0, 4) == b'exit'
assert os.read(0, 1) == b'\r'
'''

    def test_stuck_cli_is_recorded_before_cleanup(self):
        rc, report = self.drive(self.READ_EXIT + "import signal; signal.pause()", exit_timeout=0.5)
        self.assertEqual(rc, 1)
        self.assertTrue(report["forced"])
        timeout = report["timeout"]
        self.assertEqual(timeout["phase"], "cli_exit")
        self.assertEqual(timeout["pgid"], report["pane_pid"])
        self.assertIsNone(timeout["exit_code"])
        self.assertTrue(any(p["ppid"] == report["pane_pid"] for p in timeout["processes"]))

    def test_lingering_child_does_not_hide_clean_cli_exit(self):
        rc, report = self.drive(self.READ_EXIT + r'''
import signal
signal.signal(signal.SIGHUP, signal.SIG_IGN)
if os.fork() == 0:
    signal.pause()
''', exit_timeout=0.5)
        self.assertEqual(rc, 1)
        self.assertTrue(report["forced"])
        self.assertEqual(report["exit_code"], 0)
        self.assertEqual(report["timeout"]["exit_code"], 0)
        self.assertEqual(report["timeout"]["phase"], "process_group")

    def test_normal_exit_and_cursor(self):
        rc, report = self.drive(self.READ_EXIT, ["="])
        self.assertEqual(rc, 0, report)
        self.assertEqual(report["exit_code"], 0)
        self.assertFalse(report["forced"])
        self.assertNotIn("timeout", report)
        self.assertEqual(report["steps"], [dict(file="01-step.txt", cursor_flag=1, cursor_x=2, cursor_y=0)])


if __name__ == "__main__":
    unittest.main()
