// Define these functions in cua_js. Keep one state object per authorized turn.
// From ONE verified transcript, use ordered top-level bubbles, not AX rows.
// s = {source, before, body}: source pins account/thread/window + extractor;
// before is the ordered baseline of stable bubble keys. Never key by text or
// a CUA index. With no IDs use ordinals ONLY for a proven complete append-only
// view with unchanged prefix. Stop on clipping, reorder or uncertainty.
// rows: {key,role,text}. For old bubbles collect keys only. For new ones take
// one full Text source or ordered leaf spans (not both), preserving separators,
// code and blank lines. Collapse mirror nodes by identity, never by equal text.
// For split Claude bubbles supply their observed separator in `join` on each
// subsequent row. done requires positive UI completion AND idle, not a pause.
// Only after all independent preflight and exact readback checks. Pass the
// latest verified button index, not a saved one. Never recreate s on failure.
// Each cua_js call runs in a new async frame. Keep the guards across calls.
globalThis.duetSend = async function (s, source, currentKeys, sendIndex, app) {
  if (s.attempted || s.closed || !s.body.trim() || !source || s.source !== source ||
      !Number.isInteger(sendIndex) || sendIndex < 0 || currentKeys.some(k => !k) ||
      new Set(currentKeys).size !== currentKeys.length ||
      JSON.stringify(s.before) !== JSON.stringify(currentKeys)) {
    throw Error('Do not submit');
  }
  s.attempted = true;
  return await app.click(sendIndex);
};

// Call once per fresh snapshot, >=1 second apart; stop on exceptions or timeout.
globalThis.duetTurn = function (s, source, rows, done) {
  const stop = () => { s.closed = true; throw Error('Uncertain Duet turn; stop'); };
  if (!s.attempted || s.closed || !s.body.trim() || !source || s.source !== source) stop();
  const bubbles = new Map();
  for (const r of rows) {
    const prior = bubbles.get(r.key);
    if (!r.key || (prior && (r.role !== prior.role || r.text !== prior.text || r.join !== prior.join))) stop();
    bubbles.set(r.key, r);
  }
  const keys = [...bubbles.keys()];
  if ((s.seen || s.before).some((k, i) => k !== keys[i])) stop();
  s.seen = keys;
  const [you, ...reply] = [...bubbles.values()].slice(s.before.length);
  if (!you && !s.you) return { status: 'unconfirmed' };
  if (!you || you.role !== 'You' || you.text !== s.body ||
      (s.you && s.you !== you.key)) stop();
  s.you = you.key;
  let text = '';
  for (const [i, r] of reply.entries()) {
    if (r.role !== 'Claude' || typeof r.text !== 'string' ||
        (i && typeof r.join !== 'string')) stop();
    text += (i ? r.join : '') + r.text;
  }
  const stamp = done === true && text.trim() ? JSON.stringify([keys, text]) : null;
  if (stamp && stamp === s.previous) {
    s.closed = true;
    return { status: 'complete', text };
  }
  s.previous = stamp;
  return { status: 'waiting' };
};
