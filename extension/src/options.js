'use strict';
const { ext, checkHost, store, storeHost, fmtBytes, fmtCount, describeSync, setPill, openHistory } = globalThis.ZwcExtUi;
const $ = (id) => document.getElementById(id);

$('version').textContent = `v${ext.runtime.getManifest().version}`;

// ---- zcall-web --------------------------------------------------------------------
// install steps: one tab per OS, this machine's first
function showOs(os) {
  for (const el of document.querySelectorAll('#install [data-os]')) {
    if (el.getAttribute('role') === 'tab') el.setAttribute('aria-selected', String(el.dataset.os === os));
    else el.hidden = el.dataset.os !== os;
  }
}
for (const tab of document.querySelectorAll('#install [role="tab"]')) tab.onclick = () => showOs(tab.dataset.os);
showOs(/win/i.test(navigator.platform) ? 'win' : /mac/i.test(navigator.platform) ? 'mac' : 'linux');

for (const btn of document.querySelectorAll('#install .copy')) {
  btn.onclick = async () => {
    await navigator.clipboard.writeText(btn.parentElement.querySelector('pre').textContent);
    btn.textContent = 'Đã chép ✓';
    setTimeout(() => { btn.textContent = 'Sao chép'; }, 1500);
  };
}

async function showHost() {
  setPill($('hostPill'), '', 'Đang kiểm tra');
  $('hostDetail').textContent = '';
  const r = await checkHost();
  setPill($('hostPill'), r.ok ? 'ok' : 'bad', r.ok ? `Sẵn sàng · ${r.version}` : 'Chưa dùng được');
  if (!r.ok) {
    $('hostDetail').textContent = `${r.error} — cài theo hướng dẫn rồi tải lại extension.`;
    $('install').open = true;
  }
  return r.ok;
}
$('check').onclick = () => showHost().then((ok) => ok && refreshStore());

// ---- devices ---------------------------------------------------------------------
// The grant belongs to the extension's origin, so the call window reuses it.
$('perm').onclick = async () => {
  const out = [];
  for (const [kind, c] of [['Micro', { audio: true }], ['Camera', { video: true }]]) {
    try {
      const s = await navigator.mediaDevices.getUserMedia(c);
      out.push(`${kind} ✓ ${s.getTracks().map((t) => t.label || '(không tên)').join(', ')}`);
      s.getTracks().forEach((t) => t.stop());
    } catch (e) {
      out.push(`${kind} ✗ ${e.name}`);
    }
  }
  $('permResult').textContent = out.join(' · ');
};

// ---- archive ---------------------------------------------------------------------
function showConfig(c) {
  if (!c || !c.ok) { $('storeInfo').textContent = `zcall-web: ${(c && c.error) || 'không trả lời'}`; return; }
  $('storeDir').value = c.dir;
  const sep = c.dir.includes('\\') ? '\\' : '/';
  if (!$('backupPath').value) $('backupPath').value = `${c.dir}${sep}zalo-web-call-backup.zip`;
  const a = c.accounts && c.accounts[0];
  $('stats').hidden = !a;
  if (a) {
    $('statMessages').textContent = fmtCount(a.messages);
    $('statMedia').textContent = `${fmtCount(a.mediaFiles)} / ${fmtCount(a.media)}`;
    $('statBytes').textContent = fmtBytes(a.bytes);
  }
  $('storeInfo').textContent = c.accounts && c.accounts.length > 1
    ? `${c.accounts.length} tài khoản trong thư mục này`
    : a ? '' : `Chưa có dữ liệu. Mặc định: ${c.defaultDir}`;
}

async function refreshStore() {
  const { storeEnabled, storeStatus } = await store('status');
  $('storeOn').checked = !!storeEnabled;
  $('storeStatus').textContent = describeSync(storeStatus);
  showConfig(await storeHost('storeConfig'));
}

$('storeOn').onchange = () => store('enable', { on: $('storeOn').checked });
$('storeView').onclick = openHistory;

$('storeSync').onclick = async () => {
  $('storeSync').disabled = true;
  $('storeStatus').textContent = 'Đang đồng bộ…';
  try {
    $('storeStatus').textContent = describeSync(await store('sync'));
    showConfig(await storeHost('storeConfig'));
  } finally {
    $('storeSync').disabled = false;
  }
};

$('storeDirSave').onclick = async () => {
  $('storeInfo').textContent = 'Đang đổi thư mục…';
  showConfig(await storeHost('storeSetDir', { dir: $('storeDir').value.trim(), move: $('storeMove').checked }));
};

// ---- backup ----------------------------------------------------------------------
$('backup').onclick = async () => {
  $('backupResult').textContent = 'Đang sao lưu…';
  const r = await storeHost('storeBackup', { path: $('backupPath').value.trim(), account: null });
  $('backupResult').textContent = r.ok ? `Đã sao lưu ${fmtBytes(r.bytes)} vào ${r.path}` : `Lỗi: ${r.error}`;
};

$('restore').onclick = async () => {
  if (!confirm('Khôi phục dữ liệu từ file sao lưu này?')) return;
  $('backupResult').textContent = 'Đang khôi phục…';
  const r = await storeHost('storeRestore', { path: $('backupPath').value.trim(), overwrite: $('restoreOverwrite').checked });
  $('backupResult').textContent = r.ok ? `Đã khôi phục ${r.accounts.length} tài khoản` : `Lỗi: ${r.error}`;
  if (r.ok) refreshStore();
};

showHost().then((ok) => (ok ? refreshStore() : store('status').then(({ storeEnabled }) => { $('storeOn').checked = !!storeEnabled; })));
