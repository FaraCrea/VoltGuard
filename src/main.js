const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;

let state = {
  battery: null,
  config: null,
  devices_runtime: [],
};

function esc(v) {
  return String(v ?? '').replace(/[&<>"']/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
}

function primaryDeviceId() {
  const devices = state.config?.devices ?? [];
  const active = state.config?.active_device_id;
  if (active && devices.some(d => d.id === active)) return active;
  return devices[0]?.id ?? null;
}

let lastScan = [];

function switchTab(tab) {
  const ACTIVE = 'px-4 py-1.5 rounded-lg text-xs font-semibold bg-white text-slate-900 shadow-sm transition flex items-center gap-1.5';
  const IDLE = 'px-4 py-1.5 rounded-lg text-xs font-medium text-slate-600 hover:text-slate-900 transition flex items-center gap-1.5';
  for (const t of ['battery', 'schedule', 'log', 'diag']) {
    document.getElementById(`tab-btn-${t}`).className = t === tab ? ACTIVE : IDLE;
    document.getElementById(`panel-${t}`).classList.toggle('hidden', t !== tab);
  }
  if (tab === 'diag') {
    loadDiagSummary();
    loadLogs();
  }
}

function openDeviceModal() {
  const cloud = state.config?.cloud;
  if (cloud) {
    document.getElementById('cloud-access-id').value = cloud.access_id || '';
    document.getElementById('cloud-access-secret').value = cloud.access_secret || '';
  }
  renderDeviceList();
  const modal = document.getElementById('device-modal');
  modal.classList.remove('hidden');
  modal.classList.add('flex');
}

function closeDeviceModal() {
  const modal = document.getElementById('device-modal');
  modal.classList.add('hidden');
  modal.classList.remove('flex');
  document.getElementById('scan-results').classList.add('hidden');
}

async function testLanPing() {
  const ip = document.getElementById('cfg-ip').value;
  if (!ip) return showToast('Isi IP Address dulu');
  try {
    const latency = await invoke('test_lan_ping', { ip });
    showToast(`Ping lokal ke ${ip} berhasil (${latency})`);
  } catch (e) {
    showToast(`Gagal konek: ${e}`);
  }
}

async function scanLan() {
  showToast('Mencari perangkat di WiFi (6 detik)...');
  lastScan = await invoke('scan_lan_devices');
  const box = document.getElementById('scan-results');
  if (lastScan.length === 0) {
    box.innerHTML = `<p class="text-slate-400">Tidak ada perangkat terdengar. Pastikan perangkat sudah tersambung WiFi lewat app Smart Life (lampu menyala stabil) dan laptop di WiFi yang sama, bukan jaringan tamu.</p>`;
  } else {
    box.innerHTML = lastScan.map((d, i) => `
      <button type="button" data-scan="${i}" class="scan-pick w-full text-left px-2.5 py-2 rounded-lg border border-slate-200 hover:bg-slate-50 transition">
        <span class="font-mono font-semibold">${esc(d.gw_id)}</span> — ${esc(d.ip)} <span class="text-slate-400">(v${esc(d.version)})</span>
      </button>
    `).join('');
    box.querySelectorAll('.scan-pick').forEach(btn => btn.addEventListener('click', () => {
      const d = lastScan[Number(btn.dataset.scan)];
      document.getElementById('cfg-device-id').value = d.gw_id;
      document.getElementById('cfg-ip').value = d.ip;
      document.getElementById('cfg-version').value = d.version;
    }));
  }
  box.classList.remove('hidden');
}

function readDeviceForm() {
  const kind = document.getElementById('cfg-kind').value;
  return {
    id: crypto.randomUUID(),
    name: document.getElementById('cfg-name').value.trim() || (kind === 'lamp' ? 'Lampu' : 'Charger Laptop'),
    device_id: document.getElementById('cfg-device-id').value.trim(),
    local_key: document.getElementById('cfg-local-key').value.trim(),
    ip: document.getElementById('cfg-ip').value.trim(),
    protocol_version: document.getElementById('cfg-version').value,
    dps_switch: kind === 'lamp' ? 20 : 1,
    kind,
  };
}

async function testDeviceConnection() {
  const device = readDeviceForm();
  const btn = document.getElementById('test-btn');
  btn.disabled = true;
  try {
    const r = await invoke('test_device_connection', { device });
    if (r.ip !== device.ip) document.getElementById('cfg-ip').value = r.ip;
    if (r.version !== device.protocol_version) document.getElementById('cfg-version').value = r.version;
    const st = r.plug_on == null ? 'status terbaca' : `saklar sedang ${r.plug_on ? 'ON' : 'OFF'}`;
    showToast(`Berhasil: ${st} (${r.latency_ms ?? '?'} ms)`);
  } catch (e) {
    showToast(`Gagal: ${e}`, true);
  } finally {
    btn.disabled = false;
  }
}

async function cloudImport() {
  const accessId = document.getElementById('cloud-access-id').value.trim();
  const accessSecret = document.getElementById('cloud-access-secret').value.trim();
  if (!accessId || !accessSecret) return showToast('Isi Access ID dan Access Secret dulu', true);
  const btn = document.getElementById('import-btn');
  const box = document.getElementById('import-result');
  btn.disabled = true;
  btn.textContent = 'Mengimpor...';
  box.classList.remove('hidden');
  box.textContent = 'Menghubungi Tuya Cloud dan memindai WiFi (±10 detik)...';
  try {
    const r = await invoke('cloud_import', { accessId, accessSecret });
    const lines = [`Region akun: <b>${esc(r.region.toUpperCase())}</b>, ${r.total_cloud} perangkat di akun.`];
    if (r.added.length) lines.push(`Ditambahkan: ${r.added.map(esc).join(', ')}.`);
    if (r.updated.length) lines.push(`Diperbarui: ${r.updated.map(esc).join(', ')}.`);
    if (r.not_found_on_lan.length) lines.push(`Tidak terdengar di WiFi ini (cek apakah menyala &amp; di jaringan yang sama): ${r.not_found_on_lan.map(esc).join(', ')}.`);
    box.innerHTML = lines.join('<br>');
    showToast(r.added.length || r.updated.length ? 'Impor selesai' : 'Impor selesai, tidak ada perangkat baru');
    await refreshState();
    renderDeviceList();
  } catch (e) {
    box.textContent = `Gagal: ${e}`;
    showToast('Impor gagal', true);
  } finally {
    btn.disabled = false;
    btn.textContent = 'Impor Otomatis';
  }
}

function renderDeviceList() {
  const devices = state.config?.devices ?? [];
  document.getElementById('device-list-wrap').classList.toggle('hidden', devices.length === 0);
  document.getElementById('device-list').innerHTML = devices.map(d => {
    const rt = state.devices_runtime.find(r => r.device_id === d.id);
    const dot = rt?.online ? 'bg-emerald-500' : 'bg-slate-300';
    return `
      <div class="flex items-center justify-between gap-2 px-2.5 py-2 rounded-lg border border-slate-200">
        <div class="min-w-0">
          <div class="flex items-center gap-1.5 font-semibold text-slate-800"><span class="w-1.5 h-1.5 rounded-full ${dot}"></span>${esc(d.name)}</div>
          <div class="font-mono text-[11px] text-slate-400 truncate">${esc(d.ip)} · v${esc(d.protocol_version)} · ${d.kind === 'lamp' ? 'Lampu' : 'Plug'}</div>
        </div>
        <button data-remove="${esc(d.id)}" class="remove-dev shrink-0 px-2 py-1 rounded-lg text-slate-400 hover:text-rose-600 hover:bg-rose-50 transition">Hapus</button>
      </div>`;
  }).join('');
  document.querySelectorAll('.remove-dev').forEach(btn => btn.addEventListener('click', async () => {
    const d = devices.find(x => x.id === btn.dataset.remove);
    if (!d || !confirm(`Hapus "${d.name}" beserta jadwalnya?`)) return;
    await invoke('remove_device', { deviceId: d.id });
    await refreshState();
    renderDeviceList();
  }));
}

async function saveDeviceConfig() {
  const device = readDeviceForm();
  try {
    await invoke('add_device', { device });
  } catch (e) {
    return showToast(`${e}`, true);
  }
  closeDeviceModal();
  showToast('Perangkat disimpan');
  await refreshState();
}

async function setActiveDevice(id) {
  await invoke('set_active_device', { deviceId: id });
  await refreshState();
}

async function refreshDevice() {
  const id = primaryDeviceId();
  if (!id) return;
  try {
    await invoke('refresh_device', { deviceId: id });
  } catch (e) {
    showToast(`Gagal: ${e}`, true);
  }
}

async function resumeAutomation() {
  const id = primaryDeviceId();
  if (!id) return;
  await invoke('resume_automation', { deviceId: id });
  showToast('Otomatisasi dilanjutkan');
}

async function toggleAutomation() {
  const active = document.getElementById('master-toggle').checked;
  state.config.auto_active = active;
  await invoke('save_config', { cfg: state.config });
  showToast(active ? 'Otomatisasi diaktifkan' : 'Otomatisasi dijeda (Mode Manual)');
  await refreshState();
}

// Selama perintah berjalan, tombol ON/OFF dikunci supaya tidak terkirim dobel.
let plugBusy = false;

function setPlugBusy(busy) {
  plugBusy = busy;
  for (const id of ['manual-btn', 'manual-on-btn', 'manual-off-btn']) {
    document.getElementById(id).disabled = busy || !primaryDeviceId();
  }
  document.getElementById('manual-busy').style.display = busy ? '' : 'none';
}

// Backend membaca state terbaru plug (DP_QUERY) dulu, baru membalik.
async function togglePlugManual() {
  const id = primaryDeviceId();
  if (!id) return showToast('Belum ada perangkat dikonfigurasi');
  if (plugBusy) return;
  setPlugBusy(true);
  try {
    await invoke('toggle_plug_manual', { deviceId: id });
  } catch (e) {
    showToast(`Gagal: ${e}`, true);
  } finally {
    setPlugBusy(false);
    await refreshState();
  }
}

async function setPlugManual(on) {
  const id = primaryDeviceId();
  if (!id) return showToast('Belum ada perangkat dikonfigurasi');
  if (plugBusy) return;
  setPlugBusy(true);
  try {
    await invoke('set_plug', { deviceId: id, on });
  } catch (e) {
    showToast(`Gagal: ${e}`, true);
  } finally {
    setPlugBusy(false);
    await refreshState();
  }
}

// ── Simulasi baterai (tab Diagnostik) ──
let simDragging = false;
let simBusy = false;

function simSliderInput(v) {
  simDragging = true;
  document.getElementById('sim-value').textContent = `${v}%`;
}

async function applyBatterySim() {
  simDragging = false;
  const enabled = document.getElementById('sim-enabled').checked;
  const percent = parseInt(document.getElementById('sim-slider').value, 10);
  const charging = document.getElementById('sim-charging-yes').checked;
  simBusy = true;
  setSimControls(enabled);
  try {
    const sim = await invoke('set_simulated_battery', { enabled, percent, charging });
    state.sim = sim;
  } catch (e) {
    showToast(`Simulasi gagal: ${e}`, true);
  } finally {
    simBusy = false;
    await refreshState();
  }
}

async function stopBatterySim() {
  document.getElementById('sim-enabled').checked = false;
  await applyBatterySim();
}

function setSimControls(enabled) {
  document.getElementById('sim-controls').classList.toggle('opacity-50', !enabled);
  for (const id of ['sim-slider', 'sim-charging-yes', 'sim-charging-no']) {
    document.getElementById(id).disabled = !enabled;
  }
}

function renderSim(sim) {
  if (!sim) return;
  const banner = document.getElementById('sim-banner');
  banner.style.display = sim.enabled ? 'flex' : 'none';
  const mins = Math.max(1, Math.ceil(sim.remaining_secs / 60));
  const left = sim.enabled ? `Mati sendiri dalam ±${mins} menit.` : '';
  document.getElementById('sim-banner-left').textContent = left;
  document.getElementById('sim-left').textContent = left;

  if (!simBusy) {
    document.getElementById('sim-enabled').checked = sim.enabled;
    setSimControls(sim.enabled);
    if (sim.enabled && !simDragging) {
      document.getElementById('sim-slider').value = sim.percent;
      document.getElementById('sim-value').textContent = `${sim.percent}%`;
      document.getElementById(sim.charging ? 'sim-charging-yes' : 'sim-charging-no').checked = true;
    }
  }

  const box = document.getElementById('sim-reports');
  const reports = sim.reports || [];
  if (!reports.length) {
    box.innerHTML = sim.enabled ? '<div class="text-slate-500">Belum ada evaluasi.</div>' : '';
    return;
  }
  box.innerHTML = reports.map(r => {
    const plug = r.plug_state === true ? 'ON' : r.plug_state === false ? 'OFF' : 'tidak diketahui';
    const tone = !r.sent ? 'border-slate-200 bg-slate-50' : r.ok ? 'border-emerald-200 bg-emerald-50' : 'border-rose-200 bg-rose-50';
    const src = r.simulated ? 'simulasi' : 'baterai asli';
    const action = r.sent
      ? `Kirim <b>${esc(r.decision)}</b> → ${esc(r.result)} · state plug (query): <b>${esc(plug)}</b>`
      : 'Tidak ada aksi';
    const steps = (r.steps || []).length
      ? `<details class="mt-1"><summary class="cursor-pointer text-slate-500">Langkah (${r.steps.length})</summary><ol class="list-decimal ml-5 font-mono text-[10.5px] break-all">${r.steps.map(x => `<li>${esc(x)}</li>`).join('')}</ol></details>`
      : '';
    return `<div class="rounded-lg border ${tone} p-2">
      <div class="flex justify-between gap-2"><span class="font-semibold text-slate-900">${esc(r.device_name)} · ${r.percent}% (${src})</span><span class="text-slate-400 font-mono">${esc(r.time)}</span></div>
      <div class="text-slate-700">Alasan: ${esc(r.reason)}</div>
      <div class="text-slate-700">${action}</div>${steps}
    </div>`;
  }).join('');
}

async function setThreshold(type, val) {
  let num = parseInt(val, 10);
  if (type === 'min') {
    if (num >= state.config.max_limit - 4) num = state.config.max_limit - 5;
    state.config.min_limit = num;
  } else {
    if (num <= state.config.min_limit + 4) num = state.config.min_limit + 5;
    state.config.max_limit = num;
  }
  await invoke('save_config', { cfg: state.config });
  await refreshState();
}

function adjustThreshold(type, delta) {
  if (type === 'min') {
    const next = Math.max(5, Math.min(state.config.max_limit - 5, state.config.min_limit + delta));
    setThreshold('min', next);
  } else {
    const next = Math.max(state.config.min_limit + 5, Math.min(100, state.config.max_limit + delta));
    setThreshold('max', next);
  }
}

async function applyPreset(minVal, maxVal) {
  state.config.min_limit = minVal;
  state.config.max_limit = maxVal;
  await invoke('save_config', { cfg: state.config });
  showToast(`Preset ${minVal}–${maxVal}% diterapkan`);
  await refreshState();
}

async function updateSafety() {
  state.config.safe_sleep = document.getElementById('safe-sleep').checked;
  state.config.cooldown_secs = parseInt(document.getElementById('safe-cooldown').value, 10);
  state.config.override_minutes = parseInt(document.getElementById('safe-override').value, 10);
  state.config.battery_priority_guard = document.getElementById('battery-priority-guard').checked;
  state.config.autostart = document.getElementById('autostart').checked;
  try {
    await invoke('save_config', { cfg: state.config });
  } catch (e) {
    return showToast(`Gagal menyimpan: ${e}`, true);
  }
  showToast('Pengaturan keamanan diperbarui');
}

async function toggleScheduleMaster() {
  state.config.schedule_enabled = document.getElementById('schedule-master').checked;
  await invoke('save_config', { cfg: state.config });
  await refreshState();
}

async function toggleScheduleItem(id) {
  await invoke('toggle_schedule_item', { id });
  await refreshState();
}

async function deleteScheduleItem(id) {
  await invoke('delete_schedule', { id });
  showToast('Jadwal dihapus');
  await refreshState();
}

async function addSchedule() {
  const deviceId = primaryDeviceId();
  if (!deviceId) return showToast('Konfigurasi perangkat dulu sebelum bikin jadwal');

  const action = document.getElementById('new-sched-action').value;
  const time = document.getElementById('new-sched-time').value;
  const days = document.getElementById('new-sched-days').value;
  const labelInput = document.getElementById('new-sched-label');
  const label = labelInput.value.trim() || (action === 'ON' ? 'Nyalakan Terjadwal' : 'Matikan Terjadwal');
  if (!time) return;

  await invoke('add_schedule', {
    item: { id: Date.now(), device_id: deviceId, action, time, days, label, enabled: true },
  });
  labelInput.value = '';
  showToast(`Jadwal ${action} pukul ${time} ditambahkan`);
  await refreshState();
}

function scheduleDeviceTag(item) {
  const devices = state.config?.devices ?? [];
  if (devices.length < 2) return '';
  const d = devices.find(x => x.id === item.device_id);
  return d ? `<span class="text-[11px] text-slate-400">· ${esc(d.name)}</span>` : '';
}

function renderActivity() {
  const box = document.getElementById('activity-list');
  const items = state.activity ?? [];
  if (items.length === 0) {
    box.innerHTML = `<p class="text-slate-400 font-sans text-xs">Belum ada aktivitas.</p>`;
    return;
  }
  box.innerHTML = items.map(a => `
    <div class="flex gap-2 ${a.ok ? 'text-slate-600' : 'text-rose-600'}">
      <span class="text-slate-400 shrink-0">${esc(a.time)}</span>
      <span class="shrink-0 font-semibold">${esc(a.device)}</span>
      <span class="break-words">${esc(a.message)}</span>
    </div>`).join('');
}

async function toggleScheduleItemPc(id) {
  await invoke('toggle_pc_schedule_item', { id });
  await refreshState();
}

async function deletePcSchedule(id) {
  await invoke('delete_pc_schedule', { id });
  showToast('Jadwal PC dihapus');
  await refreshState();
}

async function addPcSchedule() {
  const action = document.getElementById('new-pcsched-action').value;
  const time = document.getElementById('new-pcsched-time').value;
  const days = document.getElementById('new-pcsched-days').value;
  const labelInput = document.getElementById('new-pcsched-label');
  const actionLabel = { shutdown: 'Shutdown', restart: 'Restart', sleep: 'Sleep' }[action];
  const label = labelInput.value.trim() || `${actionLabel} Terjadwal`;
  if (!time) return;

  await invoke('add_pc_schedule', {
    item: { id: Date.now(), action, time, days, label, enabled: true, warn_minutes: 0 },
  });
  labelInput.value = '';
  showToast(`Jadwal ${actionLabel} pukul ${time} ditambahkan`);
  await refreshState();
}

function renderPcSchedules() {
  const container = document.getElementById('pc-schedule-list');
  const schedules = state.config?.pc_schedules ?? [];
  if (schedules.length === 0) {
    container.innerHTML = `<div class="text-center py-5 text-xs text-slate-400 border border-dashed border-slate-200 rounded-xl">Belum ada jadwal daya PC.</div>`;
    return;
  }
  const actionLabel = { shutdown: 'Shutdown', restart: 'Restart', sleep: 'Sleep' };
  const actionColor = {
    shutdown: 'bg-rose-50 text-rose-700 border border-rose-200/70',
    restart: 'bg-amber-50 text-amber-700 border border-amber-200/70',
    sleep: 'bg-sky-50 text-sky-700 border border-sky-200/70',
  };
  container.innerHTML = schedules.map(item => `
    <div class="flex items-center justify-between gap-3 p-3 rounded-xl border ${item.enabled ? 'border-slate-200 bg-white' : 'border-slate-100 bg-slate-50/60 opacity-60'} transition">
      <div class="flex items-center gap-3">
        <span class="px-2.5 py-1 rounded-lg font-mono text-xs font-bold ${actionColor[item.action] || 'bg-slate-100 text-slate-700 border border-slate-200'}">
          ${actionLabel[item.action] || item.action}
        </span>
        <div>
          <div class="flex items-center gap-2">
            <span class="font-mono text-sm font-bold text-slate-900">${item.time}</span>
            <span class="text-xs font-medium text-slate-700">• ${esc(item.label)}</span>
          </div>
          <span class="text-[11px] text-slate-400">${esc(item.days)}</span>
        </div>
      </div>
      <div class="flex items-center gap-2">
        <input type="checkbox" ${item.enabled ? 'checked' : ''} onchange="toggleScheduleItemPc(${item.id})" class="w-4 h-4 rounded accent-slate-900 cursor-pointer" title="Aktif/Nonaktif jadwal ini" />
        <button onclick="deletePcSchedule(${item.id})" class="p-1.5 rounded-lg text-slate-400 hover:text-rose-600 hover:bg-rose-50 transition" title="Hapus jadwal">
          <svg class="w-3.5 h-3.5" fill="none" stroke="currentColor" stroke-width="2" viewBox="0 0 24 24"><path stroke-linecap="round" stroke-linejoin="round" d="M19 7l-.867 12.142A2 2 0 0116.138 21H7.862a2 2 0 01-1.995-1.858L5 7m5 4v6m4-6v6m1-10V4a1 1 0 00-1-1h-4a1 1 0 00-1 1v3M4 7h16"/></svg>
        </button>
      </div>
    </div>
  `).join('');
}

function renderSchedules() {
  const container = document.getElementById('schedule-list');
  const schedules = state.config?.schedules ?? [];
  if (schedules.length === 0) {
    container.innerHTML = `<div class="text-center py-6 text-xs text-slate-400 border border-dashed border-slate-200 rounded-xl">Belum ada jadwal harian. Tambahkan jadwal baru di bawah.</div>`;
    return;
  }
  container.innerHTML = schedules.map(item => `
    <div class="flex items-center justify-between gap-3 p-3 rounded-xl border ${item.enabled && state.config.schedule_enabled ? 'border-slate-200 bg-white' : 'border-slate-100 bg-slate-50/60 opacity-60'} transition">
      <div class="flex items-center gap-3">
        <span class="px-2.5 py-1 rounded-lg font-mono text-xs font-bold ${item.action === 'ON' ? 'bg-emerald-50 text-emerald-700 border border-emerald-200/70' : 'bg-slate-100 text-slate-700 border border-slate-200'}">
          ${item.action}
        </span>
        <div>
          <div class="flex items-center gap-2">
            <span class="font-mono text-sm font-bold text-slate-900">${item.time}</span>
            <span class="text-xs font-medium text-slate-700">• ${esc(item.label)}</span>${scheduleDeviceTag(item)}
          </div>
          <span class="text-[11px] text-slate-400">${esc(item.days)}</span>
        </div>
      </div>
      <div class="flex items-center gap-2">
        <input type="checkbox" ${item.enabled ? 'checked' : ''} onchange="toggleScheduleItem(${item.id})" class="w-4 h-4 rounded accent-slate-900 cursor-pointer" title="Aktif/Nonaktif jadwal ini" />
        <button onclick="deleteScheduleItem(${item.id})" class="p-1.5 rounded-lg text-slate-400 hover:text-rose-600 hover:bg-rose-50 transition" title="Hapus jadwal">
          <svg class="w-3.5 h-3.5" fill="none" stroke="currentColor" stroke-width="2" viewBox="0 0 24 24"><path stroke-linecap="round" stroke-linejoin="round" d="M19 7l-.867 12.142A2 2 0 0116.138 21H7.862a2 2 0 01-1.995-1.858L5 7m5 4v6m4-6v6m1-10V4a1 1 0 00-1-1h-4a1 1 0 00-1 1v3M4 7h16"/></svg>
        </button>
      </div>
    </div>
  `).join('');
}

function render() {
  if (!state.config) return;
  const cfg = state.config;
  const battery = state.battery;
  const deviceId = primaryDeviceId();
  const runtime = state.devices_runtime.find(d => d.device_id === deviceId);
  const device = cfg.devices.find(d => d.id === deviceId);

  document.getElementById('master-toggle').checked = cfg.auto_active;
  document.getElementById('auto-status-label').textContent = cfg.auto_active ? 'Otomatisasi Aktif' : 'Mode Manual';

  const picker = document.getElementById('device-picker');
  picker.classList.toggle('hidden', cfg.devices.length < 2);
  picker.innerHTML = cfg.devices.map(d => `<option value="${esc(d.id)}" ${d.id === deviceId ? 'selected' : ''}>${esc(d.name)}</option>`).join('');

  if (device) {
    document.getElementById('header-proto-badge').textContent = `Tuya v${device.protocol_version}`;
    document.getElementById('header-ip-label').textContent = `${device.ip} • ${device.name}`;
    document.getElementById('header-dot').className = `w-1.5 h-1.5 rounded-full ${runtime?.online ? 'bg-emerald-500' : 'bg-amber-400'}`;
  } else {
    document.getElementById('header-proto-badge').textContent = 'Belum ada device';
    document.getElementById('header-ip-label').textContent = 'Klik Perangkat untuk mulai';
    document.getElementById('header-dot').className = 'w-1.5 h-1.5 rounded-full bg-slate-300';
  }

  const percentEl = document.getElementById('battery-percent');
  const badge = document.getElementById('battery-badge');
  const bar = document.getElementById('battery-bar');
  const subtext = document.getElementById('battery-subtext');
  const healthMeta = document.getElementById('battery-health-meta');

  if (battery) {
    percentEl.textContent = battery.percent;
    bar.style.width = `${battery.percent}%`;
    healthMeta.textContent = battery.estimated_minutes_remaining != null
      ? `${Math.round(battery.estimated_minutes_remaining)} menit lagi`
      : '';
    if (battery.simulated) {
      badge.className = 'inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-medium bg-amber-50 text-amber-800 border border-amber-300';
      badge.innerHTML = `<span class="w-1.5 h-1.5 rounded-full bg-amber-500"></span>Simulasi · ${battery.is_charging ? 'Mengisi' : 'Baterai'}`;
      bar.className = 'h-full bg-amber-500 rounded-full transition-all duration-300';
      subtext.textContent = `Nilai simulasi dari tab Diagnostik (ON ≤ ${cfg.min_limit}%, OFF ≥ ${cfg.max_limit}%)`;
    } else if (battery.is_charging) {
      badge.className = 'inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-medium bg-emerald-50 text-emerald-700 border border-emerald-200/60';
      badge.innerHTML = `<span class="w-1.5 h-1.5 rounded-full bg-emerald-500"></span>Mengisi Daya`;
      bar.className = 'h-full bg-emerald-500 rounded-full transition-all duration-300';
      subtext.textContent = cfg.auto_active ? `Berhenti mengisi otomatis pada ${cfg.max_limit}%` : 'Mengisi daya (otomatisasi dijeda)';
    } else {
      badge.className = 'inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-medium bg-slate-100 text-slate-600 border border-slate-200/70';
      badge.innerHTML = `<span class="w-1.5 h-1.5 rounded-full bg-slate-400"></span>Baterai`;
      bar.className = battery.percent <= cfg.min_limit
        ? 'h-full bg-amber-500 rounded-full transition-all duration-300'
        : 'h-full bg-slate-800 rounded-full transition-all duration-300';
      subtext.textContent = cfg.auto_active ? `Menyala otomatis saat baterai ≤ ${cfg.min_limit}%` : 'Menggunakan daya baterai';
    }
  } else {
    percentEl.textContent = '--';
    subtext.textContent = 'Baterai tidak terbaca (PC desktop atau API gagal)';
  }

  document.getElementById('marker-min').style.left = `${cfg.min_limit}%`;
  document.getElementById('marker-max').style.left = `${cfg.max_limit}%`;
  document.getElementById('bar-label-min').textContent = `ON ≤ ${cfg.min_limit}%`;
  document.getElementById('bar-label-max').textContent = `OFF ≥ ${cfg.max_limit}%`;
  document.getElementById('guard-max-text').textContent = `${cfg.max_limit}%`;
  document.getElementById('val-min').textContent = `${cfg.min_limit}%`;
  document.getElementById('val-max').textContent = `${cfg.max_limit}%`;
  document.getElementById('slider-min').value = cfg.min_limit;
  document.getElementById('slider-max').value = cfg.max_limit;
  document.getElementById('safe-sleep').checked = cfg.safe_sleep;
  document.getElementById('safe-cooldown').value = cfg.cooldown_secs;
  document.getElementById('safe-override').value = cfg.override_minutes;
  document.getElementById('battery-priority-guard').checked = cfg.battery_priority_guard;
  document.getElementById('autostart').checked = cfg.autostart;
  document.getElementById('schedule-master').checked = cfg.schedule_enabled;

  const plugText = document.getElementById('plug-status-text');
  const viaPill = document.getElementById('plug-via-pill');
  const manualBtn = document.getElementById('manual-btn');
  const overrideBadge = document.getElementById('override-badge');
  const lastAction = document.getElementById('plug-last-action');

  manualBtn.disabled = !device || plugBusy;
  const pair = document.getElementById('manual-pair');
  const unknown = !!device && !!runtime && !runtime.state_known;
  // Status belum diketahui → dua tombol terpisah, bukan toggle yang menebak.
  pair.style.display = unknown ? 'flex' : 'none';
  manualBtn.style.display = unknown ? 'none' : '';
  document.getElementById('manual-on-btn').disabled = plugBusy;
  document.getElementById('manual-off-btn').disabled = plugBusy;

  const errEl = document.getElementById('plug-error');
  document.getElementById('resume-btn').classList.toggle('hidden', !runtime?.manual_override_active);
  document.getElementById('refresh-btn').classList.toggle('hidden', !device);
  document.getElementById('plug-latency').textContent = runtime?.latency_ms != null ? `${runtime.latency_ms} ms` : '—';
  errEl.classList.toggle('hidden', !runtime?.last_error);
  errEl.textContent = runtime?.last_error ?? '';

  if (runtime) {
    overrideBadge.classList.toggle('hidden', !runtime.manual_override_active);
    if (runtime.manual_override_active) {
      const m = Math.ceil(runtime.manual_override_remaining_secs / 60);
      overrideBadge.textContent = `Jeda Manual · ${m} mnt`;
    }
    if (!runtime.state_known) {
      plugText.textContent = '?';
      plugText.className = 'text-3xl font-bold tracking-tight text-slate-300';
      manualBtn.textContent = 'Nyalakan Plug';
      manualBtn.className = 'px-4 py-2.5 rounded-xl font-medium text-xs transition-all active:scale-95 bg-slate-900 hover:bg-slate-800 text-white shadow-sm';
    } else if (runtime.plug_on) {
      plugText.textContent = 'ON';
      plugText.className = 'text-3xl font-bold tracking-tight text-emerald-600';
      manualBtn.textContent = 'Matikan Plug';
      manualBtn.className = 'px-4 py-2.5 rounded-xl font-medium text-xs transition-all active:scale-95 bg-slate-100 hover:bg-slate-200/80 text-slate-800';
    } else {
      plugText.textContent = 'OFF';
      plugText.className = 'text-3xl font-bold tracking-tight text-slate-400';
      manualBtn.textContent = 'Nyalakan Plug';
      manualBtn.className = 'px-4 py-2.5 rounded-xl font-medium text-xs transition-all active:scale-95 bg-slate-900 hover:bg-slate-800 text-white shadow-sm';
    }
    viaPill.textContent = runtime.last_via ? runtime.last_via.toUpperCase() : '—';
    lastAction.textContent = runtime.last_action || 'Belum ada aksi';
  }

  const activeCount = cfg.schedule_enabled ? cfg.schedules.filter(s => s.enabled).length : 0;
  document.getElementById('schedule-summary-footer').textContent = activeCount > 0
    ? `Jadwal Harian: ${activeCount} Aturan Aktif`
    : 'Jadwal Harian: Nonaktif';
  document.getElementById('tab-schedule-dot').className = activeCount > 0
    ? 'w-1.5 h-1.5 rounded-full bg-emerald-500'
    : 'w-1.5 h-1.5 rounded-full bg-slate-300';

  document.querySelectorAll('.preset-pill').forEach(btn => {
    btn.className = 'preset-pill px-3 py-1.5 rounded-full text-xs font-medium border border-slate-200 bg-white text-slate-600 hover:border-slate-300 hover:text-slate-900 transition';
  });
  const activePreset = document.getElementById(`preset-${cfg.min_limit}-${cfg.max_limit}`);
  if (activePreset) {
    activePreset.className = 'preset-pill px-3 py-1.5 rounded-full text-xs font-medium border border-slate-900 bg-slate-900 text-white transition';
  }

  renderSchedules();
  renderPcSchedules();
  renderActivity();
}

function showToast(msg, isError = false) {
  const container = document.getElementById('toast-container');
  const el = document.createElement('div');
  el.className = 'pointer-events-auto bg-slate-900 text-white text-xs font-medium px-4 py-2.5 rounded-xl shadow-lg flex items-center gap-2 transition-all duration-300 opacity-0 translate-y-1';
  el.innerHTML = `<span class="w-1.5 h-1.5 rounded-full ${isError ? 'bg-rose-400' : 'bg-emerald-400'} shrink-0"></span><span>${esc(msg)}</span>`;
  container.appendChild(el);
  requestAnimationFrame(() => el.classList.remove('opacity-0', 'translate-y-1'));
  setTimeout(() => {
    el.classList.add('opacity-0', 'translate-y-1');
    setTimeout(() => el.remove(), 250);
  }, isError ? 5000 : 2600);
}

async function refreshState() {
  state = await invoke('get_full_state');
  render();
  renderSim(state.sim);
}

window.switchTab = switchTab;
window.openDeviceModal = openDeviceModal;
window.closeDeviceModal = closeDeviceModal;
window.testLanPing = testLanPing;
window.scanLan = scanLan;
window.saveDeviceConfig = saveDeviceConfig;
window.testDeviceConnection = testDeviceConnection;
window.cloudImport = cloudImport;
window.setActiveDevice = setActiveDevice;
window.refreshDevice = refreshDevice;
window.resumeAutomation = resumeAutomation;
window.toggleAutomation = toggleAutomation;
window.togglePlugManual = togglePlugManual;
window.setThreshold = setThreshold;
window.adjustThreshold = adjustThreshold;
window.applyPreset = applyPreset;
window.updateSafety = updateSafety;
window.toggleScheduleMaster = toggleScheduleMaster;
window.toggleScheduleItem = toggleScheduleItem;
window.deleteScheduleItem = deleteScheduleItem;
window.addSchedule = addSchedule;
window.toggleScheduleItemPc = toggleScheduleItemPc;
window.deletePcSchedule = deletePcSchedule;
window.addPcSchedule = addPcSchedule;


// ───────────────────────────── Diagnostik ─────────────────────────────

const LEVELS = ['ERROR', 'WARN', 'INFO', 'DEBUG', 'TRACE'];
let liveLogs = [];
let diagBusy = false;

function levelAllowed(level) {
  const min = document.getElementById('log-level')?.value || 'DEBUG';
  return LEVELS.indexOf(level) <= LEVELS.indexOf(min);
}

const LEVEL_CLASS = { ERROR: 'text-rose-400', WARN: 'text-amber-300', INFO: 'text-sky-300', DEBUG: 'text-slate-400', TRACE: 'text-slate-500' };

function logLine(e) {
  return `<div><span class="text-slate-500">${esc(e.time)}</span> <span class="${LEVEL_CLASS[e.level] || ''}">${esc(e.level.padEnd(5))}</span> <span class="text-slate-500">${esc(e.target)}</span> ${esc(e.message)}</div>`;
}

function renderLiveLog() {
  const el = document.getElementById('live-log');
  if (!el) return;
  el.innerHTML = liveLogs.filter(e => levelAllowed(e.level)).slice(-800).map(logLine).join('');
  if (document.getElementById('log-autoscroll')?.checked) el.scrollTop = el.scrollHeight;
}

async function loadLogs() {
  liveLogs = await invoke('get_logs', { minLevel: null });
  renderLiveLog();
}

function appendLog(e) {
  liveLogs.push(e);
  if (liveLogs.length > 2000) liveLogs.shift();
  const el = document.getElementById('live-log');
  if (!el || document.getElementById('panel-diag').classList.contains('hidden') || !levelAllowed(e.level)) return;
  el.insertAdjacentHTML('beforeend', logLine(e));
  while (el.childElementCount > 800) el.firstElementChild.remove();
  if (document.getElementById('log-autoscroll')?.checked) el.scrollTop = el.scrollHeight;
}

async function copyLog() {
  const text = liveLogs.filter(e => levelAllowed(e.level)).map(e => `${e.time} ${e.level} ${e.target} ${e.message}`).join('\n');
  try {
    await navigator.clipboard.writeText(text);
    showToast(`${text.split('\n').length} baris log disalin`);
  } catch (err) {
    showToast(`Gagal menyalin: ${err}`, true);
  }
}

async function exportLog() {
  try {
    const path = await invoke('export_logs');
    showToast(`Log diekspor ke ${path}`);
  } catch (err) {
    showToast(`Ekspor gagal: ${err}`, true);
  }
}

async function openLogFolder() {
  try {
    await invoke('open_log_folder');
  } catch (err) {
    showToast(`Tidak bisa membuka folder: ${err}`, true);
  }
}

function summaryCell(label, value, tone = '') {
  return `<div class="rounded-lg bg-slate-50 px-2.5 py-1.5"><div class="text-slate-400">${esc(label)}</div><div class="font-semibold ${tone}">${esc(value)}</div></div>`;
}

async function loadDiagSummary() {
  const id = primaryDeviceId();
  const box = document.getElementById('diag-summary');
  if (!id) {
    box.innerHTML = '<div class="col-span-3 text-slate-500">Belum ada device. Tambahkan lewat tombol ⚙.</div>';
    return;
  }
  try {
    const s = await invoke('diag_summary', { deviceId: id });
    document.getElementById('diag-mock-badge').classList.toggle('hidden', !s.mock_mode);
    box.innerHTML = [
      summaryCell('Device', s.device_name),
      summaryCell('IP', s.ip),
      summaryCell('Versi', s.version),
      summaryCell('Local Key terbaca', s.key_ok ? `Ya (${s.key_len} karakter)` : `Tidak (${s.key_len} karakter)`, s.key_ok ? 'text-emerald-700' : 'text-rose-700'),
      summaryCell('Koneksi aktif', s.active_connections),
      summaryCell('Sukses terakhir', s.last_ok_at || 'belum ada'),
    ].join('') + (s.key_error ? `<div class="col-span-2 sm:col-span-3 text-rose-700">${esc(s.key_error)}</div>` : '');
  } catch (err) {
    box.innerHTML = `<div class="col-span-3 text-rose-700">${esc(err)}</div>`;
  }
}

function showDiagResult(ok, title, steps, dps) {
  document.getElementById('diag-result').classList.remove('hidden');
  const t = document.getElementById('diag-result-title');
  t.textContent = title;
  t.className = `text-xs font-semibold ${ok === null ? 'text-slate-600' : ok ? 'text-emerald-700' : 'text-rose-700'}`;
  document.getElementById('diag-steps').innerHTML = (steps || []).map(s => `<li>${esc(s)}</li>`).join('');
  const pre = document.getElementById('diag-dps');
  pre.classList.toggle('hidden', !dps);
  pre.textContent = dps ? JSON.stringify(dps, null, 2) : '';
}

async function diagRun(kind) {
  const id = primaryDeviceId();
  if (!id) return showToast('Belum ada device', true);
  if (diagBusy) return;
  diagBusy = true;
  document.querySelectorAll('.diag-btn').forEach(b => b.disabled = true);
  const labels = { tcp: 'Tes koneksi', query: 'Query status', on: 'Kirim ON', off: 'Kirim OFF', versions: 'Coba semua versi' };
  showDiagResult(null, `${labels[kind]}: berjalan…`, [], null);
  try {
    if (kind === 'versions') {
      const r = await invoke('diag_versions', { deviceId: id });
      const lines = r.results.map(v => `v${v.version}: ${v.ok ? 'OK' : 'tidak'} - ${v.detail}`);
      showDiagResult(r.results.some(v => v.ok), 'Hasil per versi protokol', [...r.steps, ...lines], null);
    } else {
      const cmd = { tcp: 'diag_tcp', query: 'diag_query', on: 'diag_control', off: 'diag_control' }[kind];
      const args = { deviceId: id };
      if (kind === 'on' || kind === 'off') args.on = kind === 'on';
      const r = await invoke(cmd, args);
      showDiagResult(r.ok, `${labels[kind]}: ${r.summary}`, r.steps, r.dps);
    }
  } catch (err) {
    showDiagResult(false, `${labels[kind]} gagal: ${err}`, [], null);
  } finally {
    diagBusy = false;
    document.querySelectorAll('.diag-btn').forEach(b => b.disabled = false);
    loadDiagSummary();
  }
}

window.diagRun = diagRun;
window.setPlugManual = setPlugManual;
window.simSliderInput = simSliderInput;
window.applyBatterySim = applyBatterySim;
window.stopBatterySim = stopBatterySim;
window.renderLiveLog = renderLiveLog;
window.copyLog = copyLog;
window.exportLog = exportLog;
window.openLogFolder = openLogFolder;

listen('voltguard-log', (event) => appendLog(event.payload));

listen('voltguard-state', (event) => {
  state = event.payload;
  render();
  renderSim(state.sim);
});

listen('voltguard-sim', (event) => {
  state.sim = event.payload;
  renderSim(state.sim);
});

refreshState();
