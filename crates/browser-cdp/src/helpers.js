// Trusted helpers, called with Runtime.callFunctionOn in an isolated world.
// Page scripts cannot see or replace them, and they never run user code.
({
  // Without `nth` the selector must match exactly one element; with `nth`
  // (negative counts from the end) it picks that match or reports 0.
  resolve(selector, nth) {
    const found = document.querySelectorAll(selector);
    if (nth === null || nth === undefined) return found.length === 1 ? found[0] : found.length;
    const index = nth < 0 ? found.length + nth : nth;
    return found[index] || 0;
  },
  count(selector) {
    return document.querySelectorAll(selector).length;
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
    const nameOf = (el) => {
      const label = el.getAttribute('aria-label') || (el.labels && el.labels[0] && el.labels[0].innerText)
        || el.getAttribute('placeholder') || el.getAttribute('title') || el.getAttribute('alt') || el.innerText || el.value || '';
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
})
