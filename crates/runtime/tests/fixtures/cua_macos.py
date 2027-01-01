"""Real Chrome through cua.openBrowser() on a Mac, on a temporary profile.

/usr/bin/python3 -I crates/runtime/tests/fixtures/cua_macos.py TEST_BINARY

Needs the installed Computer Use helper (`dcl cua helper install`) with its
permissions, and a logged-in desktop. macOS asks once whether the helper may
control Chrome. The user's own Chrome is left alone.
"""
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import os
import signal
import shutil
import subprocess as sp
import sys
import tempfile
import threading
import time

LOGIN = b"""<!doctype html><meta charset=utf-8><title>Sign in page</title><h1>Sign in</h1>
<label>Email <input id=e value="old text"></label><label>Password <input type=password value=HiddenFixture></label>
<nav><button>Help</button><button>Help</button></nav>
<button id=n disabled>Next step</button>
<script>
e.oninput=()=>setTimeout(()=>n.disabled=!e.value,600);
n.onclick=()=>setTimeout(()=>location='/done?who='+encodeURIComponent(e.value),700);
</script>"""
CHROME = '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome'


class Page(BaseHTTPRequestHandler):
    profile = None

    def log_message(self, *_):
        pass

    def do_GET(self):
        if self.path == '/second':
            sp.Popen([CHROME, '--user-data-dir=' + Page.profile, '--new-window', 'about:blank'],
                     stdout=sp.DEVNULL, stderr=sp.DEVNULL)
        body = LOGIN if self.path == '/login' else b'<title>Done</title><p>All finished</p><a href=/login>Back</a>'
        self.send_response(200)
        self.send_header('content-type', 'text/html')
        self.end_headers()
        self.wfile.write(body)


def main(binary):
    home = os.path.realpath(tempfile.mkdtemp())
    Page.profile = home + '/profiles/fixture'
    server = ThreadingHTTPServer(('127.0.0.1', 0), Page)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    env = dict(os.environ, BROWSER_USE_HOME=home, RUST_MIN_STACK='16777216',
               CUA_TEST_URL=f'http://127.0.0.1:{server.server_port}')
    try:
        done = sp.run([binary, '--ignored', '--nocapture', '--test-threads=1'], env=env, timeout=240)
    finally:
        try:
            pid = int(os.readlink(Page.profile + '/SingletonLock').rsplit('-', 1)[1])
            os.kill(pid, signal.SIGTERM)
            time.sleep(2)
        except OSError:
            pass
        shutil.rmtree(home, ignore_errors=True)
    sys.exit(done.returncode)


main(sys.argv[1])
