// Applies the saved proxy: "direct", or one HTTP proxy for every address.
async function apply() {
  const { mode = 'direct', host = '', port = 0 } = await chrome.storage.local.get(['mode', 'host', 'port']);
  const value = mode === 'fixed' && host && port
    ? { mode: 'fixed_servers', rules: { singleProxy: { scheme: 'http', host, port: Number(port) }, bypassList: [] } }
    : { mode: 'direct' };
  await chrome.proxy.settings.set({ value, scope: 'regular' });
}
chrome.runtime.onStartup.addListener(apply);
chrome.runtime.onInstalled.addListener(apply);
chrome.storage.onChanged.addListener(apply);
apply();
