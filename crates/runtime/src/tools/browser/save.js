return await page.evaluate(async ({ origin, selector, publicKey }) => {
  const refuse = refused => ({ refused });
  if (window !== window.top || location.origin !== origin || !crypto.subtle) return refuse('origin');
  const matches = document.querySelectorAll(selector);
  if (matches.length !== 1) return refuse('selector');
  const el = matches[0];
  if (!el.checkVisibility({ opacityProperty: true, visibilityProperty: true })) return refuse('hidden');
  let value;
  if (el.matches('input, textarea')) {
    if (!el.readOnly || !['text', 'textarea'].includes(el.type)) return refuse('editable');
    value = el.value;
  } else if (el.matches('code, pre')) {
    value = el.innerText.trim();
  } else {
    // Some consoles show the secret in a plain element. Take it only when the
    // element holds one word and nothing else, so a wide selector cannot pass.
    if (el.isContentEditable) return refuse('editable');
    value = el.innerText.trim();
    if (el.childElementCount || !/^\S+$/.test(value)) return refuse('text');
  }
  if (!value || value.length > 65536 || value.includes('\0')) return refuse('text');
  // A hidden value is drawn as stars or dots, sometimes with its ends in clear.
  if (/[*\u2022\u25cf\u2b24\u2219\u00b7\u2217\uff0a]{3,}/.test(value)) return refuse('masked');
  const bytes = new TextEncoder().encode(value);
  try {
    if (bytes.length > 65536) return refuse('text');
    const curve = { name: 'ECDH', namedCurve: 'P-256' };
    const pair = await crypto.subtle.generateKey(curve, false, ['deriveBits']);
    const peer = await crypto.subtle.importKey('raw', Uint8Array.from(atob(publicKey), c => c.charCodeAt(0)), curve, false, []);
    const shared = await crypto.subtle.deriveBits({ name: 'ECDH', public: peer }, pair.privateKey, 256);
    const digest = await crypto.subtle.digest('SHA-256', shared);
    const aes = await crypto.subtle.importKey('raw', digest, 'AES-GCM', false, ['encrypt']);
    const iv = crypto.getRandomValues(new Uint8Array(12));
    const ciphertext = await crypto.subtle.encrypt({ name: 'AES-GCM', iv }, aes, bytes);
    const encode = data => btoa(Array.from(new Uint8Array(data), b => String.fromCharCode(b)).join(''));
    return { key: encode(await crypto.subtle.exportKey('raw', pair.publicKey)), nonce: encode(iv), data: encode(ciphertext) };
  } finally {
    bytes.fill(0);
  }
}, browserUse.args);
