"""Run cua_linux_x11's ignored test in a disposable, networkless desktop.

Usage: /usr/bin/python3 -I crates/runtime/tests/fixtures/cua_linux_x11.py TEST_BINARY [--chrome]
Requires user namespaces, Xtigervnc, xfwm4, xauth, xprop, dbus-python and PyGObject/GTK3.
"""
import os
from pathlib import Path
import secrets
import shutil
import subprocess as sp
import sys
import tempfile
import time


def launch(binary, chrome):
    out = Path.cwd() / 'temp' / 'cua-x11-check'
    out.mkdir(mode=0o700, parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=out) as tmp:
        home = Path(tmp)
        number = 200 + secrets.randbelow(600)
        display, second = f':{number}', f':{number+1}'
        auth = home / 'auth'
        auth.touch(mode=0o600)
        env = dict(HOME=tmp, TMPDIR=tmp, XDG_RUNTIME_DIR=tmp, PATH='/usr/bin:/bin',
                   LANG='C.UTF-8', DISPLAY=display, XAUTHORITY=str(auth), GDK_BACKEND='x11',
                   DEEPSEEK_CODE_DATA_DIR=tmp + '/data', GSETTINGS_BACKEND='memory',
                   DBUS_SYSTEM_BUS_ADDRESS='unix:path=' + tmp + '/absent', GIO_USE_VFS='local',
                   GTK_MODULES='gail:atk-bridge', ACCESSIBILITY_ENABLED='1', GTK_A11Y='atspi',
                   RUST_MIN_STACK='16777216', CUA_ISOLATED='1', CUA_SECOND=second)
        for screen in [display, second]:
            assert not Path('/tmp/.X11-unix/X' + screen[1:]).exists()
            sp.run(['xauth', '-q'], input=f'add {screen} . {secrets.token_hex(16)}\n',
                   text=True, check=True, env=env)
        # Keep the distribution's normal session policy, but only activate the
        # two services required here. Never launch the desktop portal/keyring.
        services = home / 'services'
        services.mkdir()
        for name in ['org.a11y.Bus.service', 'org.xfce.Xfconf.service']:
            shutil.copyfile(Path('/usr/share/dbus-1/services') / name, services / name)
        config = home / 'session.conf'
        template = Path('/usr/share/dbus-1/session.conf').read_text()
        template = template.replace('<standard_session_servicedirs />', '<standard_session_servicedirs/>')
        assert '<standard_session_servicedirs/>' in template
        config.write_text(template.replace('<standard_session_servicedirs/>',
                                           f'<servicedir>{services}</servicedir>'))
        return sp.call(['unshare', '-U', '--map-current-user', '-n', '-p', '-f', '--kill-child',
                        '--mount-proc', 'dbus-run-session', '--config-file=' + str(config), '--',
                        sys.executable, '-I', '-u', __file__, 'inner', str(Path(binary).resolve()),
                        *chrome], env=env)


def gtk(names):
    import gi
    gi.require_version('Gtk', '3.0')
    gi.require_version('Gdk', '3.0')
    gi.require_version('Atk', '1.0')
    from gi.repository import Atk, Gdk, Gtk, GLib
    windows = []
    fields = {}
    secrets_ = {}
    for i, name in enumerate(names):
        w = Gtk.Window(title=name)
        windows.append(w)
        w.set_wmclass('cua-instance', 'CuaFixture')
        w.move(30 + 430 * i, 450 if name == 'Other' else 60)
        w.set_default_size(330 + i * 30, 205)
        box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL)
        button = Gtk.Button(label='Press-' + name)

        def record(control, label=name):
            control.set_label('Confirmed-' + label)
            with open('events', 'a') as events:
                print(label, file=events)

        button.connect('clicked', record)
        box.pack_start(button, True, True, 0)
        entry = Gtk.Entry()
        fields[name] = entry
        entry.set_text('Initial' + name)
        entry.get_accessible().set_name('FixtureText' + name)
        box.pack_start(Gtk.Label(label='FixtureText' + name), False, False, 0)
        box.pack_start(entry, False, False, 0)
        secret = Gtk.Entry(visibility=False)
        secret.get_accessible().set_role(Atk.Role.PASSWORD_TEXT)
        secrets_[name] = secret
        box.pack_start(secret, False, False, 0)
        w.add(box)
        w.show_all()
        if name == 'Other':
            w.get_accessible().set_name('Unrelated')

    def read_fields():
        if not Path('read-fields').exists():
            return True
        for name, entry in fields.items():
            Path('value-' + name).write_text(entry.get_text())
            Path('secret-' + name).write_text(secrets_[name].get_text())
        return False

    GLib.timeout_add(50, read_fields)

    def respond():
        if Path('hold').exists():
            Path('hold').unlink()
            Gtk.Clipboard.get(Gdk.SELECTION_CLIPBOARD).set_text('KeepMe', -1)
            Path('held').touch()
        if Path('release').exists():
            Path('release').unlink()
            clipboard = Gtk.Clipboard.get(Gdk.SELECTION_CLIPBOARD)
            assert clipboard.wait_for_text() == 'KeepMe'
            clipboard.clear()
            Path('released').touch()
        if Path('present').exists():
            Path('present').unlink()
            windows[1].present()
        if Path('remap').exists():
            Path('remap').unlink()
            windows[1].hide()
            windows[1].show()
            windows[1].present()
            Path('remapped').touch()
        if Path('resize').exists():
            Path('resize').unlink()
            windows[1].resize(420, 205)
        if Path('overlay').exists():
            popup = Gtk.Window(type=Gtk.WindowType.POPUP)
            windows.append(popup)
            popup.move(460, 60)
            popup.set_default_size(355, 160)
            style = Gtk.CssProvider()
            style.load_from_data(b'window { background: #ff0000; }')
            popup.get_style_context().add_provider(style, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION)
            popup.show_all()
            Path('covered').touch()
            return False
        return True

    if 'Beta' in names:
        GLib.timeout_add(25, respond)
    Gtk.main()


def wait_for(check):
    for _ in range(100):
        try:
            if check():
                return
        except sp.CalledProcessError:
            pass
        time.sleep(.08)
    raise RuntimeError('fixture not ready')


def prop(*args, env=None):
    return sp.check_output(['xprop', *args], env=env, text=True, stderr=sp.DEVNULL).strip()


def chrome_controls(ax, app, pid, marker, after):
    """Independent AT-SPI readback of the labelled fixture controls."""
    import dbus
    acc = 'org.a11y.atspi.Accessible'
    button = 'ClickedBlue' if after and marker == 'Blue' else 'Offline' + marker
    field = 'FixtureText' + marker
    pending = list(dbus.Interface(app, acc).GetChildren())
    seen = set()
    actions, values, pasted, inserted = [], [], [], []
    writable = False
    while pending:
        owner, path = pending.pop()
        if owner != app.bus_name or path in seen:
            continue
        seen.add(path)
        obj = ax.get_object(owner, path, introspect=False)
        node = dbus.Interface(obj, acc)
        name = dbus.Interface(obj, 'org.freedesktop.DBus.Properties').Get(acc, 'Name')
        if name == button and node.GetRoleName() == 'push button':
            interface = 'org.a11y.atspi.Action'
            act = dbus.Interface(obj, interface)
            count = dbus.Interface(obj, 'org.freedesktop.DBus.Properties').Get(interface, 'NActions')
            names = [str(act.GetName(dbus.Int32(i))) for i in range(count)]
            print('direct GetName', button, names)
            actions.append(names)
        if name == field and node.GetState()[0] & (1 << 7):
            writable = 'org.a11y.atspi.EditableText' in node.GetInterfaces()
            text = dbus.Interface(obj, 'org.a11y.atspi.Text')
            values.append(str(text.GetText(dbus.Int32(0), dbus.Int32(-1))))
        if name == 'Paste' + marker and node.GetState()[0] & (1 << 7):
            text = dbus.Interface(obj, 'org.a11y.atspi.Text')
            pasted.append(str(text.GetText(dbus.Int32(0), dbus.Int32(-1))))
        if name == 'Insert' + marker and node.GetState()[0] & (1 << 7):
            text = dbus.Interface(obj, 'org.a11y.atspi.Text')
            inserted.append(str(text.GetText(dbus.Int32(0), dbus.Int32(-1))))
        pending.extend(node.GetChildren())
    print('direct AX', 'after' if after else 'before', pid, button, field, values, 'EditableText', writable)
    assert len(actions) == 1 and actions[0] and all(actions[0]), actions
    assert values == ['BlueTest42' if after and writable and marker == 'Blue' else 'Initial' + marker], values
    assert pasted == ['测试\nLine 2' if after and not writable and marker == 'Blue' else ''], pasted
    assert inserted == ['中文🌏\nLine 2' if after and not writable and marker == 'Blue' else ''], inserted
    print('independent paste and insert readback', marker, repr(pasted[0]), repr(inserted[0]))
    return actions[0], writable


def probe_ax(expected, browsers, after=False):
    import dbus
    bus = dbus.SessionBus().get_object('org.a11y.Bus', '/org/a11y/bus')
    ax = dbus.bus.BusConnection(dbus.Interface(bus, 'org.a11y.Bus').GetAddress())
    db = dbus.Interface(ax.get_object('org.freedesktop.DBus', '/org/freedesktop/DBus'), 'org.freedesktop.DBus')
    root = ax.get_object('org.a11y.atspi.Registry', '/org/a11y/atspi/accessible/root')
    interface = 'org.a11y.atspi.Accessible'
    count = dbus.Interface(root, 'org.freedesktop.DBus.Properties').Get(interface, 'ChildCount')
    children = dbus.Interface(root, interface).GetChildren()
    print('Registry ChildCount', type(count).__name__, count, 'GetChildren a' + children.signature)
    blue = ([], False)
    for name, path in children:
        pid = str(db.GetConnectionUnixProcessID(name))
        if pid in expected:
            app = ax.get_object(name, path)
            title = dbus.Interface(app, 'org.freedesktop.DBus.Properties').Get(interface, 'Name')
            print('verified AX owner', pid, 'Name', title, 'roots', len(dbus.Interface(app, interface).GetChildren()))
            if pid in browsers:
                marker = ['Red', 'Blue'][browsers.index(pid)]
                controls = chrome_controls(ax, app, pid, marker, after)
                if marker == 'Blue':
                    blue = controls
            expected.remove(pid)
    assert not expected, expected
    return blue


def verify_images(home, chrome):
    import gi
    gi.require_version('GdkPixbuf', '2.0')
    from gi.repository import GdkPixbuf
    pictures = sorted((home / 'data').rglob('screenshots/*.png'), key=lambda p: p.stat().st_mtime_ns)
    evidence = Path(tempfile.mkdtemp(dir=home.parent, prefix='shots-'))
    print('screenshots', evidence)
    samples = []
    for i, path in enumerate(pictures):
        shutil.copyfile(path, evidence / f'{i}.png')
        pix = GdkPixbuf.Pixbuf.new_from_file(str(path))
        offset = pix.get_rowstride() * int(pix.get_height() * .7) + pix.get_n_channels() * int(pix.get_width() * .45)
        rgb = list(pix.get_pixels()[offset:offset + 3])
        print('screenshot sample', i, pix.get_width(), rgb)
        if pix.get_width() == 850:
            samples.append(rgb)
    if chrome:
        assert samples == [[255, 0, 0], [0, 0, 255]], samples
    # The last two Beta frames were requested with a red popup over the button.
    for path in pictures[-2:]:
        pix = GdkPixbuf.Pixbuf.new_from_file(str(path))
        assert pix.get_width() == 420
        offset = pix.get_rowstride() * 40 + pix.get_n_channels() * 40
        r, g, b = pix.get_pixels()[offset:offset + 3]
        assert min(r, g, b) > 80, (r, g, b)  # neither overlay nor an undrawn backing store


def desktop(binary, chrome):
    import dbus
    home = Path.home()
    display = os.environ['DISPLAY']
    os.chdir(home)
    # Short path for Chrome's Unix domain sockets, still inside the disposable home.
    os.environ['TMPDIR'] = f'/proc/{os.getpid()}/cwd'
    processes = []

    def start(*cmd, **kwargs):
        with open(f'log{len(processes)}', 'w') as log:
            p = sp.Popen(cmd, stdout=sp.DEVNULL, stderr=log, **kwargs)
        processes.append(p)
        return p

    def fixture(*names, ax=True, screen=display):
        env = dict(os.environ, DISPLAY=screen)
        if not ax:
            env.update(NO_AT_BRIDGE='1', GTK_MODULES='')
        p = start(sys.executable, '-I', __file__, 'gtk', *names, env=env)
        wait_for(lambda: any(prop('-id', x.strip(), '_NET_WM_PID', env=env).endswith(' = ' + str(p.pid))
                             for x in prop('-root', '_NET_CLIENT_LIST', env=env).split('#')[-1].split(', ') if '0x' in x))
        return str(p.pid)

    def start_display(screen):
        env = dict(os.environ, DISPLAY=screen)
        server = start('Xtigervnc', screen, '-rfbport', '-1', '-nolisten', 'tcp', '-auth',
                       os.environ['XAUTHORITY'], '-geometry', '1300x900', '-depth', '24')
        wait_for(lambda: prop('-root', env=env))
        assert server.poll() is None
        assert all(len(Path('/proc/net/' + name).read_text().splitlines()) == 1 for name in ['tcp', 'tcp6'])
        start('xfwm4', '--compositor=off', env=env)
        wait_for(lambda: '0x' in prop('-root', '_NET_SUPPORTING_WM_CHECK', env=env))

    try:
        start_display(display)
        start_display(os.environ['CUA_SECOND'])
        fixture('Second', screen=os.environ['CUA_SECOND'])
        browsers = []
        if chrome:
            bus = dbus.SessionBus().get_object('org.a11y.Bus', '/org/a11y/bus')
            for key in ['IsEnabled', 'ScreenReaderEnabled']:
                dbus.Interface(bus, 'org.freedesktop.DBus.Properties').Set('org.a11y.Status', key, dbus.Boolean(True))
            os.environ['AT_SPI_BUS_ADDRESS'] = str(dbus.Interface(bus, 'org.a11y.Bus').GetAddress())
            for marker in ['Red', 'Blue']:
                html = home / (marker + '.html')
                html.write_text(f'''<title>LocalFixture</title><body style="background:{marker}">
                    <button onclick="this.textContent=this.dataset.done?'Repeated{marker}':'Clicked{marker}';this.dataset.done=1">Offline{marker}</button>
                    <label for="entry">FixtureText{marker}</label>
                    <input id="entry" type="text" value="Initial{marker}">
                    <textarea aria-label="Paste{marker}" onpaste="pastes++"
                        oninput="counter.textContent='PasteEvents:'+pastes+':'+(++inputs)"></textarea>
                    <span id="counter"></span><script>let pastes=0,inputs=0</script>
                    <div role="textbox" aria-label="Insert{marker}" contenteditable="true" aria-multiline="true"
                        style="white-space:pre-wrap;width:280px;height:48px;background:white"
                        onkeydown="keys++" onpaste="clip++" ondrop="drops++"
                        oninput="stats.textContent='InsertEvents:'+keys+':'+clip+':'+drops+':'+(++writes)"></div>
                    <span id="stats"></span><script>let keys=0,clip=0,drops=0,writes=0</script>
                    <div style="position:relative;width:220px">
                    <textarea aria-label="Covered{marker}" onfocus="cover.hidden=false"></textarea>
                    <button id="cover" hidden style="position:absolute;inset:0">Cover{marker}</button></div>
                    <textarea aria-label="Mismatch{marker}" ondrop="count++"
                        oninput="this.value='Changed:'+count"></textarea><script>let count=0</script>
                    <div role="feed" aria-label="Updates"><article aria-posinset="1" aria-setsize="1">
                    <a aria-current="page" href="https://example.org/messages/123?private=1#frag">Route{marker}</a>
                    </article></div><input type="password" value="Hidden{marker}">''')
                browser = start('google-chrome', '--user-data-dir=' + str(home / marker), '--no-first-run',
                                '--no-default-browser-check', '--disable-background-networking', '--disable-sync',
                                '--disable-component-update', '--force-renderer-accessibility', '--ozone-platform=x11',
                                '--window-size=850,580', html.as_uri())
                time.sleep(2)
                assert browser.poll() is None
                browsers.append(str(browser.pid))
        other = fixture('Other')
        noax = fixture('NoAX', ax=False)
        pid = fixture('Alpha', 'Beta')
        time.sleep(.7)
        print('private X11', display, 'no TCP; GTK pair', pid, 'other', other, 'noax', noax, 'chrome', browsers)
        if browsers:
            # Chrome's ATK bridge needs an event subscriber to track ACTIVE
            # on the frame, independently of the web entry's FOCUSED state.
            import gi
            gi.require_version('Atspi', '2.0')
            from gi.repository import Atspi
            listener = Atspi.EventListener.new(lambda *args: None)
            for event in ('window:activate', 'window:deactivate', 'object:state-changed:focused', 'focus'):
                assert listener.register(event)
        blue_actions, writable = probe_ax({pid, other, *browsers}, browsers)
        env = dict(os.environ, CUA_TEST_DISPLAY=display, CUA_PAIR=pid, CUA_OTHER=other,
                   CUA_CHROME_EDIT=str(int(writable)),
                   CUA_NOAX=noax, CUA_CHROME=','.join(browsers), CUA_BLUE_ACTIONS='\n'.join(blue_actions))
        del env['DISPLAY']
        cmd = [binary, 'isolated_linux_x11', '--ignored', '--nocapture']
        # Publish a known good bus on the private screen. A broken explicit
        # override must not fall through to either working discovery source.
        bus = dbus.SessionBus().get_object('org.a11y.Bus', '/org/a11y/bus')
        address = str(dbus.Interface(bus, 'org.a11y.Bus').GetAddress())
        prop('-root', '-f', 'AT_SPI_BUS', '8s', '-set', 'AT_SPI_BUS', address)
        absent = 'unix:path=' + str(home / 'absent')
        sp.run(cmd, env=dict(env, CUA_MISSING_BUS='1', AT_SPI_BUS_ADDRESS=absent), check=True, timeout=20)
        x11 = dict(env, CUA_X11_ONLY='1', DBUS_SESSION_BUS_ADDRESS=absent)
        x11.pop('AT_SPI_BUS_ADDRESS', None)
        sp.run(cmd, env=x11, check=True, timeout=20)
        sp.run(cmd, env=env, check=True, timeout=90)
        if browsers:
            assert probe_ax(set(browsers), browsers, after=True)[1] == writable
        Path('read-fields').touch()
        for name in ['Alpha', 'Beta', 'Other', 'NoAX', 'Second']:
            result = Path('value-' + name)
            wait_for(lambda: result.exists() and result.stat().st_size)
            actual = result.read_text()
            print('independent Gtk.Entry.get_text', name, actual)
            typed = {'NoAX': 'Typed 中文, Ok! 试试'}
            if not writable:
                typed['Beta'] = 'BlueTest42中文🌏'
            assert actual == typed.get(name, 'Initial' + name)
        for name, expected in [('NoAX', 'Vault-Test_42!'), ('Beta', 'Vault-Test_42!'), ('Alpha', '')]:
            assert Path('secret-' + name).read_text() == expected, name
        print('independent GTK events:', Path('events').read_text().splitlines())
        assert Path('events').read_text().splitlines() == ['NoAX', 'Alpha', 'Alpha', 'Beta']
        verify_images(home, chrome)
    finally:
        for p in reversed(processes):
            p.terminate()
            try:
                p.wait(timeout=2)
            except sp.TimeoutExpired:
                p.kill()
                p.wait()


if __name__ == '__main__':
    if sys.argv[1] not in ('gtk', 'inner'):
        sys.exit(launch(sys.argv[1], sys.argv[2:]))
    assert os.environ.get('CUA_ISOLATED') == '1' and int(os.environ['DISPLAY'][1:]) >= 200
    if sys.argv[1] == 'gtk':
        gtk(sys.argv[2:])
    else:
        desktop(sys.argv[2], '--chrome' in sys.argv)
