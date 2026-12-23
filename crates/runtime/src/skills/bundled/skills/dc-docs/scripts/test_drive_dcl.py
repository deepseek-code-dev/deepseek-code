import contextlib
import io
import json
import os
from pathlib import Path
import shutil
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

import drive_dcl


class DriverTest(unittest.TestCase):
    def test_wait_ignores_command_echo_and_old_prompt(self):
        hidden = dict(cursor_flag=0, cursor_x=0, cursor_y=0)
        visible = dict(cursor_flag=1, cursor_x=2, cursor_y=1)
        frames = iter([("❯ /project", visible), ("[Overview]", hidden),
                       ("❯\n[Overview]", hidden), ("❯ /project\n❯", visible)])
        with patch.object(drive_dcl.time, "sleep"):
            self.assertEqual(drive_dcl.wait_screen(frames.__next__, "[Overview]", 2, 0)[1], hidden)
            self.assertEqual(drive_dcl.wait_screen(frames.__next__, "@prompt", 2, 0)[1], visible)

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
    def drive(self, script, steps=()):
        with tempfile.TemporaryDirectory(prefix="driver test ") as root:
            args = SimpleNamespace(rows=16, cols=80, startup_timeout=2, step_timeout=0.4,
                                   exit_timeout=2, quiet=0.1, steps=steps, expected={}, outdir=root)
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

    def test_normal_exit_and_cursor(self):
        rc, report = self.drive(r'''
import os, tty
tty.setraw(0)
print('❯ Type / to browse\r\x1b[2C', end='', flush=True)
assert os.read(0, 1) == b'\x15'
assert os.read(0, 4) == b'exit'
assert os.read(0, 1) == b'\r'
''', ["="])
        self.assertEqual(rc, 0, report)
        self.assertEqual(report["exit_code"], 0)
        self.assertFalse(report["forced"])
        self.assertEqual(report["steps"], [dict(file="01-step.txt", cursor_flag=1, cursor_x=2, cursor_y=0)])


if __name__ == "__main__":
    unittest.main()
