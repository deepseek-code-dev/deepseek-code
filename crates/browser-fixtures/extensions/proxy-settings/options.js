const $ = (id) => document.getElementById(id);
chrome.storage.local.get(['mode', 'host', 'port']).then(({ mode = 'direct', host = '', port = '' }) => {
  $('mode').value = mode; $('host').value = host; $('port').value = port;
  $('status').textContent = 'loaded: ' + mode;
});
$('save').onclick = async () => {
  await chrome.storage.local.set({ mode: $('mode').value, host: $('host').value, port: $('port').value });
  $('status').textContent = 'saved: ' + $('mode').value;
};
