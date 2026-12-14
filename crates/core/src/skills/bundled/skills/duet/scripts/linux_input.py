"""One bounded, directed paste into an already focused Duet entry. Never submit."""

import hashlib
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


class Pending(Refusal):
    """Only a still-empty entry or a not-yet-ready Send may settle."""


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


def title_node(node, role, ancestry, headers):
    # Do not promote a transcript string, sidebar link or a heading's AX mirror.
    if role not in ("heading", "label", "static"):
        return False
    if ancestry & {"link", "heading", "navigation", "list", "list item", "log",
                   "article", "paragraph", "push button", "button", "entry"}:
        return False
    header = role == "heading" or "title bar" in ancestry or headers
    return header and node.get_name() == "Claude Duet" and {S.VISIBLE, S.SHOWING} <= states(node)


def composer(frame, expected, window=(), pin=None):
    entries, buttons, titles = [], [], []
    roles, headers = {}, set()
    for node, parents in walk(frame):
        role = node.get_role_name()
        roles[node.path] = role
        if role in ("landmark", "section", "panel"):
            attrs = node.get_attributes()
            if attrs.get("tag") == "header" or attrs.get("xml-roles") == "banner":
                headers.add(node.path)
        if role in ("entry", "text") and node.get_name() == "Message Claude Duet":
            entries.append((node, parents))
        elif role in ("heading", "label", "static"):
            if title_node(node, role, {roles[p.path] for p in parents},
                          any(p.path in headers for p in parents)):
                titles.append(parents)
        elif role in ("push button", "button"):
            name = node.get_name()
            require(not re.match(r"^(stop|cancel generation|remove|uploading)\b", name, re.I),
                    "busy or attachment")
            if name == "Send":
                buttons.append((node, parents))
    entry, parents = unique(entries)
    title_parents = unique(titles)
    # Anchor at the editor, never search upwards for a panel containing a Send.
    require(parents and parents[-1].get_role_name() in
            ("panel", "section", "grouping", "form", "filler", "tool bar"), "no local composer")
    group = parents[-1]
    require(all(p.path != group.path for p in title_parents), "unscoped composer")
    bad = {S.BUSY, S.DEFUNCT, S.STALE}
    require(not any(states(p) & bad for p in parents), "busy or stale")
    flags = states(entry)
    require({S.VISIBLE, S.SHOWING, S.ENABLED, S.SENSITIVE, S.EDITABLE, S.FOCUSED} <= flags
            and not flags & (bad | {S.READ_ONLY}), "unsafe entry")
    interfaces = set(entry.get_interfaces())
    require("Text" in interfaces, "no Text")
    kind = "setter" if "EditableText" in interfaces else "paste"
    require(kind == "setter" or "Action" in interfaces, "unsupported entry")
    # Preserve identity across separate check/paste/verify processes without
    # printing native identifiers. The replaceable end control is NOT identity.
    identity = (window, frame.app.bus_name, frame.path, group.path, entry.path, kind)
    stamp = hashlib.sha256(repr(identity).encode()).hexdigest()
    require(pin is None or pin == stamp, "composer changed")

    ready = False
    if buttons:
        send, lineage = unique(buttons)
        local = lineage[len(parents):]
        require(len(lineage) >= len(parents) and lineage[len(parents) - 1].path == group.path
                and (not local or (len(local) == 1 and local[0].get_role_name() == "tool bar")),
                "unrelated Send")
        require(not any(states(p) & bad for p in local), "stale control group")
        flags = states(send)
        actions = ("press",) if kind == "paste" else ("press", "click", "activate")
        require(not flags & bad and {S.VISIBLE, S.SHOWING} <= flags
                and send.get_action_name(0) in actions, "unexpected Send")
        ready = {S.ENABLED, S.SENSITIVE} <= flags
    count = entry.get_character_count()
    if not expected:
        require(count == 0 and entry.get_text(0, -1) == "", "draft present")
    else:
        text = entry.get_text(0, -1)
        if count == 0 and text == "":
            raise Pending("entry still empty")
        require(count > 0 and text == expected, "readback mismatch")
        if not ready:
            raise Pending("Send missing or disabled")
    return stamp, kind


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


def run(mode, pid, xid, data, pin=None):
    require(mode in ("check", "paste", "verify") and pid > 0 and xid > 1, "invalid invocation")
    body = data.decode("utf-8")
    if mode != "check":
        require(body.strip() and "\0" not in body and len(data) <= 65536, "invalid body")
        require(pin and re.fullmatch(r"[0-9a-f]{64}", pin), "missing check identity")
    require(re.fullmatch(r":\d+(?:\.\d+)?", os.getenv("DISPLAY", "")) and
            os.getenv("XDG_SESSION_TYPE", "x11") == "x11", "local X11 required")
    d = display.Display()
    try:
        require(d.has_extension(res.extname), "XRes required")
        win = d.create_resource_object("window", xid)

        def inspect(expected):
            frame = frame_for(d, win, pid)
            try:
                return composer(frame, expected, (pid, xid), pin)
            finally:
                foreground(d, win, pid)

        if mode == "check":
            stamp, kind = inspect("")
            return f"{kind} {stamp}"
        if mode == "paste":
            def recheck():
                require(inspect("")[-1] == "paste", "EditableText present")

            paste(d, win, pid, data, recheck)
        deadline = time.monotonic() + 2
        while True:
            try:
                inspect(body)
                return "matched; not submitted"
            except Pending:
                if time.monotonic() >= deadline:
                    raise
                time.sleep(0.1)  # Read-only: never repeat delivery.
    finally:
        d.close()


if __name__ == "__main__":
    try:
        signal.alarm(60)
        mode, pid, xid, *pins = sys.argv[1:]
        require(len(pins) == (0 if mode == "check" else 1), "invalid arguments")
        data = b"" if mode == "check" else sys.stdin.buffer.read(65537)
        signal.alarm(15)
        print(run(mode, int(pid), int(xid, 0), data, pins[0] if pins else None))
    except Refusal as exc:
        sys.exit(f"Stopped; not submitted: {exc}")
    except Exception:
        sys.exit("Stopped; not submitted: cannot verify input or environment")
