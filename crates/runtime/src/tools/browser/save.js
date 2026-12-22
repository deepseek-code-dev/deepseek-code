return await page.evaluate(async ({ origin, selector, publicKey }) => {
  const refuse = refused => ({ refused });
  if (window !== window.top || location.origin !== origin || !crypto.subtle) return refuse('origin');
  const matches = document.querySelectorAll(selector);
  if (matches.length !== 1) return refuse('selector');
  const el = matches[0];
  const copyControl = 'button, [role="button"], div.dtd-typography-copy';
  const visible = node => node.checkVisibility({ opacityProperty: true, visibilityProperty: true, contentVisibilityAuto: true });
  if (!visible(el)) return refuse('hidden');
  let value;
  if (el.matches('input, textarea')) {
    if (!el.readOnly || !['text', 'textarea'].includes(el.type)) return refuse('editable');
    value = el.value;
  } else if (el.childElementCount && el.querySelector(copyControl)) {
    // Never parse digits out of a row or include the copy control in the value.
    if (el.isContentEditable) return refuse('editable');
    const button = el.firstElementChild;
    if (el.childElementCount !== 1 || !button.matches(copyControl) ||
        button.isContentEditable || button.querySelector(`${copyControl}, input, textarea, [contenteditable]`)) {
      return refuse('text');
    }
    if (!visible(button) || button.closest('[hidden], [aria-hidden="true"]')) return refuse('hidden');
    const labels = [button.innerText, button.getAttribute('aria-label'), button.title]
      .map(label => label?.trim()).filter(Boolean);
    const dtd = button.matches('div.dtd-typography-copy');
    if (dtd && (button.textContent.trim() !== button.innerText.trim() ||
        button.querySelector(':not(span, i, svg, g, path, use, rect, circle, line, polyline, polygon)'))) return refuse('text');
    if ((!labels.length && !dtd) || !labels.every(label => /^(copy|复制)$/i.test(label))) return refuse('text');
    const nodes = Array.from(el.childNodes).filter(node => node.nodeType === Node.TEXT_NODE && node.data.trim());
    if (nodes.length !== 1) return refuse('text');
    value = nodes[0].data.trim();
    if (!/^\d+$/.test(value)) return refuse('text');
    const range = document.createRange();
    range.selectNodeContents(nodes[0]);
    const rect = range.getBoundingClientRect();
    const style = getComputedStyle(el);
    if (!rect.width || !rect.height || !el.innerText.includes(value) ||
        style.webkitTextFillColor === 'rgba(0, 0, 0, 0)') return refuse('hidden');
    for (let parent = el; parent; parent = parent.parentElement) {
      const css = getComputedStyle(parent);
      const box = parent.getBoundingClientRect();
      if (css.clipPath !== 'none' || css.clip !== 'auto' ||
          (css.overflowX !== 'visible' && (rect.left < box.left || rect.right > box.right)) ||
          (css.overflowY !== 'visible' && (rect.top < box.top || rect.bottom > box.bottom))) return refuse('hidden');
    }
    if (style.webkitTextSecurity && style.webkitTextSecurity !== 'none') return refuse('masked');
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
