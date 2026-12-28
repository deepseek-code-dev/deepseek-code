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
    page: 'goto, title, url, evaluate, fill, click, press, selectOption, locator, screenshot',
    locator: 'fill, click, press, selectOption, count, textContent, waitFor, nth, first, last',
    browserUse: 'args, help, close, getBrowserState, targets, attach, resumeAfterVerification',
  };

  const nthOf = (value) => {
    if (!Number.isInteger(value)) throw new BrowserError('invalid_argument', 'nth needs an integer (negative counts from the end)');
    return value;
  };
  const textOf = (value, what) => {
    if (typeof value !== 'string' || value.length === 0) throw new BrowserError('invalid_argument', `expected ${what} as a non-empty string`);
    return value;
  };

  // `nth` is undefined for a locator that must match exactly one element.
  function makeLocator(selector, nth) {
    selectorOf(selector);
    const at = nth === undefined ? {} : { nth };
    return strict('locator', {
      fill: (value, options) => op('fill', { selector, ...at, value: StringCtor(value), ...timeoutOf(options) }).then(() => undefined),
      click: (options) => op('click', { selector, ...at, ...timeoutOf(options) }).then(() => undefined),
      press: (key, options) => op('press', { selector, ...at, key: textOf(key, 'a key name'), ...timeoutOf(options) }).then(() => undefined),
      selectOption: (value, options) => op('selectOption', { selector, ...at, value: textOf(value, 'an option value or label'), ...timeoutOf(options) }),
      count: async () => {
        const total = await op('count', { selector });
        if (nth === undefined) return total;
        const index = nth < 0 ? total + nth : nth;
        return index >= 0 && index < total ? 1 : 0;
      },
      textContent: (options) => op('textContent', { selector, ...at, ...timeoutOf(options) }),
      waitFor: (options) => {
        const { state = 'visible' } = optionsOf(options);
        return op('waitFor', { selector, ...at, state, ...timeoutOf(options) }).then(() => undefined);
      },
      nth: (index) => makeLocator(selector, nthOf(index)),
      first: () => makeLocator(selector, 0),
      last: () => makeLocator(selector, -1),
    });
  }

  function functionSource(fn) {
    if (typeof fn === 'function') {
      const source = toSource.call(fn);
      if (source.includes('[native code]')) {
        throw new BrowserError('invalid_argument', 'page.evaluate needs a function written in the script, not a built-in');
      }
      return source;
    }
    if (typeof fn === 'string') return '() => (' + fn + '\n)';
    throw new BrowserError('invalid_argument', 'page.evaluate needs a function or an expression string');
  }

  const page = strict('page', {
    goto: (url, options) => op('goto', { url: StringCtor(url), ...timeoutOf(options) }).then(() => null),
    title: () => op('title', {}),
    url: () => op('url', {}),
    evaluate(fn, ...rest) {
      const source = functionSource(fn);
      const value = { source, hasArg: rest.length > 0 };
      if (rest.length > 0) {
        const arg = rest[0];
        let text;
        try { text = stringify(arg); } catch (error) {
          throw new BrowserError('invalid_argument', 'page.evaluate argument must be JSON: ' + error.message);
        }
        if (text === undefined || typeof arg === 'function') {
          throw new BrowserError('invalid_argument', 'page.evaluate argument must be JSON-serialisable (no functions, symbols or undefined)');
        }
        value.arg = parse(text);
      }
      return op('evaluate', value);
    },
    fill: (selector, value, options) => makeLocator(selector).fill(value, options),
    click: (selector, options) => makeLocator(selector).click(options),
    press: (selector, key, options) => makeLocator(selector).press(key, options),
    selectOption: (selector, value, options) => makeLocator(selector).selectOption(value, options),
    locator: (selector) => makeLocator(selector),
    screenshot: (options) => {
      if (options !== undefined) {
        throw new BrowserError('invalid_argument', 'native page.screenshot() takes no options; the host chooses the file');
      }
      return op('screenshot', {});
    },
  });

  const HELP = freeze({
    backend: 'native',
    page: SUPPORTED.page.split(', '),
    locator: SUPPORTED.locator.split(', '),
    browserUse: SUPPORTED.browserUse.split(', '),
    notSupported: ['expect', 'getByRole', 'getByLabel', 'getByText', 'context', 'page.on', 'waitForEvent', 'clickElementByIndex', 'executeJs', 'iframes', 'uploads', 'saveToVault', 'openLoginLink', 'solving human checks'],
    humanVerification: 'goto fails with reason human_verification when the page asks a person to prove they are human; nothing is clicked or solved. After a person completes it in the browser window, browserUse.resumeAfterVerification({timeout}) waits (default 120 s) until the check is gone.',
    keys: 'press takes one key: Enter, Tab, Escape, Backspace, Delete, ArrowUp/Down/Left/Right, Home, End, PageUp, PageDown, Space or a single character',
    notes: 'page.evaluate runs in the page: it cannot see script variables, so pass values as its second argument. A locator must match exactly one element unless narrowed with nth(i), first() or last(). Dialogs are answered by the host and reported.',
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
    expect: { value: () => unsupported('expect', 'expect'), enumerable: true },
  });
})();
