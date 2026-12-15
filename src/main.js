const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;

let state = {
  battery: null,
  config: null,
  devices_runtime: [],
};

function primaryDeviceId() {
  return state.config?.devices?.[0]?.id ?? null;
}

function switchTab(tab) {
  const btnBat = document.getElementById('tab-btn-battery');
  const btnSch = document.getElementById('tab-btn-schedule');
  const panBat = document.getElementById('panel-battery');
  const panSch = document.getElementById('panel-schedule');

  if (tab === 'battery') {
    btnBat.className = 'px-4 py-1.5 rounded-lg text-xs font-semibold bg-white text-slate-900 shadow-sm transition';
    btnSch.className = 'px-4 py-1.5 rounded-lg text-xs font-medium text-slate-600 hover:text-slate-900 transition flex items-center gap-1.5';
    panBat.classList.remove('hidden');
    panSch.classList.add('hidden');
  } else {
    btnSch.className = 'px-4 py-1.5 rounded-lg text-xs font-semibold bg-white text-slate-900 shadow-sm transition flex items-center gap-1.5';
    btnBat.className = 'px-4 py-1.5 rounded-lg text-xs font-medium text-slate-600 hover:text-slate-900 transition';
    panSch.classList.remove('hidden');
    panBat.classList.add('hidden');
  }
}

function openDeviceModal() {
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
  showToast('Scan LAN 4 detik...');
  const results = await invoke('scan_lan_devices');
  const box = document.getElementById('scan-results');
  if (results.length === 0) {
    box.innerHTML = `<p class="text-slate-400">Tidak ada device ditemukan. Pastikan device sudah connect WiFi lewat app Smart Life/Tuya Smart dulu (lampu nyala stabil, bukan kedap-kedip).</p>`;
  } else {
    box.innerHTML = results.map(d => `
      <button type="button" class="w-full text-left px-2.5 py-2 rounded-lg border border-slate-200 hover:bg-slate-50 transition"
        onclick="document.getElementById('cfg-device-id').value='${d.gw_id}'; document.getElementById('cfg-ip').value='${d.ip}'; document.getElementById('cfg-version').value='${d.version}';">
        <span class="font-mono font-semibold">${d.gw_id}</span> — ${d.ip} <span class="text-slate-400">(v${d.version})</span>
      </button>
    `).join('');
  }
  box.classList.remove('hidden');
}

async function saveDeviceConfig() {
  const device = {
    id: crypto.randomUUID(),
    name: document.getElementById('cfg-name').value || 'Charger Laptop',
    device_id: document.getElementById('cfg-device-id').value,
    local_key: document.getElementById('cfg-local-key').value,
    ip: document.getElementById('cfg-ip').value,
    protocol_version: document.getElementById('cfg-version').value,
    dps_switch: 1,
    kind: document.getElementById('cfg-kind').value,
  };
  if (!device.device_id || !device.local_key || !device.ip) {
    return showToast('Device ID, Local Key, dan IP wajib diisi');
  }
  await invoke('add_device', { device });
  closeDeviceModal();
  showToast('Konfigurasi perangkat disimpan');
  await refreshState();
}

async function toggleAutomation() {
  const active = document.getElementById('master-toggle').checked;
  state.config.auto_active = active;
  await invoke('save_config', { cfg: state.config });
  showToast(active ? 'Otomatisasi diaktifkan' : 'Otomatisasi dijeda (Mode Manual)');
  await refreshState();
}

async function togglePlugManual() {
  const id = primaryDeviceId();
  if (!id) return showToast('Belum ada perangkat dikonfigurasi');
  try {
    await invoke('toggle_plug_manual', { deviceId: id });
  } catch (e) {
    showToast(`Gagal: ${e}`);
  }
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
  await invoke('save_config', { cfg: state.config });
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
            <span class="text-xs font-medium text-slate-700">• ${item.label}</span>
          </div>
          <span class="text-[11px] text-slate-400">${item.days}</span>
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

  if (device) {
    document.getElementById('header-proto-badge').textContent = `Tuya v${device.protocol_version}`;
    document.getElementById('header-ip-label').textContent = `${device.ip} • ${device.name}`;
    document.getElementById('header-dot').className = 'w-1.5 h-1.5 rounded-full bg-emerald-500';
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
    if (battery.is_charging) {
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
  document.getElementById('schedule-master').checked = cfg.schedule_enabled;

  const plugText = document.getElementById('plug-status-text');
  const viaPill = document.getElementById('plug-via-pill');
  const manualBtn = document.getElementById('manual-btn');
  const overrideBadge = document.getElementById('override-badge');
  const lastAction = document.getElementById('plug-last-action');

  manualBtn.disabled = !device;

  if (runtime) {
    overrideBadge.classList.toggle('hidden', !runtime.manual_override_active);
    if (runtime.plug_on) {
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
}

function showToast(msg) {
  const container = document.getElementById('toast-container');
  const el = document.createElement('div');
  el.className = 'pointer-events-auto bg-slate-900 text-white text-xs font-medium px-4 py-2.5 rounded-xl shadow-lg flex items-center gap-2 transition-all duration-300 opacity-0 translate-y-1';
  el.innerHTML = `<span class="w-1.5 h-1.5 rounded-full bg-emerald-400 shrink-0"></span><span>${msg}</span>`;
  container.appendChild(el);
  requestAnimationFrame(() => el.classList.remove('opacity-0', 'translate-y-1'));
  setTimeout(() => {
    el.classList.add('opacity-0', 'translate-y-1');
    setTimeout(() => el.remove(), 250);
  }, 2600);
}

async function refreshState() {
  state = await invoke('get_full_state');
  render();
}

window.switchTab = switchTab;
window.openDeviceModal = openDeviceModal;
window.closeDeviceModal = closeDeviceModal;
window.testLanPing = testLanPing;
window.scanLan = scanLan;
window.saveDeviceConfig = saveDeviceConfig;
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

listen('voltguard-state', (event) => {
  state = event.payload;
  render();
});

refreshState();
