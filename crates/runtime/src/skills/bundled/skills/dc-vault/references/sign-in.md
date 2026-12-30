When the password comes after the account, still pass both references and write one script that stops if the site asks for a code instead:

```js
const checkOrigin = async () => {
  if (!(await page.url()).startsWith("https://example.com/")) throw Error("wrong site");
};
await checkOrigin();
await page.locator("input[autocomplete~=username]:visible").fill(browserUse.args.username);
await page.getByRole("button", {name: "Continue", exact: true}).click();
const {matched} = await page.waitForAny([
  {type: "human-verification"}, {type: "error"}, {type: "verification-code"}, {type: "password"}
], {timeout: 15000});
if (matched === "password") {
  await checkOrigin();
  const box = page.locator("[role=dialog]:visible");
  await box.locator("input[type=password]:visible").fill(browserUse.args.password);
  await box.getByRole("button", {name: "Continue", exact: true}).click();
}
```

## Verification codes

Handle a verification code yourself where you can:
   - **By email:** if the user let you use that mailbox, or it is already signed in in this browser, get the code there. Do not switch to another method such as a password while the site waits for an emailed code: that can trigger a further check you cannot pass. Open the mailbox with `browserUse.newTab(url)` so the sign-in page stays as it is (`browserUse.targets()` and `browserUse.attach({targetId})` go back to it), open the newest message, check that the sender, the site and the time match this attempt, then enter the code or click the link. If it has expired, request one new message.
   - **By text message, authenticator app or security key:** ask the user once. For a code, ask them to send it here in the chat.
   - **A code the user sends you is meant to be used.** A one-time code is not a stored password: enter it at once in the waiting page through `args`. Do not ask them to type it themselves, send it again or save it in the Vault.
   - A code field often submits itself after the last digit. Fill it, wait, and press Enter only if the field is still there.

   Otherwise ask the user only for a CAPTCHA or a confirmed login failure. An empty form is not a reason to ask.
