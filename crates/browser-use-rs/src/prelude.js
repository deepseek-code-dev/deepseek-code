// Native Browser prelude. Trusted; evaluated before the user body in a fresh
// QuickJS realm. It exposes `page`, `browserUse`, `console` and `log`, deletes
// every raw bridge, and offers nothing else: no tools.call, require, files,
// network, process, environment, raw CDP or Vault.
(() => {
  const parse = JSON.parse;
  const stringify = JSON.stringify;
  const rawCall = __toolscript_host_call;
  const rawLog = __toolscript_log;
  const args = parse(__toolscript_args);
  for (const name of ['__toolscript_host_call', '__toolscript_log', '__toolscript_sleep', '__toolscript_args', '__toolscript_config']) {
    delete globalThis[name];
  }
  const ErrorCtor = Error;
  const StringCtor = String;
  const freeze = Object.freeze;
  const toSource = Function.prototype.toString;

  class BrowserError extends ErrorCtor {
    constructor(reason, message) {
      super(StringCtor(message));
      this.name = 'BrowserError';
      this.reason = StringCtor(reason);
      this.code = this.reason;
    }
  }

  async function op(name, value) {
    const reply = parse(await rawCall(name, value));
    if (reply && reply.ok === true) return reply.value;
    const info = (reply && reply.error) || {};
    throw new BrowserError(info.code || 'failed', info.message || name + ' failed');
  }

  const unsupported = (owner, name) => {
    throw new BrowserError('unsupported', `${owner}.${StringCtor(name)} is not supported by the native Browser. Supported: ${SUPPORTED[owner] || 'see browserUse.help()'}`);
  };
  // Unknown members fail loudly instead of returning undefined.
  const strict = (owner, target) => new Proxy(freeze(target), {
    get(object, key) {
      if (typeof key === 'symbol' || key in object) return object[key];
      if (key === 'then') return undefined;
      return unsupported(owner, key);
    },
    set() { throw new BrowserError('read_only', `${owner} is read-only`); },
  });

  const selectorOf = (value) => {
    if (typeof value !== 'string' || value.length === 0) {
      const got = value === null ? 'null' : value === '' ? 'an empty string' : Array.isArray(value) ? 'an array' : typeof value === 'object' ? `an object with ${Object.keys(value).slice(0, 5).join(', ') || 'no fields'}` : typeof value;
      throw new BrowserError('invalid_argument', `expected a CSS selector string or an @ref, got ${got}. page.waitForAny returns {matched, index}; pass its selector again to act on the element`);
    }
    return value;
  };
  const optionsOf = (value) => (value === undefined || value === null ? {} : value);
  const timeoutOf = (options) => {
    const { timeout } = optionsOf(options);
    return timeout === undefined ? {} : { timeout };
  };

  const SUPPORTED = {
    page: 'goto, goBack, goForward, reload, title, url, content, evaluate, locator, frameLocator, frame, frames, mainFrame, dragAndDrop, waitForResponse, waitForRequest, waitForDownload, waitForPopup, handleDialogs, dialogs, route, unroute, pdf, getByRole, getByText, getByLabel, getByPlaceholder, getByTestId, getByAltText, getByTitle, fill, click, clickAndObserve, dblclick, hover, press, type, check, uncheck, selectOption, textContent, innerText, getAttribute, inputValue, inspect, isVisible, isChecked, setInputFiles, waitForSelector, waitForAny, waitForURL, waitForLoadState, waitForFunction, waitForTimeout, keyboard, screenshot',
    locator: 'locator, getByRole, getByText, getByLabel, getByPlaceholder, getByTestId, getByAltText, getByTitle, fill, clear, click, clickAndObserve, dblclick, hover, press, type, pressSequentially, check, uncheck, setChecked, selectOption, setInputFiles, dragTo, frameLocator, contentFrame, count, textContent, innerText, innerHTML, getAttribute, inputValue, inspect, isVisible, isHidden, isEnabled, isDisabled, isChecked, boundingBox, waitFor, evaluate, scrollIntoViewIfNeeded, screenshot, nth, first, last',
    browserUse: 'args, help, close, closeTab, newTab, detach, status, events, extensions, openExtensionPage, snapshot, observe, frames, getBrowserState, signInState, targets, attach, resumeAfterVerification',
    expect: 'toBeVisible, toBeHidden, toBeEnabled, toBeDisabled, toBeChecked, toBeFocused, toBeEditable, toBeEmpty, toBeAttached, toHaveText, toContainText, toHaveValue, toHaveCount, toHaveAttribute, toHaveClass, toHaveURL, toHaveTitle, not',
  };

  const nthOf = (value) => {
    if (!Number.isInteger(value)) throw new BrowserError('invalid_argument', 'nth needs an integer (negative counts from the end)');
    return value;
  };
  const textOf = (value, what) => {
    if (typeof value !== 'string' || value.length === 0) throw new BrowserError('invalid_argument', `expected ${what} as a non-empty string`);
    return value;
  };
  // A string, or a RegExp sent as {regex: {source, flags}}.
  const textArg = (value, what) => {
    if (value instanceof RegExp) return { regex: { source: value.source, flags: value.flags.replace(/[gyd]/g, '') } };
    if (typeof value === 'string') return value;
    throw new BrowserError('invalid_argument', `${what} must be a string or a RegExp`);
  };
  const exactOf = (spec, options) => {
    const { exact } = optionsOf(options);
    if (exact !== undefined) spec.exact = exact === true;
    return spec;
  };
  const SPECS = {
    locator: (css) => ({ kind: 'css', value: selectorOf(css) }),
    getByText: (text, options) => exactOf({ kind: 'text', value: textArg(text, 'getByText') }, options),
    getByRole: (role, options) => {
      const spec = { kind: 'role', value: textOf(role, 'a role') };
      const { name } = optionsOf(options);
      if (name !== undefined) spec.name = textArg(name, 'name');
      return exactOf(spec, options);
    },
    getByLabel: (text, options) => exactOf({ kind: 'label', value: textArg(text, 'getByLabel') }, options),
    getByPlaceholder: (text, options) => exactOf({ kind: 'placeholder', value: textArg(text, 'getByPlaceholder') }, options),
    getByTestId: (id) => ({ kind: 'testId', value: textOf(id, 'a test id') }),
    getByAltText: (text, options) => exactOf({ kind: 'altText', value: textArg(text, 'getByAltText') }, options),
    getByTitle: (text, options) => exactOf({ kind: 'title', value: textArg(text, 'getByTitle') }, options),
  };
  // File names for setInputFiles: the host decides which folder they come from.
  const filesOf = (files) => {
    const list = Array.isArray(files) ? files : [files];
    if (list.length === 0 || !list.every((f) => typeof f === 'string' && f.length > 0)) {
      throw new BrowserError('invalid_argument', 'setInputFiles takes a file name or a list of file names in the folder the host allowed');
    }
    return list;
  };
  // Lets expect() find the target of a locator proxy.
  const TARGETS = new WeakMap();
  const done = (promise) => promise.then(() => undefined);

  // `nth` is undefined for a locator that must match exactly one element.
  function makeLocator(spec, nth, frames = []) {
    const target = nth === undefined ? { by: spec } : { by: spec, nth };
    if (frames.length > 0) target.frames = frames;
    const link = nth === undefined ? { spec } : { spec, nth };
    const call = (name, extra, options) => op(name, { ...target, ...extra, ...timeoutOf(options) });
    const read = (what, arg, options) => call('read', arg === undefined ? { what } : { what, arg }, options);
    const children = {};
    for (const [name, build] of Object.entries(SPECS)) {
      children[name] = (...args) => makeLocator({ ...build(...args), parent: link }, undefined, frames);
    }
    const self = nth === undefined ? { by: spec } : { by: spec, nth };
    const locator = strict('locator', {
      ...children,
      fill: (value, options) => done(call('fill', { value: StringCtor(value) }, options)),
      clear: (options) => done(call('fill', { value: '' }, options)),
      click: (options) => {
        const { clickCount } = optionsOf(options);
        return done(call(clickCount === 2 ? 'dblclick' : 'click', {}, options));
      },
      dblclick: (options) => done(call('dblclick', {}, options)),
      // One click, then what changed on the page (see browserUse.observe).
      clickAndObserve: (options) => {
        const { timeout, observeTimeout, until } = optionsOf(options);
        return op('clickAndObserve', { ...target, ...(timeout === undefined ? {} : { timeout }), ...(observeTimeout === undefined ? {} : { observeTimeout }), ...(until === undefined ? {} : { until }) });
      },
      hover: (options) => done(call('hover', {}, options)),
      press: (key, options) => done(call('press', { key: textOf(key, 'a key name') }, options)),
      type: (text, options) => done(call('type', { text: StringCtor(text) }, options)),
      pressSequentially: (text, options) => done(call('type', { text: StringCtor(text) }, options)),
      check: (options) => done(call('check', { checked: true }, options)),
      uncheck: (options) => done(call('check', { checked: false }, options)),
      setChecked: (checked, options) => done(call('check', { checked: checked === true }, options)),
      selectOption: (value, options) => {
        // Playwright's {label} and {value}; a plain string is tried as both.
        const what = "an option value or label (or {value} or {label})";
        const by = value && typeof value === 'object' && !Array.isArray(value) ? Object.keys(value) : [];
        if (by.length !== 1 || !['label', 'value'].includes(by[0])) return call('selectOption', { value: textOf(value, what) }, options);
        return call('selectOption', { value: textOf(value[by[0]], what), match: by[0] }, options);
      },
      setInputFiles: (files, options) => done(call('setInputFiles', { files: filesOf(files) }, options)),
      dragTo: (other, options) => {
        const to = TARGETS.get(other);
        if (!to) throw new BrowserError('invalid_argument', 'dragTo needs a locator');
        if (stringify(to.frames || []) !== stringify(frames)) throw new BrowserError('invalid_argument', 'dragTo works within one frame');
        return done(call('dragTo', { to: to.nth === undefined ? { by: to.by } : { by: to.by, nth: to.nth } }, options));
      },
      frameLocator: (selector) => makeFrame([...frames, { by: { kind: 'css', value: selectorOf(selector), parent: link } }]),
      contentFrame: () => makeFrame([...frames, self]),
      count: async () => {
        const total = await op('count', frames.length > 0 ? { by: spec, frames } : { by: spec });
        if (nth === undefined) return total;
        const index = nth < 0 ? total + nth : nth;
        return index >= 0 && index < total ? 1 : 0;
      },
      textContent: (options) => call('textContent', {}, options),
      innerText: (options) => read('innerText', undefined, options),
      innerHTML: (options) => read('innerHTML', undefined, options),
      getAttribute: (name, options) => read('getAttribute', textOf(name, 'an attribute name'), options),
      inputValue: (options) => read('inputValue', undefined, options),
      inspect: (options) => read('inspect', undefined, options),
      isVisible: () => read('isVisible'),
      isHidden: async () => !(await read('isVisible')),
      isEnabled: () => read('isEnabled'),
      isDisabled: async () => !(await read('isEnabled')),
      isChecked: () => read('isChecked'),
      boundingBox: (options) => read('boundingBox', undefined, options),
      waitFor: (options) => {
        const { state = 'visible' } = optionsOf(options);
        return done(call('waitFor', { state }, options));
      },
      evaluate(fn, ...rest) {
        return op('elementEvaluate', { ...target, ...evaluateArgs(fn, rest, 'locator.evaluate') });
      },
      scrollIntoViewIfNeeded: () => done(op('elementEvaluate', { ...target, source: '(el) => el.scrollIntoView({block: "center", inline: "center"})', hasArg: false })),
      screenshot: (options) => {
        if (options !== undefined && Object.keys(options).length > 0) {
          throw new BrowserError('invalid_argument', 'locator.screenshot() takes no options; the host chooses the file');
        }
        return op('screenshot', target);
      },
      nth: (index) => makeLocator(spec, nthOf(index), frames),
      first: () => makeLocator(spec, 0, frames),
      last: () => makeLocator(spec, -1, frames),
    });
    TARGETS.set(locator, target);
    return locator;
  }

  const ON_PAGE = (build) => (...args) => makeLocator(build(...args));

  // A live frame locator, unlike the metadata returned by page.frames().
  function makeFrame(frames) {
    const inside = {};
    for (const [name, build] of Object.entries(SPECS)) {
      inside[name] = (...args) => makeLocator(build(...args), undefined, frames);
    }
    return strict('frameLocator', {
      ...inside,
      url: async () => (await op('frameInfo', { frames })).url,
      title: async () => (await op('frameInfo', { frames })).title,
      name: async () => (await op('frameInfo', { frames })).name,
      // Runs on the frame's root element, so it reaches frames of other sites
      // too; what it sees is the document, not the variables of its scripts.
      evaluate: (fn, ...rest) => {
        const { source, ...arg } = evaluateArgs(fn, rest, 'frame.evaluate');
        return op('elementEvaluate', { by: SPECS.locator(':root'), frames, source: `(root, arg) => (${source}\n)(arg)`, ...arg });
      },
      frameLocator: (selector) => makeFrame([...frames, { by: SPECS.locator(selector) }]),
      waitForAny: (conditions, options) => op('waitForAny', { conditions: anyConditions(conditions), frames, ...timeoutOf(options) }),
      first: () => makeFrame([...frames.slice(0, -1), { ...frames[frames.length - 1], nth: 0 }]),
      last: () => makeFrame([...frames.slice(0, -1), { ...frames[frames.length - 1], nth: -1 }]),
      nth: (index) => makeFrame([...frames.slice(0, -1), { ...frames[frames.length - 1], nth: nthOf(index) }]),
    });
  }

  const anyConditions = (conditions) => {
    if (!Array.isArray(conditions)) throw new BrowserError('invalid_argument', 'waitForAny needs a list of conditions');
    return conditions.map((c) => {
      if (c === null || typeof c !== 'object') throw new BrowserError('invalid_argument', 'each waitForAny condition is an object');
      const out = { ...c };
      for (const key of ['name', 'text', 'label', 'placeholder']) if (out[key] instanceof RegExp) out[key] = textArg(out[key], key);
      if (out.url !== undefined) out.url = urlPattern(out.url);
      if (out.url !== undefined && out.type === undefined) out.type = 'url';
      return out;
    });
  };
  const framed = (f) => {
    const base = f.path.length === 0 ? mainFrame : makeFrame(f.path);
    return freeze({ ...base, name: () => f.name || '', url: () => f.url || '', title: () => f.title || '', isCrossSite: () => f.process === 'own', index: f.index, parentIndex: f.parent, ...(f.unreachable ? { unreachable: f.unreachable } : {}) });
  };
  function makeLocatorRoot() {
    const inside = {};
    for (const [name, build] of Object.entries(SPECS)) inside[name] = (...args) => makeLocator(build(...args));
    return { ...inside, frameLocator: (selector) => makeFrame([{ by: SPECS.locator(selector) }]) };
  }
  const mainFrame = freeze({ ...makeLocatorRoot(), name: () => '', isCrossSite: () => false, url: () => op('url', {}), title: () => op('title', {}), evaluate: (fn, ...rest) => op('evaluate', evaluateArgs(fn, rest, 'frame.evaluate')) });

  // Waits that must start before the action that causes them: the mark is
  // taken when the wait is created, the waiting happens when it is awaited.
  const later = (markOp, waitOp, extra, wrap) => {
    const mark = op(markOp, {});
    let started;
    const start = () => (started = started || mark.then((since) => op(waitOp, { ...extra, since })).then(wrap));
    return { then: (resolve, reject) => start().then(resolve, reject), catch: (reject) => start().catch(reject), finally: (fn) => start().finally(fn) };
  };
  const networkPattern = (pattern, what) => {
    if (typeof pattern === 'function') throw new BrowserError('invalid_argument', `${what} takes a URL string, a glob or a RegExp, not a function`);
    return urlPattern(pattern);
  };
  const responseOf = (info) => {
    const text = async () => {
      const body = await op('responseBody', { requestId: info.requestId });
      if (body.base64) throw new BrowserError('binary_body', 'the response body is binary; use response.body() for Base64');
      return body.body;
    };
    return freeze({
      url: () => info.url, status: () => info.status, statusText: () => info.statusText || '', ok: () => info.ok === true,
      request: () => freeze({ url: () => info.url, method: () => info.method }),
      headers: () => ({}), resourceType: () => info.resourceType,
      text, json: async () => parse(await text()),
      body: async () => (await op('responseBody', { requestId: info.requestId })).body,
    });
  };
  const requestOf = (info) => freeze({ url: () => info.url, method: () => info.method, resourceType: () => info.resourceType });
  const routeHandler = (handler) => {
    if (typeof handler === 'function') {
      throw new BrowserError('invalid_argument', "page.route takes an object, not a function: {abort: true}, {fulfill: {status, body, contentType, headers}} or {continue: {headers}}");
    }
    const h = optionsOf(handler);
    if (h.abort) return { action: 'abort' };
    if (h.fulfill) {
      const f = h.fulfill;
      const body = f.json !== undefined ? stringify(f.json) : f.body === undefined ? '' : StringCtor(f.body);
      const rule = { action: 'fulfill', status: f.status === undefined ? 200 : f.status, body };
      const contentType = f.contentType || (f.json !== undefined ? 'application/json' : undefined);
      if (contentType !== undefined) rule.contentType = StringCtor(contentType);
      if (f.headers) rule.headers = f.headers;
      return rule;
    }
    return h.continue && h.continue.headers ? { action: 'continue', headers: h.continue.headers } : { action: 'continue' };
  };

  function evaluateArgs(fn, rest, what) {
    const value = { source: functionSource(fn, what), hasArg: rest.length > 0 };
    if (rest.length > 0) {
      const arg = rest[0];
      let text;
      try { text = stringify(arg); } catch (error) {
        throw new BrowserError('invalid_argument', what + ' argument must be JSON: ' + error.message);
      }
      if (text === undefined || typeof arg === 'function') {
        throw new BrowserError('invalid_argument', what + ' argument must be JSON-serialisable (no functions, symbols or undefined)');
      }
      value.arg = parse(text);
    }
    return value;
  }

  const urlPattern = (pattern) => {
    if (pattern instanceof RegExp) return textArg(pattern);
    if (typeof pattern === 'string' && pattern.length > 0) return pattern.includes('*') ? { glob: pattern } : { exact: pattern };
    throw new BrowserError('invalid_argument', 'waitForURL needs a URL string, a glob with * or **, or a RegExp');
  };

  function expectOf(subject) {
    const isPage = subject === page;
    const target = isPage ? null : TARGETS.get(subject);
    if (!isPage && !target) throw new BrowserError('invalid_argument', 'expect() takes a locator or page');
    const build = (negate) => {
      const assert = (matcher, expected, options) => done(op('expect', {
        ...(isPage ? { page: true } : target), matcher, not: negate,
        ...(expected === undefined ? {} : { expected }), ...timeoutOf(options),
      }));
      const matchers = isPage ? {
        toHaveURL: (value, options) => assert('toHaveURL', textArg(value, 'toHaveURL'), options),
        toHaveTitle: (value, options) => assert('toHaveTitle', textArg(value, 'toHaveTitle'), options),
      } : {
        toBeVisible: (options) => assert('toBeVisible', undefined, options),
        toBeHidden: (options) => assert('toBeHidden', undefined, options),
        toBeEnabled: (options) => assert('toBeEnabled', undefined, options),
        toBeDisabled: (options) => assert('toBeDisabled', undefined, options),
        toBeChecked: (options) => assert('toBeChecked', undefined, options),
        toBeFocused: (options) => assert('toBeFocused', undefined, options),
        toBeEditable: (options) => assert('toBeEditable', undefined, options),
        toBeEmpty: (options) => assert('toBeEmpty', undefined, options),
        toBeAttached: (options) => assert('toBeAttached', undefined, options),
        toHaveText: (value, options) => assert('toHaveText', textArg(value, 'toHaveText'), options),
        toContainText: (value, options) => assert('toContainText', textArg(value, 'toContainText'), options),
        toHaveValue: (value, options) => assert('toHaveValue', textArg(value, 'toHaveValue'), options),
        toHaveClass: (value, options) => assert('toHaveClass', textArg(value, 'toHaveClass'), options),
        toHaveCount: (count, options) => {
          if (!Number.isInteger(count) || count < 0) throw new BrowserError('invalid_argument', 'toHaveCount needs a whole number');
          return assert('toHaveCount', count, options);
        },
        toHaveAttribute: (name, value, options) => {
          const expected = { name: textOf(name, 'an attribute name') };
          if (value !== undefined && !(value && typeof value === 'object' && !(value instanceof RegExp))) expected.value = textArg(value, 'toHaveAttribute');
          return assert('toHaveAttribute', expected, value && typeof value === 'object' && !(value instanceof RegExp) ? value : options);
        },
      };
      return matchers;
    };
    return strict('expect', { ...build(false), not: strict('expect', build(true)) });
  }

  function functionSource(fn, what = 'page.evaluate') {
    if (typeof fn === 'function') {
      const source = toSource.call(fn);
      if (source.includes('[native code]')) {
        throw new BrowserError('invalid_argument', what + ' needs a function written in the script, not a built-in');
      }
      return source;
    }
    if (typeof fn === 'string') return '() => (' + fn + '\n)';
    throw new BrowserError('invalid_argument', what + ' needs a function or an expression string');
  }

  const css = (selector) => makeLocator(SPECS.locator(selector));
  const page = strict('page', {
    goto: (url, options) => op('goto', { url: StringCtor(url), ...timeoutOf(options) }).then(() => null),
    goBack: (options) => op('history', { which: 'goBack', ...timeoutOf(options) }).then(() => null),
    goForward: (options) => op('history', { which: 'goForward', ...timeoutOf(options) }).then(() => null),
    reload: (options) => op('history', { which: 'reload', ...timeoutOf(options) }).then(() => null),
    title: () => op('title', {}),
    url: () => op('url', {}),
    content: () => op('content', {}),
    evaluate(fn, ...rest) {
      return op('evaluate', evaluateArgs(fn, rest, 'page.evaluate'));
    },
    locator: (selector) => css(selector),
    getByText: ON_PAGE(SPECS.getByText),
    getByRole: ON_PAGE(SPECS.getByRole),
    getByLabel: ON_PAGE(SPECS.getByLabel),
    getByPlaceholder: ON_PAGE(SPECS.getByPlaceholder),
    getByTestId: ON_PAGE(SPECS.getByTestId),
    getByAltText: ON_PAGE(SPECS.getByAltText),
    getByTitle: ON_PAGE(SPECS.getByTitle),
    fill: (selector, value, options) => css(selector).fill(value, options),
    click: (selector, options) => css(selector).click(options),
    clickAndObserve: (selector, options) => css(selector).clickAndObserve(options),
    // The first of several outcomes, checked together: [{type: 'password'},
    // {type: 'verification-code'}, {type: 'error'}, {type: 'navigation'},
    // {role: 'button', name: 'Continue'}, {selector}, {text}, {type: 'url', url}].
    waitForAny: (conditions, options) => op('waitForAny', { conditions: anyConditions(conditions), allFrames: options?.frames === 'all', ...timeoutOf(options) }),
    dblclick: (selector, options) => css(selector).dblclick(options),
    hover: (selector, options) => css(selector).hover(options),
    press: (selector, key, options) => css(selector).press(key, options),
    type: (selector, text, options) => css(selector).type(text, options),
    check: (selector, options) => css(selector).check(options),
    uncheck: (selector, options) => css(selector).uncheck(options),
    selectOption: (selector, value, options) => css(selector).selectOption(value, options),
    setInputFiles: (selector, files, options) => css(selector).setInputFiles(files, options),
    textContent: (selector, options) => css(selector).textContent(options),
    innerText: (selector, options) => css(selector).innerText(options),
    getAttribute: (selector, name, options) => css(selector).getAttribute(name, options),
    inputValue: (selector, options) => css(selector).inputValue(options),
    inspect: (selector, options) => css(selector).inspect(options),
    isVisible: (selector) => css(selector).isVisible(),
    isChecked: (selector) => css(selector).isChecked(),
    waitForSelector: (selector, options) => css(selector).waitFor(options),
    frameLocator: (selector) => makeFrame([{ by: SPECS.locator(selector) }]),
    // page.frame('name'), page.frame({name}) or page.frame({url}): a frame of
    // this page by its name or address (string, substring, or RegExp).
    frame: (which) => {
      const wanted = typeof which === 'string' ? { name: which } : optionsOf(which);
      if (wanted.name !== undefined) return makeFrame([{ by: { kind: 'frameName', value: StringCtor(wanted.name) } }]);
      if (wanted.url !== undefined) return makeFrame([{ by: { kind: 'frameUrl', value: textArg(wanted.url, 'url') } }]);
      throw new BrowserError('invalid_argument', 'page.frame needs a name or {name} or {url}');
    },
    // Every frame, nested and cross-site ones included, each usable like a
    // frameLocator, with name(), url(), title() and isCrossSite().
    frames: () => op('frames', {}).then((list) => list.map((f) => framed(f))),
    mainFrame: () => mainFrame,
    dragAndDrop: (source, target, options) => css(source).dragTo(css(target), options),
    waitForResponse: (pattern, options) => later('networkMark', 'waitForResponse', { pattern: networkPattern(pattern, 'waitForResponse'), ...timeoutOf(options) }, responseOf),
    waitForRequest: (pattern, options) => later('networkMark', 'waitForRequest', { pattern: networkPattern(pattern, 'waitForRequest'), ...timeoutOf(options) }, requestOf),
    waitForDownload: (options) => later('downloadMark', 'waitForDownload', timeoutOf(options), (d) => d),
    // Starts waiting when awaited, so `const p = page.waitForPopup();
    // await page.click(...); await p` works: a tab opened in between is kept.
    waitForPopup: (options) => {
      const { attach } = optionsOf(options);
      let started;
      const start = () => (started = started || op('waitForPopup', { ...timeoutOf(options), attach: attach !== false }));
      return { then: (resolve, reject) => start().then(resolve, reject), catch: (reject) => start().catch(reject), finally: (fn) => start().finally(fn) };
    },
    handleDialogs: (options) => op('dialogPolicy', optionsOf(options)),
    dialogs: () => op('dialogs', {}),
    on: () => { throw new BrowserError('unsupported', "page.on is not supported: a script ends with its call, so listeners would miss events. Read what happened with browserUse.events({types, since}), or wait with page.waitForResponse, waitForRequest, waitForDownload, waitForPopup or browserUse.waitForAny"); },
    waitForEvent: () => { throw new BrowserError('unsupported', "page.waitForEvent is not supported; use page.waitForResponse, waitForRequest, waitForDownload, waitForPopup or browserUse.waitForAny, and browserUse.events() for what already happened"); },
    route: (pattern, handler) => op('route', { pattern: networkPattern(pattern, 'route'), handler: routeHandler(handler) }).then(() => undefined),
    unroute: (pattern) => op('unroute', pattern === undefined ? {} : { pattern: networkPattern(pattern, 'unroute') }).then(() => undefined),
    pdf: (options) => {
      if (options !== undefined && Object.keys(options).length > 0) throw new BrowserError('invalid_argument', 'page.pdf() takes no options; the host chooses the file');
      return op('pdf', {});
    },
    waitForURL: (pattern, options) => op('waitForURL', { pattern: urlPattern(pattern), ...timeoutOf(options) }).then(() => undefined),
    waitForLoadState: (state, options) => op('waitForLoadState', { state: state === undefined ? 'load' : StringCtor(state), ...timeoutOf(options) }).then(() => undefined),
    // One step in the page, so waiting costs no round trips. The host starts it
    // again when the page moves on.
    waitForFunction: async (fn, arg, options) => {
      const { timeout = 10000 } = optionsOf(options);
      if (!Number.isInteger(timeout) || timeout < 1 || timeout > 60000) throw new BrowserError('invalid_argument', 'waitForFunction timeout must be 1..60000 ms');
      const call = evaluateArgs(fn, [arg === undefined ? null : arg], 'page.waitForFunction');
      const source = `async ({ arg, timeout }) => {
        const check = (${call.source});
        const end = Date.now() + timeout;
        for (;;) {
          const value = await check(arg);
          if (value) return { value };
          if (Date.now() >= end) return null;
          await new Promise((resolve) => setTimeout(resolve, 80));
        }
      }`;
      const found = await op('waitForFunction', { source, arg: call.arg, timeout });
      return found.value;
    },
    waitForTimeout: (ms) => {
      if (!Number.isInteger(ms) || ms < 0) throw new BrowserError('invalid_argument', 'waitForTimeout needs whole milliseconds');
      return op('waitForTimeout', { ms }).then(() => undefined);
    },
    keyboard: strict('keyboard', {
      press: (key) => op('keyboard', { action: 'press', text: textOf(key, 'a key name') }).then(() => undefined),
      type: (text) => op('keyboard', { action: 'type', text: StringCtor(text) }).then(() => undefined),
    }),
    screenshot: (options) => {
      const { fullPage, ...rest } = optionsOf(options);
      if (Object.keys(rest).length > 0) {
        throw new BrowserError('invalid_argument', 'page.screenshot() takes only {fullPage}; the host chooses the file');
      }
      return op('screenshot', fullPage === true ? { fullPage: true } : {});
    },
  });

  const TOPICS = freeze({
    snapshot: "browserUse.snapshot({limit = 80, scope: css, mode: 'full' | 'diff'}) returns text: 'Page: \"title\" url', an open dialog first, alerts, controls (@N role \"name\" = value [states] (in section)), headings, short texts, frames (other sites marked) and open shadow roots. Secret-like values show as [hidden]. Use @N as a selector: page.click('@3'), page.fill('@4', v), page.locator('@5'). A reference keeps its number while the element lives; after the element or its document is replaced it fails with STALE_REF and nothing is done: take a new snapshot. mode 'diff' (or browserUse.observe) returns only changes: Removed/Added/Changed lines, URL, Title, Dialog, Sign-in; 'OK · unchanged' when nothing changed; a new document gives the whole page.",
    locators: "await page.inspect('@1') or locator.inspect() reports actionable, visible, editable, covered, aria_hidden, inert and focused without values. page.locator(css), getByRole(role, {name, exact}), getByText, getByLabel, getByPlaceholder, getByTestId, getByAltText, getByTitle; chain them (locator.getByRole(...)); nth(i), first(), last(). CSS and the getBy* locators reach into open shadow roots. End a CSS selector with :visible to filter before nth or strict matching, e.g. input:visible. A locator must match exactly one element: otherwise the action fails with AMBIGUOUS, lists the matches and does nothing. Texts match case-insensitively as substrings unless {exact: true}, or take a RegExp.",
    actions: "fill, clear, click, dblclick, hover, press(key), type(text), check, uncheck, selectOption('value or label' or {label}), setInputFiles(paths), dragTo(locator), scrollIntoViewIfNeeded. Actions wait up to 6.5 s ({timeout}) until the element is visible, enabled and not covered, then send real input once. page.clickAndObserve(selector) clicks once and returns what changed. A failed action says whether anything was sent (NOT_DISPATCHED: nothing was done; OUTCOME_UNKNOWN: do not retry, look first).",
    waiting: "Prefer conditions to sleeps. page.waitForAny([{type: 'account' | 'password' | 'verification-code' | 'error' | 'navigation' | 'dialog' | 'popup' | 'download' | 'js-dialog' | 'human-verification'}, {type: 'url', url}, {role, name}, {selector}, {text}, {label}, {placeholder}, {testId}], {timeout = 10000}) returns {matched, index} (add frames:'all' in options for nested frames, a frame path and ref when available) for the first that happens; add {as: 'name'} to name one. locator.waitFor({state}), page.waitForURL(url | glob | RegExp), page.waitForLoadState(state), page.waitForFunction(fn, arg, {timeout = 10000}) (runs in the page until truthy, returns that value; goes on in the next page after a navigation, so fn must only read), browserUse.observe({until: 'changed' | 'stable', timeout = 5000}). A changed page does not prove that a business step succeeded: read the result.",
    frames: "await page.frame({name}).url(), .title(), .name() read live metadata. page.frameLocator(css) enters an iframe, also one from another site that runs in its own process (input still goes to the page; nothing is loaded separately). Chain it for nested frames. page.frame({name} | {url}) finds a frame of the page by name or address; await page.frames() lists every frame (nested and other sites too), each usable like a frameLocator with name(), url(), title(), isCrossSite(). frame.evaluate(fn, arg) reads the frame's document (not its scripts' variables). browserUse.frames() returns the same list as data. A frame behind an open modal dialog cannot be used until the dialog closes.",
    network: "Start the wait, act, then await it: const r = page.waitForResponse(url | glob | RegExp); await page.click(...); const res = await r; res.status(), res.ok(), await res.json(), await res.text(). page.waitForRequest likewise. page.route and context.cookies/addCookies/clearCookies work only when the host allows them.",
    downloads: "const d = page.waitForDownload(); await page.click(...); const file = await d; returns the saved file path. Downloads are saved only in a Chrome this host started (or with a host download folder). page.pdf() and page.screenshot({fullPage}) return saved file paths.",
    uploads: "The snapshot lists each file input with an @N, also one hidden behind a styled button; never click that button. page.setInputFiles('@N', path or [paths]) or locator.setInputFiles takes any local file except keys, credentials, browser profiles and DeepSeek Code's own data.",
    dialogs: "Alerts are accepted; confirm, prompt and beforeunload are dismissed unless page.handleDialogs({confirm: 'accept', prompt: 'accept', promptText, beforeunload: 'accept'}) says otherwise. page.dialogs() lists what the page showed. A modal <dialog> on the page is shown first by browserUse.snapshot().",
    popups: "When the page opens a new tab, the result says so. await page.waitForPopup() switches to it ({attach: false} only reports its id); a sign-in popup (OAuth) works the same way, and when it closes itself the task goes back to the remaining tab. browserUse.newTab(url) opens a tab of this task's own browser. browserUse.targets() lists the browser's tabs; browserUse.attach({targetId}) in a separate call switches to one. If the current tab closes, the next call takes the other open tab of this task's browser (an action is then not sent).",
    extensions: "browserUse.extensions() lists this browser's extensions with their options and popup pages; browserUse.openExtensionPage({id, page: 'options' | 'popup'}) opens one in the current tab, where locators work as on any page. The person sets up which extensions a persistent profile has (dcl browser extensions add --profile NAME DIR, or browser-use start --extension DIR); a temporary profile has none. Extensions are never installed by a script, and Chrome Web Store installs are confirmed by the person in Chrome.",
    events: "browserUse.events({types, since, limit}) returns {events, next}: what the page did, oldest first. types: console, pageerror, request, response, requestfailed, dialog, download (all by default); pass next as since to get only newer ones. Up to 50 by default, 200 at most; addresses are masked, no headers, bodies or cookies. page.on is not supported.",
    keys: "press takes one key (Enter, Tab, Escape, Backspace, Delete, Insert, arrows, Home, End, PageUp, PageDown, Space, F1-F12 or one character), optionally with modifiers: Control+A, Shift+Tab, Alt+F4, Meta+K, ControlOrMeta+C. page.keyboard.press(key) and page.keyboard.type(text) act on the focused element.",
    expect: "expect(locator | page).toBeVisible, toBeHidden, toBeEnabled, toBeDisabled, toBeChecked, toBeFocused, toBeEditable, toBeEmpty, toBeAttached, toHaveText, toContainText, toHaveValue, toHaveCount, toHaveAttribute, toHaveClass, toHaveURL, toHaveTitle and .not; retries for up to 5 s ({timeout}) and never acts.",
    signin: "Check the origin with (await page.url()).startsWith('https://example.com/') before filling. await browserUse.signInState({timeout}) returns one fixed word: account_required, password_required, credentials_required, verification_required (email_, sms_, authenticator_), device_approval_required, credentials_rejected, verification_rejected, authentication_failed, browser_rejected, rate_limited, human_verification_required, redirecting, unknown or sign_in_form_not_detected. For browser_rejected stop; ask for manual sign-in in a supported regular browser, not another password attempt. It reads identity frames of other sites too and never returns values or page text. It never says 'signed in': check the application's own page for that.",
    human: "goto fails with human_verification when the page asks a person to prove they are human; nothing is clicked or solved. After a person completes it in the visible browser window, browserUse.resumeAfterVerification({timeout}) waits (default 120 s) until it is gone and sends no input.",
    profiles: "Pass profile: 'name' to the Browser call (not in code) for a persistent profile whose sign-ins, cookies and site storage stay after the browser closes; when another task has the profile open, this task gets its own window in that browser and never sees the other's tabs (no downloads there; PROFILE_BUSY when a browser-use session, Computer Use or the user has it open); a page with another profile must be closed first. Without it the page uses a temporary profile that is removed when it closes. browserUse.status() says which profile, browser and tab are in use. browserUse.close({}) ends a browser this task started (a persistent profile stays), browserUse.closeTab() closes a tab this task may close, browserUse.detach() stops controlling a tab of another browser and leaves it open. browserUse.targets() and browserUse.attach({targetId}) switch tabs; references from before a switch become STALE_REF.",
    addresses: "Addresses in results keep their route and business parameters; credentials are hidden. A value the same page may need again appears as {browser.env.NAME}: pass it back unchanged in page.goto on the same origin and path and the host puts the real value back (VARIABLE_EXPIRED or VARIABLE_MISUSE otherwise).",
  });

  const HELP = freeze({
    backend: 'native',
    topics: 'call browserUse.help(topic) with one of: ' + Object.keys(TOPICS).join(', '),
    page: SUPPORTED.page.split(', '),
    locator: SUPPORTED.locator.split(', '),
    browserUse: SUPPORTED.browserUse.split(', '),
    expect: SUPPORTED.expect.split(', '),
    context: ['cookies', 'addCookies', 'clearCookies'],
    notSupported: ['page.on and waitForEvent (use browserUse.events, waitForResponse, waitForRequest, waitForDownload, waitForPopup, handleDialogs)', 'route handlers as functions (pass an object)', 'uploading keys, credentials or browser profiles', 'clickElementByIndex', 'saveToVault', 'openLoginLink', 'solving human checks'],
    humanVerification: 'goto fails with reason human_verification when the page asks a person to prove they are human; nothing is clicked or solved. After a person completes it in the browser window, browserUse.resumeAfterVerification({timeout}) waits (default 120 s) until the check is gone.',
    keys: 'press takes one key (Enter, Tab, Escape, Backspace, Delete, Insert, arrows, Home, End, PageUp, PageDown, Space, F1-F12 or a single character), optionally with modifiers: Control+A, Shift+Tab, Alt+F4, Meta+K, ControlOrMeta+C',
    gated: 'page.route and context cookies work only when the host turns them on (browser-use --allow-routes, --allow-cookies); downloads only with a download folder',
    snapshot: 'browserUse.snapshot({limit, scope}) lists what matters first (an open dialog, alerts, controls in view, headings, short texts), frames of other sites and open shadow roots included; secret-like values show as [hidden]. Each control has an @N reference: use it as a selector (page.click(\'@3\'), page.locator(\'@3\').fill(...)). A reference stays bound to that element; after the element or its document is replaced, using it fails with STALE_REF and nothing is done. A locator that matches several elements fails with AMBIGUOUS and lists them.',
    waiting: "Instead of fixed sleeps: page.waitForAny([{type: 'account'}, {type: 'password'}, {type: 'verification-code'}, {type: 'error'}, {type: 'navigation'}, {role: 'button', name: 'Continue'}], {timeout}) returns {matched, index} (add frames:'all' in options for nested frames, a frame path and ref when available) for the first that happens (also: selector, text, label, placeholder, testId, {url}, human-verification, dialog, popup, download, js-dialog; name one with as). page.clickAndObserve('@3') clicks once and returns what changed. browserUse.snapshot({mode: 'diff'}) and browserUse.observe({until: 'changed' | 'stable', timeout}) return only the changes since the last snapshot ('OK · unchanged' when nothing changed). A changed page is not proof that the business step succeeded.",
    frames: 'await page.frame({name}).url(), .title(), .name() read live metadata. page.frameLocator(css) enters an iframe, also one of another site that runs in its own process. page.frame({name} or {url}) finds a frame of the page by name or address; page.frames() lists every frame (nested ones too) and each can be used like a frameLocator. frame.evaluate(fn, arg) reads the frame document.',
    notes: 'page.evaluate runs in the page: it cannot see script variables, so pass values as its second argument. A locator must match exactly one element unless narrowed with nth(i), first() or last(). getByRole/getByText/getByLabel match visible elements; names and texts match case-insensitively as substrings unless {exact: true}, or take a RegExp. locator.evaluate(fn, arg) calls fn(element, arg) in an isolated world (DOM only, not the page scripts). expect(...) retries observations for up to 5 s ({timeout}) and never acts. Alerts are accepted; confirm, prompt and beforeunload are dismissed unless page.handleDialogs({confirm, prompt, promptText, beforeunload}) says accept. Start waitForResponse, waitForRequest and waitForDownload before the action that causes them, then await them.',
  });

  const browserUse = strict('browserUse', {
    args: freeze(args),
    // help() is the overview; help('frames') and the other TOPICS explain one area.
    help: (topic) => {
      if (topic === undefined) return HELP;
      if (topic === 'topics') return Object.keys(TOPICS);
      const key = StringCtor(topic);
      if (!Object.keys(TOPICS).includes(key)) throw new BrowserError('invalid_argument', 'help topics: ' + Object.keys(TOPICS).join(', '));
      return TOPICS[key];
    },
    close: (options) => {
      const { closeBrowser } = optionsOf(options);
      if (closeBrowser) {
        throw new BrowserError('invalid_argument', 'closeBrowser is not accepted; browserUse.close({}) closes only this task\'s page');
      }
      return op('close', {});
    },
    // A compact view of the page for deciding the next step: controls with
    // @N references, headings, alerts and short texts, frames (other sites
    // too) and open shadow roots. Pass {limit} (default 80) or {scope: css}.
    // Use a reference as a selector: page.click('@3'), page.locator('@3').
    snapshot: (options) => {
      const { limit, scope, timeout, mode } = optionsOf(options);
      const extra = {};
      if (mode !== undefined) {
        if (mode !== 'full' && mode !== 'diff') throw new BrowserError('invalid_argument', "snapshot mode is 'full' or 'diff'");
        extra.mode = mode;
      }
      if (limit !== undefined) extra.limit = limit;
      if (scope !== undefined) extra.scope = typeof scope === 'string' ? scope : StringCtor(scope);
      if (timeout !== undefined) extra.timeout = timeout;
      return op('snapshot', extra);
    },
    // Waits until the page differs from the last snapshot ({until: 'stable'}
    // also lets it settle), then returns only what changed, or 'OK · unchanged'.
    observe: (options) => {
      const { until, timeout } = optionsOf(options);
      return op('observe', { ...(until === undefined ? {} : { until }), ...(timeout === undefined ? {} : { timeout }) });
    },
    frames: () => op('frames', {}).then((list) => list.map(({ path, ...rest }) => rest)),
    // Stops controlling a tab of a browser this task did not start; the tab
    // stays open. (A browser this task started ends with close.)
    detach: () => op('detach', {}).then(() => undefined),
    // Closes the current tab where this task may (a tab it opened, or one of
    // several tabs of its own browser); never the user's own tabs.
    closeTab: () => op('closeTab', {}),
    // Which profile, browser and tab this task uses now.
    status: () => op('status', {}),
    // Opens a new tab in this task's own browser and controls it; the
    // previous tab stays open (browserUse.targets() lists both).
    newTab: async (url) => {
      const opened = await op('newTab', {});
      if (url !== undefined) await page.goto(url);
      return opened;
    },
    // The browser's extensions ({available, extensions: [{id, name, version,
    // enabled, pages}]}); the host decides which a profile has.
    extensions: () => op('extensions', {}),
    // Opens an extension's options or popup page (or another of its pages)
    // in the current tab: {id (or name), page: 'options' | 'popup' | path}.
    openExtensionPage: async (options) => {
      const { id, page: which = 'options' } = optionsOf(options);
      if (typeof id !== 'string' || id.length === 0) throw new BrowserError('invalid_argument', 'browserUse.openExtensionPage needs {id} from browserUse.extensions()');
      const url = await op('extensionPage', { id, page: StringCtor(which) });
      await page.goto(url);
      return url;
    },
    // What the page did since `since` (the `next` of an earlier call), oldest
    // first: console, pageerror, request, response, requestfailed, dialog,
    // download. Addresses are masked; no headers, bodies or cookies.
    events: (options) => {
      const { types, since, limit } = optionsOf(options);
      const list = types === undefined ? undefined : (Array.isArray(types) ? types : [types]);
      return op('events', { ...(list === undefined ? {} : { types: list }), ...(since === undefined ? {} : { since }), ...(limit === undefined ? {} : { limit }) });
    },
    targets: () => op('targets', {}),
    attach: (options) => {
      const { targetId, endpoint } = optionsOf(options);
      if (endpoint !== undefined) {
        throw new BrowserError('invalid_argument', 'CDP endpoints are host settings; pass only targetId from browserUse.targets()');
      }
      if (typeof targetId !== 'string' || targetId.length === 0) {
        throw new BrowserError('invalid_argument', 'browserUse.attach needs {targetId} from browserUse.targets()');
      }
      return op('attach', { targetId });
    },
    resumeAfterVerification: (options) => op('resumeAfterVerification', timeoutOf(options)),
    getBrowserState: (options) => {
      const { includeElements = false } = optionsOf(options);
      return op('getBrowserState', { includeElements: includeElements === true });
    },
    // Where a sign-in stands, as one fixed word: password_required,
    // verification_required, credentials_rejected, ... Never text or values.
    signInState: (options) => op('signInState', timeoutOf(options)).then((r) => r.state),
  });

  const write = (...items) => {
    const text = items.map((item) => (typeof item === 'string' ? item : (() => { try { return stringify(item); } catch (_) { return StringCtor(item); } })())).join(' ');
    rawLog(text);
  };
  const consoleObject = freeze({ log: write, info: write, warn: write, error: write, debug: write });
  const notHere = (name) => new Proxy(freeze({}), {
    get(_, key) {
      if (key === 'then' || typeof key === 'symbol') return undefined;
      throw new BrowserError('unsupported', `${name} is not available in the native Browser`);
    },
  });

  Object.defineProperties(globalThis, {
    page: { value: page, enumerable: true },
    browserUse: { value: browserUse, enumerable: true },
    console: { value: consoleObject, enumerable: true },
    log: { value: write, enumerable: true },
    context: { value: strict('context', {
      cookies: (urls) => op('cookies', urls === undefined ? {} : { urls: Array.isArray(urls) ? urls : [StringCtor(urls)] }),
      addCookies: (cookies) => op('setCookies', { cookies }).then(() => undefined),
      clearCookies: (filter) => op('clearCookies', { filter: optionsOf(filter) }).then(() => undefined),
    }), enumerable: true },
    expect: { value: (subject) => expectOf(subject), enumerable: true },
    URL: { value: function URL() {
      throw new BrowserError('unsupported', 'URL is not available in Browser scripts; read the parts in the page, such as page.evaluate(() => location.pathname) or page.evaluate(u => new URL(u, location.href).pathname, address)');
    } },
  });
})();
