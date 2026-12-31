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
  // Ids resolve in the element's own tree (its shadow root or the document).
  const byIds = (ids, el) => {
    const scope = el.getRootNode && el.getRootNode().getElementById ? el.getRootNode() : document;
    return norm(ids.split(/\s+/).map((id) => scope.getElementById(id)).filter(Boolean).map((n) => n.innerText || n.textContent).join(' '));
  };
  const labelText = (el) => {
    const ids = el.getAttribute('aria-labelledby');
    if (ids && byIds(ids, el)) return byIds(ids, el);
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
  // The focused element, inside open shadow roots too.
  const activeDeep = () => {
    let a = document.activeElement;
    while (a && a.shadowRoot && a.shadowRoot.activeElement) a = a.shadowRoot.activeElement;
    return a;
  };
  // Every element under `root` in document order, open shadow roots
  // included (closed ones cannot be read and are reported elsewhere).
  const SKIPPED = new Set(['SCRIPT', 'STYLE', 'HEAD', 'TITLE', 'NOSCRIPT', 'TEMPLATE']);
  const deep = (root) => {
    const out = [];
    const visit = (parent) => {
      for (let el = parent.firstElementChild; el; el = el.nextElementSibling) {
        out.push(el);
        if (el.shadowRoot) visit(el.shadowRoot);
        visit(el);
      }
    };
    if (root.shadowRoot) visit(root.shadowRoot);
    visit(root);
    return out;
  };
  const all = (root) => deep(root).filter((el) => !SKIPPED.has(el.tagName));
  // An element's text without the source of scripts and styles inside it.
  const textOf = (el) => {
    if (!el.querySelector('script,style,noscript,template')) return el.textContent;
    let out = '';
    const walk = (node) => { for (let c = node.firstChild; c; c = c.nextSibling) { if (c.nodeType === 3) out += c.data; else if (c.nodeType === 1 && !SKIPPED.has(c.tagName)) walk(c); } };
    walk(el);
    return out;
  };
  // Only a trailing :visible on a selector branch is ours. Leave strings,
  // escapes, attribute values and nested CSS functions to the browser.
  const visibleBranches = (selector) => {
    const plain = [], filtered = [];
    let start = 0, depth = 0, quote = '', suffix = -1;
    for (let i = 0; i <= selector.length; i++) {
      const ch = selector[i];
      if (ch === '\\') { i++; continue; }
      if (quote) { if (ch === quote) quote = ''; continue; }
      if (ch === '"' || ch === "'") { quote = ch; continue; }
      if (selector.startsWith('/*', i)) {
        const end = selector.indexOf('*/', i + 2);
        if (end < 0) return null;
        i = end + 1;
        continue;
      }
      if (ch === '(' || ch === '[') depth++;
      if (ch === ')' || ch === ']') depth--;
      if (depth) continue;
      if (selector.startsWith(':visible', i)) suffix = i;
      if (ch !== ',' && i < selector.length) continue;
      if (suffix >= start && !selector.slice(suffix + 8, i).trim()) {
        // :is(*) also works for bare :visible or a descendant like div :visible.
        filtered.push(selector.slice(start, suffix) + ':is(*)');
      } else plain.push(selector.slice(start, i));
      start = i + 1;
    }
    if (start !== selector.length + 1 || !filtered.length) return null;
    return { all: [...plain, ...filtered].join(','), plain: plain.join(',') };
  };
  // CSS matches inside each open shadow root as well as in `root`.
  const css = (root, selector) => {
    const branches = selector.includes(':visible') && visibleBranches(selector);
    const scopes = [root, ...(root.shadowRoot ? [root.shadowRoot] : []), ...deep(root).filter((el) => el.shadowRoot).map((el) => el.shadowRoot)];
    const seen = new Set();
    const out = [];
    for (const scope of scopes) {
      const plain = branches && branches.plain ? new Set(scope.querySelectorAll(branches.plain)) : null;
      for (const el of scope.querySelectorAll(branches ? branches.all : selector)) {
        if (seen.has(el) || (branches && !plain?.has(el) && !visible(el))) continue;
        seen.add(el);
        out.push(el);
      }
    }
    return out;
  };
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
      case 'css': return css(root, value);
      case 'text': {
        // Innermost elements whose text matches, hidden ones included (as in
        // Playwright); visibility is for the action or assertion to judge.
        const hits = all(root).filter((el) => matches(textOf(el), value, exact));
        return hits.filter((el) => !hits.some((other) => other !== el && el.contains(other)));
      }
      case 'role': return all(root).filter((el) => roleOf(el) === value && rendered(el)
        && (name === undefined || name === null || matches(nameOf(el), name, exact)));
      case 'label': return all(root).filter((el) => rendered(el) && labelText(el) && matches(labelText(el), value, exact));
      case 'placeholder': return css(root, '[placeholder]').filter((el) => matches(el.getAttribute('placeholder'), value, exact));
      case 'testId': return css(root, '[data-testid]').filter((el) => el.getAttribute('data-testid') === value);
      case 'altText': return css(root, '[alt]').filter((el) => matches(el.getAttribute('alt'), value, exact));
      case 'title': return css(root, '[title]').filter((el) => matches(el.getAttribute('title'), value, exact));
      // Frames by their name or address, for page.frame({name}) / frame({url}).
      case 'frameName': return css(root, 'iframe,frame').filter((el) => matches(el.getAttribute('name') || el.name || '', value, true));
      case 'frameUrl': return css(root, 'iframe,frame').filter((el) => matches(el.src || el.getAttribute('src') || '', value, exact));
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
  const codeWords = /\b(code|otp|one[- ]?time|verif\w*|passcode|pin|2fa|mfa|digit)\b|验证码|校验码|动态码/i;
  const words = (el) => [el.name, el.id, el.getAttribute('autocomplete'), labelText(el), el.getAttribute('placeholder')].filter(Boolean).join(' ').replace(/_/g, ' ').toLowerCase();
  // "Code" also names addresses and offers; those are no sign-in step.
  const plainCode = /\b(zip|postal|post|country|area|region|dial(l?ing)?|currency|language|product|coupon|promo\w*|discount|voucher|referral)[- ]?code\b/i;
  const signInCode = /\b(otp|one[- ]?time|verif\w*|passcode|pin|2fa|mfa|digit)\b|验证码|校验码|动态码/i;
  const isCodeText = (text) => codeWords.test(text) && (signInCode.test(text) || !plainCode.test(text));
  const isCode = (el) => el.type !== 'password' && isCodeText(words(el));
  const valueOf = (el) => (el.isContentEditable ? el.innerText : el.value);
  const checkedOf = (el) => {
    if (el.type === 'checkbox' || el.type === 'radio') return el.checked;
    const aria = el.getAttribute('aria-checked');
    return aria === null ? null : aria === 'true';
  };

  // How to reach the frame element `el` from its document: a short unique
  // locator when there is one, else its position among the frames.
  const hopFor = (el) => {
    const frames = css(document, 'iframe,frame');
    const unique = (sel) => css(document, sel).length === 1;
    const quote = (v) => '"' + v.replace(/["\\]/g, '\\$&') + '"';
    const tag = el.tagName.toLowerCase();
    const name = el.getAttribute('name') || '';
    const title = el.getAttribute('title') || '';
    if (el.id && /^[A-Za-z][\w-]*$/.test(el.id) && unique('#' + el.id)) return { by: { kind: 'css', value: '#' + el.id } };
    if (name && name.length < 80 && unique(tag + '[name=' + quote(name) + ']')) return { by: { kind: 'css', value: tag + '[name=' + quote(name) + ']' } };
    if (title && title.length < 80 && unique(tag + '[title=' + quote(title) + ']')) return { by: { kind: 'css', value: tag + '[title=' + quote(title) + ']' } };
    return { by: { kind: 'css', value: 'iframe,frame' }, nth: frames.indexOf(el) };
  };

  // Geometry alone includes fields staged for the next sign-in step. Report
  // the reason separately: tabindex=-1 alone does not prevent interaction.
  const inspect = (el) => {
    if (!el.isConnected) return { connected: false };
    const tag = el.tagName.toLowerCase();
    const text = tag === 'textarea' || (tag === 'input' && !['checkbox', 'radio', 'button', 'submit', 'reset', 'file', 'image', 'hidden', 'range', 'color'].includes(el.type));
    let aria_hidden = false, inert = false, hidden = false, disabled = el.matches(':disabled');
    for (let n = el; n; n = n.parentElement || n.getRootNode().host) {
      aria_hidden ||= n.getAttribute('aria-hidden') === 'true';
      inert ||= !!n.inert;
      hidden ||= !!n.hidden;
      disabled ||= n.getAttribute('aria-disabled') === 'true';
    }
    const shown = visible(el) && !hidden && (!el.checkVisibility || el.checkVisibility({ opacityProperty: true }));
    const r = el.getBoundingClientRect(), x = r.x + r.width / 2, y = r.y + r.height / 2;
    const offscreen = x < 0 || y < 0 || x >= innerWidth || y >= innerHeight;
    const covered = shown && !offscreen && !helpers.hits.call(el, x, y).ok;
    const enabled = !disabled && !inert;
    const editable = enabled && ((text && !el.readOnly) || el.isContentEditable);
    return { connected: true, tag, role: roleOf(el), input_type: tag === 'input' ? el.type : null,
      visible: shown, enabled, editable, readonly: !!el.readOnly, focused: activeDeep() === el,
      aria_hidden, inert, covered, offscreen, tab_index: el.tabIndex,
      actionable: shown && !aria_hidden && enabled && !covered && !offscreen && (!text || editable) };
  };
  let matchedElement, mouseSeen = false;
  // A covered frame may be the last sign-in step, still in place. Text and
  // other named content in it counts, as it does under an overlay in the page.
  const frameShown = (el, covered) => {
    const r = el.getBoundingClientRect();
    if (r.width <= 20 || r.height <= 20) return false;
    const info = inspect(el);
    // elementFromPoint never finds a frame without pointer events.
    return info.visible && !info.inert && !info.aria_hidden
      && (covered || !info.covered || getComputedStyle(el).pointerEvents === 'none');
  };
  const helpers = ({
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
    // With no spec, `this` is the element (an @ref resolved by the host).
    const found = spec === null ? [this] : find(spec);
    if (matcher === 'toHaveCount') {
      const n = found.length;
      return { pass: n === expected, actual: n };
    }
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
      case 'toBeFocused': return { pass: activeDeep() === el, actual: activeDeep() === el ? 'focused' : 'not focused' };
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
  // A short fingerprint of what a person sees and can use: the address,
  // title, open dialog, alerts, headings and each control's name and state.
  // Animations, clocks and attribute noise do not change it.
  signature() {
    const parts = [location.href, document.title];
    let modal = null;
    try { modal = document.querySelector('dialog:modal'); } catch (e) { modal = null; }
    parts.push(modal ? 'modal:' + norm(labelText(modal)) : '');
    for (const el of all(document)) {
      const role = roleOf(el);
      if (!role || !rendered(el)) continue;
      if (['alert', 'status', 'heading', 'alertdialog'].includes(role)) { parts.push(role + ':' + norm(el.textContent).slice(0, 120)); continue; }
      if (!['button', 'link', 'textbox', 'searchbox', 'checkbox', 'radio', 'combobox', 'listbox', 'slider', 'spinbutton', 'switch', 'tab', 'menuitem'].includes(role)) continue;
      let state = role + ':' + nameOf(el).slice(0, 60);
      if (el.matches(':disabled')) state += ':d';
      const c = checkedOf(el); if (c !== null) state += ':' + c;
      if (el.getAttribute('aria-invalid') === 'true') state += ':i';
      try { if (el.matches(':user-invalid')) state += ':u'; } catch (e) { /* older engines */ }
      if (el.getAttribute('aria-expanded') !== null) state += ':' + el.getAttribute('aria-expanded');
      if (el.tagName === 'SELECT') state += ':' + el.value;
      parts.push(state);
      if (el.tagName === 'IFRAME') parts.push(el.src);
    }
    for (const el of css(document, 'iframe,frame')) if (rendered(el)) parts.push('frame:' + (el.src || '') + ':' + (el.name || ''));
    let h = 2166136261;
    const text = parts.join('\n');
    for (let i = 0; i < text.length; i++) { h ^= text.charCodeAt(i); h = Math.imul(h, 16777619); }
    return (h >>> 0).toString(16) + ':' + parts.length;
  },
  // Resolves when the fingerprint is no longer `sig` (checked on every DOM
  // change, at most every 50 ms), or after `ms` with {changed: false}.
  changeFrom(sig, ms) {
    const self = this;
    return new Promise((resolve) => {
      let done = false;
      let timer = null;
      let pending = null;
      // States that change no DOM (form validity, focus) are caught by a
      // bounded look every 250 ms.
      const tick = setInterval(() => { if (!pending) look(); }, 250);
      const finish = (value) => { if (done) return; done = true; observer.disconnect(); clearTimeout(timer); clearTimeout(pending); clearInterval(tick); resolve(value); };
      const look = () => { pending = null; const now = self.signature(); if (now !== sig) finish({ changed: true, sig: now }); };
      const observer = new MutationObserver(() => { if (!pending) pending = setTimeout(look, 50); });
      observer.observe(document, { subtree: true, childList: true, attributes: true, characterData: true });
      timer = setTimeout(() => { const now = self.signature(); finish(now !== sig ? { changed: true, sig: now } : { changed: false, sig: now }); }, Math.max(0, ms));
      look();
    });
  },
  // After a click: the browser's own form check stopped a submission (it
  // focuses the first invalid field and shows a bubble the DOM lacks).
  formBlocked() {
    const el = activeDeep();
    if (!el || !el.willValidate || el.validity.valid) return null;
    return { name: nameOf(el).slice(0, 60), message: String(el.validationMessage || '').slice(0, 120) };
  },
  // waitForAny: the first condition that holds, checked now and on every DOM
  // change; {matched: null} after `ms`. Conditions the host watches itself
  // (navigation, popup, download, js dialog) are skipped here.
  anyOf(conds, ms) {
    const self = this;
    const seen = (spec) => (matchedElement = find(spec).find(visible));
    // Reuse the same DOM walk for code and error checks within one observation.
    let flags;
    const fields = {};
    const signIn = () => flags ??= self.signIn(fields);
    const check = (c) => {
      switch (c.type) {
        case 'account': case 'password': case 'verification-code': {
          const key = c.type === 'verification-code' ? 'code' : c.type;
          return signIn()[key] && (matchedElement = fields[key]);
        }
        case 'error': {
          const f = signIn();
          let native = false;
          try { native = css(document, 'input,select,textarea').some((el) => el.matches(':user-invalid')); } catch (e) { native = false; }
          return native || !!(f.rejected || f.failed || f.limited || f.browserRejected) || css(document, '[role=alert],[aria-invalid=true]').some((el) => visible(el) && (el.getAttribute('aria-invalid') === 'true' || norm(el.textContent)));
        }
        case 'human-verification': return !!self.verification();
        case 'dialog': { let m = null; try { m = document.querySelector('dialog:modal'); } catch (e) { m = null; } return !!m || css(document, '[aria-modal=true],[role=dialog],[role=alertdialog]').some(visible); }
        case 'url': return self.urlMatches(c.url);
        case 'navigation': case 'popup': case 'download': case 'js-dialog': return false;
        default: break;
      }
      if (c.selector) return seen({ kind: 'css', value: c.selector });
      if (c.role) return seen({ kind: 'role', value: c.role, name: c.name, exact: c.exact });
      if (c.text) return seen({ kind: 'text', value: c.text, exact: c.exact });
      if (c.label) return seen({ kind: 'label', value: c.label, exact: c.exact });
      if (c.placeholder) return seen({ kind: 'placeholder', value: c.placeholder, exact: c.exact });
      if (c.testId) return seen({ kind: 'testId', value: c.testId });
      return false;
    };
    const first = () => {
      flags = undefined;
      for (let i = 0; i < conds.length; i++) {
        matchedElement = null;
        try { if (check(conds[i])) return i; } catch (e) { if (String(e).includes('valid selector')) throw e; }
      }
      return null;
    };
    if (ms === null) return first();
    return new Promise((resolve) => {
      let done = false;
      let timer = null;
      let pending = null;
      const tick = setInterval(() => { if (!pending) look(); }, 250);
      const finish = (value) => { if (done) return; done = true; observer.disconnect(); clearTimeout(timer); clearTimeout(pending); clearInterval(tick); resolve(value); };
      const look = () => { pending = null; const i = first(); if (i !== null) finish({ matched: i }); };
      const observer = new MutationObserver(() => { if (!pending) pending = setTimeout(look, 30); });
      observer.observe(document, { subtree: true, childList: true, attributes: true, characterData: true });
      timer = setTimeout(() => finish({ matched: first() }), Math.max(0, ms));
      look();
    });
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

  inspect() { return inspect(this); },
  // Only the local terminal calls these. Bind the confirmation to the original
  // element, not to a selector or whichever field happens to be focused later.
  otpTarget() {
    if (location.protocol !== 'https:' || self.origin !== location.origin || !isSecureContext || helpers.verification()) return null;
    const el = activeDeep();
    if (!el || !inspect(el).actionable) return null;
    if (el.matches('iframe,frame')) return el;
    if (!el.matches('input') || el.value || !['text', 'tel', 'number'].includes(el.type)) return null;
    const otp = /one[- ]?time|\botp\b|verif\w*|passcode|2fa|mfa|验证码|校验码|动态码/.test(words(el));
    return otp && (el.maxLength < 0 || el.maxLength >= 4) ? el : null;
  },
  otpOrigin() { return helpers.otpTarget() === this ? location.origin : null; },
  enterOtp(origin, code) {
    if (helpers.otpOrigin.call(this) !== origin || (this.maxLength >= 0 && this.maxLength < code.length)) return false;
    return document.execCommand('insertText', false, code);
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
    const describe = (n) => n ? n.tagName.toLowerCase() + (n.id ? '#' + n.id : '') : 'nothing: the point is outside the view';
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
  // One isolated world per document, regardless of process or site.
  probe(conditions) {
    const matched = conditions ? helpers.anyOf(conditions, null) : null;
    const frames = matched === null ? css(document, 'iframe,frame').filter((el) => frameShown(el, conditions && conditions.every((c) => !c.type))) : [];
    const flags = conditions ? null : { ...helpers.signIn(), unreached: frames.length, human: !!helpers.verification() };
    return { flags, matched, hops: frames.slice(0, 30).map(hopFor) };
  },
  matchedElement() { return matchedElement; },
  // Notes the next mouse movement that reaches this document.
  watchMouse() {
    mouseSeen = false;
    const seen = () => { mouseSeen = true; };
    for (const type of ['pointermove', 'mousemove']) addEventListener(type, seen, { capture: true, once: true, passive: true });
  },
  mouseSeen() { return mouseSeen; },
  // Flags only. The matched controls stay in the isolated world.
  signIn(fields = {}) {
    const roots = [];
    const walk = (root) => {
      roots.push(root);
      for (const el of root.querySelectorAll('*')) {
        if (el.shadowRoot) walk(el.shadowRoot);
      }
    };
    walk(document);
    const shown = (el) => {
      const r = el.getBoundingClientRect();
      const style = getComputedStyle(el);
      return r.width > 0 && r.height > 0 && style.visibility !== 'hidden' && style.display !== 'none' && !el.closest('[hidden],[aria-hidden="true"]');
    };
    const inputs = roots.flatMap((r) => [...r.querySelectorAll('input,textarea')]).filter((el) => {
      const info = inspect(el);
      return info.actionable && info.editable;
    });
    const type = (el) => (el.getAttribute('type') || 'text').toLowerCase();
    fields.password = inputs.find((el) => type(el) === 'password');
    const password = !!fields.password;
    const singleChar = inputs.filter((el) => el.maxLength === 1 && type(el) !== 'password');
    fields.code = singleChar.length >= 4 ? singleChar[0] : inputs.find(isCode);
    const code = !!fields.code;
    const accountWords = /\b(user(name)?|e-?mail|login|account|phone|mobile|apple ?id|id)\b|账号|用户名|邮箱|手机/;
    fields.account = inputs.find((el) => !['password', 'search', 'hidden', 'checkbox', 'radio', 'submit', 'button'].includes(type(el))
      && el.getAttribute('role') !== 'searchbox' && !isCodeText(words(el))
      && (['email', 'tel'].includes(type(el)) || /username|email/.test(el.getAttribute('autocomplete') || '') || accountWords.test(words(el))));
    const texts = (selector) => roots.flatMap((r) => [...r.querySelectorAll(selector)]).filter(shown).map((el) => (el.innerText || '').toLowerCase()).join(' \n ');
    const alerts = texts('[role=alert],[aria-live=assertive],.error,.errors,.alert,[class*="error" i],[id*="error" i]')
      + ' ' + (inputs.some((el) => el.getAttribute('aria-invalid') === 'true') ? 'invalid-field' : '');
    const near = texts('form,fieldset,legend,h1,h2,h3,label,p,[role=dialog]');
    const has = (text, re) => re.test(text);
    // A lone account field counts only where the page reads as a sign-in;
    // a contact form's email field is not one.
    const context = has((document.title + ' ' + near + ' ' + texts('button,[role=button],a') + ' ' + roots.flatMap((r) => [...r.querySelectorAll('input[type=submit],input[type=button]')]).map((b) => b.value).join(' ')).toLowerCase(),
      /sign ?in|log ?in|login|sign ?on|identity|authenticat|continue with|登录|登入|身份|帐号|账号/);
    const failure = /could not sign you in|couldn['’]t sign you in|sign[- ]?in failed|authentication failed|unable to sign in|login failed|登录失败|无法登录/;
    const failed = has(alerts, failure);
    // Some providers put the reason in a plain div below the sign-in error.
    const unsupported = /this browser or app may not be secure|(?:此|这个)浏览器或应用可能不安全/i;
    const flags = {
      password, code, account: !!fields.account && (context || password || fields.account.autocomplete === 'username'),
      browserRejected: has(alerts, unsupported) || ((failed || has(near, failure)) && has(norm(document.body?.innerText), unsupported)),
      rejected: has(alerts, /incorrect|wrong|invalid|not (correct|recognized|valid)|doesn['’]t match|didn['’]t match|invalid-field|密码错误|不正确|错误/),
      // "Try again later" alone also ends ordinary failures, so it counts
      // as a rate limit only when nothing says the sign-in failed.
      limited: has(alerts + ' ' + near, /too many|rate limit|temporarily (locked|blocked)|次数过多/)
        || (has(alerts + ' ' + near, /try again later|稍后再试/) && !failed),
      failed,
      email: code && has(near, /e-?mail|inbox|邮箱|邮件/),
      sms: code && has(near, /\bsms\b|text message|phone|mobile|短信|手机/),
      app: code && has(near, /authenticator|auth app|authentication app|验证器/),
      device: !password && !code && has(near, /approve (this )?sign[- ]?in|check your (phone|device)|confirm on your (phone|device)|notification to your|trusted device|在您的设备上确认/),
      loading: document.readyState !== 'complete',
    };
    return flags;
  },
  // A compact, prioritized view of this document for browserUse.snapshot():
  // what a person would act on or read first. Returns {json, els}: the
  // description, and the elements that get references. Field values are
  // shown only where they are not secret-like.
  snapshot(options) {
    const opts = options || {};
    const limit = Math.max(1, Math.min(opts.limit || 80, 400));
    let root = document;
    if (opts.root) {
      const found = find(opts.root);
      if (found.length === 0) return { json: JSON.stringify({ error: 'scope_not_found' }), els: [] };
      root = found[0];
    }
    const modal = (() => { try { return document.querySelector('dialog:modal'); } catch (e) { return null; } })()
      || [...document.querySelectorAll('[aria-modal=true]')].find(rendered) || null;
    const INTERACTIVE = new Set(['button', 'link', 'textbox', 'searchbox', 'checkbox', 'radio', 'combobox', 'listbox', 'option', 'slider', 'spinbutton', 'switch', 'tab', 'menuitem', 'menuitemcheckbox', 'menuitemradio', 'treeitem']);
    const TEXTROLES = new Set(['heading', 'alert', 'status', 'log', 'alertdialog']);
    const SECRET_WORDS = /pass(word|code)?|secret|token|api[-_ ]?key|apikey|private|\botp\b|one[- ]?time|cvc|cvv|card ?number|\bssn\b|\bpin\b|密码|验证码|密钥/i;
    const looksSecret = (v) => /^(sk|pk|rk|ghp|gho|ghs|xox[abprs]|AKIA)[-_][-_A-Za-z0-9]{6,}/.test(v)
      || (/^[A-Za-z0-9_\-+/=.]{24,}$/.test(v) && /\d/.test(v) && /[A-Za-z]/.test(v));
    const short = (t, n) => { const v = norm(t); return v.length > n ? v.slice(0, n) + '…' : v; };
    // Key- or token-like words inside a text are hidden, the rest is kept.
    const scrub = (t) => t.replace(/\b(?:sk|pk|rk|ghp|gho|ghs|xox[abprs]|AKIA)[-_][-_A-Za-z0-9]{6,}|\b(?=[A-Za-z0-9_\-]*\d)(?=[A-Za-z0-9_\-]*[A-Za-z])[A-Za-z0-9_\-]{32,}\b|\beyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{4,}/g, '[hidden]');
    const valueFor = (el) => {
      const tag = el.tagName;
      const type = (el.getAttribute('type') || '').toLowerCase();
      if (tag === 'SELECT') return { value: short([...el.selectedOptions].map((o) => o.label || o.text).join(', '), 60) };
      if (!(tag === 'INPUT' || tag === 'TEXTAREA' || el.isContentEditable)) return null;
      if (['checkbox', 'radio', 'button', 'submit', 'reset', 'image', 'file', 'hidden', 'range', 'color'].includes(type)) return null;
      const v = String(valueOf(el) == null ? '' : valueOf(el));
      if (!v) return { value: '' };
      const words = [el.getAttribute('name'), el.id, el.getAttribute('autocomplete'), labelText(el), el.getAttribute('placeholder')].join(' ');
      if (type === 'password' || el.maxLength === 1 || isCode(el) || SECRET_WORDS.test(words) || /cc-|one-time-code|password/.test(el.getAttribute('autocomplete') || '') || looksSecret(v)) return { hidden: true };
      return { value: scrub(short(v, 60)) };
    };
    const contextOf = (el) => {
      for (let node = el.parentNode || el.host; node; node = node.parentNode || node.host) {
        if (node.nodeType !== 1) continue;
        const role = roleOf(node);
        if (['dialog', 'alertdialog', 'region', 'form', 'navigation', 'group', 'search'].includes(role) || node.tagName === 'SECTION' || node.tagName === 'FIELDSET') {
          let name = labelText(node);
          if (!name && node.tagName === 'FIELDSET') { const legend = node.querySelector('legend'); if (legend) name = norm(legend.textContent); }
          if (!name) { const h = node.querySelector('h1,h2,h3,h4,[role=heading]'); if (h) name = norm(h.textContent); }
          if (name) return short(name, 40);
        }
      }
      return '';
    };
    const inViewport = (el) => { const r = el.getBoundingClientRect(); return r.bottom > 0 && r.right > 0 && r.top < innerHeight && r.left < innerWidth; };
    const insideControl = (el, labels) => { for (let n = el.parentElement; n; n = n.parentElement) { if (INTERACTIVE.has(roleOf(n)) || (labels && n.tagName === 'LABEL')) return true; } return false; };
    // Sites hide the real file input and style its label or a button instead;
    // it still takes files as long as the part of the page around it shows.
    const fileInput = (el) => el.tagName === 'INPUT' && el.type === 'file';
    const offered = (el) => rendered(el) || (el.parentElement && rendered(el.parentElement)) || [...(el.labels || [])].some(rendered);
    const candidates = [];
    let closedShadow = 0;
    let behind = 0;
    for (const el of all(root)) {
      if (el.tagName === 'IFRAME' || el.tagName === 'FRAME') {
        if (!rendered(el)) continue;
        if (modal && !modal.contains(el)) { behind++; continue; }
        candidates.push({ el, kind: 'frame', prio: 2 });
        continue;
      }
      // A custom element with no open shadow root may hide a closed one.
      if (el.tagName.includes('-') && !el.shadowRoot && el.childElementCount === 0 && !norm(el.textContent) && rendered(el)) closedShadow++;
      if (fileInput(el)) {
        if (!offered(el)) continue;
        if (modal && !modal.contains(el)) { behind++; continue; }
        candidates.push({ el, kind: 'control', role: 'file input', prio: modal ? 0 : 2 });
        continue;
      }
      const role = roleOf(el);
      const interactive = INTERACTIVE.has(role) || el.tagName === 'SUMMARY' || el.isContentEditable && !(el.parentElement && el.parentElement.isContentEditable);
      if (!interactive && !TEXTROLES.has(role) && !el.hasAttribute('aria-live')) {
        // Short text that is not part of a control or a label.
        if (['LABEL', 'LEGEND', 'OPTION', 'SCRIPT', 'STYLE'].includes(el.tagName)) continue;
        const own = [...el.childNodes].filter((n) => n.nodeType === 3).map((n) => n.textContent).join(' ');
        const text = norm(own);
        if (!text || text.length > 160 || el.childElementCount > 2 || !rendered(el) || insideControl(el, true)) continue;
        if (modal && !modal.contains(el)) { behind++; continue; }
        candidates.push({ el, kind: 'text', role: 'text', text, prio: modal ? 3 : inViewport(el) ? 6 : 7 });
        continue;
      }
      if (!rendered(el)) continue;
      if (!interactive && !norm(el.textContent)) continue;
      if (interactive && insideControl(el, false) && role !== 'option') continue;
      if (modal && !modal.contains(el)) { behind++; continue; }
      let prio;
      if (modal) prio = 0;
      else if (['alert', 'status', 'log', 'alertdialog'].includes(role) || el.hasAttribute('aria-live')) prio = 1;
      else if (interactive) prio = inViewport(el) ? 2 : 5;
      else prio = 4;
      candidates.push({ el, kind: interactive ? 'control' : 'text', role, prio });
    }
    const chosen = [...candidates].sort((a, b) => a.prio - b.prio).slice(0, limit);
    const keep = new Set(chosen);
    const items = [];
    const els = [];
    for (const c of candidates) {
      if (!keep.has(c)) continue;
      const el = c.el;
      const item = { kind: c.kind, role: c.role || 'frame' };
      if (c.kind === 'frame') {
        item.name = short(el.getAttribute('title') || el.getAttribute('name') || el.getAttribute('aria-label') || '', 60);
        item.el = els.length; els.push(el);
      } else if (c.kind === 'text') {
        const t = c.text || norm(el.innerText || el.textContent);
        if (!t) continue;
        if (c.role === 'heading') item.level = Number((el.tagName.match(/^H(\d)$/) || [])[1] || el.getAttribute('aria-level') || 0) || undefined;
        item.name = scrub(short(t, 120));
      } else {
        item.name = scrub(short(nameOf(el), 80));
        const v = fileInput(el) ? { value: short([...el.files].map((f) => f.name).join(', '), 60) } : valueFor(el);
        if (v) Object.assign(item, v);
        const states = [];
        const checked = checkedOf(el);
        if (checked === true) states.push('checked');
        else if (checked === false && ['checkbox', 'radio', 'switch', 'menuitemcheckbox', 'menuitemradio'].includes(c.role)) states.push('unchecked');
        if (el.matches && el.matches(':disabled') || el.getAttribute('aria-disabled') === 'true') states.push('disabled');
        if (el.readOnly) states.push('readonly');
        if (el.required) states.push('required');
        if (el.getAttribute('aria-expanded') !== null) states.push(el.getAttribute('aria-expanded') === 'true' ? 'expanded' : 'collapsed');
        let userInvalid = false;
        try { userInvalid = el.matches(':user-invalid'); } catch (e) { userInvalid = false; }
        // The browser's own form check (a bubble, not part of the page).
        if (userInvalid && el.validationMessage) states.push('invalid: ' + short(el.validationMessage, 80));
        else if (el.getAttribute('aria-invalid') === 'true' || userInvalid) states.push('invalid');
        if (fileInput(el)) {
          // Clicking opens the system's file dialog, which nothing here can use.
          states.push((el.multiple ? 'multiple, ' : '') + 'use setInputFiles');
          item.states = states;
          item.el = els.length; els.push(el);
          item.ctx = contextOf(el);
          if (modal) item.dialog = true;
          items.push(item);
          continue;
        }
        const info = inspect(el);
        if (info.aria_hidden) states.push('aria-hidden');
        if (info.inert) states.push('inert');
        if (info.covered) states.push('covered');
        if (!info.visible) states.push('hidden');
        if (info.offscreen) states.push('offscreen');
        if (!info.actionable) states.push('not-actionable');
        if (states.length) item.states = states;
        item.el = els.length; els.push(el);
      }
      item.ctx = contextOf(el);
      if (modal && modal.contains(el)) item.dialog = true;
      items.push(item);
    }
    // Context is shown only where it tells same-named controls apart.
    const key = (i) => i.role + '\u0000' + i.name;
    const counts = new Map();
    for (const i of items) counts.set(key(i), (counts.get(key(i)) || 0) + 1);
    for (const i of items) if (!(counts.get(key(i)) > 1) || !i.ctx) delete i.ctx;
    const out = { items, total: candidates.length, shown: items.length, behind, closedShadow, title: document.title.slice(0, 120), url: location.href };
    if (modal) out.dialog = short(labelText(modal) || (modal.querySelector('h1,h2,h3') || {}).textContent || 'dialog', 60);
    return { json: JSON.stringify(out), els };
  },
  frameInfo() {
    let name = '';
    try { name = window.name || ''; } catch (e) { name = ''; }
    return { url: location.href, title: document.title.slice(0, 120), name: name.slice(0, 80) };
  },
  // How to reach each frame of this document (open shadow roots included):
  // a short unique locator when there is one, else its position.
  frameHops() {
    return css(document, 'iframe,frame').slice(0, 40).map((el) => ({ ...hopFor(el),
      name: (el.getAttribute('name') || '').slice(0, 80), title: (el.getAttribute('title') || '').slice(0, 80), visible: visible(el) }));
  },
  // What keeps a person from using the element `this` at all: an open modal
  // dialog it is not part of, or an inert ancestor. Null when nothing does.
  blockedBy() {
    let modal = null;
    try { modal = document.querySelector('dialog:modal'); } catch (e) { modal = null; }
    if (modal && !modal.contains(this)) return 'an open dialog' + (labelText(modal) ? ' "' + labelText(modal).slice(0, 40) + '"' : '');
    for (let n = this; n; n = n.parentElement) if (n.inert) return 'an inert part of the page';
    return null;
  },
  // The hop to the frame `this`, as frames() lists it.
  hopOf() {
    return hopFor(this);
  },
  // Short descriptions of what `spec` matches, for an AMBIGUOUS error.
  candidates(spec) {
    const seen = find(spec).slice(0, 5).map((el) => {
      const role = roleOf(el) || el.tagName.toLowerCase();
      let ctx = '';
      for (let node = el.parentNode || el.host; node && !ctx; node = node.parentNode || node.host) {
        if (node.nodeType !== 1) continue;
        if (['dialog', 'region', 'form', 'navigation'].includes(roleOf(node)) || node.tagName === 'SECTION' || node.tagName === 'FIELDSET') ctx = labelText(node) || norm((node.querySelector('h1,h2,h3,legend') || {}).textContent || '');
      }
      const name = norm(nameOf(el)).slice(0, 60);
      return { el, name, text: role + ' "' + name + '"' + (ctx ? ' in ' + ctx.slice(0, 40) : '') + (visible(el) ? '' : ' (hidden)') };
    });
    // Two equal lines say nothing about which is which: an icon's own text
    // and the place in the view tell them apart.
    return seen.map(({ el, name, text }) => {
      if (seen.filter((other) => other.text === text).length < 2) return text;
      const shown = norm(el.innerText).slice(0, 40);
      const box = el.getBoundingClientRect();
      return text + (shown === name ? '' : shown ? ' showing "' + shown + '"' : ' without text')
        + ` at x=${Math.round(box.x)} y=${Math.round(box.y)}, ${Math.round(box.width)}x${Math.round(box.height)}`;
    });
  },
  center() { this.scrollIntoView({ block: 'center', inline: 'nearest', behavior: 'instant' }); },
  focus() {
    this.focus();
    return activeDeep() === this || this.contains(activeDeep());
  },
  // Chooses an <option> by value, else by its visible label, and fires the
  // events a user's choice fires. `by` limits the match to one of the two.
  selectOption(wanted, by) {
    if (this.tagName !== 'SELECT') return { ok: false, reason: 'not_select' };
    const options = [...this.options];
    const option = (by !== 'label' && options.find((o) => o.value === wanted))
      || (by !== 'value' && options.find((o) => o.label.trim() === wanted.trim() || o.text.trim() === wanted.trim()));
    if (!option) return { ok: false, reason: 'no_option', options: options.slice(0, 20).map((o) => (by === 'label' ? o.label.trim() : o.value)) };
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
    return activeDeep() === this || this.contains(activeDeep());
  },
  currentValue() {
    return this.isContentEditable ? this.innerText : this.value;
  },
  text() {
    return this.textContent;
  },
  // What the page shows, for the message of a wait that ran out: its headings,
  // those of an open dialog first, or else the start of its text.
  pageNow() {
    const short = (s, max) => { const t = (s || '').replace(/\s+/g, ' ').trim(); return t.length > max ? t.slice(0, max) + '…' : t; };
    const heads = [...document.querySelectorAll('h1,h2,h3,[role=heading]')].filter(visible);
    const inDialog = (el) => !!el.closest('dialog,[role=dialog],[role=alertdialog]');
    const shows = [...new Set([...heads.filter(inDialog), ...heads.filter((el) => !inDialog(el))].map((el) => short(el.innerText, 80)))].filter(Boolean).slice(0, 5);
    return { title: short(document.title, 80), url: location.href, shows: shows.length ? shows : [short(document.body?.innerText, 200)].filter(Boolean) };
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
return helpers;
})()
