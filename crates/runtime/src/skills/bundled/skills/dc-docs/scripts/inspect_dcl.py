#!/usr/bin/env python3
"""Inspect DeepSeek Code (dc / dcl / dcd) sessions, stream-json runs, and LLM requests.

Standard library only. Resolves DATA_DIR by: --data-dir > DEEPSEEK_CODE_DATA_DIR > ~/.deepseek-code.

Examples:
  python inspect_dcl.py session <session-id-or-session.db>
  python inspect_dcl.py stream run.jsonl --tail 15
  python inspect_dcl.py requests <session-id> --show-tools 1
  python inspect_dcl.py requests <session-id> --prefix-diff 1 2
  python inspect_dcl.py requests <session-id> --reasoning [SEQ] --json
"""

from collections import Counter, defaultdict
from contextlib import closing
from datetime import datetime
import argparse
import json
import os
from pathlib import Path
import re
import shutil
import sqlite3
import sys
import tempfile

CD_RE = re.compile(r"(?:^|[;&|]\s*)cd\s+([^\s;&|]+)")
SLEEP_RE = re.compile(r"\bsleep\b")
READ_VIA_BASH_TOKENS = ("sed -n", "grep ", "cat ", "head ", "tail ")


def resolve_data_dir(explicit=None):
    if explicit:
        return Path(explicit).expanduser()
    env = os.environ.get("DEEPSEEK_CODE_DATA_DIR")
    if env:
        return Path(env).expanduser()
    return Path.home() / ".deepseek-code"


def parse_iso_seconds(start_text, end_text):
    if not start_text or not end_text:
        return None
    try:
        s = datetime.fromisoformat(start_text.replace("Z", "+00:00"))
        e = datetime.fromisoformat(end_text.replace("Z", "+00:00"))
        return (e - s).total_seconds()
    except Exception:
        return None


def open_sqlite_readonly(db_path):
    """Open SQLite safely without contending with a live dcl writer."""
    db_path = Path(db_path)
    tmp_dir = tempfile.mkdtemp(prefix="inspect-dcl-")
    copied = Path(tmp_dir) / db_path.name
    shutil.copy2(db_path, copied)
    for suffix in ("-wal", "-shm"):
        side = Path(str(db_path) + suffix)
        if side.exists():
            shutil.copy2(side, Path(str(copied) + suffix))
    conn = sqlite3.connect(f"file:{copied}?mode=ro", uri=True)
    conn.row_factory = sqlite3.Row
    return conn, tmp_dir


def classify_bash_commands(cmds):
    """cmds: list of (cmd_str, duration_ms, is_error, is_bg, has_cwd)."""
    cd_count = 0
    redundant_cd = 0
    prev_target = None
    cd_targets = Counter()
    sleep_count = 0
    sleep_ms = 0
    chained = 0
    read_via_bash = 0
    fg = 0
    bg = 0
    errors = 0
    with_cwd = 0

    for cmd, dur_ms, is_err, is_bg, has_cwd in cmds:
        if is_bg:
            bg += 1
        else:
            fg += 1
        if is_err:
            errors += 1
        if has_cwd:
            with_cwd += 1
        if any(op in cmd for op in ("&&", ";", "\n")):
            chained += 1
        if SLEEP_RE.search(cmd):
            sleep_count += 1
            sleep_ms += dur_ms or 0
        if (
            any(tok in cmd for tok in READ_VIA_BASH_TOKENS)
            and "cargo " not in cmd
            and "sleep " not in cmd
            and "git " not in cmd
        ):
            read_via_bash += 1
        match = CD_RE.search(cmd)
        if match:
            cd_count += 1
            target = match.group(1)
            cd_targets[target] += 1
            if target == prev_target:
                redundant_cd += 1
            prev_target = target

    return {
        "total": len(cmds),
        "fg": fg,
        "bg": bg,
        "errors": errors,
        "with_cwd": with_cwd,
        "cd_calls": cd_count,
        "redundant_same_cd": redundant_cd,
        "top_cd_targets": cd_targets.most_common(5),
        "sleep_calls": sleep_count,
        "sleep_seconds": round(sleep_ms / 1000.0, 1),
        "chained_calls": chained,
        "read_grep_via_bash": read_via_bash,
    }


def max_consecutive_run(names, target="Bash"):
    best = 0
    cur = 0
    for name in names:
        if name == target:
            cur += 1
            if cur > best:
                best = cur
        else:
            cur = 0
    return best


def json_object(text):
    try:
        value = json.loads(text or "{}")
    except (ValueError, TypeError):
        return {}
    return value if isinstance(value, dict) else {}


def managed_shell_stats(db_path, task_ids):
    """Look up only tasks launched by the selected Bash calls, not notification text."""
    statuses = Counter()
    durations = []
    sessions = db_path.parent.parent
    path = sessions.parent / "session-tasks" / (db_path.parent.name + ".sqlite3")
    if sessions.name == "sessions" and path.is_file():
        try:
            with closing(sqlite3.connect(f"{path.resolve().as_uri()}?mode=ro", uri=True, timeout=1)) as db:
                tables = {r[0] for r in db.execute("SELECT name FROM sqlite_master WHERE type='table'")}
                table = "deepseek_code_tasks" if "deepseek_code_tasks" in tables else "tasks"
                for task_id in task_ids:
                    row = db.execute(f"SELECT body FROM {table} WHERE id=?", (task_id,)).fetchone()
                    task = json_object(row[0]) if row else {}
                    metadata = task.get("metadata")
                    if not isinstance(metadata, dict) or not metadata.get("managed_shell"):
                        continue
                    status = task.get("status")
                    if status not in ("running", "completed", "failed", "cancelled"):
                        continue
                    statuses[status] += 1
                    ms = json_object(task.get("output")).get("duration_ms")
                    if status != "running" and type(ms) is int and ms >= 0:
                        durations.append(ms)
        except sqlite3.Error as exc:
            print(f"Note: incomplete background task data: {exc}", file=sys.stderr)
    missing = len(task_ids) - sum(statuses.values())
    if missing:
        statuses["unknown"] = missing
    return {"statuses": dict(statuses), "timed_tasks": len(durations),
            "total_s": sum(durations) / 1000 if durations else None}


def parse_since(text):
    """An ISO time as epoch seconds; without an offset it is local time."""
    try:
        return datetime.fromisoformat(text.strip().replace("Z", "+00:00")).timestamp()
    except ValueError:
        raise ValueError(f"--since expects an ISO time such as 2026-01-31T09:00, got {text!r}") from None


def select_turns(conn, table, args):
    """The session's own turns matching --last-turn, --turn or --since, oldest first."""
    columns = {r[1] for r in conn.execute(f"PRAGMA table_info({table})")}
    # A fork copies earlier turns, but didn't run them itself.
    own = " WHERE source_turn_id IS NULL" if "source_turn_id" in columns else ""
    turns = [dict(r) for r in conn.execute(f"SELECT id, started_at FROM {table}{own} ORDER BY started_at, rowid")]
    if args.last_turn:
        turns = turns[-1:]
    elif args.turn:
        turns = [t for t in turns if t["id"].startswith(args.turn)]
        if len(turns) > 1:
            raise ValueError(f"--turn {args.turn} matches {len(turns)} turns; use a longer ID")
    else:
        since = parse_since(args.since)
        turns = [t for t in turns if parse_since(t["started_at"]) >= since]
    if not turns:
        raise ValueError("no turn matches the selection")
    return turns


def cmd_session(args):
    data_dir = resolve_data_dir(args.data_dir)
    target = Path(args.target).expanduser()
    if target.is_file():
        db_path = target
        session_id = target.parent.name
    else:
        session_id = args.target
        db_path = data_dir / "data" / "sessions" / session_id / "session.db"

    if not db_path.is_file():
        print(f"Error: session database not found: {db_path}", file=sys.stderr)
        return 1

    conn, tmp_dir = open_sqlite_readonly(db_path)
    try:
        tables = {r[0] for r in conn.execute("SELECT name FROM sqlite_master WHERE type = 'table'")}
        def resolve_table(base):
            prefixed = f"deepseek_code_{base}"
            if prefixed in tables:
                return prefixed
            if base in tables:
                return base
            return None

        t_messages = resolve_table("messages")
        t_model_requests = resolve_table("model_requests")
        t_tool_calls = resolve_table("tool_calls")
        t_tool_call_timings = resolve_table("tool_call_timings")
        t_request_metadata = resolve_table("request_metadata")
        t_turns = resolve_table("execution_turns")
        t_origins = resolve_table("tool_call_origins")

        missing = {
            name
            for name, resolved in (
                ("messages", t_messages),
                ("model_requests", t_model_requests),
                ("tool_calls", t_tool_calls),
                ("tool_call_timings", t_tool_call_timings),
            )
            if resolved is None
        }
        if missing:
            print("Note: missing tables: " + ", ".join(sorted(missing))
                  + "; corresponding statistics are unavailable.", file=sys.stderr)

        reqs, tcs, msgs = [], [], []
        turns = []
        selected = None
        if args.last_turn or args.turn or args.since:
            t_message_turns = resolve_table("message_turns")
            if not t_turns or not t_message_turns:
                raise ValueError("this session does not record which turn a message belongs to")
            selected = select_turns(conn, t_turns, args)
            conn.execute("CREATE TEMP TABLE selected_turns(id TEXT PRIMARY KEY)")
            conn.executemany("INSERT INTO selected_turns VALUES (?)", [(t["id"],) for t in selected])
            conn.execute(f"CREATE TEMP TABLE selected_messages AS SELECT message_id FROM {t_message_turns} "
                         "WHERE turn_id IN (SELECT id FROM selected_turns)")

        def only_selected(column, table="selected_messages", key="message_id", joiner="WHERE"):
            return f" {joiner} {column} IN (SELECT {key} FROM {table})" if selected else ""

        if t_turns:
            columns = {r[1] for r in conn.execute(f"PRAGMA table_info({t_turns})")}
            if {"status", "elapsed_ms"} <= columns:
                # A fork copies earlier turns, but didn't run them itself.
                own = " WHERE source_turn_id IS NULL" if "source_turn_id" in columns else ""
                turns = list(conn.execute(f"SELECT status, elapsed_ms FROM {t_turns}{own}"
                    + only_selected("id", "selected_turns", "id", "AND" if own else "WHERE")))
        nested = set()
        if t_origins:
            nested = {r[0] for r in conn.execute(f"SELECT tool_call_id FROM {t_origins} WHERE parent_tool_call_id IS NOT NULL")}
        if t_model_requests:
            request_columns = {r[1] for r in conn.execute(f"PRAGMA table_info({t_model_requests})")}
            own = " WHERE origin_session IS NULL" if "origin_session" in request_columns else ""
            sql = (f"SELECT * FROM {t_model_requests}{own}"
                   + only_selected("message_id", joiner="AND" if own else "WHERE") + " ORDER BY rowid")
            reqs = [dict(r) for r in conn.execute(sql)]
        # A request beside the conversation's own steps carries its kind.
        kinds = {}
        if t_request_metadata:
            for request_id, value in conn.execute(f"SELECT request_id, value FROM {t_request_metadata}"):
                try:
                    kinds[request_id] = json.loads(value).get("kind")
                except (ValueError, AttributeError):
                    pass
        if t_tool_calls:
            sql = f"SELECT * FROM {t_tool_calls}{only_selected('message_id')} ORDER BY rowid"
            if t_tool_call_timings:
                sql = (f"SELECT tc.*, tt.duration_ms AS tc_duration_ms FROM {t_tool_calls} tc "
                       f"LEFT JOIN {t_tool_call_timings} tt ON tc.id = tt.tool_call_id{only_selected('tc.message_id')} ORDER BY tc.rowid")
            tcs = [dict(r) for r in conn.execute(sql)]
        if t_messages:
            msgs = list(conn.execute(
                f"SELECT rowid, id, role, created_at, length(content) AS len, "
                f"substr(content, 1, 100) AS preview FROM {t_messages}{only_selected('id')} ORDER BY rowid"
            ))
    finally:
        conn.close()
        shutil.rmtree(tmp_dir, ignore_errors=True)

    have_tool_times = not ({"tool_calls", "tool_call_timings"} & missing)
    # The parent tool's duration already includes calls it made itself.
    top_level = [t for t in tcs if t.get("id") not in nested]
    nested_calls = len(tcs) - len(top_level)
    tot_tc_ms = sum((t.get("tc_duration_ms") or 0) for t in top_level)
    elapsed = [t["elapsed_ms"] for t in turns if t["elapsed_ms"] is not None]
    # Keep the full request span (including idle gaps) separate from turn time.
    def wall_seconds(rows):
        starts = [r["started_at_ms"] for r in rows if r.get("started_at_ms") is not None]
        ends = [r["ended_at_ms"] for r in rows if r.get("ended_at_ms") is not None]
        return round((max(ends) - min(starts)) / 1000.0, 3) if starts and ends else None

    wall_s = wall_seconds(reqs)

    for request in reqs:
        try:
            usage = json.loads(request.get("normalized_usage") or "{}")
        except Exception:
            usage = {}
        if usage:
            request["input_including_cache"] = sum(
                usage.get(key) or 0 for key in ("input_uncached", "cache_read", "cache_write")
            )
            request["cache_read"] = usage.get("cache_read") or 0
            request["output"] = usage.get("output") or 0
        else:
            request["input_including_cache"] = request.get("input_tokens") or 0
            request["cache_read"] = request.get("cache_read_tokens") or 0
            request["output"] = request.get("output_tokens") or 0

    # Count side requests separately even when they reuse the main prefix.
    side_requests = {}
    for request in reqs:
        kind = kinds.get(request.get("id"))
        if kind:
            side = side_requests.setdefault(kind, {"count": 0, "model_s": 0.0, "input": 0, "cache_read": 0, "output": 0})
            side["count"] += 1
            side["model_s"] = round(side["model_s"] + (request.get("total_duration_ms") or 0) / 1000.0, 1)
            for key, field in (("input", "input_including_cache"), ("cache_read", "cache_read"), ("output", "output")):
                side[key] += request[field] or 0
    reqs = [r for r in reqs if not kinds.get(r.get("id"))]
    durations = [r["total_duration_ms"] for r in reqs if r.get("total_duration_ms") is not None]
    tot_model_ms = sum(durations)
    ttfts = [r["ttft_ms"] for r in reqs if r.get("ttft_ms") is not None]
    generations = [r["generation_ms"] for r in reqs if r.get("generation_ms") is not None]
    # Tool arguments may arrive as a single block. The elapsed tail is not
    # necessarily streaming generation time and must not be used for tokens/s.
    tails = [(r["total_duration_ms"] - r["ttft_ms"], r.get("generation_ms") is None)
             for r in reqs if r.get("ttft_ms") is not None and r.get("total_duration_ms") is not None
             and 0 <= r["ttft_ms"] <= r["total_duration_ms"]]

    def seconds(samples):
        return round(sum(samples) / 1000.0, 3) if samples else None

    tot_in = sum(r["input_including_cache"] for r in reqs)
    tot_cache = sum(r["cache_read"] or 0 for r in reqs)
    tot_out = sum(r["output"] or 0 for r in reqs)
    tot_reason = sum((r.get("reasoning_tokens") or 0) for r in reqs)

    cache_misses = [
        {
            "request_number": r.get("request_number"),
            "input_tokens": r["input_including_cache"],
            "cache_read_tokens": r["cache_read"],
            "ttft_ms": r.get("ttft_ms"),
            "total_duration_ms": r.get("total_duration_ms"),
        }
        for r in reqs
        if r["input_including_cache"] > 10000
        and (r["cache_read"] or 0) < r["input_including_cache"] * 0.5
    ]

    # Per-request tool call counts
    tc_counts = Counter()
    # Requests whose only call was this tool, and the model time they took.
    alone = {"Bash": [0, 0], "TodoWrite": [0, 0]}
    for r in reqs:
        try:
            blocks = json.loads(r.get("response_blocks_json") or "[]")
        except Exception:
            blocks = []
        names = [b.get("name") for b in blocks if isinstance(b, dict) and b.get("type") == "tool_call"]
        tc_counts[len(names)] += 1
        if len(names) == 1 and names[0] in alone:
            alone[names[0]][0] += 1
            alone[names[0]][1] += r.get("total_duration_ms") or 0

    tool_counts = Counter(t["name"] for t in tcs)
    tool_dur = defaultdict(int)
    tool_errors = Counter()
    bash_rows = []
    shell_ids = set()
    for t in tcs:
        tool_dur[t["name"]] += t.get("tc_duration_ms") or 0
        failed = t.get("is_error")
        result = json_object(t.get("output")) if failed is None or t["name"] == "Bash" else {}
        if failed is None:
            failed = result.get("success") is False
        if failed:
            tool_errors[t["name"]] += 1
        if t["name"] != "Bash":
            continue
        inp = json_object(t.get("input"))
        cmd = inp.get("command") or ""
        has_cwd = isinstance(inp.get("cwd"), str) and bool(inp["cwd"].strip())
        background = bool(inp.get("run_in_background"))
        task_id = result.get("task_id")
        if not failed and result.get("status") == "running" and isinstance(task_id, str) and task_id:
            shell_ids.add(task_id)
            background = True  # A foreground command can also be moved to the background.
        bash_rows.append((cmd, t.get("tc_duration_ms") or 0, failed, background, has_cwd))

    bash_stats = classify_bash_commands(bash_rows)
    if shell_ids:
        bash_stats["managed_tasks"] = managed_shell_stats(db_path, shell_ids)
    bash_stats["max_consecutive_bash"] = max_consecutive_run([t["name"] for t in tcs], "Bash")

    cwd_file = data_dir / "state" / "shell-cwd" / session_id
    saved_cwd = cwd_file.read_text(encoding="utf-8", errors="replace").strip() if cwd_file.is_file() else None

    report = {
        "session_id": session_id,
        "db_path": str(db_path),
        "saved_shell_cwd": saved_cwd,
        "messages": len(msgs),
        "model_requests": len(reqs),
        "request_statuses": dict(Counter(r.get("status") or "unknown" for r in reqs)),
        "turn_statuses": dict(Counter(t["status"] for t in turns)),
        "side_requests": side_requests,
        "tool_calls": len(tcs),
        "nested_tool_calls": nested_calls if t_origins else None,
        "models": dict(Counter(r.get("model") for r in reqs)),
        "efforts": dict(Counter(str(r.get("effort")) for r in reqs)),
        "timing": {
            "wall_clock_s": wall_s,
            "main_wall_clock_s": wall_seconds(reqs),
            "timed_turns": len(elapsed),
            "turn_total_s": round(sum(elapsed) / 1000.0, 1) if elapsed else None,
            "timed_requests": len(durations),
            "model_total_s": seconds(durations),
            "ttft_requests": len(ttfts),
            "ttft_total_s": seconds(ttfts),
            "generation_requests": len(generations),
            "generation_total_s": seconds(generations),
            "post_first_content_requests": len(tails),
            "post_first_content_s": seconds([ms for ms, _ in tails]),
            "post_without_generation_s": seconds([ms for ms, missing_gen in tails if missing_gen]),
            "tool_total_s": round(tot_tc_ms / 1000.0, 1) if have_tool_times else None,
            "avg_model_s": round(tot_model_ms / len(durations) / 1000.0, 2) if durations else None,
        },
        "tokens": {
            "input": tot_in,
            "cache_read": tot_cache,
            "cache_hit_pct": round(100.0 * tot_cache / max(1, tot_in), 1),
            "output": tot_out,
            "reasoning": tot_reason,
            "reasoning_pct": round(100.0 * tot_reason / max(1, tot_out), 1),
            "cache_miss_spikes": len(cache_misses),
        },
        "batching": {
            "tools_per_request": dict(tc_counts.most_common()),
            "single_tool_requests": tc_counts.get(1, 0),
            "single_bash_requests": alone["Bash"][0],
            "single_bash_model_s": round(alone["Bash"][1] / 1000.0, 1),
            "single_todo_requests": alone["TodoWrite"][0],
            "single_todo_model_s": round(alone["TodoWrite"][1] / 1000.0, 1),
        },
        "tools": {
            name: {
                "count": cnt,
                "errors": tool_errors[name],
                "total_s": round(tool_dur[name] / 1000.0, 1) if have_tool_times else None,
                "avg_ms": round(tool_dur[name] / cnt) if have_tool_times else None,
            }
            for name, cnt in tool_counts.most_common()
        },
        "bash": bash_stats,
    }

    if selected:
        report["selected_turns"] = selected
    if missing:
        report["missing_tables"] = sorted(missing)

    if args.json:
        print(json.dumps(report, ensure_ascii=False, indent=2))
        return 0

    print(f"=== Session {session_id} ===")
    print(f"DB: {db_path}")
    if saved_cwd:
        print(f"Saved shell-cwd: {saved_cwd}")
    if selected:
        print("Selected turns: " + ", ".join(f"{t['id'][:8]} ({t['started_at']})" for t in selected))
    print(f"Models: {report['models']} | Efforts: {report['efforts']}")
    t = report["timing"]
    print(f"Main requests: {report['request_statuses']}")
    if turns:
        turn_time = f"{t['turn_total_s']}s" if elapsed else "n/a"
        print(f"Turns: {report['turn_statuses']} | execution={turn_time} ({len(elapsed)} timed, excludes gaps)")
    wall_str = f"{t['wall_clock_s']}s ({t['wall_clock_s']/60:.1f}m)" if t["wall_clock_s"] is not None else "n/a"
    average = f"{t['avg_model_s']}s/req" if durations else "n/a"
    tool_time = f"{t['tool_total_s']}s" if have_tool_times else "n/a"
    def duration(field):
        return f"{t[field]}s" if t[field] is not None else "n/a"

    print(
        f"Timing: wall={wall_str} (includes gaps) | main wall={duration('main_wall_clock_s')} "
        f"| model={duration('model_total_s')} (avg={average}, {len(durations)} timed) "
        f"| tools={tool_time}"
    )
    print(f"Main request coverage: ttft={duration('ttft_total_s')} ({len(ttfts)}/{len(reqs)}), "
          f"gen={duration('generation_total_s')} ({len(generations)}/{len(reqs)}), "
          f"post-first-content={duration('post_first_content_s')} ({len(tails)}/{len(reqs)}, "
          f"of which {duration('post_without_generation_s')} without generation timing)")
    tk = report["tokens"]
    print(
        f"Tokens: in={tk['input']:,} (cache_hit={tk['cache_hit_pct']}%, misses<50%={tk['cache_miss_spikes']}) "
        f"| out={tk['output']:,} (reasoning={tk['reasoning']:,}, {tk['reasoning_pct']}%)"
    )

    for kind, side in side_requests.items():
        print(f"Side {kind}: {side['count']} requests, {side['model_s']}s, in={side['input']:,} "
              f"(cached={side['cache_read']:,}), out={side['output']:,}")

    detail = f", {report['nested_tool_calls']} nested" if t_origins else ""
    print(f"\n--- Tool Breakdown ({len(tcs)} calls{detail} across {len(reqs)} requests) ---")
    for name, info in report["tools"].items():
        duration = (f"total={info['total_s']:7.1f}s | avg={info['avg_ms']:6d}ms"
                    if have_tool_times else "timing unavailable")
        print(f"  {name:24s}: {info['count']:4d} calls | err={info['errors']} | {duration}")

    b = report["batching"]
    print(
        f"\nBatching: tools/req={b['tools_per_request']} | "
        f"single-Bash reqs={b['single_bash_requests']}/{len(reqs)} ({b['single_bash_model_s']}s model time) | "
        f"TodoWrite-only reqs={b['single_todo_requests']} ({b['single_todo_model_s']}s model time)"
    )

    bs = report["bash"]
    if bs["total"]:
        print(
            f"Bash ({bs['total']} total: fg={bs['fg']}, bg={bs['bg']}, err={bs['errors']}): "
            f"cd={bs['cd_calls']} (redundant_same={bs['redundant_same_cd']}), "
            f"sleep={bs['sleep_calls']} ({bs['sleep_seconds']}s), "
            f"chained={bs['chained_calls']}, read/grep_via_bash={bs['read_grep_via_bash']}, "
            f"with_cwd={bs['with_cwd']}/{bs['total']}, max_consecutive={bs['max_consecutive_bash']}"
        )
        if bs["top_cd_targets"]:
            print(f"  Top cd targets: {bs['top_cd_targets']}")
        if "managed_tasks" in bs:
            tasks = bs["managed_tasks"]
            total = f"{tasks['total_s']}s" if tasks["timed_tasks"] else "n/a"
            print(f"  Managed Bash tasks: {tasks['statuses']} | runtime={total} "
                  f"({tasks['timed_tasks']} timed, separate from tool calls; may overlap)")

    if cache_misses:
        print(f"\n--- Cache Miss Spikes (<50% hit, >10k input): {len(cache_misses)} ---")
        for m in cache_misses[: args.top]:
            print(
                f"  req#{m['request_number']} in={m['input_tokens']} cache={m['cache_read_tokens']} "
                f"ttft={m['ttft_ms']}ms dur={m['total_duration_ms']}ms"
            )

    if args.top > 0 and tcs and have_tool_times:
        print(f"\n--- Top {args.top} Slowest Tool Calls ---")
        for tc in sorted(tcs, key=lambda x: x.get("tc_duration_ms") or 0, reverse=True)[: args.top]:
            preview = (tc.get("input") or "").replace("\n", " ")[:120]
            print(f"  {(tc.get('tc_duration_ms') or 0)/1000:6.1f}s | {tc['name']:15s} | {preview}")

    if args.show_messages:
        print(f"\n--- Messages ({len(msgs)}) ---")
        for m in msgs:
            print(f"  #{m['rowid']:2d} {m['role']:9s} {m['created_at']} ({m['len']} chars) | {m['preview']!r}")

    if args.show_bash > 0 and bash_rows:
        n = args.show_bash
        print(f"\n--- Last {min(n, len(bash_rows))} Bash Commands ---")
        start = max(0, len(bash_rows) - n)
        for idx, (cmd, dur_ms, is_err, is_bg, has_cwd) in enumerate(bash_rows[start:], start=start):
            flags = ("BG " if is_bg else "FG ") + ("ERR" if is_err else "STARTED" if is_bg else "OK ")
            preview = cmd.replace(chr(10), ' \\n ')[:140]
            print(f"  [{idx:3d}] {dur_ms/1000:5.1f}s {flags} | {preview}")

    return 0


def cmd_stream(args):
    path = Path(args.jsonl).expanduser()
    if not path.is_file():
        print(f"Error: file not found: {path}", file=sys.stderr)
        return 1

    events = []
    bad_lines = 0
    with path.open(encoding="utf-8", errors="replace") as f:
        for line in f:
            line = line.strip()
            if not line:
                continue
            try:
                events.append(json.loads(line))
            except json.JSONDecodeError:
                bad_lines += 1

    session_id = None
    model = None
    cwd = None
    reqs = []
    cur_req = None
    id_to_name = {}
    tool_results_by_id = {}
    req_attempts = []
    result_event = None
    turn_timings = []

    for e in events:
        if not session_id and e.get("session_id"):
            session_id = e.get("session_id")
        etype = e.get("type")
        if etype == "system":
            model = model or e.get("model")
            cwd = cwd or e.get("cwd")
        elif etype == "request_attempt":
            req_attempts.append(e)
        elif etype == "message_start":
            if cur_req is not None:
                reqs.append(cur_req)
            cur_req = {"tools": []}
        elif etype == "assistant":
            for b in ((e.get("message") or {}).get("content") or []):
                if isinstance(b, dict) and b.get("type") == "tool_use":
                    if cur_req is None:
                        cur_req = {"tools": []}
                    tid = b.get("id")
                    name = b.get("name")
                    inp = b.get("input") or {}
                    cur_req["tools"].append((tid, name, inp))
                    if tid:
                        id_to_name[tid] = name
        elif etype == "tool_result":
            tid = e.get("id") or e.get("tool_use_id")
            if tid:
                tool_results_by_id[tid] = e
        elif etype == "turn_timing":
            turn_timings.append(e)
        elif etype == "result":
            result_event = e

    if cur_req is not None:
        reqs.append(cur_req)

    all_tools = [(i + 1, tid, name, inp) for i, r in enumerate(reqs) for tid, name, inp in r["tools"]]
    tool_counts = Counter(name for _, _, name, _ in all_tools)
    per_req_dist = Counter(len(r["tools"]) for r in reqs)
    single_bash_reqs = sum(1 for r in reqs if len(r["tools"]) == 1 and r["tools"][0][1] == "Bash")
    batched_reqs = sum(1 for r in reqs if len(r["tools"]) > 1)

    bash_rows = []
    for _, tid, name, inp in all_tools:
        if name != "Bash":
            continue
        res = tool_results_by_id.get(tid) or {}
        out = str(res.get("output") or res.get("content") or "")
        bash_rows.append(
            (
                inp.get("command") or "",
                0,
                bool(res.get("is_error")),
                bool(inp.get("run_in_background")),
                '"cwd"' in out or "cwd:" in out,
            )
        )

    bash_stats = classify_bash_commands(bash_rows)
    bash_stats["max_consecutive_bash"] = max_consecutive_run([name for _, _, name, _ in all_tools], "Bash")

    ttfb_sum = sum((a.get("elapsedMs") or 0) for a in req_attempts)
    retries = sum((a.get("retries") or 0) for a in req_attempts)

    status = "running"
    summary_result = {}
    if result_event:
        status = result_event.get("subtype") or ("error" if result_event.get("is_error") else "completed")
        usage = result_event.get("usage") or {}
        prompt_tok = usage.get("input_including_cache")
        if prompt_tok is None:
            prompt_tok = usage.get("prompt_tokens") or usage.get("input_tokens") or 0
        cached_tok = usage.get("cache_read")
        if cached_tok is None:
            cached_tok = (usage.get("prompt_tokens_details") or {}).get("cached_tokens") \
                or usage.get("cache_read_input_tokens") or 0
        comp_tok = usage.get("output")
        if comp_tok is None:
            comp_tok = usage.get("completion_tokens") or usage.get("output_tokens") or 0
        reason_tok = (usage.get("completion_tokens_details") or {}).get("reasoning_tokens") or 0
        summary_result = {
            "duration_s": round((result_event.get("duration_ms") or 0) / 1000.0, 1),
            "num_turns": result_event.get("num_turns"),
            "num_requests": result_event.get("num_requests"),
            "cost_usd": result_event.get("total_cost_usd"),
            "stop_reason": result_event.get("stop_reason"),
            "permission_denials": len(result_event.get("permission_denials") or []),
            "prompt_tokens": prompt_tok,
            "cached_tokens": cached_tok,
            "cache_hit_pct": round(100.0 * cached_tok / max(1, prompt_tok), 1) if prompt_tok else None,
            "completion_tokens": comp_tok,
            "reasoning_tokens": reason_tok,
        }

    report = {
        "file": str(path),
        "session_id": session_id,
        "model": model,
        "cwd": cwd,
        "status": status,
        "events": len(events),
        "parse_errors": bad_lines,
        "requests": len(reqs),
        "request_attempts": len(req_attempts),
        "avg_ttfb_ms": round(ttfb_sum / max(1, len(req_attempts))),
        "retries": retries,
        "tool_calls": len(all_tools),
        "tools": dict(tool_counts.most_common()),
        "tools_per_request": dict(per_req_dist.most_common()),
        "batched_requests": batched_reqs,
        "single_bash_requests": single_bash_reqs,
        "bash": bash_stats,
        "result": summary_result,
    }

    if args.json:
        print(json.dumps(report, ensure_ascii=False, indent=2))
        return 0

    print(f"=== Stream {path.name} ({status}) ===")
    print(f"Session: {session_id} | Model: {model} | CWD: {cwd}")
    print(
        f"Requests: {len(reqs)} (attempts={len(req_attempts)}, retries={retries}, "
        f"avg_ttfb={report['avg_ttfb_ms']}ms) | Tool calls: {len(all_tools)}"
    )
    print(f"Tools: {report['tools']}")
    print(
        f"Batching: tools/req={report['tools_per_request']} | "
        f"batched(>1)={batched_reqs}/{len(reqs)} | single-Bash={single_bash_reqs}/{len(reqs)}"
    )
    if bash_stats["total"]:
        print(
            f"Bash ({bash_stats['total']}): cd={bash_stats['cd_calls']} "
            f"(redundant={bash_stats['redundant_same_cd']}), sleep={bash_stats['sleep_calls']}, "
            f"chained={bash_stats['chained_calls']}, read/grep={bash_stats['read_grep_via_bash']}, "
            f"with_cwd={bash_stats['with_cwd']}/{bash_stats['total']}, "
            f"max_consecutive={bash_stats['max_consecutive_bash']}"
        )
    if summary_result:
        print(
            f"Result: duration={summary_result['duration_s']}s, turns={summary_result['num_turns']}, requests={summary_result['num_requests']}, "
            f"cost=${summary_result['cost_usd']}, stop={summary_result['stop_reason']}, "
            f"denials={summary_result['permission_denials']}, "
            f"cache_hit={summary_result['cache_hit_pct']}%, "
            f"out={summary_result['completion_tokens']} (reasoning={summary_result['reasoning_tokens']})"
        )

    if args.tail > 0 and all_tools:
        print(f"\n--- Last {min(args.tail, len(all_tools))} Tool Calls ---")
        for req_num, tid, name, inp in all_tools[-args.tail :]:
            res = tool_results_by_id.get(tid)
            state = "PENDING" if res is None else ("ERR" if res.get("is_error") else "OK ")
            if name == "Bash":
                detail = (inp.get("command") or "").replace("\n", " ")[:110]
            else:
                detail = (
                    inp.get("file_path")
                    or inp.get("path")
                    or inp.get("pattern")
                    or json.dumps(inp, ensure_ascii=False)
                )[:110]
            print(f"  req#{req_num:3d} {state} {name:12s} | {detail}")

    if args.show_bash and bash_rows:
        print(f"\n--- All Bash Commands ({len(bash_rows)}) ---")
        for idx, (cmd, _, is_err, is_bg, _) in enumerate(bash_rows):
            flags = ("BG " if is_bg else "FG ") + ("ERR" if is_err else "OK ")
            preview = cmd.replace(chr(10), ' \\n ')[:140]
            print(f"  [{idx:2d}] {flags} | {preview}")

    return 0


def query_requests(rec_dir, sql, *args):
    """Bodies are kept in requests.sqlite, where requests share equal parts."""
    path = rec_dir / "requests.sqlite"
    if not path.is_file():
        return []
    conn = sqlite3.connect(f"{path.resolve().as_uri()}?mode=ro", uri=True, timeout=5)
    try:
        return conn.execute(sql, args).fetchall()
    finally:
        conn.close()


def request_text(record):
    path = record["request_path"]
    if path:
        return path.read_text(encoding="utf-8")
    rows = query_requests(record["dir"], "SELECT parts FROM deepseek_code_recorded_requests WHERE name=?", record["base"])
    if not rows:
        return None
    body = b""
    for run in filter(None, rows[0][0].split(",")):
        first, _, last = run.partition("-")
        found = query_requests(record["dir"], "SELECT body FROM deepseek_code_request_parts WHERE id BETWEEN ? AND ? ORDER BY id",
                               int(first), int(last or first))
        body += b"".join(part for (part,) in found)
    return body.decode("utf-8")


def load_request_records(rec_dir):
    metas = sorted(rec_dir.glob("*.meta.json"))
    records = []
    sizes = dict(query_requests(rec_dir, "SELECT name, bytes FROM deepseek_code_recorded_requests"))
    for meta_path in metas:
        base = meta_path.name[: -len(".meta.json")]
        seq = int(base.split("-", 1)[0]) if base.split("-", 1)[0].isdigit() else None
        try:
            meta = json.loads(meta_path.read_text(encoding="utf-8", errors="replace"))
        except Exception as exc:
            meta = {"_parse_error": str(exc)}
        req_path = rec_dir / f"{base}.request.json"
        sse_path = rec_dir / f"{base}.sse.txt"
        resp_path = rec_dir / f"{base}.response.json"
        headers_path = rec_dir / f"{base}.headers.json"
        records.append(
            {
                "seq": seq,
                "base": base,
                "dir": rec_dir,
                "meta": meta,
                "request_bytes": sizes.get(base) or (req_path.stat().st_size if req_path.is_file() else 0),
                "request_path": req_path if req_path.is_file() else None,
                "headers_path": headers_path if headers_path.is_file() else None,
                "sse_path": sse_path if sse_path.is_file() else None,
                "response_path": resp_path if resp_path.is_file() else None,
            }
        )
    return sorted(records, key=lambda r: (r["seq"] or 0, r["meta"].get("attempt") or 0))


def request_protocol(body):
    if "contents" in body:
        return "google-generative-ai"
    if "input" in body or "instructions" in body:
        return "responses"
    if "system" in body or "anthropic_version" in body:
        return "anthropic"
    tools = body.get("tools") or []
    if any("input_schema" in tool for tool in tools):
        return "anthropic"
    # Chat gateways such as DeepSeek also accept a top-level "thinking", so
    # the Chat markers are checked before it.
    if (any("function" in tool for tool in tools) or "stream_options" in body
            or "reasoning_effort" in body):
        return "chat"
    if "thinking" in body:
        return "anthropic"
    # Some Anthropic requests omit system and tools. Look for a distinctive
    # content block; plain role/text alone does not distinguish the formats.
    for message in body.get("messages", []):
        if (message.get("role") in ("tool", "system", "developer")
                or "tool_calls" in message or "reasoning_content" in message):
            return "chat"
        content = message.get("content")
        if isinstance(content, list) and any(
            b.get("type") in ("thinking", "redacted_thinking", "tool_use", "tool_result", "image", "document")
            for b in content if isinstance(b, dict)
        ):
            return "anthropic"
    return "chat/anthropic"


def request_history(body):
    if "contents" in body:
        return body["contents"] or []
    if "input" in body:
        history = body["input"]
        if isinstance(history, str):
            return [{"role": "user", "content": history}]
        return history or []
    return body.get("messages") or []


def extract_tool_names(body):
    names = []
    for tool in body.get("tools") or []:
        if isinstance(tool, dict):
            if "functionDeclarations" in tool:
                names.extend(f["name"] for f in tool["functionDeclarations"] if f.get("name"))
                continue
            # Chat wraps function definitions; Responses and Anthropic use name.
            name = tool.get("name") or (tool.get("function") or {}).get("name") or tool.get("type")
            if name:
                names.append(name)
    return names


def system_parts(body):
    parts = [body[k] for k in ("instructions", "system", "systemInstruction") if k in body]
    parts.extend(item for item in request_history(body)
                 if item.get("role") in ("system", "developer"))
    return parts


def block_text(value):
    """Read text from a wire string or ordered text blocks, retaining Unicode."""
    if isinstance(value, str):
        return value
    if isinstance(value, list):
        return "".join(block.get("text", "") for block in value if isinstance(block, dict))
    return ""


def extract_system_text(body):
    return "\n".join(block_text(part.get("content", part.get("parts")) if isinstance(part, dict) else part)
                     for part in system_parts(body))


def has_user_input(content):
    # Anthropic wraps tool results in a user message, sometimes alongside an
    # injected reminder. A mixed message may also contain genuine user input.
    if isinstance(content, str):
        return bool(re.sub(r"<system-reminder>.*?</system-reminder>", "", content, flags=re.S).strip())
    for block in content or []:
        kind = block.get("type")
        if kind in ("text", "input_text") and has_user_input(block.get("text", "")):
            return True
        if kind in ("image", "document", "image_url", "input_image", "input_file", "file", "input_audio"):
            return True
    return False


def anthropic_block(block):
    kind = block["type"]
    details = {"type": kind}
    if kind in ("thinking", "redacted_thinking"):
        field = "thinking" if kind == "thinking" else "data"
        details["chars"] = len(block.get(field) or "")
        details["signature_chars"] = len(block.get("signature") or "")
    return details


def google_part(part):
    # Signatures can be attached to a function call, not just a thought.
    kind = next((k for k in ("functionCall", "functionResponse", "inlineData", "fileData", "text")
                 if k in part), "unknown")
    if part.get("thought") or part.get("thoughtSignature"):
        return {"type": "thought" if part.get("thought") else kind,
                "chars": len(part.get("text") or ""), "signature_chars": len(part.get("thoughtSignature") or "")}
    return {"type": kind}


def reasoning_report(body):
    protocol = request_protocol(body)
    sequence = []
    assistants = []  # (wire index, carries reasoning), one per assistant entry
    last_user = None
    response_open = False
    for i, item in enumerate(request_history(body)):
        role = item.get("role")
        kind = item.get("type", "message")
        content = item.get("content")
        if role == "user" and has_user_input(content):
            last_user = i

        entry = {"type": kind}
        if role:
            entry["role"] = role
        if protocol == "responses":
            if kind == "reasoning":
                fields = {key: block_text(item[key]) for key in ("summary", "content", "encrypted_content")
                          if item.get(key) is not None}
                entry.update({key + "_chars": len(text) for key, text in fields.items()})
                carries_reasoning = any(fields.values())
                # Describe overlap without changing wire lengths or printing either field.
                summary = fields.get("summary", "")
                if summary.strip() and summary == fields.get("content"):
                    entry["duplicate_chars"] = len(summary)
                assistants.append((i, carries_reasoning))
                response_open = True
            elif kind == "function_call" or role == "assistant":
                # Sibling calls and the message of the same response share its
                # preceding reasoning item. A tool output begins a new group.
                if not response_open:
                    assistants.append((i, False))
                response_open = True
            else:
                response_open = False
        elif protocol == "google-generative-ai":
            parts = item.get("parts") or []
            entry["blocks"] = [google_part(p) for p in parts]
            if role == "user" and any(has_user_input(p.get("text")) or "inlineData" in p or "fileData" in p
                                      for p in parts):
                last_user = i
            if role == "model":
                assistants.append((i, any(p.get("thought") or p.get("thoughtSignature") for p in parts)))
        elif protocol == "chat":
            if role == "assistant":
                chars = len(block_text(item.get("reasoning_content")))
                entry.update(reasoning_content_chars=chars, tool_calls=len(item.get("tool_calls") or []))
                assistants.append((i, chars > 0))
        else:
            blocks = []
            carries_reasoning = False
            if isinstance(content, list):
                blocks = [anthropic_block(block) for block in content]
                carries_reasoning = any(b.get("chars") or b.get("signature_chars") for b in blocks)
            if blocks:
                entry["blocks"] = blocks
            if role == "assistant":
                assistants.append((i, carries_reasoning))
        sequence.append(entry)

    counts = {key: {"with_reasoning": 0, "without_reasoning": 0}
              for key in ("before_last_user", "after_last_user")}
    if last_user is None:
        counts["no_user"] = {"with_reasoning": 0, "without_reasoning": 0}
    for index, carries in assistants:
        side = "no_user"
        if last_user is not None:
            side = "before_last_user" if index < last_user else "after_last_user"
        counts[side]["with_reasoning" if carries else "without_reasoning"] += 1
    return {"protocol": protocol, "last_user_index": last_user, "counts": counts, "sequence": sequence}


def entry_label(entry, protocol=None):
    kind = entry["type"]
    role = entry.get("role")
    label = role if kind == "message" and role else kind
    if protocol == "responses" and kind == "message":
        return f"message({label})"
    if "reasoning_content_chars" in entry:
        return f"{label}[reasoning_content={entry['reasoning_content_chars']} chars, tool_calls={entry['tool_calls']}]"
    if "blocks" in entry:
        return label + "[" + ", ".join(entry_label(b) for b in entry["blocks"]) + "]"
    if "signature_chars" in entry:
        return f"{label}[{entry['chars']} chars, signature={entry['signature_chars']}]"
    if kind == "reasoning":
        fields = [f"{k[:-6]}={v}" for k, v in entry.items() if k.endswith("_chars")]
        return "reasoning[" + ", ".join(fields) + "]"
    return label


LAST_MAIN = object()


def read_request(records, seq):
    if seq is LAST_MAIN:
        candidates = (r for r in reversed(records) if r["meta"].get("purpose") == "main")
        label = "last main request"
    else:
        candidates = (r for r in reversed(records) if r["seq"] == seq)
        label = f"request #{seq}"
    record = next(candidates, None)
    text = record and request_text(record)
    if not text:
        raise ValueError(f"No recorded body for {label}")
    body = json.loads(text)
    if not isinstance(body, dict):
        raise ValueError(f"Invalid request body for {label}")
    return record, body


def cmd_requests(args):
    data_dir = resolve_data_dir(args.data_dir)
    target = Path(args.target).expanduser()
    rec_dir = target if target.is_dir() else data_dir / "diagnostics" / "request-records" / args.target
    if not rec_dir.is_dir():
        print(f"Error: request-records directory not found: {rec_dir}", file=sys.stderr)
        return 1

    records = load_request_records(rec_dir)
    compactions = sorted(rec_dir.glob("compaction-*.json"))

    if args.reasoning is not None:
        record, body = read_request(records, args.reasoning)
        replay = reasoning_report(body)
        replay.update(seq=record["seq"], attempt=record["meta"].get("attempt"))
        if args.json:
            print(json.dumps(replay, ensure_ascii=False))
        else:
            print(f"Request #{replay['seq']} | {replay['protocol']} | last user index={replay['last_user_index']}")
            for side, counts in replay["counts"].items():
                print(f"{side}: with_reasoning={counts['with_reasoning']} without_reasoning={counts['without_reasoning']}")
            labels = [entry_label(entry, replay["protocol"]) for entry in replay["sequence"]]
            for offset in range(0, len(labels), 6):
                print(f"{offset:4d}  " + " > ".join(labels[offset:offset + 6]))
        return 0

    if args.show_tools is not None:
        match, body = read_request(records, args.show_tools)
        tools = extract_tool_names(body)
        generation = body.get("generationConfig") or {}
        info = {
            "seq": match["seq"], "protocol": request_protocol(body),
            "model": body.get("model") or match["meta"].get("model"),
            "max_tokens": (body.get("max_tokens") or body.get("max_completion_tokens")
                           or body.get("max_output_tokens") or generation.get("maxOutputTokens")),
            "reasoning": (body.get("reasoning") or body.get("reasoning_effort")
                          or body.get("thinking") or generation.get("thinkingConfig")),
            "system_chars": len(extract_system_text(body)), "messages": len(request_history(body)), "tool_names": tools,
        }
        if args.json:
            print(json.dumps(info, ensure_ascii=False))
            return 0
        print(f"=== Request #{match['seq']} ({match['base']}, {info['protocol']}) ===")
        print(f"model={info['model']} | max_tokens={info['max_tokens']} | reasoning={info['reasoning']}")
        print(f"system_chars={info['system_chars']:,} | messages={info['messages']} | tools={len(tools)}")
        print("tool_names:", ", ".join(tools))
        return 0

    if args.prefix_diff is not None:
        seq_a, seq_b = args.prefix_diff
        _, body_a = read_request(records, seq_a)
        _, body_b = read_request(records, seq_b)
        protocols = [request_protocol(body) for body in (body_a, body_b)]
        sys_same = system_parts(body_a) == system_parts(body_b)
        tools_a = extract_tool_names(body_a)
        tools_b = extract_tool_names(body_b)
        tools_same = body_a.get("tools") == body_b.get("tools")
        # Compare actual wire items. A scalar Responses input counts as one
        # item but differs from an explicit user message containing that text.
        msgs_a, msgs_b = ([body["input"]] if isinstance(body.get("input"), str) else request_history(body)
                          for body in (body_a, body_b))
        first_diff = next((i for i, (a, b) in enumerate(zip(msgs_a, msgs_b)) if a != b), None)
        added = [t for t in tools_b if t not in tools_a]
        removed = [t for t in tools_a if t not in tools_b]
        if args.json:
            print(json.dumps({"sequences": [seq_a, seq_b], "protocols": protocols,
                              "system_identical": sys_same, "tools_identical": tools_same,
                              "added_tools": added, "removed_tools": removed,
                              "lengths": [len(msgs_a), len(msgs_b)], "first_different_item": first_diff,
                              "shared_items": min(len(msgs_a), len(msgs_b)) if first_diff is None else first_diff}))
            return 0
        print(f"=== Prefix Diff: #{seq_a} ({protocols[0]}) vs #{seq_b} ({protocols[1]}) ===")
        print(f"system identical: {sys_same}")
        print(f"tools identical:  {tools_same} (count {len(tools_a)} -> {len(tools_b)})")
        if tools_a != tools_b:
            print(f"  added tools:   {added}")
            print(f"  removed tools: {removed}")
        if first_diff is None:
            print(f"shared message prefix identical across all {min(len(msgs_a), len(msgs_b))} messages (len {len(msgs_a)} -> {len(msgs_b)})")
        else:
            print(f"FIRST MESSAGE DIVERGENCE at index {first_diff} (of {len(msgs_a)} -> {len(msgs_b)}):")
            for label, messages, protocol in zip("AB", (msgs_a, msgs_b), protocols):
                item = messages[first_diff]
                if protocol == "google-generative-ai":
                    item = {"role": item.get("role"), "parts": [google_part(p) for p in item.get("parts", [])]}
                print(f"  {label}[{first_diff}]: {json.dumps(item, ensure_ascii=False)[:240]}")
        return 0

    rows = []
    for r in records:
        m = r["meta"]
        dur_s = parse_iso_seconds(m.get("started_at"), m.get("ended_at"))
        rows.append(
            {
                "seq": r["seq"],
                "purpose": m.get("purpose"),
                "turn_id": m.get("turn_id"),
                "first_event_ms": (m.get("event_timing") or {}).get("first_event_ms"),
                "attempt": m.get("attempt"),
                "model": m.get("model"),
                "http_status": m.get("http_status"),
                "completed": m.get("stream_completed"),
                "duration_s": round(dur_s, 2) if dur_s is not None else None,
                "req_bytes": r["request_bytes"],
                "transport": m.get("transport"),
                "incremental": m.get("incremental"),
                "full_reason": m.get("full_reason"),
                "websocket_connection": m.get("websocket_connection"),
                "websocket_fallback": m.get("websocket_fallback"),
                "sends": [{k: send.get(k) for k in ("transport", "incremental", "bytes_sent",
                          "full_reason", "websocket_connection")} for send in (m.get("sends") or [])
                          if isinstance(send, dict)],
                "bytes_sent": m.get("bytes_sent"),
                "error": m.get("error") or m.get("recording_error"),
            }
        )

    if args.json:
        print(json.dumps({"dir": str(rec_dir), "requests": rows, "compactions": [c.name for c in compactions]}, ensure_ascii=False, indent=2))
        return 0

    print(f"=== Request Records: {rec_dir} ({len(rows)} attempts, {len(compactions)} compactions) ===")
    for row in rows:
        dur = f"{row['duration_s']:6.2f}s" if row["duration_s"] is not None else "    n/a"
        first = row["first_event_ms"]
        dur += f" (first {first / 1000:.2f}s)" if first is not None else ""
        err = f" ERR={row['error']}" if row["error"] else ""
        transport = row["transport"] or ""
        if transport == "websocket" and row["incremental"] is not None:
            transport += " delta" if row["incremental"] else " full"
            if row["full_reason"]:
                transport += f" ({row['full_reason']})"
        if row["bytes_sent"] is not None:
            transport += f" sent={row['bytes_sent']}B"
        ws = row["websocket_connection"] or {}
        if ws:
            transport += f" ws={str(ws.get('id'))[:8]} age={ws.get('age_ms')}ms"
            transport += " reused" if ws.get("reused") else f" open={ws.get('open_reason')}"
            previous = ws.get("previous") or {}
            if previous.get("idle_ms") is not None:
                transport += f" idle={previous['idle_ms']}ms"
            if previous.get("close_code") is not None:
                transport += f" close={previous['close_code']}"
        if row["websocket_fallback"]:
            transport += f" fallback={row['websocket_fallback']}"
        print(
            f"  #{row['seq']:04d} a{row['attempt']} | {str(row['purpose']):10s} | "
            f"HTTP {str(row['http_status']):>3s} | ok={str(row['completed']):5s} | "
            f"{dur} | {row['req_bytes']:8d}B {transport} | {row['model']}{err}"
        )
    if compactions:
        print("Compaction files:", ", ".join(c.name for c in compactions))
    return 0


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = parser.add_subparsers(dest="command", required=True)

    p_sess = sub.add_parser("session", help="Audit a session.db for timings, cache hit rate, tools, and shell patterns")
    p_sess.add_argument("target", help="Session ID or path to session.db")
    p_sess.add_argument("--data-dir", help="Override DEEPSEEK_CODE_DATA_DIR")
    scope = p_sess.add_mutually_exclusive_group()
    scope.add_argument("--last-turn", action="store_true", help="Only the last turn")
    scope.add_argument("--turn", metavar="ID", help="Only the turn with this ID or unique ID prefix")
    scope.add_argument("--since", metavar="TIME",
                       help="Only turns started at or after this ISO time (local time without an offset), e.g. after a restart")
    p_sess.add_argument("--top", type=int, default=10, help="Show top N slowest tool calls (default 10)")
    p_sess.add_argument("--show-messages", action="store_true", help="List user/assistant messages")
    p_sess.add_argument("--show-bash", type=int, default=0, help="Show last N Bash commands")
    p_sess.add_argument("--json", action="store_true", help="Emit JSON summary")
    p_sess.set_defaults(func=cmd_session)

    p_stream = sub.add_parser("stream", help="Inspect a stream-json run log (live or completed)")
    p_stream.add_argument("jsonl", help="Path to stream-json output file")
    p_stream.add_argument("--tail", type=int, default=15, help="Show last N tool calls (default 15)")
    p_stream.add_argument("--show-bash", action="store_true", help="List all Bash commands")
    p_stream.add_argument("--json", action="store_true", help="Emit JSON summary")
    p_stream.set_defaults(func=cmd_stream)

    p_req = sub.add_parser("requests", help="Inspect diagnostics/request-records for a session")
    p_req.add_argument("target", help="Session ID or path to request-records/<session> directory")
    p_req.add_argument("--data-dir", help="Override DEEPSEEK_CODE_DATA_DIR")
    mode = p_req.add_mutually_exclusive_group()
    mode.add_argument("--reasoning", nargs="?", const=LAST_MAIN, type=int, metavar="SEQ",
                      help="Show reasoning replay for SEQ (default: last main request)")
    mode.add_argument("--show-tools", type=int, metavar="SEQ", help="Show model/system/tools of request #SEQ")
    mode.add_argument("--prefix-diff", type=int, nargs=2, metavar=("A", "B"), help="Compare prompt prefix of requests #A and #B")
    p_req.add_argument("--json", action="store_true", help="Emit JSON summary")
    p_req.set_defaults(func=cmd_requests)

    args = parser.parse_args()
    try:
        return args.func(args)
    except (OSError, ValueError, sqlite3.Error) as exc:
        print(f"Error: {exc}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
