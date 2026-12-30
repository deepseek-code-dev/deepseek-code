#!/usr/bin/env python3
"""Drive the dcl REPL through a real PTY and capture rendered screens.

- macOS / Linux: uses `tmux` (no extra Python dependencies).
- Windows: uses ConPTY via `pywinpty` and `pyte` (`pip install pywinpty pyte`).
"""

import argparse
import json
import math
import os
import re
import select
import signal
import shutil
import subprocess
import sys
import tempfile
import threading
import time

# Win32 input mode: CSI Vk ; Sc ; Uc ; Kd ; Cs ; Rc _
WIN32_KEYS = {
    "enter": "\x1b[13;28;13;1;0;1_\x1b[13;28;13;0;0;1_",
    "esc": "\x1b[27;1;27;1;0;1_\x1b[27;1;27;0;0;1_",
    "space": "\x1b[32;57;32;1;0;1_\x1b[32;57;32;0;0;1_",
    "tab": "\x1b[9;15;9;1;0;1_\x1b[9;15;9;0;0;1_",
    "right": "\x1b[39;77;0;1;0;1_\x1b[39;77;0;0;0;1_",
    "left": "\x1b[37;75;0;1;0;1_\x1b[37;75;0;0;0;1_",
    "up": "\x1b[38;72;0;1;0;1_\x1b[38;72;0;0;0;1_",
    "down": "\x1b[40;80;0;1;0;1_\x1b[40;80;0;0;0;1_",
    "ctrl+u": "\x1b[85;22;21;1;8;1_\x1b[85;22;21;0;8;1_",
}

TMUX_KEYS = {
    "enter": "C-m",
    "esc": "Escape",
    "space": "Space",
    "tab": "Tab",
    "right": "Right",
    "left": "Left",
    "up": "Up",
    "down": "Down",
    "ctrl+u": "C-u",
}

MOCK_PROVIDERS = [
    {
        "id": "fixture",
        "name": "Fixture",
        "base_url": "http://127.0.0.1:1/v1",
        "api_key": "fixture-only",
        "api_format": "openai",
        "enabled": True,
        "models": [
            {
                "id": "fixture-model",
                "name": "Fixture",
                "enabled": True,
                "context_window": 128000,
                "max_tokens": 4096,
                "supports_web_search": False,
                "supports_vision": False,
            }
        ],
    }
]


def seed_trust(data_dir, cwd):
    if os.name == "nt":
        folder = os.path.abspath(cwd)
        if not folder.startswith("\\\\?\\"):
            folder = "\\\\?\\" + folder
    else:
        folder = os.path.realpath(cwd)
    path = os.path.join(data_dir, "config", "startup-prompts.json")
    current = {}
    if os.path.exists(path):
        try:
            with open(path, encoding="utf-8") as handle:
                current = json.load(handle)
        except (OSError, ValueError):
            current = {}
    folders = list(current.get("trusted_folders", []))
    if folder not in folders:
        folders.append(folder)
    current.update(
        {
            "trusted_folders": folders,
            "bypass_accepted": True,
            "full_access_accepted": True,
        }
    )
    with open(path, "w", encoding="utf-8") as handle:
        json.dump(current, handle)


def seed_mock_providers(data_dir):
    path = os.path.join(data_dir, "config", "providers.json")
    if not os.path.exists(path):
        with open(path, "w", encoding="utf-8") as handle:
            json.dump(MOCK_PROVIDERS, handle)


def slug(text):
    cleaned = re.sub(r"[^A-Za-z0-9]+", "-", text.strip()).strip("-")
    return cleaned or "step"


def run_windows(args, argv, cwd):
    try:
        import pyte
        import winpty
    except ImportError as error:  # noqa: BLE001
        sys.exit(f"missing dependency: {error}\nRun: pip install pywinpty pyte")

    def render(buffer, rows, cols):
        screen = pyte.HistoryScreen(cols, rows, history=6000)
        pyte.Stream(screen).feed(buffer)
        lines = []
        for line in screen.history.top:
            lines.append("".join(line[column].data for column in range(cols)).rstrip())
        lines.extend(screen.display)
        return [line.rstrip() for line in lines]

    env = os.environ.copy()
    if env.get("TERM", "").lower() in ("", "dumb"):
        env["TERM"] = "xterm-256color"
    process = winpty.PtyProcess.spawn(argv, cwd=cwd, env=env, dimensions=(args.rows, args.cols))
    chunks = []
    lock = threading.Lock()
    stop = False

    def reader():
        while not stop:
            try:
                data = process.read(8192)
            except EOFError:
                break
            except Exception:  # noqa: BLE001 - the PTY closes on exit
                break
            if not data:
                break
            with lock:
                chunks.append(data)

    threading.Thread(target=reader, daemon=True).start()

    def text():
        with lock:
            return "".join(chunks)

    def wait_for(needle, timeout):
        deadline = time.time() + timeout
        while time.time() < deadline:
            if needle in text():
                return True
            if not process.isalive():
                return False
            time.sleep(0.2)
        return False

    def wait_quiet(idle, timeout):
        deadline = time.time() + timeout
        last = len(text())
        quiet_since = time.time()
        while time.time() < deadline:
            time.sleep(0.3)
            now = len(text())
            if now != last:
                last = now
                quiet_since = time.time()
            elif time.time() - quiet_since >= idle:
                return True
            if not process.isalive():
                return False
        return False

    def send(data, wait=0.5):
        try:
            process.write(data)
        except Exception as error:  # noqa: BLE001
            print("write failed:", error)
        time.sleep(wait)

    if not wait_for("Type / to browse", args.startup_timeout):
        tail = "\n".join(render(text(), args.rows, args.cols)[-20:])
        print("startup failed; last screen:\n" + tail)
        if process.isalive():
            process.terminate()
        stop = True
        return 1

    failures = 0
    for index, step in enumerate(args.steps, start=1):
        if step.startswith("@"):
            name = step[1:].lower()
            if name not in WIN32_KEYS:
                print(f"unknown key: {name}")
                failures += 1
                continue
            send(WIN32_KEYS[name], 0.4)
        elif step.startswith("="):
            send(step[1:], 0.4)
        else:
            send(step, 0.4)
            send(WIN32_KEYS["enter"], 0.4)
        wait_quiet(args.quiet, 30)
        lines = render(text(), args.rows, args.cols)
        tail = [line for line in lines if line.strip()][-args.rows:]
        path = os.path.join(args.outdir, f"{index:02d}-{slug(step)}.txt")
        with open(path, "w", encoding="utf-8") as handle:
            handle.write("\n".join(tail))
        print(f"{path}: {len(tail)} lines")
        if not tail:
            failures += 1

    send(WIN32_KEYS["esc"], 1.0)
    send("/exit", 0.3)
    send(WIN32_KEYS["enter"], 2.5)
    if process.isalive():
        process.terminate()
    time.sleep(0.5)
    stop = True
    return 1 if failures else 0


# tmux may leave pane_dead_status empty. Have the shell wait for the exact
# child it launched and save its status outside the capture directory.
PANE_COMMAND = r'''
tmux set-option -p remain-on-exit on || exit 125
status=$1
shift
trap ':' TERM
"$@"
code=$?
printf '%s\n' "$code" > "$status"
exit "$code"
'''


def child_status(path):
    try:
        with open(path, encoding="ascii") as handle:
            code = int(handle.read())
        return code if 0 <= code <= 255 else None
    except (OSError, ValueError):
        return None


def pane_processes(pgid):
    # Never include command arguments, environment or other groups.
    try:
        output = subprocess.check_output(
            ["ps", "-A", "-o", "pid=,ppid=,pgid=,stat=,comm="],
            stderr=subprocess.DEVNULL, text=True, errors="replace", timeout=2,
        )
    except (OSError, subprocess.SubprocessError):
        return None
    members = []
    for line in output.splitlines():
        fields = line.split(None, 4)
        if len(fields) < 3 or fields[2] != str(pgid):
            continue
        if len(fields) < 4 or not fields[0].isdigit() or not fields[1].isdigit():
            return None
        name = os.path.basename(fields[4]) if len(fields) == 5 else ""
        members.append(dict(pid=int(fields[0]), ppid=int(fields[1]), state=fields[3], name=name))
    return members


def exit_phase(code, pid, members):
    # The wrapper writes the CLI status before exiting. tmux must reap that
    # wrapper, but a different member can still keep the group alive.
    if members is not None and not any(p["pid"] == pid for p in members):
        return "process_group" if members else "deadline"
    if code is None:
        return "cli_exit"
    if members and any(p["pid"] != pid for p in members):
        return "process_group"
    return "tmux_reap"


def only_dead_wrapper(pid, members):
    return bool(members and len(members) == 1 and members[0]["pid"] == pid
                and members[0]["state"].startswith("Z"))


def wait_for_group(pid, status, timeout, release_wrapper, pidfd=None):
    started = time.monotonic()
    deadline = started + timeout
    probe_at = started + 0.1
    if pidfd is not None:
        poll = select.poll()
        poll.register(pidfd, select.POLLIN)
        poll.poll(math.ceil(timeout * 1000))
    # A readable pidfd means the wrapper exited, not that tmux reaped it
    # or that its descendants exited. Require the group to actually vanish.
    while True:
        try:
            os.killpg(pid, 0)
        except ProcessLookupError:
            return True
        now = time.monotonic()
        if now >= deadline:
            return False
        # Signal zero also finds zombies. Only close our private tmux server
        # early when the CLI reported its status and no live member remains.
        if release_wrapper and now >= probe_at and child_status(status) is not None:
            members = pane_processes(pid)
            if only_dead_wrapper(pid, members):
                release_wrapper(members[0])
                release_wrapper = None
            probe_at = now + 1
            continue
        time.sleep(min(0.1, deadline - now))


def composer_line(screen, cursor):
    lines = screen.split("\n")
    row = cursor["cursor_y"]
    return lines[row].strip() if cursor["cursor_flag"] and row < len(lines) else ""


def wait_screen(snapshot, needle, timeout, quiet):
    deadline = time.monotonic() + timeout
    last = None
    while True:
        current = snapshot()
        now = time.monotonic()
        if current != last:
            last = current
            since = now
        screen, cursor = current
        matched = needle in screen
        if needle == "@prompt":
            line = composer_line(screen, cursor)
            matched = line == "❯" or line.startswith("❯ Type / to browse")
        if matched and screen.strip() and now - since >= quiet:
            return screen, cursor
        if now >= deadline:
            raise TimeoutError(f"screen did not settle with {needle!r}; last screen:\n{screen}")
        time.sleep(0.1)


def run_tmux(args, argv, cwd):
    if not shutil.which("tmux"):
        sys.exit("tmux is required on macOS/Linux (install tmux or run cargo test --test terminal_pty)")

    with tempfile.TemporaryDirectory(prefix="dcl-pane-") as private:
        status = os.path.join(private, "exit")
        # Never attach to the user's server or inherit its configuration/environment.
        tmux = ["tmux", "-L", f"drive-{os.getpid()}-{time.time_ns()}", "-f", "/dev/null"]
        env = os.environ.copy()
        for key in ("TMUX", "TMUX_PANE", "DEEPSEEK_CODE_BACKGROUND_CONTROL", "DEEPSEEK_CODE_BACKGROUND_JOB"):
            env.pop(key, None)

        def call(*parts, check=True):
            result = subprocess.run(tmux + list(parts), capture_output=True, text=True, env=env, timeout=5)
            if check and result.returncode:
                raise RuntimeError(result.stderr.strip() or "tmux command failed")
            return result.stdout

        def snapshot():
            screen, data = call("capture-pane", "-p", ";", "display-message", "-p",
                                "#{cursor_flag} #{cursor_x} #{cursor_y} #{pane_dead}").rstrip("\n").rsplit("\n", 1)
            flag, x, y, dead = map(int, data.split())
            if dead:
                raise RuntimeError(f"dcl exited early; last screen:\n{screen}")
            return screen, dict(cursor_flag=flag, cursor_x=x, cursor_y=y)

        def send(step):
            if step.startswith("@"):
                call("send-keys", TMUX_KEYS[step[1:].lower()])
            elif step.startswith("="):
                call("send-keys", "-l", "--", step[1:])
            else:
                call("send-keys", "-l", "--", step)
                time.sleep(0.25)
                call("send-keys", "C-m")
                if step.startswith("/"):
                    time.sleep(0.5)
                    # Retry only a visible, unsubmitted draft in the composer.
                    if composer_line(*snapshot()) == f"❯ {step}":
                        call("send-keys", "C-m")

        def release_wrapper(wrapper):
            call("kill-server", check=False)
            report["tmux_reap"] = wrapper

        def wait_dead(timeout):
            release = None if "tmux_reap" in report else release_wrapper
            return wait_for_group(pid, status, timeout, release, pidfd)

        report = {"steps": [], "exit_code": None, "forced": False, "reaped": False}
        success = False
        pid = None
        pidfd = None
        phase = "startup"
        try:
            pid = int(call("new-session", "-d", "-P", "-F", "#{pane_pid}", "-c", cwd,
                           "-x", str(args.cols), "-y", str(args.rows),
                           "/bin/sh", "-c", PANE_COMMAND, "driver", status, *argv, "repl"))
            report["pane_pid"] = pid
            if hasattr(os, "pidfd_open"):
                try:
                    pidfd = os.pidfd_open(pid)
                except OSError:
                    pass  # The kernel may predate pidfds or the child already exited.
            prompt = "Type / to browse"
            _, report["startup"] = wait_screen(snapshot, prompt, args.startup_timeout, 0)
            phase = "screen"
            for index, step in enumerate(args.steps, start=1):
                send(step)
                needle = args.expected.get(index, "[Overview]" if step == "/project" else "")
                screen, cursor = wait_screen(snapshot, needle, args.step_timeout, args.quiet)
                filename = f"{index:02d}-{slug(step)}.txt"
                path = os.path.join(args.outdir, filename)
                with open(path, "w", encoding="utf-8") as handle:
                    handle.write(screen)
                report["steps"].append(dict(file=filename, **cursor))
                print(f"{path}: {cursor}")

            # Do not type an exit command into an input field or append it to a draft.
            phase = "exit_prompt"
            if not composer_line(*snapshot()).startswith("❯"):
                send("@Esc")
                time.sleep(0.3)
            send("@Ctrl+U")
            wait_screen(snapshot, "@prompt", args.exit_timeout, 0.1)
            send("exit")
            phase = "exit"
            started = time.monotonic()
            success = wait_dead(args.exit_timeout)
            report["exit_wait_seconds"] = round(time.monotonic() - started, 3)
            if not success:
                raise TimeoutError(f"exit timed out after {args.exit_timeout:g}s")
        except (OSError, RuntimeError, ValueError, subprocess.TimeoutExpired) as error:
            if pid and isinstance(error, (TimeoutError, subprocess.TimeoutExpired)):
                code = child_status(status)
                members = pane_processes(pid)
                if phase == "exit":
                    phase = exit_phase(code, pid, members)
                report["timeout"] = dict(phase=phase, pgid=pid, exit_code=code, processes=members)
                print(f"{error} ({phase}, pgid={pid}, exit_code={code}); see tmux.json", file=sys.stderr)
            else:
                print(error, file=sys.stderr)
        finally:
            if pid and not wait_dead(0.2):
                report["forced"] = True
                # The isolated pane's shell leads its own process group.
                for sig in (signal.SIGTERM, signal.SIGKILL):
                    try:
                        os.killpg(pid, sig)
                    except ProcessLookupError:
                        break
                    if wait_dead(2):
                        break
            report["reaped"] = bool(pid and wait_dead(1))
            if pidfd is not None:
                os.close(pidfd)
            report["exit_code"] = child_status(status)
            if report["exit_code"] is None or not report["reaped"]:
                report["pane_status"] = call("display-message", "-p", "#{pane_dead_status} #{pane_dead_signal}", check=False).strip()
            if "tmux_reap" not in report:
                call("kill-server", check=False)
            with open(os.path.join(args.outdir, "tmux.json"), "w", encoding="utf-8") as handle:
                json.dump(report, handle, indent=2)
            print(f"exit_code={report['exit_code']} forced={report['forced']} reaped={report['reaped']}")
        return 0 if success and not report["forced"] and report["reaped"] and report["exit_code"] == 0 else 1


def main():
    parser = argparse.ArgumentParser(
        description="Drive dcl REPL in a real PTY (tmux on macOS/Linux, ConPTY on Windows)."
    )
    parser.add_argument("--bin", required=True, help="dcl executable to drive")
    parser.add_argument("--cwd", default=".", help="workspace passed to dcl")
    parser.add_argument("--data-dir", help="throwaway data directory")
    parser.add_argument("--config", help="config.json copied into the data directory")
    parser.add_argument(
        "--mock-provider",
        action="store_true",
        help="seed a valid mock providers.json + startup-prompts.json (no hand-crafted config.json needed)",
    )
    parser.add_argument("--outdir", required=True, help="where screen captures are written")
    parser.add_argument(
        "--steps",
        nargs="*",
        default=["/skills", "/plugins", "/tools"],
        help="steps: '/cmd' sends text+Enter, '=text' types literal text, '@Key' sends key (Enter/Esc/Space/Tab/Left/Right/Up/Down/Ctrl+U)",
    )
    parser.add_argument("--rows", type=int, default=42)
    parser.add_argument("--cols", type=int, default=150)
    parser.add_argument("--startup-timeout", type=float, default=40.0)
    parser.add_argument("--expect", action="append", default=[], metavar="N:TEXT",
                        help="tmux: wait for literal TEXT or @prompt on step N (1-based, repeat for other steps)")
    parser.add_argument("--step-timeout", type=float, default=30.0, help="tmux: seconds per screen")
    parser.add_argument("--exit-timeout", type=float, default=30.0, help="tmux: seconds to exit (default: 30)")
    parser.add_argument("--quiet", type=float, default=1.0)
    parser.add_argument("--no-seed-trust", action="store_true")
    args = parser.parse_args()
    if any(not math.isfinite(t) or t <= 0 for t in (args.startup_timeout, args.step_timeout, args.exit_timeout)):
        parser.error("timeouts must be finite and positive")
    if not math.isfinite(args.quiet) or args.quiet < 0:
        parser.error("--quiet must be finite and nonnegative")
    args.expected = {}
    for item in args.expect:
        number, _, text = item.partition(":")
        if not number.isdecimal() or not 1 <= int(number) <= len(args.steps) or not text:
            parser.error("--expect requires N:TEXT for an existing step")
        if int(number) in args.expected:
            parser.error("use only one --expect per step")
        args.expected[int(number)] = text
    if os.name == "nt" and args.expected:
        parser.error("--expect requires tmux")
    for step in args.steps:
        if step.startswith("@") and step[1:].lower() not in TMUX_KEYS:
            parser.error(f"unknown key: {step}")
    if args.mock_provider and args.config:
        parser.error("--mock-provider cannot be combined with --config")

    cwd = os.path.abspath(args.cwd)
    os.makedirs(args.outdir, exist_ok=True)
    data_dir = os.path.abspath(args.data_dir) if args.data_dir else None
    if args.mock_provider and data_dir and os.path.exists(data_dir) and os.listdir(data_dir):
        parser.error("--mock-provider requires a fresh, empty --data-dir")
    temp_dir = None
    if (args.config or args.mock_provider) and not data_dir:
        temp_dir = tempfile.mkdtemp(prefix="dcl-pty-")
        data_dir = temp_dir
    try:
        if data_dir:
            os.makedirs(os.path.join(data_dir, "config"), exist_ok=True)
        if args.config and data_dir:
            shutil.copy(args.config, os.path.join(data_dir, "config", "config.json"))
        if args.mock_provider and data_dir and not args.config:
            seed_mock_providers(data_dir)
        if data_dir and (args.config or args.mock_provider) and not args.no_seed_trust:
            seed_trust(data_dir, cwd)

        argv = [args.bin]
        if data_dir:
            argv += ["--data-dir", data_dir]

        if os.name == "nt":
            return run_windows(args, argv, cwd)
        return run_tmux(args, argv, cwd)
    finally:
        if temp_dir:
            shutil.rmtree(temp_dir, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
