"""Real Chrome through cua.openBrowser() and locators on a private desktop.

env -u DISPLAY -u WAYLAND_DISPLAY XDG_RUNTIME_DIR=$(mktemp -d) xvfb-run -a -n 220 -s "-screen 0 1280x960x24" \\
  dbus-run-session -- /usr/bin/python3 -I crates/runtime/tests/fixtures/cua_browser.py TEST_BINARY
"""
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import os
import signal
import subprocess as sp
import sys
import tempfile
import threading
import time

LOGIN = b"""<!doctype html><meta charset=utf-8><title>Loading</title><h1>Sign in</h1>
<label>Email <input id=e value="old text"></label><label>Password <input type=password value=HiddenFixture></label>
<nav><button>Help</button><button>Help</button></nav>
<button id=n disabled>Next step</button><p id=s></p>
<script>
let i=0; const t=setInterval(()=>{document.title='Loading '+i; if(++i>25){clearInterval(t);document.title='Sign in page'}},60);
e.oninput=()=>setTimeout(()=>n.disabled=!e.value,600);
n.onclick=()=>{fetch('/clicked');s.textContent='Working';setTimeout(()=>location='/done?who='+encodeURIComponent(e.value),700)}
</script>"""

VAULT = b"""<!doctype html><meta charset=utf-8><title>Vault</title><div id=top></div>
<form id=f><label id=l>Account <input id=e></label><button>Continue</button></form><p id=s></p>
<script>
const box=document.getElementById('top');
document.addEventListener('input',()=>{box.innerHTML='<button>Clear</button><p>Typing</p>';box.style.height='40px'});
f.onsubmit=ev=>{ev.preventDefault();
 if(window.p){s.textContent=p.value==='Vault-Test_42!'?'Signed in':'Wrong';return}
 if(e.value!=='user@b.example'){s.textContent='Unknown';return}
 f.innerHTML='<label>Secret <input type=password id=p></label><button>Sign in</button>'}
</script>"""

# An empty mail: blocks inside an editor that reaches far below the window.
REPLY = b"""<!doctype html><meta charset=utf-8><title>Reply</title><button>Send</button><div style="height:250px"></div>
<div role=textbox aria-label="Message body" aria-multiline=true contenteditable=true style="height:1400px;border:1px solid">
<div><br></div><div><br></div></div>"""


class Page(BaseHTTPRequestHandler):
    clicks = 0
    env = None

    def log_message(self, *_):
        pass

    def do_GET(self):
        if self.path == '/clicked':
            Page.clicks += 1
        if self.path == '/steal':
            threading.Timer(2, sp.Popen, [['xterm']], {'env': Page.env}).start()
        if self.path.startswith('/done'):
            time.sleep(.6)
        body = LOGIN if self.path == '/login' else VAULT if self.path == '/vault' else REPLY if self.path == '/reply' else b'<title>Done</title><p>All finished</p><a href=/login>Back</a>'
        self.send_response(200)
        self.send_header('content-type', 'text/html')
        self.end_headers()
        self.wfile.write(body)


def main(binary):
    import dbus
    bus = dbus.SessionBus().get_object('org.a11y.Bus', '/org/a11y/bus')
    server = ThreadingHTTPServer(('127.0.0.1', 0), Page)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    home = tempfile.mkdtemp()
    own = home + '/.config/google-chrome'
    os.makedirs(own)
    open(own + '/First Run', 'w').close()
    # A desktop keyring would ask for a password and hold the keyboard.
    chrome = home + '/google-chrome'
    with open(chrome, 'w') as script:
        script.write('#!/bin/sh\nexec /usr/bin/google-chrome-stable --password-store=basic "$@"\n')
    os.chmod(chrome, 0o755)
    env = dict(os.environ, HOME=home, XDG_CONFIG_HOME=home + '/.config', DEEPSEEK_CODE_BROWSER_CHROME=chrome, BROWSER_USE_HOME=home, DEEPSEEK_CODE_DATA_DIR=home + '/data', CUA_ISOLATED='1',
               CUA_TEST_URL=f'http://127.0.0.1:{server.server_port}')
    # As in a terminal service started at boot: the bus is there, but only the
    # runtime folder says where.
    dbus.Interface(bus, 'org.a11y.Bus').GetAddress()
    env.pop('AT_SPI_BUS_ADDRESS', None)
    socket = env.pop('DBUS_SESSION_BUS_ADDRESS').split('path=')[1].split(',')[0]
    os.symlink(socket, os.environ['XDG_RUNTIME_DIR'] + '/bus')
    Page.env = env
    wm = sp.Popen(['xfwm4', '--compositor=off'], stderr=sp.DEVNULL)
    try:
        time.sleep(.8)
        # Started by systemd, the AT-SPI launcher leaves no address on the display.
        sp.run(['xprop', '-root', '-remove', 'AT_SPI_BUS'], stderr=sp.DEVNULL)
        done = sp.run([binary, 'chrome_locators', '--ignored', '--nocapture', '--exact'], env=env)
        assert done.returncode == 0
        assert Page.clicks == 2, Page.clicks
    finally:
        for lock in (home + '/profiles/fixture/SingletonLock', own + '/SingletonLock'):
            if os.path.islink(lock):
                # The profile is in this run's own temporary home.
                os.kill(int(os.readlink(lock).rsplit('-', 1)[1]), signal.SIGTERM)
        wm.terminate()


main(sys.argv[1])
