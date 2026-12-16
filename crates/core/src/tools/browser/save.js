return await page.evaluate(async ({ origin, selector, publicKey }) => {
  if (window !== window.top || location.origin !== origin || !crypto.subtle) return null;
  const matches = document.querySelectorAll(selector);
  if (matches.length !== 1) return null;
  const el = matches[0];
  if (!el.checkVisibility({ opacityProperty: true, visibilityProperty: true })) return null;
  const input = el.matches('input, textarea') && el.readOnly && ['text', 'textarea'].includes(el.type);
  if (!input && !el.matches('code, pre')) return null;
  const value = input ? el.value : el.innerText.trim();
  if (!value || value.length > 65536 || value.includes('\0')) return null;
  const bytes = new TextEncoder().encode(value);
  try {
    if (bytes.length > 65536) return null;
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
