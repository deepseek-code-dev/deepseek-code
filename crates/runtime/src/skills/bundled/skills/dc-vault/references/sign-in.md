Use one snapshot to identify the form. Prefer one protected script for the steps available now. Check both the application and the identity provider's exact HTTPS origins, including after each transition. For an embedded form, use the same verified frame for the wait and the action; never send a credential to whichever frame matches first. For a top-level form use `page` instead of `form` (e.g. `await page.waitForAny([{type:'password'}, {type:'verification-code'}, {type:'error'}])`) and check just its origin. Adapt these example selectors to the actual form.

```js
const form = page.frame({name: 'login'});
const checkOrigins = async () => {
  if (!(await page.url()).startsWith('https://example.com/') ||
      !(await form.url()).startsWith('https://id.example.com/')) throw Error('wrong site');
};
await checkOrigins();
const state = await browserUse.signInState();
if (state === 'account_required' || state === 'credentials_required') {
  await form.locator('input[autocomplete~=username]:visible').fill(browserUse.args.username);
  if (state === 'account_required') await form.getByRole('button', {name:'Continue', exact:true}).click();
} else if (state !== 'password_required') return;
const {matched} = await form.waitForAny([
  {type:'human-verification'}, {type:'error'}, {type:'verification-code'}, {type:'password'}
], {timeout:15000});
if (matched === 'password') {
  await checkOrigins();
  const field = form.locator('input[type=password]:visible');
  if (!(await field.inspect()).actionable) return;
  await field.fill(browserUse.args.password);
  await form.getByRole('button', {name:'Sign in', exact:true}).click();
}
```

## Verification codes

Prefer verification in the open browser. Never ask for a code in chat or put one into a model message, script, tool argument, screenshot, log or history.
   - **By email:** if the user let you use that mailbox, or it is already signed in in this browser, get the code there. Do not switch to another method such as a password while the site waits for an emailed code: that can trigger a further check you cannot pass. Open the mailbox with `browserUse.newTab(url)` so the sign-in page stays as it is (`browserUse.targets()` and `browserUse.attach({targetId})` go back to it), open the newest message, check that the sender, the site and the time match this attempt, then enter the code or click the link. If it has expired, request one new message.
   - **Phone, authenticator or security key:** ask once for verification in the browser. In a local interactive CLI the user may focus an empty single HTTPS code field, type `/otp` alone between turns, verify both origins and enter 4–10 digits in the private panel. For split fields or device approval use the site itself. The site may auto-submit; never repeat the code or press Enter on the user's behalf.
   - When the user says they finished, reuse this tab with `ensure_page:false`, check the application result read-only, and continue the original task. A missing form is not proof of sign-in. For an account region use the signed-in account settings, not the public footer or UI language.
