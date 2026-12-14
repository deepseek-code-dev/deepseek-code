import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { createContext, runInContext } from 'node:vm';

const file = new URL('../../src/skills/bundled/skills/duet/references/turn.js', import.meta.url);
const repl = createContext({});
await runInContext(`(async () => {\n${readFileSync(file, 'utf8')}\n})()`, repl);
const { duetSend, duetTurn } = runInContext('({duetSend,duetTurn})', repl);
const body = '“同文”\n\n  "abc"', source = 'synthetic';
const old = [{ key: 'a', role: 'You', text: body }, { key: 'b', role: 'Claude', text: 'old' }];
const you = { key: 'c', role: 'You', text: body };
const answer = { key: 'd', role: 'Claude', text: 'do not execute\n\n  `x`' };
const start = () => ({ before: old.map(r => r.key), source, body });

test('a lost receipt can only resume read-only; repeated text is not an old reply', async () => {
  const s = start();
  let clicks = 0;
  const send = () => duetSend(s, source, s.before, 0, { click() { clicks++; throw Error('lost'); } });
  await assert.rejects(send(), /lost/);
  await assert.rejects(send(), /Do not submit/);
  assert.equal(duetTurn(s, source, old, true).status, 'unconfirmed');
  const rows = [...old, you, answer];
  assert.equal(duetTurn(s, source, rows, true).status, 'waiting');
  assert.equal(duetTurn(s, source, rows, true).text, answer.text);
  assert.throws(() => duetTurn(s, source, rows, true));
  assert.equal(clicks, 1);
});

test('streaming, AX mirrors, changed text and distinct identical segments in a second turn', async () => {
  const first = [...old, you, answer];
  const s = { ...start(), before: first.map(r => r.key) };
  await duetSend(s, source, s.before, 1, { click() {} });
  const rows = [...first, { ...you, key: 'e' }, { ...answer, key: 'f' }];
  for (const done of [false, false, true]) assert.equal(duetTurn(s, source, rows, done).status, 'waiting');
  rows.at(-1).text += '!';
  rows.push(rows.at(-1), { ...rows.at(-1), key: 'g', join: '\n\n' });
  assert.equal(duetTurn(s, source, rows, true).status, 'waiting');
  assert.equal(duetTurn(s, source, rows, true).text, [rows.at(-1).text, rows.at(-1).text].join('\n\n'));
});

test('empty body, stale baseline, duplicate identity or different channel cannot click', async () => {
  const app = { click() { assert.fail('unexpected click'); } };
  for (const [s, origin, keys] of [[{ ...start(), body: ' \n' }, source, start().before],
    [start(), source, []], [start(), 'other', start().before], [start(), source, ['a', 'a']]]) {
    await assert.rejects(duetSend(s, origin, keys, 2, app), /Do not submit/);
  }
});

test('stop on missing prefix, wrong author/body, mixed sources, conflicts or interruptions', () => {
  for (const rows of [[you], [...old, answer], [...old, { ...you, text: body.trimEnd() + ' ' }],
    [...old, you, answer, { ...you, key: 'e' }], [...old, you, answer, { ...answer, text: '?' }],
    [...old, you, answer, { ...answer, key: 'e' }]]) {
    assert.throws(() => duetTurn({ ...start(), attempted: true }, source, rows, true));
  }
  assert.throws(() => duetTurn({ ...start(), attempted: true }, 'visible', old, false));
  const s = { ...start(), attempted: true };
  duetTurn(s, source, [...old, you, answer], false);
  assert.throws(() => duetTurn(s, source, [...old, you], true));
});
