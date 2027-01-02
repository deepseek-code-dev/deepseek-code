chrome.storage.local.get(['mode', 'host', 'port']).then(({ mode = 'direct', host = '', port = '' }) => {
  document.getElementById('current').textContent = mode === 'fixed' ? `proxy ${host}:${port}` : 'direct';
});
