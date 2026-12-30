#!/usr/bin/env python3
"""Supervise dcl sessions that run in tmux panes (Linux, macOS). Standard library only.

  python3 tmux_sessions.py status
  python3 tmux_sessions.py send SESSION "text"            # message queue, the default
  python3 tmux_sessions.py send SESSION "text" --as-user  # typed in the terminal
  python3 tmux_sessions.py wait SESSION [SESSION ...] --minutes 60
  python3 tmux_sessions.py report SESSION

SESSION is a tmux session name, a dcl session ID or the start of one.

--as-user makes the message count as the user's own: it can open the Vault. Use it only when
the user has agreed to that exact text in this conversation. It is sent at most once, never
while a turn runs, and never over text that is already in the input box.

Exit codes: 0 done, 1 refused or failed, 2 bad arguments, 3 `wait` ran out of time.
"""
import argparse
from contextlib import closing
import json
import os
from pathlib import Path
import re
import shutil
import sqlite3
import subprocess
import sys
import time

from inspect_dcl import resolve_data_dir

RESUME = re.compile(r"--(?:resume|session-id)[ =]([0-9a-f]{8}-[0-9a-f-]{27})")
PRESENCE = re.compile(r"/state/presence/([0-9a-f-]{36})\.lock$")
RULE = re.compile(r"^\s*─{10,}")
BACKGROUND = re.compile(r"\b\d+ shells?\b")
PASTED = re.compile(r"\[Pasted Content (\d+) chars\]")
SECRETS = [
    (re.compile(r"\b(?:xox[a-z]-|xapp-|sk-|gh[pousr]_|github_pat_|glpat-|AKIA|AIza)[\w-]{8,}"), "[redacted]"),
    (re.compile(r"\b\d{6,}:[\w-]{30,}"), "[redacted]"),  # Telegram bot token
    (re.compile(r"\beyJ[\w-]+\.[\w-]+\.[\w-]*"), "[redacted]"),  # JWT
    (re.compile(r"(?i)\b(bearer\s+)[\w.~+/=-]{12,}"), r"\1[redacted]"),
    (re.compile(r"""(?ix)((?:api[_-]?key|secret(?:_?access)?(?:_?key)?|token|passw(?:or)?d)
                    \\?["']?\s*[:=]\s*\\?["']?)[^\s"'\\,;]{6,}"""), r"\1[redacted]"),
]


class Refused(Exception):
    pass


class NotFound(Refused):
    pass


def redact(text):
    """Best effort: hides common key formats, not every secret."""
    for pattern, replacement in SECRETS:
        text = pattern.sub(replacement, text)
    return text


def run(*command, check=True):
    done = subprocess.run(command, capture_output=True, text=True)
    if check and done.returncode:
        if command[-2:-1] == ("--",):
            # Both send-keys and dcl may echo the message on failure.
            raise Refused(f"{command[0]} failed (exit {done.returncode}); check delivery before retrying")
        raise Refused(f"{command[0]} failed: {redact((done.stderr or done.stdout).strip()[:400])}")
    return done.stdout


def query(path, sql, *args):
    with closing(sqlite3.connect(f"{Path(path).resolve().as_uri()}?mode=ro", uri=True, timeout=5)) as db:
        db.row_factory = sqlite3.Row
        return db.execute(sql, args).fetchall()


# --- sessions and panes ---------------------------------------------------------------

def processes():
    """pid -> (parent pid, command line)"""
    rows = (line.split(None, 2) for line in run("ps", "-axo", "pid=,ppid=,args=").splitlines())
    return {int(row[0]): (int(row[1]), row[2] if len(row) > 2 else "") for row in rows}


def below(root, table):
    found = {root}
    while True:
        more = {pid for pid, (parent, _) in table.items() if parent in found} - found
        if not more:
            return sorted(found)
        found |= more


def incarnation(pid):
    """The lock a live dcl holds. Unlike --resume it stays right after /new or /resume."""
    try:
        links = [os.readlink(entry.path) for entry in os.scandir(f"/proc/{pid}/fd")]
    except OSError:
        return None
    return next((m[1] for m in map(PRESENCE.search, links) if m), None)


def sessions(data):
    """Every dcl session shown in a tmux pane."""
    table = processes()
    found = []
    listing = run("tmux", "list-panes", "-a", "-F", "#{pane_id}\t#{pane_pid}\t#{session_name}", check=False)
    for line in listing.splitlines():
        pane, pid, name = line.split("\t")
        for child in below(int(pid), table):
            held, resumed = incarnation(child), RESUME.search(table.get(child, (0, ""))[1])
            if held:
                where, value = "incarnation", held
            elif resumed and "dcl" in table[child][1].split()[0]:
                where, value = "id", resumed[1]
            else:
                continue
            rows = query(data / "global.db", "SELECT id, title, workspace_path FROM "
                         f"deepseek_code_conversations WHERE {where} = ?", value)
            if rows:
                found.append({"tmux": name, "pane": pane, **dict(rows[0])})
                break
    return found


def pick(data, wanted):
    # dcl is not recognised for a moment while it starts or changes its lease.
    for _ in range(3):
        try:
            return pick_now(data, wanted)
        except NotFound:
            time.sleep(1)
    return pick_now(data, wanted)


def pick_now(data, wanted):
    known = sessions(data)
    match = [s for s in known if s["tmux"] == wanted] or \
            [s for s in known if len(wanted) >= 4 and s["id"].startswith(wanted)]
    if len(match) == 1:
        return match[0]
    if match:
        raise Refused(f"{wanted} matches several panes; give the session ID: "
                      + ", ".join(f"{s['id']} ({s['pane']})" for s in match))
    if re.fullmatch(r"[0-9a-f-]{36}", wanted) and database(data, wanted).exists():
        rows = query(data / "global.db", "SELECT id, title, workspace_path FROM "
                     "deepseek_code_conversations WHERE id = ?", wanted)
        if rows:
            return {"tmux": None, "pane": None, **dict(rows[0])}
    raise NotFound(f"no dcl session in tmux matches {wanted}")


def database(data, session):
    return data / "data" / "sessions" / session / "session.db"


def last_turn(data, session):
    rows = query(database(data, session), "SELECT rowid AS number, status, started_at, ended_at "
                 "FROM deepseek_code_execution_turns ORDER BY rowid DESC LIMIT 1")
    return dict(rows[0]) if rows else {"number": 0, "status": "none", "started_at": "", "ended_at": None}


def last_reply(data, session, since=""):
    rows = query(database(data, session), "SELECT content FROM deepseek_code_messages WHERE role = 'assistant' "
                 "AND length(content) > 2 AND created_at >= ? ORDER BY rowid DESC LIMIT 1", since)
    return rows[0][0] if rows else ""


# --- the screen -----------------------------------------------------------------------

def screen(pane):
    return run("tmux", "capture-pane", "-p", "-t", pane)


def input_box(text):
    """What the input box holds, or None when it is not on screen, as in a dialog."""
    lines = [line for line in text.splitlines() if line.strip()]
    rules = [i for i, line in enumerate(lines) if RULE.match(line)]
    if len(rules) < 2:
        return None
    box = lines[rules[-2] + 1:rules[-1]]
    if not box or not box[0].lstrip().startswith("❯"):
        return None
    return "\n".join([box[0].lstrip()[1:].strip(), *(line.strip() for line in box[1:])]).strip()


def is_suggestion(styled):
    """Whether the input box shows only dcl's own suggestion, which typing replaces.

    `styled` is the screen with its colours. A suggestion is dim or grey from its first
    character on; typed text is not. Anything unclear counts as typed text."""
    lines = [line for line in styled.splitlines() if "❯" in line]
    if not lines:
        return False
    before, after = lines[-1].rsplit("❯", 1)
    lead = re.match(r"(?:\s|\x1b\[[0-9;]*m)*", after).group()
    dim = False
    for code in re.findall(r"\x1b\[([0-9;]*)m", before + lead):
        if code in ("", "0", "22", "39"):
            dim = False
        elif code == "2":
            dim = True
        elif colour := re.fullmatch(r"38;2;(\d+);(\d+);(\d+)", code):
            dim = len(set(colour.groups())) == 1 and 100 <= int(colour[1]) <= 175
    rest = after[len(lead):]
    return dim and bool(rest) and not re.search(r"\x1b\[[0-9;]*m\s*[^\s\x1b]", rest)


def look(data, item):
    turn = last_turn(data, item["id"])
    state, background = "running" if turn["status"] == "running" else "idle", False
    if item["pane"]:
        text = screen(item["pane"])
        if input_box(text) is None:
            state = "dialog"  # a permission request, a question or a panel
        tail = [line for line in text.splitlines() if line.strip()][-1:]
        background = bool(tail and BACKGROUND.search(tail[0]))
    return turn, state, background


def settled(data, item, seconds):
    """The last turn, once no turn has run for `seconds`; None as soon as one runs."""
    first, state, _ = look(data, item)
    end = time.monotonic() + seconds
    while state == "idle" and time.monotonic() < end:
        time.sleep(min(2, seconds))
        now, state, _ = look(data, item)
        if now["number"] != first["number"]:
            return None
    return first if state == "idle" else None


# --- commands -------------------------------------------------------------------------

def cmd_status(data, args):
    rows = []
    for item in sessions(data):
        turn, state, background = look(data, item)
        reply = next((line for line in last_reply(data, item["id"]).splitlines() if line.strip()), "")
        rows.append({"tmux": item["tmux"], "session": item["id"], "state": state, "background": background,
                     "turn": turn["status"], "started_at": turn["started_at"], "title": item["title"],
                     "path": item["workspace_path"], "reply": redact(reply)[:120]})
    if args.json:
        print(json.dumps(rows, ensure_ascii=False, indent=2))
        return 0
    for row in rows:
        extra = " +background" if row["background"] else ""
        print(f"{row['tmux']}  {row['session']}  {row['state']}{extra}  last turn {row['turn']} {row['started_at'][:19]}")
        print(f"    {row['title']} | {row['path']}\n    {row['reply']}")
    if not rows:
        print("no dcl session in tmux")
    return 0


def type_in(data, item, text):
    pane = item["pane"]
    if not pane:
        raise Refused("this session is not in a tmux pane")
    if "\n" in text or text[:1] in "/!#":
        raise Refused("--as-user takes one line of plain text, not a command")
    if run("tmux", "display-message", "-p", "-t", pane, "#{pane_in_mode}").strip() != "0":
        raise Refused("the pane is in copy mode")
    turn, state, _ = look(data, item)
    if state != "idle":
        raise Refused(f"the session is not idle ({state}); nothing was typed")
    if input_box(screen(pane)) and not is_suggestion(run("tmux", "capture-pane", "-p", "-e", "-t", pane)):
        raise Refused("the input box already holds text; nothing was typed")
    run("tmux", "send-keys", "-t", pane, "-l", "--", text)
    time.sleep(1)
    shown = input_box(screen(pane)) or ""
    folded = PASTED.fullmatch(shown)  # a long text is shown only by its length
    same = int(folded[1]) == len(text) if folded else re.sub(r"\s", "", shown) == re.sub(r"\s", "", text)
    if not same:
        raise Refused("the text is not in the input box as given, or someone else is typing; "
                      "Enter was not pressed, look at the terminal")
    if last_turn(data, item["id"])["number"] != turn["number"]:
        raise Refused("a turn started meanwhile; the text is in the input box, Enter was not pressed")
    run("tmux", "send-keys", "-t", pane, "Enter")


def cmd_send(data, args):
    item = pick(data, args.session)
    text = Path(args.file).read_text(encoding="utf-8").strip() if args.file else (args.text or "").strip()
    if not text:
        raise Refused("the message is empty")
    before = last_turn(data, item["id"])
    if args.as_user:
        type_in(data, item, text)
    else:
        dcl = args.dcl or shutil.which("dcl")
        if not dcl:
            raise Refused("dcl is not in PATH; give --dcl")
        run(dcl, "sessions", "send", item["id"], "--mode", args.mode, "-C", item["workspace_path"],
            "--data-dir", str(data), "--", text)
        if before["status"] == "running":
            print("queued; a turn is running")
            return 0
    end = time.monotonic() + args.start_seconds
    while time.monotonic() < end:
        turn = last_turn(data, item["id"])
        if turn["number"] > before["number"]:
            print(f"sent; turn {turn['number']} started {turn['started_at'][:19]}")
            return 0
        time.sleep(1)
    print("sent, but no turn has started yet; look at the terminal and do not send it again", file=sys.stderr)
    return 1


def cmd_wait(data, args):
    """Returns at once for a session that is already idle, so a short turn is never missed."""
    items = [pick(data, name) for name in args.session]
    end = time.monotonic() + args.minutes * 60
    while True:
        for item in items:
            _, state, background = look(data, item)
            if state == "dialog":
                print(f"{item['tmux'] or item['id']}: a dialog is waiting for an answer in the terminal")
                return 0
            if (background and args.background) or not settled(data, item, args.settle):
                continue
            show_report(data, item)
            if background:
                print("\n(background tasks still run; the session may continue by itself)")
            return 0
        if time.monotonic() >= end:
            print("still running", file=sys.stderr)
            return 3
        time.sleep(5)


def show_report(data, item):
    turn = last_turn(data, item["id"])
    print(f"# {item['tmux'] or '-'}  {item['id']}  turn {turn['number']} {turn['status']}  "
          f"{turn['started_at'][:19]} - {(turn['ended_at'] or '')[:19]}\n")
    print(redact(last_reply(data, item["id"], turn["started_at"])) or "(no reply in this turn)")
    if not turn["started_at"]:
        return
    failed = query(database(data, item["id"]),
                   "SELECT t.name, t.input, t.output FROM deepseek_code_tool_calls t "
                   "JOIN deepseek_code_tool_call_timings x ON x.tool_call_id = t.id "
                   "WHERE t.is_error = 1 AND x.started_at_ms >= "
                   "CAST(strftime('%s', ?) AS INTEGER) * 1000 ORDER BY t.rowid", turn["started_at"])
    if failed:
        print(f"\n## Failed tool calls: {len(failed)}")
    for row in failed[-20:]:
        call, result = (" ".join(redact(str(row[k])).split()) for k in ("input", "output"))
        print(f"- {row['name']} | {call[:300]} | {result[:400]}")


def cmd_report(data, args):
    show_report(data, pick(data, args.session))
    return 0


class CommandParser(argparse.ArgumentParser):
    def error(self, message):
        if self.prog.endswith(" send"):
            # Invalid option values may be the message itself.
            message = "invalid send arguments; give one message as text or with --file"
        super().error(message)


def main(argv=None):
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--data-dir")
    commands = p.add_subparsers(dest="command", required=True, parser_class=CommandParser)
    c = commands.add_parser("status", help="list the dcl sessions in tmux")
    c.add_argument("--json", action="store_true")
    c = commands.add_parser("send", allow_abbrev=False, help="send one message and check that a turn starts")
    send = c
    c.add_argument("session")
    c.add_argument("text", nargs="?")
    c.add_argument("--file", help="read the message from a file")
    c.add_argument("--as-user", action="store_true",
                   help="type it in the terminal; only for text the user has agreed to")
    c.add_argument("--mode", choices=["steer", "next-turn"], default="steer")
    c.add_argument("--dcl", help="dcl executable (default: from PATH)")
    c.add_argument("--start-seconds", type=float, default=30)
    c = commands.add_parser("wait", help="wait until one of the sessions stops, then report")
    c.add_argument("session", nargs="+")
    c.add_argument("--minutes", type=float, default=60)
    c.add_argument("--settle", type=float, default=20, help="seconds without a turn before it counts as stopped")
    c.add_argument("--background", action="store_true", help="also wait for background tasks")
    c = commands.add_parser("report", help="the last reply and the failed tool calls of the last turn")
    c.add_argument("session")
    args, extra = p.parse_known_args(argv)
    if args.command == "send":
        # argparse can consume the optional text as absent when an option
        # separates it from session. Accept only one leftover literal.
        if args.text is None and extra:
            if len(extra) == 2 and extra[0] == "--":
                args.text = extra[1]
            elif len(extra) == 1 and not extra[0].startswith("-"):
                args.text = extra[0]
            else:
                send.error("invalid message")
        elif extra:
            send.error("unexpected arguments")
        if (args.file is None) == (args.text is None):
            send.error("give the message either as text or with --file")
    elif extra:
        p.error("unrecognized arguments: " + " ".join(extra))
    try:
        return globals()[f"cmd_{args.command}"](resolve_data_dir(args.data_dir), args)
    except (Refused, OSError, sqlite3.Error) as error:
        print(f"error: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
