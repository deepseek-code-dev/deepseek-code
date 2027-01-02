// Playwright-style locators over the structured accessibility tree. A locator
// holds a query, never an element: every use reads a fresh tree and waits for a
// unique match, so no index can go stale between steps. Input is sent once.
const LOCATOR_TIMEOUT = 10000;
// ARIA role names, as in Playwright, and what AT-SPI calls the same controls.
const ARIA_ROLES = {
  button: ['push button', 'button', 'toggle button', 'push button menu'],
  textbox: ['entry', 'text'], searchbox: ['entry', 'text'], checkbox: ['check box'],
  radio: ['radio button'], combobox: ['combo box', 'entry'], tab: ['page tab'],
  listitem: ['list item'], option: ['list item', 'menu item', 'option'],
  menuitem: ['menu item', 'check menu item', 'radio menu item'], img: ['image', 'icon'],
  dialog: ['dialog', 'alert'], switch: ['toggle button', 'switch', 'check box'],
  row: ['table row'], cell: ['table cell'], document: ['document web'], password: ['password text'],
};
const LABELLED = new Set([...ARIA_ROLES.textbox, ...ARIA_ROLES.combobox, ...ARIA_ROLES.checkbox,
  ...ARIA_ROLES.radio, 'spin button', 'slider', 'switch', 'toggle button', 'list box']);
const plain = value => String(value ?? '').replace(/\s+/g, ' ').trim();

function textMatcher(want, exact, label) {
  if (want instanceof RegExp) return value => plain(value).search(want) >= 0;
  if (typeof want !== 'string' || !plain(want)) throw TypeError(`${label} must be a nonempty string or RegExp`);
  const wanted = plain(want);
  return exact === true ? value => plain(value) === wanted
    : value => plain(value).toLowerCase().includes(wanted.toLowerCase());
}

const usable = node => !node.is_password || node.role === 'password text';
const shown = node => !node.states || (node.states.includes('visible') &&
  !node.states.includes('defunct') && !node.states.includes('stale'));
const content = node => plain(node.text) || plain(node.name);
const describe = node => `${node.role} ${JSON.stringify(plain(node.name).slice(0, 60))}`;

function inside(nodes, node, wanted) {
  for (let at = node.parent; at !== undefined && at !== null; at = nodes[at]?.parent)
    if (wanted.has(at)) return true;
  return false;
}

// Reads that fail while a page loads or a window changes title say nothing about
// the target. Anything else, such as missing accessibility, cannot get better.
const passing = error => /no unique title and geometry|stale element|could not be described|listed twice|AX wait timed out|structured AX timed out/.test(String(error));

async function poll(app, opts, what, check) {
  const { timeoutMs, intervalMs } = waitOptions({ timeoutMs: LOCATOR_TIMEOUT, ...opts });
  const deadline = Date.now() + timeoutMs;
  let last = '';
  while (true) {
    const left = deadline - Date.now();
    if (left <= 0) throw Error(`Timed out after ${timeoutMs} ms waiting for ${what}${last && ': ' + last}`);
    try {
      // One read of a browser takes about 0.4 s. The first may finish after a
      // short timeout, so that the error tells what is wrong with the control.
      const budget = last ? left : Math.max(left, 3000);
      const tree = await app.getAXTree({ textLimit: 'max', maxTreeNodes: 2500, ...opts, timeoutMs: budget }, true);
      const { value, reason } = await check(tree);
      if (value !== undefined) return value;
      last = reason || last;
    } catch (error) {
      if (!passing(error)) throw error;
      last ||= String(error);
    }
    await call('__sleep', { ms: Math.max(1, Math.min(intervalMs, deadline - Date.now())) });
  }
}

// Playwright sees only the page. In a browser window look there too, unless the
// caller asks for the whole window with its toolbar, tabs and prompts.
function searched(nodes, query) {
  const page = query.scope === 'window' ? undefined : shownPage({ nodes });
  if (!page) return nodes;
  const root = new Set([page.index]);
  return nodes.filter(node => inside(nodes, node, root));
}

// A page takes long text at once as a drop. Dropped line breaks press no Enter.
// The address bar would open dropped text, so only fields of the page count.
const LONG_TEXT = 200;
function droppable(nodes, node) {
  const page = shownPage({ nodes });
  return Boolean(page && node.editable && !node.is_password && !node.interfaces?.includes('EditableText')
    && inside(nodes, node, new Set([page.index])));
}

// Text with its spaces taken out, because editors show other ones.
const squeezed = value => String(value ?? '').replace(/[\s\u200b\ufeff\ufffc]+/g, '');
const held = nodes => squeezed(nodes.map(n => n.text || n.name || '').join(' '));
// Whether a field shows the value. A reply field counts the quoted message as
// its own text once something is typed; that text was on the page before.
function shows(text, value, before) {
  if (plain(text) === plain(value)) return true;
  const [now, want] = [squeezed(text), squeezed(value)];
  const rest = now.slice(want.length);
  return Boolean(want) && now.startsWith(want) && rest.length >= 20
    && before.includes(rest.slice(0, 60)) && before.includes(rest.slice(-60));
}

// Empty when the text was dropped, otherwise why nothing was inserted.
async function dropped(app, node, value, at) {
  try {
    await app.insertText(node.index, value, at);
    return '';
  } catch (error) {
    // fill() compares the field itself, and knows what it held before.
    if (/insert readback mismatch/.test(String(error))) return '';
    if (/^(Error: )?(unsupported on this platform|safety denial|stale element reference|invalid argument): /.test(String(error))) return String(error);
    throw error;
  }
}

// Long text for the empty field that has the focus. False means type it.
async function dropIntoFocus(app, value, at) {
  let nodes;
  try { ({ nodes } = await app.getAXTree({ textLimit: 'max', maxTreeNodes: 2500, ...at }, true)); } catch { return false; }
  const node = nodes.find(n => n.focused && n.editable);
  return Boolean(node) && !plain(node.text) && droppable(nodes, node) && !await dropped(app, node, value, at);
}

function locator(app, query) {
  const find = nodes => {
    let hits = searched(nodes, query).filter(node => usable(node) && shown(node) && query.test(node));
    if (query.parent) {
      const within = new Set(query.parent.find(nodes).map(node => node.index));
      hits = hits.filter(node => inside(nodes, node, within));
    }
    if (query.smallest) {
      // As in Playwright, text means the innermost element that shows it.
      const outer = new Set();
      for (const hit of hits)
        for (let at = hit.parent; at !== undefined && at !== null; at = nodes[at]?.parent) outer.add(at);
      hits = hits.filter(node => !outer.has(node.index));
    }
    if (query.pick !== undefined) hits = hits.slice(query.pick, query.pick === -1 ? undefined : query.pick + 1);
    return hits;
  };
  const missing = nodes => {
    const outside = nodes.filter(n => usable(n) && shown(n) && query.test(n));
    if (outside.length && query.scope !== 'window' && !query.parent)
      return `no match in the page; outside it, for scope:'window': ${outside.slice(0, 3).map(describe).join(', ')}`;
    const alike = query.alike ? searched(nodes, query).filter(n => usable(n) && shown(n) && query.alike(n) && plain(n.name)) : [];
    return alike.length ? `no match; present: ${alike.slice(0, 8).map(describe).join(', ')}` : 'no match';
  };
  const unique = (nodes, ready) => {
    const hits = find(nodes);
    if (!hits.length) return { reason: missing(nodes) };
    if (hits.length > 1) return { reason: `${hits.length} matches: ${hits.slice(0, 5).map(describe).join(', ')}; narrow it with exact:true, a parent locator or nth()` };
    return ready && !hits[0].enabled ? { reason: 'the control is disabled' } : { value: hits[0] };
  };
  const one = (opts, ready) => poll(app, opts, query.label, tree => unique(tree.nodes, ready));
  const derived = extra => locator(app, { ...query, ...extra });
  const press = async (node, opts) => {
    const at = { windowId: opts?.windowId };
    if (node.primary_action) return await app.click(node.index, at);
    const { x, y, width, height } = node.frame || {};
    if (!(width > 0 && height > 0)) throw Error(`${query.label} has no action and no position to click`);
    return await app.click([Math.floor(x + width / 2), Math.floor(y + height / 2)], at);
  };
  const self = {
    find,
    scope: query.scope,
    nth: index => derived({ pick: index, label: `${query.label}.nth(${index})` }),
    first: () => self.nth(0),
    last: () => self.nth(-1),
    async click(opts) { return await press(await one(opts, true), opts); },
    async fill(value, opts) {
      if (typeof value !== 'string') throw TypeError('fill requires a string');
      const lines = /[\r\n]/.test(value);
      const at = { windowId: opts?.windowId };
      let node = await one(opts, true);
      if (node.is_password) throw Error('fill never types passwords; click the field, then use cua.fillFromVault()');
      if (!node.editable) throw Error(`${query.label} is not editable`);
      const oneLine = 'fill cannot enter several lines here, because the field takes one line or a typed line break presses Enter; nothing was changed';
      if (lines && node.states?.includes('singleLine')) throw TypeError(oneLine);
      const id = node.id;
      let before = '';
      if (node.interfaces?.includes('EditableText')) await app.setValue(node.index, value, at);
      else {
        let nodes;
        const until = (what, state, reason) => poll(app, opts, `${what} ${query.label}`, tree => {
          const live = (nodes = tree.nodes).find(n => n.id === id);
          return live && state(live) ? { value: live } : { reason: live ? reason : 'the field was replaced' };
        });
        if (!node.focused) await press(node, opts);
        node = await until('focus in', live => live.focused, 'not focused');
        // Rich-text editors keep blocks inside the field and can miss typed keys.
        const rich = nodes.some(n => n.parent === node.index && n.role !== 'static');
        before = held(nodes);
        const quoted = held(nodes.filter(n => inside(nodes, n, new Set([node.index])))).length >= 40;
        const drop = Boolean(value) && (lines || rich || value.length >= LONG_TEXT) && droppable(nodes, node);
        if (lines && !drop) throw TypeError(oneLine);
        if (plain(node.text)) {
          await app.pressKey('Ctrl+A', at);
          if (!value || drop) await app.pressKey('Delete', at);
          if (drop) node = await until('an empty', live => !plain(live.text), 'the old text is still there');
        }
        const refused = drop ? await dropped(app, node, value, at) : 'short';
        if (refused && lines) throw Error(`${query.label} took no dropped text, and a typed line break presses Enter; the field is empty: ${refused}`);
        if (refused && value) {
          // These editors take keys only once they hold a selection.
          if (rich) await app.pressKey(quoted && !plain(node.text) ? 'Ctrl+Home' : 'Ctrl+A', at);
          await app.typeText(value, { ...at, keys: true });
        } else if (drop && rich && !/^\s/.test(value)) {
          // ProseMirror keeps its empty first line in front of the dropped text.
          node = await until('the text in', live => plain(live.text), 'no text');
          if (/^\s*[\r\n]/.test(node.text)) for (const key of ['Ctrl+Home', 'Delete']) await app.pressKey(key, at);
        }
      }
      await poll(app, { ...opts, timeoutMs: Math.min(opts?.timeoutMs ?? 3000, 3000) }, `${query.label} to show the value; it was typed once, check it before typing again`,
        tree => shows(tree.nodes.find(n => n.id === id)?.text, value, before) ? { value: true } : { reason: 'the field shows something else' });
    },
    async press(key, opts) {
      const node = await one(opts, true);
      if (!node.focused) throw Error(`${query.label} does not have the focus; click() or fill() it first`);
      return await app.pressKey(key, { windowId: opts?.windowId });
    },
    async waitFor(opts = {}) {
      const { state = 'visible', ...rest } = opts;
      if (state === 'visible') return void await poll(app, rest, query.label, tree => find(tree.nodes).length ? { value: true } : { reason: missing(tree.nodes) });
      if (state !== 'hidden') throw TypeError("waitFor state must be 'visible' or 'hidden'");
      await poll(app, rest, `${query.label} to disappear`, tree => find(tree.nodes).length ? { reason: 'still present' } : { value: true });
    },
    async textContent(opts) { return content(await one(opts)); },
    async inputValue(opts) {
      const node = await one(opts);
      if (node.is_password) throw Error('password fields are never read');
      return node.text ?? '';
    },
    async isEnabled(opts) { return (await one(opts)).enabled === true; },
    // These look once, after any page change has finished, and do not wait for a match.
    async all(opts) { return await poll(app, opts, 'a complete tree', tree => ({ value: find(tree.nodes) })); },
    async count(opts) { return (await self.all(opts)).length; },
    async isVisible(opts) { return (await self.count(opts)) > 0; },
    async allTextContents(opts) { return (await self.all(opts)).map(content); },
    ...finders(app, () => self),
  };
  return Object.freeze(self);
}

function finders(app, parent) {
  const scoped = (query, scope) => {
    if (scope !== undefined && scope !== 'page' && scope !== 'window') throw TypeError("scope must be 'page' or 'window'");
    return locator(app, { ...query, scope: scope ?? parent?.().scope, parent: parent?.() });
  };
  return {
    getByRole(role, opts = {}) {
      if (typeof role !== 'string' || !role.trim()) throw TypeError('getByRole requires a role');
      const wanted = role.trim().toLowerCase();
      const roles = new Set([wanted, ...(ARIA_ROLES[wanted] || [])]);
      const named = opts.name === undefined ? () => true : textMatcher(opts.name, opts.exact, 'name');
      const alike = node => roles.has(node.role);
      const label = `${wanted}${opts.name === undefined ? '' : ` ${opts.name instanceof RegExp ? opts.name : JSON.stringify(opts.name)}`}`;
      return scoped({ label, alike, test: node => alike(node) && named(node.name) }, opts.scope);
    },
    getByLabel(text, opts = {}) {
      const named = textMatcher(text, opts.exact, 'label');
      const alike = node => LABELLED.has(node.role);
      return scoped({ label: `field ${text}`, alike, test: node => alike(node) && named(node.name) }, opts.scope);
    },
    getByText(text, opts = {}) {
      const named = textMatcher(text, opts.exact, 'text');
      return scoped({ label: `text ${text}`, smallest: true, test: node => node.role !== 'frame' && (named(node.name) || named(node.text)) }, opts.scope);
    },
  };
}

const shownPage = tree => {
  const pages = tree.nodes.filter(n => n.role === 'document web' && !n.is_password && (!n.states || n.states.includes('showing')));
  // Frames of other sites are documents inside the page's document.
  return pages.sort((a, b) => a.depth - b.depth)[0];
};
const sameRoute = (a, b) => String(a || '').split(/[?#]/)[0].replace(/\/$/, '') === String(b || '').split(/[?#]/)[0].replace(/\/$/, '');

function checkUrl(url) {
  if (typeof url !== 'string' || !/^https?:\/\/[^\s]+$/i.test(url)) throw TypeError('an http or https URL is required');
}

// What the focused field outside the page holds, or undefined when the tree
// does not say. The tree can be a moment behind the keyboard.
async function addressBar(app, at, wanted) {
  let text;
  for (let tries = 0; tries < 3; tries++) {
    if (tries) await call('__sleep', { ms: 150 });
    let tree;
    try { tree = await app.getAXTree({ ...at, textLimit: 'max' }); } catch { continue; }
    const page = shownPage(tree);
    const field = tree.nodes.find(n => n.focused && n.role === 'entry' && !n.is_password && !(page && inside(tree.nodes, n, new Set([page.index]))));
    text = field && String(field.text ?? '');
    if (text === wanted) break;
  }
  return text;
}

// A program started before the accessibility service never joins it. Its
// windows still take keys and show in screenshots.
const UNREGISTERED = /is not registered on the \w+ accessibility bus/;

async function openUnread(app, url, opts, at) {
  for (const key of ['Ctrl+L', undefined, 'Delete', 'Enter']) {
    if (key) await app.pressKey(key, at);
    else await app.typeText(url, at);
  }
  const shot = await app.getScreenshot({ ...at, settle: true, timeoutMs: Math.min(opts.timeoutMs ?? 10000, 30000) });
  baseWrite('This window exposes no controls, because its program started before the accessibility service; only restarting that program changes this. '
    + 'The address was typed and Enter pressed once, and the app is bound to the window: check the page in the screenshot, then continue with app.clickScreenshot([x,y]), app.pressKey() and app.typeText(). Locators and readPage() cannot work here.');
  return { title: shot.window_title, verified: false };
}

// A page counts as loading until its last image and frame has arrived, which on
// some sites never happens. What has stood still this long can be used.
const LOADING_STILL = 2000;

async function openPage(app, url, opts = {}) {
  checkUrl(url);
  const wait = { timeoutMs: 30000, ...opts };
  const at = { windowId: opts.windowId };
  let before;
  try {
    before = await poll(app, wait, 'the browser window', tree => ({ value: { page: shownPage(tree)?.id, url: shownPage(tree)?.url, platform: tree.platform } }));
  } catch (error) {
    if (!UNREGISTERED.test(String(error))) throw error;
    return await openUnread(app, url, opts, at);
  }
  // Another window can take the focus while typing. Nothing went to it, and
  // Ctrl+L replaces a half-typed address, so starting over is safe.
  // macOS opens the address in a window behind others, where keys do not arrive.
  const direct = before.platform === 'macos';
  if (direct) await call('open_url', { app: app.app, window_id: opts.windowId ?? app.windowId, url });
  for (let left = 2; !direct; left--) {
    await app.pressKey('Ctrl+L', at);
    try {
      await app.typeText(url, at);
    } catch (error) {
      if (left < 2 || !/requires the selected X11 window to be focused/.test(String(error))) throw error;
      await call('__sleep', { ms: 300 });
      continue;
    }
    // The address bar may have completed the typed text to another page.
    await app.pressKey('Delete', at);
    // A page that finishes loading meanwhile can clear what was typed so far.
    const typed = await addressBar(app, at, url);
    if (typed === undefined || typed === url) break;
    if (!left) throw Error(`the address bar holds ${JSON.stringify(typed.slice(0, 200))} instead of ${url}; Enter was not pressed`);
  }
  if (!direct) await app.pressKey('Enter', at);
  const sent = Date.now();
  let seen, since;
  return await poll(app, wait, `${url} to load`, tree => {
    const page = shownPage(tree);
    if (!page) return { reason: 'no page yet' };
    const moved = page.id !== before.page || page.url !== before.url;
    const loading = page.states?.includes('busy');
    if (loading) {
      const now = outline(tree, 8000);
      if (now !== seen) { seen = now; since = Date.now(); }
      if (!moved || !now.includes('\n') || Date.now() - since < LOADING_STILL) return { reason: 'still loading' };
    }
    // Opening the same address again: give the reload time to start.
    if (!moved && Date.now() - sent < 1000) return { reason: 'the page has not changed yet' };
    if (!sameRoute(page.url, url) && !(moved && page.url)) return { reason: `still at ${page.url || 'the previous page'}` };
    return { value: { url: page.url, title: tree.window_title, ...(loading && { loading }) } };
  });
}

const CONTROLS = new Set([...LABELLED, ...ARIA_ROLES.button, ...ARIA_ROLES.tab, ...ARIA_ROLES.option, ...ARIA_ROLES.menuitem,
  'link', 'password text', 'tree item']);
const SHOWN_STATES = ['checked', 'selected', 'expanded', 'pressed', 'required', 'invalid', 'busy'];

// The page as short lines: what it says and what can be used, in page order.
// `[12]` works with click(12) until the next read. An open dialog comes alone.
function outline(tree, maxChars) {
  const page = shownPage(tree);
  const nodes = page ? searched(tree.nodes, {}) : tree.nodes;
  const visible = nodes.filter(shown);
  const dialog = visible.filter(n => ['dialog', 'alert'].includes(n.role) && n.states?.includes('modal')).pop();
  const scope = dialog && new Set([dialog.index]);
  const told = new Set(), lines = [], holders = new Set();
  for (const node of visible)
    if (CONTROLS.has(node.role))
      for (let at = node.parent; at !== undefined && at !== null && !holders.has(at); at = tree.nodes[at]?.parent) holders.add(at);
  const cut = (value, most) => value.length > most ? `${value.slice(0, most)}…` : value;
  // `said` is the name of the control just listed; its visible label often follows.
  let last, said;
  for (const node of visible) {
    if (scope && !inside(tree.nodes, node, scope)) continue;
    // The text of a control or heading is its name; do not say it twice.
    if (inside(tree.nodes, node, told)) continue;
    const full = plain(node.name), name = full.slice(0, 200);
    // And a label in front of its field.
    if (full && LABELLED.has(node.role) && last !== undefined && lines[lines.length - 1] === full) lines.pop();
    if (node.role === 'combo box') {
      // Its options are in the tree, though hidden while the list is closed.
      const options = tree.nodes.filter(n => ARIA_ROLES.option.includes(n.role) && inside(tree.nodes, n, new Set([node.index])));
      const chosen = options.find(n => n.states?.includes('selected')), names = options.map(n => plain(n.name).slice(0, 60));
      const value = plain(node.text) || plain(chosen?.name);
      lines.push(`[${node.index}] combo box${name && ' ' + JSON.stringify(name)}${value ? ` = ${JSON.stringify(value.slice(0, 200))}` : ''}${node.enabled ? '' : ' (disabled)'}`
        + (names.length ? `; options: ${names.slice(0, 20).join(' | ')}${names.length > 20 ? ` | … ${names.length - 20} more` : ''}` : ''));
      told.add(node.index);
      last = undefined;
      said = full;
    } else if (node.role === 'list item' && !name) {
      // An item of an ordinary list only holds its content.
      last = undefined;
    } else if (CONTROLS.has(node.role)) {
      const value = node.role === 'password text' ? '' : plain(node.text).slice(0, 200);
      const notes = SHOWN_STATES.filter(s => node.states?.includes(s));
      if (['check box', 'radio button', 'switch'].includes(node.role) && !notes.includes('checked')) notes.push('not checked');
      if (node.focused) notes.push('focused');
      if (!node.enabled) notes.push('disabled');
      lines.push(`[${node.index}] ${node.role}${name && ' ' + JSON.stringify(name)}${value && value !== name ? ` = ${JSON.stringify(value)}` : ''}${notes.length ? ` (${notes.join(', ')})` : ''}`);
      if (node.role !== 'list box' && !(node.role === 'list item' && holders.has(node.index))) told.add(node.index);
      last = undefined;
      said = full;
    } else if (node.role === 'heading' && name) {
      lines.push(`# ${name}`);
      // A heading may hold a link or a button.
      if (!holders.has(node.index)) told.add(node.index);
      last = said = undefined;
    } else if (node.role === 'static' && (name || plain(node.text))) {
      const text = cut(full || plain(node.text), 2000);
      const label = text === said;
      said = undefined;
      if (label) continue;
      // Pieces of one sentence, such as "ready in " + "3 days".
      if (last === node.parent && lines.length) lines[lines.length - 1] += ` ${text}`;
      else if (lines[lines.length - 1] !== text) lines.push(text);
      last = node.parent;
    }
  }
  const head = `Page ${JSON.stringify(plain(tree.window_title || page?.name))} ${page?.url || ''}`.trim();
  if (dialog) lines.unshift(`Open dialog${dialog.name ? ' ' + JSON.stringify(plain(dialog.name)) : ''}, the page behind it is left out:`);
  let size = head.length, kept = 0;
  while (kept < lines.length && (size += lines[kept].length + 1) <= maxChars) kept++;
  if (kept < lines.length) lines.splice(kept, Infinity, `… ${lines.length - kept} more lines; pass {maxChars} or use findMany`);
  return [head, ...lines].join('\n');
}

// Waits until the page has stopped changing. After input it first gives the
// page time to react, and then longer to finish: a dialog often closes at once
// and the next step appears a second later. That is far cheaper than a new call.
const lastRead = new Map();
async function readPage(app, opts = {}) {
  const { maxChars = 8000, ...rest } = opts;
  if (!Number.isInteger(maxChars) || maxChars < 200 || maxChars > 50000) throw RangeError('maxChars must be 200..50000');
  const key = `${app.app} ${app.windowId}`, before = lastRead.get(key), start = Date.now();
  const reacting = before && before.inputs !== inputs;
  let previous, since;
  const text = await poll(app, { timeoutMs: 15000, maxTreeNodes: 5000, ...rest }, 'the page to be readable', tree => {
    const now = outline(tree, maxChars), at = Date.now();
    if (now !== previous) { previous = now; since = at; }
    if (at - start > 5000) return { value: now };
    if (shownPage(tree)?.states?.includes('busy') && at - since < LOADING_STILL) return { reason: 'still loading' };
    if (reacting && now === before.text && at - start < 1500) return { reason: 'no reaction yet' };
    return at - since >= (reacting ? 1200 : 300) ? { value: now } : { reason: 'still changing' };
  });
  lastRead.set(key, { text, inputs });
  return text;
}

async function pageUrl(app, opts) {
  // A new tab is a page without a web address. Say so once it has settled,
  // since a page that is just opening has none for a moment either.
  let bare;
  return await poll(app, opts, 'the page address', tree => {
    const page = shownPage(tree);
    if (page?.url) return { value: page.url };
    if (!page || page.states?.includes('busy')) { bare = undefined; return { reason: 'no page yet' }; }
    bare ??= Date.now();
    return Date.now() - bare >= 600 ? { value: '' } : { reason: 'the page has no web address' };
  });
}

async function waitForUrl(app, url, opts) {
  const matches = url instanceof RegExp ? value => value.search(url) >= 0
    : typeof url === 'string' && url ? value => value.includes(url) : undefined;
  if (!matches) throw TypeError('waitForURL requires part of the URL or a RegExp');
  return await poll(app, { timeoutMs: 30000, ...opts }, `URL ${url}`, tree => {
    const page = shownPage(tree)?.url;
    return page && matches(page) ? { value: page } : { reason: page ? `at ${page}` : 'no page' };
  });
}
