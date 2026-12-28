#!/bin/sh
# Runs a command as the dedicated non-root user, with the pinned Chrome and the Xvfb display.
exec setpriv --reuid=chromeuser --regid=chromeuser --init-groups env -i PATH=/usr/bin:/bin HOME=/tmp/ct/home TMPDIR=/tmp/ct DISPLAY=:99 LANG=C.UTF-8 DEEPSEEK_CODE_BROWSER_CHROME=/opt/cft/chrome-linux64/chrome BROWSER_NATIVE_EVIDENCE_DIR=/tmp/ct/evidence "$@"
