// What a sign-in page asks for next, as booleans only. The host turns them into
// fixed sentences, so no text, value or address of the page reaches the model.
const look = () => page.evaluate(() => {
  const seen = el => {
    const box = el.getBoundingClientRect(), style = getComputedStyle(el);
    if (box.width < 2 || box.height < 2 || style.visibility !== 'visible' || style.opacity === '0') return false;
    const hit = document.elementFromPoint(box.x + box.width / 2, box.y + box.height / 2);
    // Outside the viewport there is no hit. A covered field belongs to another step.
    return !hit || el.contains(hit) || hit.contains(el) || [...(el.labels || [])].some(l => l.contains(hit));
  };
  const fields = root => [...root.querySelectorAll('input')]
    .filter(el => !/^(hidden|checkbox|radio|submit|button|image|file|range|color)$/.test(el.type) && !el.disabled && seen(el));
  const dialogs = [...document.querySelectorAll('dialog[open],[role=dialog],[aria-modal=true]')].filter(el => fields(el).length);
  const root = dialogs.at(-1) || document.body;
  const inputs = fields(root), text = (root.innerText || '').slice(0, 20000);
  const names = el => [el.name, el.id, el.autocomplete, el.placeholder, el.getAttribute('aria-label'),
    ...[...(el.labels || [])].map(l => l.innerText)].join(' ');
  const plain = inputs.filter(el => /^(text|tel|number)$/.test(el.type));
  const asksCode = /(verification|security|confirmation|login|sign-in|one-time|access|\d-digit) code|passcode|enter (the|your|a) code|code (we|that was) sent|验证码|校验码|动态码/i.test(text);
  const codes = plain.filter(el => el.autocomplete === 'one-time-code'
    || /one.?time|\botp\b|totp|passcode|verif\w*.?code|security.?code|验证码|校验码/i.test(names(el)));
  if (!codes.length && asksCode && !inputs.some(el => el.type === 'password')
      && (plain.length === 1 || (plain.length >= 4 && plain.every(el => el.maxLength === 1)))) codes.push(plain[0]);
  const code = codes.length > 0;
  const captcha = [...document.querySelectorAll('iframe')].some(el => /captcha|turnstile|arkoselabs|funcaptcha/i.test(el.src)
    && !/size=invisible/i.test(el.src) && el.getBoundingClientRect().height > 30 && seen(el))
    || /verify (that )?you are (a )?human|i['’]m not a robot|请完成人机验证|请验证您是真人/i.test(document.body.innerText);
  return {
    account: inputs.some(el => !codes.includes(el) && (el.type === 'email' || /user|e-?mail|login|account|phone|账号|用户名|邮箱|手机/i.test(names(el)))),
    password: inputs.some(el => el.type === 'password'),
    code,
    email: code && /e-?mail|inbox|邮箱|邮件/i.test(text),
    phone: code && /text message|\bsms\b|phone|texted|短信|手机/i.test(text),
    app: code && /authenticator|authentication app|验证器/i.test(text),
    captcha,
    rejected: /(incorrect|wrong|invalid)[^.\n]{0,40}(password|code|credentials|username|e-?mail)|(password|code|credentials|username|e-?mail)[^.\n]{0,50}(incorrect|wrong|invalid|expired|not match|n.t match)|(密码|账号|用户名|验证码)[^。\n]{0,12}(错误|不正确|有误|无效|过期)/i.test(text),
    limited: /too many (attempts|tries|requests|times)|try again later|尝试次数过多|稍后再试|过于频繁/i.test(text),
  };
});
// A submitted form stays on screen until the site answers.
let last, same = 0;
for (let i = 0; i < 12; i++) {
  if (i) await page.waitForTimeout(500);
  let now;
  try { now = await look(); } catch { same = 0; continue; }
  same = JSON.stringify(now) === JSON.stringify(last) ? same + 1 : 0;
  last = now;
  const waiting = (now.account || now.password) && !now.code && !now.captcha && !now.rejected && !now.limited;
  if (same >= 2 && !waiting) break;
}
return last && {...last, stable: same >= 2};
