const note = document.getElementById('note');
chrome.storage.local.get('note').then(({ note: saved = '' }) => { note.value = saved; document.getElementById('status').textContent = 'loaded: ' + saved; });
document.getElementById('save').onclick = async () => { await chrome.storage.local.set({ note: note.value }); document.getElementById('status').textContent = 'saved: ' + note.value; };
