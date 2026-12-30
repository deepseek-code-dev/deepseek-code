"""/usr/bin/python3 -I crates/runtime/tests/fixtures/cua_submit.py RUNTIME_LIB_TEST_BINARY"""
import os
from pathlib import Path
import subprocess as sp
import sys
import tempfile
import time


def fixture(case, marker):
    import gi
    gi.require_version('Gtk', '3.0')
    from gi.repository import Gtk, Gdk, GdkX11
    window = Gtk.Window(title='CUA submit fixture')
    box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL)
    window.add(box)
    field, other = Gtk.Entry(), Gtk.Entry()
    field.set_visibility(case == 'visible')
    other.set_visibility(False)
    box.add(field)
    box.add(other)
    count = 0

    def record(*_):
        text = field.get_text()
        status = 'empty' if not text else 'filled' if text == 'Fixture42' else 'partial'
        if text and case == 'changed' and status == 'filled':
            other.grab_focus()
        tmp = marker.with_suffix('.new')
        tmp.write_text(f'{status}:{count}')
        tmp.replace(marker)

    def pressed(_, event):
        nonlocal count
        if event.keyval in (Gdk.KEY_Return, Gdk.KEY_KP_Enter):
            count += 1
            record()

    field.connect('changed', record)
    window.connect('key-press-event', pressed)
    field.grab_focus()
    window.show_all()
    record()
    print(hex(window.get_window().get_xid()), flush=True)
    Gtk.main()


def run(binary):
    import dbus
    bus = dbus.SessionBus().get_object('org.a11y.Bus', '/org/a11y/bus')
    os.environ['AT_SPI_BUS_ADDRESS'] = str(dbus.Interface(bus, 'org.a11y.Bus').GetAddress())
    os.environ['CUA_PRIVATE_XVFB'] = os.environ['DISPLAY']
    wm = sp.Popen(['xfwm4', '--compositor=off'])
    try:
        time.sleep(.6)
        assert wm.poll() is None
        for case, expected in [('submit', 'filled:1'), ('changed', 'filled:0'),
                               ('visible', 'empty:0'), ('unknown', 'filled:0'), ('default', 'filled:0')]:
            marker = Path.home() / case
            env = dict(os.environ, CUA_FIXTURE_MARKER=str(marker), CUA_FIXTURE_CASE=case)
            child = sp.Popen([sys.executable, '-I', __file__, 'gtk'], stdout=sp.PIPE, text=True,
                             env=dict(env, NO_AT_BRIDGE='1' if case == 'unknown' else '0'))
            try:
                xid = child.stdout.readline().strip()
                assert xid.startswith('0x')
                time.sleep(.4)
                sp.run([binary, '--ignored', 'native_submit_provider_loop', '--nocapture'],
                       env=dict(env, CUA_FIXTURE_PID=str(child.pid), CUA_FIXTURE_XID=xid),
                       timeout=40, check=True)
                time.sleep(.15)
                assert marker.read_text() == expected, (case, marker.read_text())
            finally:
                child.terminate()
                child.wait()
    finally:
        wm.terminate()
        wm.wait()


if sys.argv[1] in ('gtk', 'inner'):
    assert int(os.environ['DISPLAY'][1:]) >= 99
    if sys.argv[1] == 'gtk':
        fixture(os.environ['CUA_FIXTURE_CASE'], Path(os.environ['CUA_FIXTURE_MARKER']))
    else:
        run(sys.argv[2])
else:
    with tempfile.TemporaryDirectory(dir='temp') as tmp:
        home = str(Path(tmp).resolve())
        env = dict(PATH='/usr/bin:/bin', HOME=home, TMPDIR=home, XDG_RUNTIME_DIR=home,
                   DEEPSEEK_CODE_DATA_DIR=home + '/data', GTK_A11Y='atspi', GDK_BACKEND='x11',
                   ACCESSIBILITY_ENABLED='1', GIO_USE_VFS='local', RUST_MIN_STACK='16777216')
        sys.exit(sp.call(['xvfb-run', '-a', '-s', '-screen 0 1024x768x24 -nolisten tcp',
                          'dbus-run-session', '--', sys.executable, '-I', __file__, 'inner',
                          str(Path(sys.argv[1]).resolve())], env=env))
