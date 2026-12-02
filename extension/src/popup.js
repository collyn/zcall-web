'use strict';
const { ext, checkHost, store, storeHost, fmtCount, describeSync, setPill, openHistory } = globalThis.ZwcExtUi;
const $ = (id) => document.getElementById(id);

$('version').textContent = `v${ext.runtime.getManifest().version}`;

async function showHost() {
  const r = await checkHost();
  setPill($('hostPill'), r.ok ? 'ok' : 'bad', r.ok ? 'Sẵn sàng' : 'Chưa cài zcall-web');
  if (!r.ok) $('callHint').textContent = 'Cần cài zcall-web để gọi và lưu tin nhắn — xem Tuỳ chọn.';
  return r.ok;
}

async function showStore(hostOk) {
  const { storeEnabled, storeStatus } = await store('status');
  $('storeOn').checked = !!storeEnabled;
  let total = '';
  if (hostOk) {
    const cfg = await storeHost('storeConfig').catch(() => null);
    const a = cfg && cfg.ok && cfg.accounts && cfg.accounts[0];
    if (a) total = `${fmtCount(a.messages)} tin đã lưu · `;
  }
  $('storeSummary').textContent = storeEnabled || storeStatus ? total + describeSync(storeStatus) : 'Tắt — bật để chép tin nhắn của Zalo Web về máy';
}

$('openZalo').onclick = async () => {
  const [tab] = await ext.tabs.query({ url: 'https://chat.zalo.me/*' });
  if (tab) {
    await ext.tabs.update(tab.id, { active: true });
    await ext.windows.update(tab.windowId, { focused: true });
  } else {
    await ext.tabs.create({ url: 'https://chat.zalo.me/' });
  }
  window.close();
};

$('storeOn').onchange = async () => {
  await store('enable', { on: $('storeOn').checked });
  showStore(true);
};

$('sync').onclick = async () => {
  $('sync').disabled = true;
  $('storeSummary').textContent = 'Đang đồng bộ…';
  try { await store('sync'); } finally { $('sync').disabled = false; }
  showStore(true);
};

$('history').onclick = () => { openHistory(); window.close(); };
$('opts').onclick = (e) => { e.preventDefault(); ext.runtime.openOptionsPage(); };

showHost().then(showStore).catch(() => showStore(false));
