"""One bounded, directed paste into an already focused Duet entry. Never submit."""

import os
import re
import select
import signal
import sys
import time
from contextlib import contextmanager

import gi
from Xlib import X, XK, Xatom, display
from Xlib.ext import res
from Xlib.protocol import event

gi.require_version("Atspi", "2.0")
from gi.repository import Atspi

S = Atspi.StateType


class Refusal(Exception):
    pass


def require(ok, reason):
    if not ok:
        raise Refusal(reason)


def unique(items):
    values = list(items)
    require(len(values) == 1, "missing or ambiguous target")
    return values[0]


def children(node):
    count = node.get_child_count()
    require(0 <= count <= 4096, "invalid tree")
    for i in range(count):
        child = node.get_child_at_index(i)
        require(child is not None, "incomplete tree")
        yield child


def states(node):
    return set(node.get_state_set().get_states())


def owner(d, win, pid):
    spec = {"client": win.id, "mask": res.LocalClientPIDMask}
    record = unique(d.res_query_client_ids([spec]).ids)
    require(record.spec.mask == res.LocalClientPIDMask and list(record.value) == [pid],
            "XRes owner mismatch")


def foreground(d, win, pid):
    owner(d, win, pid)
    active = d.screen().root.get_full_property(d.intern_atom("_NET_ACTIVE_WINDOW"), Xatom.WINDOW)
    require(active and list(active.value) == [win.id] and d.get_input_focus().focus == win
            and win.get_attributes().map_state == X.IsViewable, "not foreground")


def frame_for(d, win, pid):
    foreground(d, win, pid)
    app = unique(a for a in children(Atspi.get_desktop(0)) if a.get_process_id() == pid)
    # Discard stale data, but keep libatspi's child cache usable during a walk.
    app.clear_cache()
    title = win.get_full_property(d.intern_atom("_NET_WM_NAME"), d.intern_atom("UTF8_STRING"))
    require(title and title.value, "no window title")
    pos = d.screen().root.translate_coords(win, 0, 0)
    size = win.get_geometry()
    matches = []
    for frame in children(app):
        require(frame.app.bus_name == app.app.bus_name, "foreign frame")
        frame.clear_cache()
        flags = states(frame)
        if not {S.VISIBLE, S.SHOWING} <= flags:
            require(S.ACTIVE not in flags, "conflicting frames")
            continue
        rect = frame.get_extents(Atspi.CoordType.SCREEN)
        same = (rect.x, rect.y, rect.width, rect.height) == (pos.x, pos.y, size.width, size.height)
        require(same == (S.ACTIVE in flags), "ambiguous frame")
        if same:
            require(frame.get_name() == title.value.decode("utf-8"), "title changed")
            matches.append(frame)
    return unique(matches)


def walk(frame):
    stack = [(frame, ())]
    seen = set()
    while stack:
        node, parents = stack.pop()
        require(node.app.bus_name == frame.app.bus_name and node.path not in seen
                and len(seen) < 4096, "foreign or incomplete tree")
        seen.add(node.path)
        node.clear_cache()
        yield node, parents
        stack.extend((child, parents + (node,)) for child in reversed(list(children(node))))


def composer(frame, expected):
    entries, buttons, titles = [], [], []
    for node, parents in walk(frame):
        role = node.get_role_name()
        if role not in ("entry", "text", "heading", "label", "static", "push button", "button"):
            continue
        name = node.get_name()
        if name == "Message Claude Duet" and role in ("entry", "text"):
            entries.append((node, parents))
        elif name == "Claude Duet" and not any(p.get_role_name() == "link" for p in parents):
            titles.append(node)
        elif role in ("push button", "button"):
            require(not re.match(r"^(stop|cancel generation|remove|uploading)\b", name, re.I),
                    "busy or attachment")
            if name == "Send":
                buttons.append((node, parents))
    entry, parents = unique(entries)
    send, lineage = unique(buttons)
    require(any({S.SHOWING, S.VISIBLE} <= states(t) for t in titles), "missing title")
    common = [p for p, q in zip(parents, lineage) if p.path == q.path]
    require(common and common[-1].get_role_name() not in
            ("frame", "window", "document web", "application", "landmark"), "unrelated Send")
    require(not any(states(p) & {S.BUSY, S.DEFUNCT, S.STALE} for p in parents + lineage),
            "busy or stale")
    flags = states(entry)
    require({S.VISIBLE, S.SHOWING, S.ENABLED, S.SENSITIVE, S.EDITABLE, S.FOCUSED} <= flags
            and not flags & {S.BUSY, S.READ_ONLY, S.DEFUNCT, S.STALE}, "unsafe entry")
    require(send.get_action_name(0) in ("press", "click", "activate")
            and {S.SHOWING, S.VISIBLE} <= states(send),
            "unexpected Send")
    if expected:
        require({S.ENABLED, S.SENSITIVE} <= states(send), "Send unavailable")
    interfaces = set(entry.get_interfaces())
    require("Text" in interfaces, "no Text")
    kind = "setter" if "EditableText" in interfaces else "paste"
    require(kind == "setter" or ("Action" in interfaces and send.get_action_name(0) == "press"),
            "unsupported entry")
    count = entry.get_character_count()
    require((count > 0 if expected else count == 0) and entry.get_text(0, -1) == expected,
            "draft or readback mismatch")
    return (frame.app.bus_name, frame.path, entry.path, send.path, kind)


@contextmanager
def atomic_x(d):
    # Only short X requests here. Never wait for AT-SPI or another X client.
    d.grab_server()
    try:
        yield
    finally:
        d.ungrab_server()
        d.flush()


def paste(d, win, pid, data, recheck):
    root = d.screen().root
    clipboard, targets, utf8, plain = map(d.intern_atom, (
        "CLIPBOARD", "TARGETS", "UTF8_STRING", "text/plain;charset=utf-8"))
    key = d.keysym_to_keycode(XK.XK_v)
    require(key and d.keycode_to_keysym(key, 0) == XK.XK_v, "unavailable paste key")
    holder = root.create_window(0, 0, 1, 1, 0, X.CopyFromParent)
    try:
        recheck()
        with atomic_x(d):
            foreground(d, win, pid)
            require(d.get_selection_owner(clipboard) == X.NONE, "clipboard occupied")
            holder.set_selection_owner(clipboard, X.CurrentTime)
            require(d.get_selection_owner(clipboard) == holder, "cannot own selection")
            for kind in (event.KeyPress, event.KeyRelease):
                win.send_event(kind(time=X.CurrentTime, root=root, window=win, child=X.NONE,
                                    root_x=0, root_y=0, event_x=0, event_y=0, same_screen=1,
                                    state=X.ControlMask, detail=key), propagate=False)
        deadline = time.monotonic() + 4
        while True:
            left = deadline - time.monotonic()
            require(left > 0 and (d.pending_events() or select.select([d], [], [], left)[0]),
                    "selection timed out")
            req = d.next_event()
            require(req.type == X.SelectionRequest and not req.send_event and req.owner == holder
                    and req.selection == clipboard and req.property != X.NONE, "unexpected request")
            try:
                owner(d, req.requestor, pid)
            except Refusal:
                # X servers and clipboard observers can probe TARGETS as soon
                # as ownership changes. Do not even send them metadata.
                if req.target == targets:
                    continue
                raise
            text = req.target in (utf8, plain)
            if text:
                recheck()
            with atomic_x(d):
                foreground(d, win, pid)
                owner(d, req.requestor, pid)
                require(d.get_selection_owner(clipboard) == holder and time.monotonic() < deadline,
                        "selection lost or expired")
                if text:
                    req.requestor.change_property(req.property, req.target, 8, data)
                elif req.target == targets:
                    req.requestor.change_property(req.property, Xatom.ATOM, 32, [targets, utf8, plain])
                req.requestor.send_event(event.SelectionNotify(
                    time=req.time, requestor=req.requestor, selection=clipboard, target=req.target,
                    property=req.property if text or req.target == targets else X.NONE))
            if text:
                return  # Never service a second request for the body.
    finally:
        # Destroy only our window; the server drops its selection iff still owned.
        holder.destroy()
        d.sync()


def run(mode, pid, xid, data):
    require(mode in ("check", "paste", "verify") and pid > 0 and xid > 1, "invalid invocation")
    body = data.decode("utf-8")
    if mode != "check":
        require(body.strip() and "\0" not in body and len(data) <= 65536, "invalid body")
    require(re.fullmatch(r":\d+(?:\.\d+)?", os.getenv("DISPLAY", "")) and
            os.getenv("XDG_SESSION_TYPE", "x11") == "x11", "local X11 required")
    d = display.Display()
    try:
        require(d.has_extension(res.extname), "XRes required")
        win = d.create_resource_object("window", xid)

        def inspect(expected):
            result = composer(frame_for(d, win, pid), expected)
            foreground(d, win, pid)
            return result

        identity = inspect(body if mode == "verify" else "")
        if mode == "check":
            return identity[-1]
        if mode == "paste":
            require(identity[-1] == "paste", "EditableText present")

            def recheck():
                require(inspect("") == identity, "composer changed")

            paste(d, win, pid, data, recheck)
            require(inspect(body) == identity, "composer changed")
        return "matched; not submitted"
    finally:
        d.close()


if __name__ == "__main__":
    try:
        signal.alarm(60)
        mode, pid, xid = sys.argv[1:]
        data = b"" if mode == "check" else sys.stdin.buffer.read(65537)
        signal.alarm(15)
        print(run(mode, int(pid), int(xid, 0), data))
    except Refusal as exc:
        sys.exit(f"Stopped; not submitted: {exc}")
    except Exception:
        sys.exit("Stopped; not submitted: cannot verify input or environment")
