// Trusted helpers, called with Runtime.callFunctionOn in an isolated world.
// Page scripts cannot see or replace them, and they never run user code.
(() => {
  // ---- Locator engine. A spec is a CSS string or
  // {kind, value, name, exact, parent: {spec, nth}} with kind css, text, role,
  // label, placeholder, testId, altText or title. Text values may be
  // {regex: {source, flags}}.
  const norm = (t) => String(t == null ? '' : t).replace(/\s+/g, ' ').trim();
  const matches = (actual, want, exact) => {
    const text = norm(actual);
    if (want && typeof want === 'object' && want.regex) return new RegExp(want.regex.source, want.regex.flags || '').test(text);
    const target = norm(want);
    return exact ? text === target : text.toLowerCase().includes(target.toLowerCase());
  };
  const rendered = (el) => el.getClientRects().length > 0 && getComputedStyle(el).visibility !== 'hidden';
  const implicitRole = (el) => {
    const tag = el.tagName.toLowerCase();
    const type = (el.getAttribute('type') || '').toLowerCase();
    switch (tag) {
      case 'a': case 'area': return el.hasAttribute('href') ? 'link' : null;
      case 'button': case 'summary': return 'button';
      case 'input':
        if (['button', 'submit', 'reset', 'image'].includes(type)) return 'button';
        if (type === 'checkbox') return 'checkbox';
        if (type === 'radio') return 'radio';
        if (type === 'range') return 'slider';
        if (type === 'number') return 'spinbutton';
        if (type === 'search') return 'searchbox';
        if (type === 'hidden' || type === 'file') return null;
        return el.hasAttribute('list') ? 'combobox' : 'textbox';
      case 'textarea': return 'textbox';
      case 'select': return el.multiple || el.size > 1 ? 'listbox' : 'combobox';
      case 'option': return 'option';
      case 'h1': case 'h2': case 'h3': case 'h4': case 'h5': case 'h6': return 'heading';
      case 'img': return el.getAttribute('alt') === '' ? 'presentation' : 'img';
      case 'ul': case 'ol': return 'list';
      case 'li': return 'listitem';
      case 'nav': return 'navigation';
      case 'main': return 'main';
      case 'header': return 'banner';
      case 'footer': return 'contentinfo';
      case 'form': return 'form';
      case 'table': return 'table';
      case 'tr': return 'row';
      case 'td': return 'cell';
      case 'th': return 'columnheader';
      case 'dialog': return 'dialog';
      case 'p': return 'paragraph';
      case 'article': return 'article';
      case 'aside': return 'complementary';
      case 'section': return el.hasAttribute('aria-label') || el.hasAttribute('aria-labelledby') ? 'region' : null;
      case 'fieldset': return 'group';
      case 'progress': return 'progressbar';
      default: return el.isContentEditable ? 'textbox' : null;
    }
  };
  const roleOf = (el) => (el.getAttribute('role') || '').trim().split(/\s+/)[0] || implicitRole(el);
  const byIds = (ids) => norm(ids.split(/\s+/).map((id) => document.getElementById(id)).filter(Boolean).map((n) => n.innerText || n.textContent).join(' '));
  const labelText = (el) => {
    const ids = el.getAttribute('aria-labelledby');
    if (ids && byIds(ids)) return byIds(ids);
    if (norm(el.getAttribute('aria-label'))) return norm(el.getAttribute('aria-label'));
    if (el.labels && el.labels.length) return norm([...el.labels].map((l) => l.innerText || l.textContent).join(' '));
    return '';
  };
  const nameOf = (el) => {
    const label = labelText(el);
    if (label) return label;
    const tag = el.tagName;
    const type = (el.getAttribute('type') || '').toLowerCase();
    if (tag === 'INPUT' && ['button', 'submit', 'reset'].includes(type)) return norm(el.value || (type === 'submit' ? 'Submit' : type === 'reset' ? 'Reset' : ''));
    if (tag === 'IMG' || (tag === 'INPUT' && type === 'image')) return norm(el.getAttribute('alt') || el.getAttribute('title'));
    if (['INPUT', 'TEXTAREA', 'SELECT'].includes(tag)) return norm(el.getAttribute('title') || el.getAttribute('placeholder'));
    return norm(el.innerText || el.textContent) || norm(el.getAttribute('title'));
  };
  const all = (root) => [...root.querySelectorAll('*')].filter((el) => !['SCRIPT', 'STYLE', 'HEAD', 'TITLE', 'NOSCRIPT', 'TEMPLATE'].includes(el.tagName));
  let find;
  const one = (link) => {
    const found = find(link.spec);
    if (link.nth === null || link.nth === undefined) return found.length === 1 ? found[0] : null;
    return found[link.nth < 0 ? found.length + link.nth : link.nth] || null;
  };
  find = (spec) => {
    if (typeof spec === 'string') spec = { kind: 'css', value: spec };
    let root = document;
    if (spec.parent) {
      root = one(spec.parent);
      if (!root) return [];
    }
    const { kind, value, name, exact } = spec;
    switch (kind) {
      case 'css': return [...root.querySelectorAll(value)];
      case 'text': {
        // Innermost elements whose text matches, hidden ones included (as in
        // Playwright); visibility is for the action or assertion to judge.
        const hits = all(root).filter((el) => matches(el.textContent, value, exact));
        return hits.filter((el) => !hits.some((other) => other !== el && el.contains(other)));
      }
      case 'role': return all(root).filter((el) => roleOf(el) === value && rendered(el)
        && (name === undefined || name === null || matches(nameOf(el), name, exact)));
      case 'label': return all(root).filter((el) => rendered(el) && labelText(el) && matches(labelText(el), value, exact));
      case 'placeholder': return [...root.querySelectorAll('[placeholder]')].filter((el) => matches(el.getAttribute('placeholder'), value, exact));
      case 'testId': return [...root.querySelectorAll('[data-testid]')].filter((el) => el.getAttribute('data-testid') === value);
      case 'altText': return [...root.querySelectorAll('[alt]')].filter((el) => matches(el.getAttribute('alt'), value, exact));
      case 'title': return [...root.querySelectorAll('[title]')].filter((el) => matches(el.getAttribute('title'), value, exact));
      default: throw new Error('unknown locator kind ' + kind);
    }
  };
  const visible = (el) => {
    if (!el.isConnected) return false;
    const style = getComputedStyle(el);
    const rect = el.getBoundingClientRect();
    return rect.width > 0 && rect.height > 0 && style.visibility !== 'hidden'
      && (typeof el.checkVisibility !== 'function' || el.checkVisibility());
  };
  const valueOf = (el) => (el.isContentEditable ? el.innerText : el.value);
  const checkedOf = (el) => {
    if (el.type === 'checkbox' || el.type === 'radio') return el.checked;
    const aria = el.getAttribute('aria-checked');
    return aria === null ? null : aria === 'true';
  };

  return ({
  // Without `nth` the spec must match exactly one element; with `nth`
  // (negative counts from the end) it picks that match or reports 0.
  resolve(spec, nth) {
    const found = find(spec);
    if (nth === null || nth === undefined) return found.length === 1 ? found[0] : found.length;
    const index = nth < 0 ? found.length + nth : nth;
    return found[index] || 0;
  },
  count(spec) {
    return find(spec).length;
  },
  // Reads of one element (`this`), bounded.
  read(what, arg) {
    const el = this;
    switch (what) {
      case 'innerText': return el.innerText;
      case 'innerHTML': return el.innerHTML.length > 200000 ? el.innerHTML.slice(0, 200000) + '…[truncated]' : el.innerHTML;
      case 'getAttribute': return el.getAttribute(arg);
      case 'inputValue': return valueOf(el);
      case 'isVisible': return visible(el);
      case 'isEnabled': return !(typeof el.matches === 'function' && el.matches(':disabled'));
      case 'isChecked': return checkedOf(el);
      case 'boundingBox': { const r = el.getBoundingClientRect(); return { x: r.x, y: r.y, width: r.width, height: r.height }; }
      default: throw new Error('unknown read ' + what);
    }
  },
  // One observation for expect(); never changes the page.
  assess(spec, nth, matcher, expected) {
    if (matcher === 'toHaveCount') {
      const n = find(spec).length;
      return { pass: n === expected, actual: n };
    }
    const found = find(spec);
    let el;
    if (nth === null || nth === undefined) {
      if (found.length > 1) return { pass: false, actual: found.length + ' matches', strict: true };
      el = found[0];
    } else {
      el = found[nth < 0 ? found.length + nth : nth];
    }
    if (!el) {
      if (matcher === 'toBeHidden') return { pass: true, actual: 'absent' };
      if (matcher === 'toBeAttached') return { pass: false, actual: 'absent' };
      return { pass: false, actual: 'no element' };
    }
    switch (matcher) {
      case 'toBeAttached': return { pass: true, actual: 'attached' };
      case 'toBeVisible': return { pass: visible(el), actual: visible(el) ? 'visible' : 'hidden' };
      case 'toBeHidden': return { pass: !visible(el), actual: visible(el) ? 'visible' : 'hidden' };
      case 'toBeEnabled': case 'toBeDisabled': {
        const enabled = !el.matches(':disabled');
        return { pass: matcher === 'toBeEnabled' ? enabled : !enabled, actual: enabled ? 'enabled' : 'disabled' };
      }
      case 'toBeChecked': return { pass: checkedOf(el) === true, actual: String(checkedOf(el)) };
      case 'toBeFocused': return { pass: document.activeElement === el, actual: document.activeElement === el ? 'focused' : 'not focused' };
      case 'toBeEditable': {
        const editable = !el.matches(':disabled') && ((['INPUT', 'TEXTAREA'].includes(el.tagName) && !el.readOnly) || el.isContentEditable);
        return { pass: editable, actual: editable ? 'editable' : 'not editable' };
      }
      case 'toBeEmpty': {
        const empty = ['INPUT', 'TEXTAREA'].includes(el.tagName) ? el.value === '' : norm(el.textContent) === '';
        return { pass: empty, actual: empty ? 'empty' : 'not empty' };
      }
      case 'toHaveText': return { pass: matches(el.textContent, expected, !(expected && expected.regex)), actual: norm(el.textContent).slice(0, 200) };
      case 'toContainText': return { pass: matches(el.textContent, expected, false), actual: norm(el.textContent).slice(0, 200) };
      case 'toHaveValue': return { pass: matches(valueOf(el), expected, !(expected && expected.regex)), actual: String(valueOf(el)).slice(0, 200) };
      case 'toHaveAttribute': {
        const actual = el.getAttribute(expected.name);
        const pass = expected.value === undefined ? actual !== null : actual !== null && matches(actual, expected.value, !(expected.value && expected.value.regex));
        return { pass, actual: actual === null ? 'absent' : actual.slice(0, 200) };
      }
      case 'toHaveClass': return { pass: matches(el.className, expected, !(expected && expected.regex)), actual: String(el.className).slice(0, 200) };
      default: throw new Error('unknown matcher ' + matcher);
    }
  },
  assessPage(matcher, expected) {
    const actual = matcher === 'toHaveURL' ? location.href : document.title;
    return { pass: matches(actual, expected, !(expected && expected.regex)), actual: actual.slice(0, 300) };
  },
  urlMatches(pattern) {
    const url = location.href;
    if (pattern.regex) return new RegExp(pattern.regex.source, pattern.regex.flags || '').test(url);
    if (!pattern.glob) return url === pattern.exact;
    const source = pattern.glob.split('**').map((part) => part.split('*').map((s) => s.replace(/[.+?^${}()|[\]\\]/g, '\\$&')).join('[^/]*')).join('.*');
    return new RegExp('^' + source + '$').test(url);
  },
  content() {
    const html = document.documentElement ? document.documentElement.outerHTML : '';
    return html.length > 500000 ? html.slice(0, 500000) + '<!--[truncated]-->' : html;
  },

  // Runs with `this` bound to the element.
  inspect() {
    const el = this;
    if (!el.isConnected) return { connected: false };
    const style = getComputedStyle(el);
    const rect = el.getBoundingClientRect();
    const visible = rect.width > 0 && rect.height > 0 && style.visibility !== 'hidden'
      && (typeof el.checkVisibility !== 'function' || el.checkVisibility());
    const disabled = typeof el.matches === 'function' && el.matches(':disabled');
    const tag = el.tagName.toLowerCase();
    const textInput = (tag === 'input' && !['checkbox', 'radio', 'button', 'submit', 'reset', 'file', 'image', 'hidden', 'range', 'color'].includes((el.type || '').toLowerCase()))
      || tag === 'textarea';
    const editable = !disabled && ((textInput && !el.readOnly) || el.isContentEditable);
    return { connected: true, visible, enabled: !disabled, editable, tag };
  },
  hits(x, y) {
    let hit = document.elementFromPoint(x, y);
    while (hit && hit.shadowRoot) {
      const inner = hit.shadowRoot.elementFromPoint(x, y);
      if (!inner || inner === hit) break;
      hit = inner;
    }
    for (let node = hit; node; node = node.parentNode || node.host) {
      if (node === this) return { ok: true };
    }
    const describe = (n) => n ? n.tagName.toLowerCase() + (n.id ? '#' + n.id : '') : 'nothing';
    return { ok: false, covering: describe(hit) };
  },
  // A page that asks a person to prove they are human. Only strong signals:
  // known interstitial titles or a visible challenge widget. Reads only.
  verification() {
    const title = (document.title || '').trim().toLowerCase();
    const titles = ['just a moment', 'attention required', 'client challenge', 'verify you are human', 'are you a robot', 'checking your browser', 'human verification', 'security check'];
    const hit = titles.find((t) => title.startsWith(t));
    if (hit) return { kind: 'interstitial', detail: 'page title: ' + document.title.slice(0, 80) };
    const visible = (el) => { const r = el.getBoundingClientRect(); return r.width > 30 && r.height > 30 && getComputedStyle(el).visibility !== 'hidden'; };
    const widgets = [
      ['cloudflare', '#challenge-form, #cf-challenge-running, .cf-turnstile, iframe[src*="challenges.cloudflare.com"]'],
      ['hcaptcha', 'iframe[src*="hcaptcha.com"]'],
      ['recaptcha', 'iframe[src*="/recaptcha/"][src*="anchor"], iframe[src*="/recaptcha/"][src*="bframe"]'],
      ['perimeterx', '#px-captcha'],
      ['datadome', 'iframe[src*="captcha-delivery.com"]'],
      ['arkose', 'iframe[src*="arkoselabs.com"], iframe[src*="funcaptcha.com"]'],
    ];
    for (const [kind, selector] of widgets) {
      const el = [...document.querySelectorAll(selector)].find((e) => e.tagName !== 'IFRAME' || visible(e));
      if (el) return { kind, detail: kind + ' challenge on the page' };
    }
    return null;
  },
  // Where a sign-in stands in this document, as flags only: never a field's
  // value, a message's text or an address. Open shadow roots and frames this
  // document can reach are included; frames it cannot reach are counted.
  signIn() {
    const roots = [];
    let unreached = 0;
    const walk = (root) => {
      roots.push(root);
      for (const el of root.querySelectorAll('*')) {
        if (el.shadowRoot) walk(el.shadowRoot);
        if (el.tagName === 'IFRAME' || el.tagName === 'FRAME') {
          let doc = null;
          try { doc = el.contentDocument; } catch (e) { doc = null; }
          const box = el.getBoundingClientRect();
          if (doc && doc.documentElement) walk(doc);
          else if (box.width > 20 && box.height > 20) unreached++;
        }
      }
    };
    walk(document);
    const shown = (el) => {
      const r = el.getBoundingClientRect();
      const style = getComputedStyle(el);
      return r.width > 0 && r.height > 0 && style.visibility !== 'hidden' && style.display !== 'none' && !el.closest('[hidden],[aria-hidden="true"]');
    };
    const inputs = roots.flatMap((r) => [...r.querySelectorAll('input,textarea')]).filter((el) => shown(el) && !el.disabled);
    const words = (el) => [el.name, el.id, el.getAttribute('autocomplete'), el.getAttribute('aria-label'), el.getAttribute('placeholder'),
      ...(el.labels ? [...el.labels].map((l) => l.innerText) : [])].filter(Boolean).join(' ').toLowerCase();
    const type = (el) => (el.getAttribute('type') || 'text').toLowerCase();
    const password = inputs.some((el) => type(el) === 'password');
    const codeWords = /\b(code|otp|one[- ]?time|verif\w*|passcode|pin|2fa|mfa|digit)\b|验证码|校验码|动态码/;
    const singleChar = inputs.filter((el) => el.maxLength === 1 && type(el) !== 'password');
    const code = singleChar.length >= 4 || inputs.some((el) => type(el) !== 'password'
      && ((el.getAttribute('autocomplete') || '').includes('one-time-code') || codeWords.test(words(el))));
    const accountWords = /\b(user(name)?|e-?mail|login|account|phone|mobile|apple ?id|id)\b|账号|用户名|邮箱|手机/;
    const account = inputs.some((el) => !['password', 'search', 'hidden', 'checkbox', 'radio', 'submit', 'button'].includes(type(el))
      && el.getAttribute('role') !== 'searchbox' && !codeWords.test(words(el))
      && (['email', 'tel'].includes(type(el)) || /username|email/.test(el.getAttribute('autocomplete') || '') || accountWords.test(words(el))));
    const texts = (selector) => roots.flatMap((r) => [...r.querySelectorAll(selector)]).filter(shown).map((el) => (el.innerText || '').toLowerCase()).join(' \n ');
    const alerts = texts('[role=alert],[aria-live=assertive],.error,.errors,.alert,[class*="error" i],[id*="error" i]')
      + ' ' + (inputs.some((el) => el.getAttribute('aria-invalid') === 'true') ? 'invalid-field' : '');
    const near = texts('form,fieldset,legend,h1,h2,h3,label,p,[role=dialog]');
    const has = (text, re) => re.test(text);
    const flags = {
      password, code, account,
      rejected: has(alerts, /incorrect|wrong|invalid|not (correct|recognized|valid)|doesn['’]t match|didn['’]t match|invalid-field|密码错误|不正确|错误/),
      limited: has(alerts + ' ' + near, /too many|try again later|rate limit|temporarily (locked|blocked)|稍后再试|次数过多/),
      failed: has(alerts, /could not sign you in|couldn['’]t sign you in|sign[- ]?in failed|authentication failed|unable to sign in|login failed|登录失败/),
      email: code && has(near, /e-?mail|inbox|邮箱|邮件/),
      sms: code && has(near, /\bsms\b|text message|phone|mobile|短信|手机/),
      app: code && has(near, /authenticator|auth app|authentication app|验证器/),
      device: !password && !code && has(near, /approve (this )?sign[- ]?in|check your (phone|device)|confirm on your (phone|device)|notification to your|trusted device|在您的设备上确认/),
      loading: document.readyState !== 'complete',
      unreached,
    };
    return flags;
  },
  focus() {
    this.focus();
    return document.activeElement === this || this.contains(document.activeElement);
  },
  // Chooses an <option> by value, else by its visible label, and fires the
  // events a user's choice fires.
  selectOption(wanted) {
    if (this.tagName !== 'SELECT') return { ok: false, reason: 'not_select' };
    const options = [...this.options];
    const option = options.find((o) => o.value === wanted) || options.find((o) => o.label.trim() === wanted || o.text.trim() === wanted);
    if (!option) return { ok: false, reason: 'no_option', options: options.slice(0, 20).map((o) => o.value) };
    if (option.disabled) return { ok: false, reason: 'disabled_option' };
    this.focus();
    option.selected = true;
    this.dispatchEvent(new Event('input', { bubbles: true }));
    this.dispatchEvent(new Event('change', { bubbles: true }));
    return { ok: true, value: this.value };
  },
  focusAndSelect() {
    this.focus();
    if (typeof this.select === 'function' && (this.tagName === 'INPUT' || this.tagName === 'TEXTAREA')) {
      this.select();
    } else {
      const range = document.createRange();
      range.selectNodeContents(this);
      const selection = getSelection();
      selection.removeAllRanges();
      selection.addRange(range);
    }
    return document.activeElement === this || this.contains(document.activeElement);
  },
  currentValue() {
    return this.isContentEditable ? this.innerText : this.value;
  },
  text() {
    return this.textContent;
  },
  // A compact, bounded description of the page for browserUse.getBrowserState.
  state(includeElements, limit) {
    const out = { url: location.href, title: document.title };
    out.viewport = { width: innerWidth, height: innerHeight, scrollY: Math.round(scrollY) };
    if (!includeElements) return out;
    const selectorFor = (el) => {
      const esc = (v) => CSS.escape(v);
      if (el.id && document.querySelectorAll('#' + esc(el.id)).length === 1) return '#' + esc(el.id);
      for (const attr of ['data-testid', 'name', 'aria-label', 'placeholder']) {
        const v = el.getAttribute(attr);
        if (v && v.length < 80) {
          const s = el.tagName.toLowerCase() + '[' + attr + '="' + v.replace(/["\\]/g, '\\$&') + '"]';
          if (document.querySelectorAll(s).length === 1) return s;
        }
      }
      const parts = [];
      for (let node = el; node && node.nodeType === 1 && node !== document.documentElement; node = node.parentElement) {
        if (node.id && document.querySelectorAll('#' + esc(node.id)).length === 1) {
          parts.unshift('#' + esc(node.id));
          break;
        }
        const tag = node.tagName.toLowerCase();
        const same = node.parentElement ? [...node.parentElement.children].filter((c) => c.tagName === node.tagName) : [];
        parts.unshift(same.length > 1 ? tag + ':nth-of-type(' + (same.indexOf(node) + 1) + ')' : tag);
      }
      const s = parts.join(' > ');
      return document.querySelectorAll(s).length === 1 ? s : null;
    };
    const roleOf = (el) => el.getAttribute('role') || ({ a: 'link', button: 'button', select: 'combobox', textarea: 'textbox' })[el.tagName.toLowerCase()]
      || (el.tagName === 'INPUT' ? ({ checkbox: 'checkbox', radio: 'radio', submit: 'button', button: 'button', range: 'slider' })[(el.type || '').toLowerCase()] || 'textbox' : null)
      || (el.isContentEditable ? 'textbox' : 'generic');
    // A field's name never comes from what is typed in it: a value can be a
    // password, a code or a key. Only button-like inputs are named by value.
    const buttonValue = (el) => el.tagName === 'INPUT' && ['button', 'submit', 'reset'].includes((el.type || '').toLowerCase()) ? el.value : '';
    const nameOf = (el) => {
      const label = el.getAttribute('aria-label') || (el.labels && el.labels[0] && el.labels[0].innerText)
        || el.getAttribute('placeholder') || el.getAttribute('title') || el.getAttribute('alt')
        || (['INPUT', 'TEXTAREA', 'SELECT'].includes(el.tagName) ? '' : el.innerText) || buttonValue(el) || '';
      const t = String(label).replace(/\s+/g, ' ').trim();
      return t.length > 80 ? t.slice(0, 80) + '…' : t;
    };
    const candidates = document.querySelectorAll('a[href],button,input:not([type=hidden]),select,textarea,summary,[role=button],[role=link],[role=checkbox],[role=tab],[role=menuitem],[contenteditable=""],[contenteditable=true],[onclick],[tabindex]:not([tabindex="-1"])');
    const elements = [];
    let omitted = 0;
    for (const el of candidates) {
      const rect = el.getBoundingClientRect();
      if (rect.width <= 0 || rect.height <= 0 || getComputedStyle(el).visibility === 'hidden') continue;
      if (elements.length >= limit) { omitted++; continue; }
      const item = { index: elements.length, role: roleOf(el), name: nameOf(el), selector: selectorFor(el) };
      if (el.matches(':disabled')) item.disabled = true;
      if (rect.bottom < 0 || rect.top > innerHeight) item.offscreen = true;
      elements.push(item);
    }
    out.elements = elements;
    if (omitted) out.omittedElements = omitted;
    return out;
  },
});
})()
