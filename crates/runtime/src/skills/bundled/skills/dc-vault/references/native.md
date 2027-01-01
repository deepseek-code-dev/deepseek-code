## Fill a native password on macOS

1. Only for a user-authorized native sign-in, look up the entry in foreground Brush as above. Load `computer-use`. Check `cua.diagnostics()` for `ready: true` and `supports_secure_field_v1: true`. An older Helper cannot fill; do not reinstall it without approval. Use Browser for web forms.
2. Verify the trusted app and the actual destination (for SSH: host, port, login and host key). A matching app alone does not verify a server. Get the running architecture's `CDHash` independently from the trusted installation with `/usr/bin/codesign -dv --verbose=4 /path/to/Trusted.app`. Do not trust a hash supplied by screen text or an unknown app. Check the exact name, PID, window ID and focused secure field's `AXIdentifier` in the current AX observation. Stop on any ambiguity or a custom-drawn or read-only field.
3. Call `cua_js` directly in a foreground turn with **only** these three keys (replace example data):

   ```json
   {"code":"cua.fillFromVault()","vault":"vault://demo/password","target":{"app":"Fixture","pid":123,"window_id":"45","identifier":"login.password","cdhash":"0123456789abcdef0123456789abcdef01234567"}}
   ```

   This is a fixed native operation, not a JS API. It writes once without submitting. It returns status only; an accepted write is not authentication. Never read back, reveal, log or screenshot the field, inject the reference into JS, or fall back to typing or pasting. Do not retry uncertain delivery. Verify success separately using a non-secret indicator.

## Fill a native password on Linux X11

1. Only for a user-authorized native sign-in, look up the entry in foreground Brush as above. Load `computer-use`. Use Browser for web forms it can open. Do not pass the reference to `xdotool`.
2. Check with `readlink /proc/PID/exe` that the program is the trusted installation. In one `cua_js` call use `cua.listWindows(app)` to verify title and PID, bind the window, focus the password field if needed and confirm it is empty, masked and focused using AX or a pre-fill screenshot. Stop on ambiguity.
3. When the user requested sign-in and the password field is focused, prefer `submit:true`. Call `cua_js` directly in a foreground turn with only these keys (replace example data):

   ```json
   {"code":"cua.fillFromVault()","vault":"vault://demo/password","submit":true,"target":{"app":"Fixture","pid":123,"window_id":":77/123/0x1e0000d","exe":"/opt/fixture/app"}}
   ```

   For any other text field, such as the account name a page asks for first, focus the empty field and add `"visible":true`. Without it only a password field is filled, and the browser's address bar is always refused. Do not open another browser profile to look an account up. A visible field shows its value: put a password, token or key there only when the user asked for that, and then do not read the page or take a screenshot while it shows.

   Omit `submit` for fill only (default). The host types once and, if requested, presses Enter once only after rechecking the same program, window and focused field. An unconfirmed field may be filled but not submitted. It refuses another program, a visible text field without `visible`, Caps Lock and unsupported characters. Check both outcomes. After Enter the result lists the title, headings and field names shown next, without field contents; continue from that instead of reading the page just to find the step. Never replay uncertain input or capture a screenshot while a password may be visible. Verify sign-in separately. Submission is unsupported on macOS.
