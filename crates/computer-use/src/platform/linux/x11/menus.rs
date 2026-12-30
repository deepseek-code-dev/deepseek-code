use super::*;
use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use x11rb::protocol::xproto::{CreateWindowAux, InputFocus, PropMode, WindowClass};
use x11rb::wrapper::ConnectionExt as _;

// Run only under a fresh, private xvfb-run without a window manager.
const GTK: &str = r#"
import gi
gi.require_version('Gtk', '3.0')
from gi.repository import Gtk, GLib
GLib.set_prgname('fixture')
menu = Gtk.Menu()
sub = Gtk.Menu()
def item(parent, name):
    i = Gtk.MenuItem.new_with_mnemonic(name)
    parent.append(i)
    return i
def selected(i):
    print('selected', flush=True)
    Gtk.main_quit()
item(menu, '_Choose item').connect('activate', selected)
item(menu, '_More').set_submenu(sub)
item(sub, '_Nested item').connect('activate', selected)
menu.show_all()
menu.popup(None,None,None,None,0,0)
def ready():
    print('ready', flush=True)
    return False
GLib.timeout_add(350,ready)
GLib.timeout_add_seconds(10,Gtk.main_quit)
Gtk.main()
"#;

#[tokio::test]
#[ignore = "requires a private blank Xvfb and Python GTK3"]
async fn gtk_menu_input() {
    let display = std::env::var("CUA_PRIVATE_XVFB").unwrap();
    assert_eq!(display, std::env::var("DISPLAY").unwrap());
    assert!(display.strip_prefix(':').unwrap().parse::<u32>().unwrap() >= 99);
    let connect = || X11::connect(display.clone()).unwrap();
    let host = connect();
    let conn = &host.conn;
    assert!(conn
        .query_tree(host.root)
        .unwrap()
        .reply()
        .unwrap()
        .children
        .is_empty());
    conn.change_property32(
        PropMode::REPLACE,
        host.root,
        host.atom(b"_NET_CLIENT_LIST").unwrap(),
        AtomEnum::WINDOW,
        &[],
    )
    .unwrap()
    .check()
    .unwrap();
    for nested in [false, true] {
        let mut child = Command::new("python3")
            .args(["-I", "-c", GTK])
            .env("GDK_BACKEND", "x11")
            .env("NO_AT_BRIDGE", "1")
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let pid = child.id().to_string();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        assert_eq!(lines.next().unwrap().unwrap(), "ready");
        let win = host.resolve_x11_window(&pid, None).unwrap();
        let id = &win.summary.window_id;
        assert!(win.menu && win.summary.title.starts_with("[Menu]"));
        assert!(host
            .input_feedback("click", &pid)
            .note
            .unwrap()
            .contains(id));
        let shot = CaptureCache::default()
            .capture(display.clone(), win.clone())
            .await
            .unwrap();
        assert_eq!(shot.width as i32, win.summary.bounds.width);
        let click = |app: &str, button| {
            connect().pointer(
                app,
                Some(id),
                Some(win.summary.bounds),
                PointerAction::Buttons(
                    Some((shot.width as i32 / 2, shot.height as i32 / 4)),
                    button,
                    1,
                ),
            )
        };
        assert!(connect().type_secret(&win, "fixture").is_err());
        assert!(connect().press_key(&pid, Some(id), "Ctrl+A").is_err());
        assert!(click("different-app", 1).is_err());
        if nested {
            for key in ["End", "Right"] {
                connect().press_key(&pid, Some(id), key).unwrap();
                std::thread::sleep(Duration::from_millis(180));
            }
            let windows = host.list_x11_windows().unwrap();
            assert_eq!(windows.len(), 2, "{windows:?}");
            let sub = &windows[0].summary.window_id;
            assert_ne!(sub, id);
            assert!(click(&pid, 1).is_err());
            for key in ["Home", "Enter"] {
                connect().press_key(&pid, Some(sub), key).unwrap();
            }
        } else {
            let cover = conn.generate_id().unwrap();
            let b = win.summary.bounds;
            conn.create_window(
                0,
                cover,
                host.root,
                b.x as i16,
                b.y as i16,
                shot.width as u16,
                shot.height as u16,
                0,
                WindowClass::INPUT_OUTPUT,
                0,
                &CreateWindowAux::new().override_redirect(1),
            )
            .unwrap()
            .check()
            .unwrap();
            conn.map_window(cover).unwrap().check().unwrap();
            assert!(matches!(click(&pid, 1), Err(CuaError::SafetyDenied(_))));
            assert!(connect().press_key(&pid, Some(id), "Enter").is_err());
            // A separate client owns this popup, while GTK holds the grabs.
            conn.change_property32(
                PropMode::REPLACE,
                cover,
                host.atom(b"_NET_WM_PID").unwrap(),
                AtomEnum::CARDINAL,
                &[child.id()],
            )
            .unwrap();
            conn.change_property32(
                PropMode::REPLACE,
                cover,
                host.atom(b"_NET_WM_WINDOW_TYPE").unwrap(),
                AtomEnum::ATOM,
                &[host.atom(b"_NET_WM_WINDOW_TYPE_COMBO").unwrap()],
            )
            .unwrap()
            .check()
            .unwrap();
            assert_eq!(
                host.menu_info(cover).unwrap().unwrap().summary.pid,
                std::process::id()
            );
            assert!(host
                .resolve_x11_window(&pid, Some(&format!("{display}/{pid}/0x{cover:x}")))
                .is_err());
            conn.change_property8(
                PropMode::REPLACE,
                cover,
                AtomEnum::WM_CLASS,
                AtomEnum::STRING,
                b"keepassxc\0KeePassXC\0",
            )
            .unwrap()
            .check()
            .unwrap();
            assert!(host.menu_info(cover).unwrap().is_none());
            assert!(click(&pid, 1).is_err());
            conn.destroy_window(cover).unwrap().check().unwrap();
            click(&pid, 5).unwrap();
            click(&pid, 1).unwrap();
        }
        assert_eq!(lines.next().unwrap().unwrap(), "selected");
        assert!(child.wait().unwrap().success());
        assert!(host.list_x11_windows().unwrap().is_empty());
    }

    // No menu: a grab on another connection must still block an otherwise
    // focused, uncovered ordinary target (including secure keyboard input).
    let other = connect();
    let app = std::process::id().to_string();
    let win = conn.generate_id().unwrap();
    conn.create_window(
        0,
        win,
        host.root,
        0,
        0,
        250,
        200,
        0,
        WindowClass::INPUT_OUTPUT,
        0,
        &CreateWindowAux::new(),
    )
    .unwrap();
    conn.change_property32(
        PropMode::REPLACE,
        win,
        host.atom(b"_NET_WM_PID").unwrap(),
        AtomEnum::CARDINAL,
        &[std::process::id()],
    )
    .unwrap();
    for key in [b"_NET_CLIENT_LIST".as_slice(), b"_NET_ACTIVE_WINDOW"] {
        conn.change_property32(
            PropMode::REPLACE,
            host.root,
            host.atom(key).unwrap(),
            AtomEnum::WINDOW,
            &[win],
        )
        .unwrap();
    }
    conn.map_window(win).unwrap();
    conn.set_input_focus(InputFocus::PARENT, win, 0u32)
        .unwrap()
        .check()
        .unwrap();
    let target = host.resolve_x11_window(&app, None).unwrap();
    assert!(host.foreground(&target).unwrap());
    let mode = GrabMode::ASYNC;
    assert_eq!(
        other
            .conn
            .grab_pointer(
                false,
                host.root,
                EventMask::NO_EVENT,
                mode,
                mode,
                0u32,
                0u32,
                0u32
            )
            .unwrap()
            .reply()
            .unwrap()
            .status,
        GrabStatus::SUCCESS
    );
    assert_eq!(
        other
            .conn
            .grab_keyboard(false, host.root, 0u32, mode, mode)
            .unwrap()
            .reply()
            .unwrap()
            .status,
        GrabStatus::SUCCESS
    );
    assert!(connect()
        .pointer(&app, None, None, PointerAction::Buttons(None, 1, 1))
        .unwrap_err()
        .to_string()
        .contains("pointer is grabbed"));
    assert!(connect()
        .press_key(&app, None, "Enter")
        .unwrap_err()
        .to_string()
        .contains("holds the keyboard"));
    assert!(connect().type_secret(&target, "fixture").is_err());
}
