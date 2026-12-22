// node --test crates/runtime/src/tools/browser/save.test.mjs
import assert from 'node:assert/strict';
import { createDecipheriv, createECDH, createHash } from 'node:crypto';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import { JSDOM } from 'jsdom';

const source = readFileSync(new URL('./save.js', import.meta.url), 'utf8');
const AsyncFunction = (async () => {}).constructor;
const origin = 'https://fixture.invalid';
const host = createECDH('prime256v1');
const publicKey = host.generateKeys('base64');
const digits = '001234567890123456789';
const copy = '<button>Copy</button>';
const dtd = content => `<div class="dtd-typography-copy">${content}</div>`;

async function save(html, attributes = '') {
  const { window } = new JSDOM(`<div id="row" ${attributes}>${html}</div>`, { url: origin });
  // jsdom parses the actual markup but does not implement layout or innerText.
  const { document, Node, HTMLElement, Range } = window;
  HTMLElement.prototype.checkVisibility = function () { return !this.closest('[hidden]'); };
  Object.defineProperties(HTMLElement.prototype, {
    innerText: { get() { return this.textContent; } },
    isContentEditable: { get() { return !!this.closest('[contenteditable]'); } },
  });
  Range.prototype.getBoundingClientRect = () => ({ width: 100, height: 16 });
  const getComputedStyle = () => ({ clipPath: 'none', clip: 'auto', overflowX: 'visible', overflowY: 'visible' });
  const run = new AsyncFunction('page', 'browserUse', 'window', 'document', 'Node', 'location', 'getComputedStyle', source);
  const page = { evaluate: (fn, args) => fn(args) };
  try {
    return await run(page, { args: { origin, selector: '#row', publicKey } }, window, document, Node, window.location, getComputedStyle);
  } finally {
    window.close();
  }
}

test('vault save encrypts only the direct digits, preserving leading zeros and precision', async () => {
  for (const html of [
    ` \n${digits} ${copy}`, `<button aria-label="复制"><svg></svg></button>${digits}`,
    `${digits}${dtd('<span><svg><path/></svg></span>')}`, `${digits}${dtd('Copy')}`, `${digits}${dtd('复制')}`,
  ]) {
    const result = await save(html);
    assert.deepEqual(Object.keys(result).sort(), ['data', 'key', 'nonce']);
    assert.ok(!JSON.stringify(result).includes(digits));
    const key = createHash('sha256').update(host.computeSecret(result.key, 'base64')).digest();
    const cipher = createDecipheriv('aes-256-gcm', key, Buffer.from(result.nonce, 'base64'));
    const data = Buffer.from(result.data, 'base64');
    cipher.setAuthTag(data.subarray(-16));
    const value = Buffer.concat([cipher.update(data.subarray(0, -16)), cipher.final()]);
    assert.ok(value.equals(Buffer.from(digits)));
  }
});

test('vault save refuses ambiguous, hidden and editable rows without echoing the value', async () => {
  for (const html of [
    copy, `${digits}${copy}${digits}`, `${digits}<!-- split -->1${copy}`, `ID: ${digits}${copy}`,
    `${digits} 123${copy}`, `***${digits}${copy}`, `<span hidden>${digits}</span>${copy}`,
    `${digits}<span hidden>123</span>${copy}`, `${digits}${copy}${copy}`, `${digits}<button>Delete</button>`,
    `${digits}<button aria-label="Copy">123</button>`, `${digits}<button></button>`, `${'1'.repeat(65537)}${copy}`,
    `${digits}${dtd('123')}`, `${digits}${dtd('<span hidden>123</span>')}`, `${digits}${dtd('<input>')}`,
    `${digits}<div class="dtd-typography-copy-other"><svg></svg></div>`, `${digits}${dtd('复制')}${digits}`,
  ]) {
    assert.deepEqual(await save(html), { refused: 'text' });
  }
  assert.deepEqual(await save(`${digits}${copy}`, 'hidden'), { refused: 'hidden' });
  assert.deepEqual(await save(`${digits}${copy}`, 'aria-hidden="true"'), { refused: 'hidden' });
  assert.deepEqual(await save(`${digits}<button hidden>Copy</button>`), { refused: 'hidden' });
  assert.deepEqual(await save(`${digits}<div class="dtd-typography-copy" hidden>复制</div>`), { refused: 'hidden' });
  assert.deepEqual(await save(`${digits}${copy}`, 'contenteditable'), { refused: 'editable' });
});
