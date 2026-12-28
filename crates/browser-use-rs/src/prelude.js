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
      throw new BrowserError('invalid_argument', 'expected a CSS selector string');
    }
    return value;
  };
  const optionsOf = (value) => (value === undefined || value === null ? {} : value);
  const timeoutOf = (options) => {
    const { timeout } = optionsOf(options);
    return timeout === undefined ? {} : { timeout };
  };

  const SUPPORTED = {
    page: 'goto, goBack, goForward, reload, title, url, content, evaluate, locator, getByRole, getByText, getByLabel, getByPlaceholder, getByTestId, getByAltText, getByTitle, fill, click, dblclick, hover, press, type, check, uncheck, selectOption, textContent, innerText, getAttribute, inputValue, isVisible, isChecked, setInputFiles, waitForSelector, waitForURL, waitForLoadState, waitForTimeout, keyboard, screenshot',
    locator: 'locator, getByRole, getByText, getByLabel, getByPlaceholder, getByTestId, getByAltText, getByTitle, fill, clear, click, dblclick, hover, press, type, pressSequentially, check, uncheck, setChecked, selectOption, setInputFiles, count, textContent, innerText, innerHTML, getAttribute, inputValue, isVisible, isHidden, isEnabled, isDisabled, isChecked, boundingBox, waitFor, evaluate, scrollIntoViewIfNeeded, screenshot, nth, first, last',
    browserUse: 'args, help, close, getBrowserState, targets, attach, resumeAfterVerification',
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
  function makeLocator(spec, nth) {
    const target = nth === undefined ? { by: spec } : { by: spec, nth };
    const link = nth === undefined ? { spec } : { spec, nth };
    const call = (name, extra, options) => op(name, { ...target, ...extra, ...timeoutOf(options) });
    const read = (what, arg, options) => call('read', arg === undefined ? { what } : { what, arg }, options);
    const children = {};
    for (const [name, build] of Object.entries(SPECS)) {
      children[name] = (...args) => makeLocator({ ...build(...args), parent: link });
    }
    const locator = strict('locator', {
      ...children,
      fill: (value, options) => done(call('fill', { value: StringCtor(value) }, options)),
      clear: (options) => done(call('fill', { value: '' }, options)),
      click: (options) => {
        const { clickCount } = optionsOf(options);
        return done(call(clickCount === 2 ? 'dblclick' : 'click', {}, options));
      },
      dblclick: (options) => done(call('dblclick', {}, options)),
      hover: (options) => done(call('hover', {}, options)),
      press: (key, options) => done(call('press', { key: textOf(key, 'a key name') }, options)),
      type: (text, options) => done(call('type', { text: StringCtor(text) }, options)),
      pressSequentially: (text, options) => done(call('type', { text: StringCtor(text) }, options)),
      check: (options) => done(call('check', { checked: true }, options)),
      uncheck: (options) => done(call('check', { checked: false }, options)),
      setChecked: (checked, options) => done(call('check', { checked: checked === true }, options)),
      selectOption: (value, options) => call('selectOption', { value: textOf(value, 'an option value or label') }, options),
      setInputFiles: (files, options) => done(call('setInputFiles', { files: filesOf(files) }, options)),
      count: async () => {
        const total = await op('count', { by: spec });
        if (nth === undefined) return total;
        const index = nth < 0 ? total + nth : nth;
        return index >= 0 && index < total ? 1 : 0;
      },
      textContent: (options) => call('textContent', {}, options),
      innerText: (options) => read('innerText', undefined, options),
      innerHTML: (options) => read('innerHTML', undefined, options),
      getAttribute: (name, options) => read('getAttribute', textOf(name, 'an attribute name'), options),
      inputValue: (options) => read('inputValue', undefined, options),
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
      nth: (index) => makeLocator(spec, nthOf(index)),
      first: () => makeLocator(spec, 0),
      last: () => makeLocator(spec, -1),
    });
    TARGETS.set(locator, target);
    return locator;
  }

  const ON_PAGE = (build) => (...args) => makeLocator(build(...args));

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
    isVisible: (selector) => css(selector).isVisible(),
    isChecked: (selector) => css(selector).isChecked(),
    waitForSelector: (selector, options) => css(selector).waitFor(options),
    waitForURL: (pattern, options) => op('waitForURL', { pattern: urlPattern(pattern), ...timeoutOf(options) }).then(() => undefined),
    waitForLoadState: (state, options) => op('waitForLoadState', { state: state === undefined ? 'load' : StringCtor(state), ...timeoutOf(options) }).then(() => undefined),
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

  const HELP = freeze({
    backend: 'native',
    page: SUPPORTED.page.split(', '),
    locator: SUPPORTED.locator.split(', '),
    browserUse: SUPPORTED.browserUse.split(', '),
    expect: SUPPORTED.expect.split(', '),
    notSupported: ['context', 'page.on', 'waitForEvent', 'waitForResponse', 'route', 'frames and iframes', 'uploads outside the folder the host allowed', 'downloads', 'pdf', 'cookies and storage APIs', 'key combinations', 'clickElementByIndex', 'saveToVault', 'openLoginLink', 'solving human checks'],
    humanVerification: 'goto fails with reason human_verification when the page asks a person to prove they are human; nothing is clicked or solved. After a person completes it in the browser window, browserUse.resumeAfterVerification({timeout}) waits (default 120 s) until the check is gone.',
    keys: 'press takes one key: Enter, Tab, Escape, Backspace, Delete, ArrowUp/Down/Left/Right, Home, End, PageUp, PageDown, Space or a single character',
    notes: 'page.evaluate runs in the page: it cannot see script variables, so pass values as its second argument. A locator must match exactly one element unless narrowed with nth(i), first() or last(). getByRole/getByText/getByLabel match visible elements; names and texts match case-insensitively as substrings unless {exact: true}, or take a RegExp. locator.evaluate(fn, arg) calls fn(element, arg) in an isolated world (DOM only, not the page scripts). expect(...) retries observations for up to 5 s ({timeout}) and never acts. Dialogs are answered by the host and reported.',
  });

  const browserUse = strict('browserUse', {
    args: freeze(args),
    help: () => HELP,
    close: (options) => {
      const { closeBrowser } = optionsOf(options);
      if (closeBrowser) {
        throw new BrowserError('invalid_argument', 'closeBrowser is not accepted; browserUse.close({}) closes only this task\'s page');
      }
      return op('close', {});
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
    context: { value: notHere('context'), enumerable: true },
    expect: { value: (subject) => expectOf(subject), enumerable: true },
  });
})();
