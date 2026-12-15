mod autostart;
mod battery_monitor;
mod config;
mod devices;
mod log_rotate;
mod logging;
mod power_events;
mod scheduler;
mod tray_manager;
mod tuya;

use battery_monitor::BatteryStatus;
use chrono::Datelike;
use config::{AppConfig, CloudConfig, ScheduleItem, TuyaDevice};
use scheduler::{Decision, RuntimeState};
use serde::Serialize;
use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tauri::{Emitter, Manager};

/// Interval baca status asli plug (deteksi saklar diubah dari app Smart Life / tombol fisik).
const SYNC_INTERVAL: Duration = Duration::from_secs(60);
const TICK: Duration = Duration::from_secs(7);
/// Perubahan status di luar VoltGuard dalam jendela ini dianggap efek perintah kita sendiri.
const OWN_SWITCH_GRACE: Duration = Duration::from_secs(20);
const MAX_LOG: usize = 80;

struct AppState {
    config: Mutex<AppConfig>,
    battery: Mutex<Option<BatteryStatus>>,
    runtime: Mutex<RuntimeState>,
    activity: Mutex<VecDeque<LogEntry>>,
}

#[derive(Serialize, Clone)]
struct LogEntry {
    time: String,
    device: String,
    message: String,
    ok: bool,
}

#[derive(Serialize, Clone)]
struct DeviceRuntimeDto {
    device_id: String,
    plug_on: bool,
    state_known: bool,
    online: bool,
    manual_override_active: bool,
    manual_override_remaining_secs: u64,
    last_action: String,
    last_via: String,
    last_error: String,
    latency_ms: Option<u64>,
}

#[derive(Serialize, Clone)]
struct StateDto {
    battery: Option<BatteryStatus>,
    config: AppConfig,
    devices_runtime: Vec<DeviceRuntimeDto>,
    activity: Vec<LogEntry>,
}

fn build_state_dto(state: &AppState) -> StateDto {
    let cfg = state.config.lock().unwrap().clone();
    let battery = state.battery.lock().unwrap().clone();
    let activity = state.activity.lock().unwrap().iter().rev().cloned().collect();
    let runtime = state.runtime.lock().unwrap();

    let devices_runtime = cfg
        .devices
        .iter()
        .map(|d| {
            let default = scheduler::DeviceRuntime::default();
            let r = runtime.devices.get(&d.id).unwrap_or(&default);
            DeviceRuntimeDto {
                device_id: d.id.clone(),
                plug_on: r.plug_on.unwrap_or(false),
                state_known: r.plug_on.is_some(),
                online: r.online,
                manual_override_active: scheduler::override_is_active(r),
                manual_override_remaining_secs: r
                    .manual_override_until
                    .map(|until| until.saturating_duration_since(Instant::now()).as_secs())
                    .unwrap_or(0),
                last_action: r.last_action.clone(),
                last_via: r.last_via.clone(),
                last_error: r.last_error.clone(),
                latency_ms: r.last_latency_ms,
            }
        })
        .collect();

    StateDto { battery, config: cfg, devices_runtime, activity }
}

fn emit_state(app: &tauri::AppHandle) {
    let state = app.state::<AppState>();
    let dto = build_state_dto(&state);
    let _ = app.emit("voltguard-state", dto);
}

fn log_activity(app: &tauri::AppHandle, device: &str, message: impl Into<String>, ok: bool) {
    let message = message.into();
    if ok {
        log::info!("[{device}] {message}");
    } else {
        log::warn!("[{device}] {message}");
    }
    let state = app.state::<AppState>();
    let mut log = state.activity.lock().unwrap();
    log.push_back(LogEntry {
        time: chrono::Local::now().format("%H:%M:%S").to_string(),
        device: device.to_string(),
        message,
        ok,
    });
    while log.len() > MAX_LOG {
        log.pop_front();
    }
}

fn device_and_cloud(app: &tauri::AppHandle, device_id: &str) -> Option<(TuyaDevice, Option<CloudConfig>)> {
    let state = app.state::<AppState>();
    let cfg = state.config.lock().unwrap();
    let device = cfg.devices.iter().find(|d| d.id == device_id).cloned()?;
    Some((device, cfg.cloud.clone()))
}

/// Simpan IP/versi baru kalau device ditemukan pindah alamat.
fn persist_rediscovery(app: &tauri::AppHandle, device_id: &str, outcome: &devices::Outcome) {
    if outcome.new_ip.is_none() && outcome.new_version.is_none() {
        return;
    }
    let state = app.state::<AppState>();
    let mut cfg = state.config.lock().unwrap();
    let Some(d) = cfg.devices.iter_mut().find(|d| d.id == device_id) else { return };
    if let Some(ip) = &outcome.new_ip {
        d.ip = ip.clone();
    }
    if let Some(v) = &outcome.new_version {
        d.protocol_version = v.clone();
    }
    let name = d.name.clone();
    if let Err(e) = config::save_config(&cfg) {
        log::error!("gagal simpan config: {e}");
    }
    drop(cfg);
    log_activity(app, &name, format!("Alamat diperbarui otomatis → {}", outcome.new_ip.clone().unwrap_or_default()), true);
}

/// Kirim perintah ON/OFF dan catat hasilnya di runtime + log.
async fn switch_device(app: &tauri::AppHandle, device_id: &str, target: bool, reason: &str, manual_override_mins: Option<u32>) -> Result<(), String> {
    switch_device_traced(app, device_id, target, reason, manual_override_mins, None).await.map(|_| ())
}

async fn switch_device_traced(
    app: &tauri::AppHandle,
    device_id: &str,
    target: bool,
    reason: &str,
    manual_override_mins: Option<u32>,
    trace: Option<tuya::lan::Trace>,
) -> Result<devices::Outcome, String> {
    let Some((device, cloud)) = device_and_cloud(app, device_id) else {
        return Err("device tidak ditemukan".into());
    };
    {
        let state = app.state::<AppState>();
        let mut runtime = state.runtime.lock().unwrap();
        runtime.devices.entry(device_id.to_string()).or_default().last_attempt_at = Some(Instant::now());
    }
    let result = devices::set_switch(&device, target, cloud, trace).await;
    let onoff = if target { "ON" } else { "OFF" };

    let state = app.state::<AppState>();
    let mut runtime = state.runtime.lock().unwrap();
    let entry = runtime.devices.entry(device_id.to_string()).or_default();
    match &result {
        Ok(outcome) => {
            entry.plug_on = Some(outcome.state.unwrap_or(target));
            entry.online = true;
            entry.last_ok_at = Some(chrono::Local::now());
            entry.last_switch_at = Some(Instant::now());
            entry.last_failure_at = None;
            entry.last_error.clear();
            entry.last_via = outcome.via.clone();
            entry.last_latency_ms = outcome.latency_ms;
            if let Some(mins) = manual_override_mins {
                entry.manual_override_until = Some(Instant::now() + Duration::from_secs(mins as u64 * 60));
                entry.last_action = format!("{reason} {onoff} (otomatis dijeda {mins} mnt)");
            } else {
                entry.last_action = format!("{reason} → {onoff}");
            }
        }
        Err(e) => {
            entry.last_failure_at = Some(Instant::now());
            entry.online = false;
            entry.last_error = e.clone();
            entry.last_action = format!("Gagal {onoff}: {reason}");
        }
    }
    drop(runtime);

    match &result {
        Ok(outcome) => {
            persist_rediscovery(app, device_id, outcome);
            log_activity(app, &device.name, format!("{reason} → {onoff} via {}", outcome.via.to_uppercase()), true);
        }
        Err(e) => log_activity(app, &device.name, format!("Gagal {onoff} ({reason}): {e}"), false),
    }
    emit_state(app);
    result
}

async fn apply_decision(app: &tauri::AppHandle, device_id: &str, decision: Decision, reason: &str) {
    let target = match decision {
        Decision::TurnOn => true,
        Decision::TurnOff => false,
        Decision::None => return,
    };
    let _ = switch_device(app, device_id, target, reason, None).await;
}

/// Baca status asli plug. Kalau berubah tanpa perintah dari VoltGuard
/// (ditekan tombol fisik / app Smart Life), otomatisasi dijeda sesuai
/// pengaturan "tahan manual" supaya tidak langsung dilawan.
async fn sync_device(app: &tauri::AppHandle, device_id: &str) {
    let Some((device, cloud)) = device_and_cloud(app, device_id) else { return };
    let result = devices::query_switch(&device, cloud, None).await;
    let override_mins = app.state::<AppState>().config.lock().unwrap().override_minutes;

    let mut external_change: Option<bool> = None;
    {
        let state = app.state::<AppState>();
        let mut runtime = state.runtime.lock().unwrap();
        let entry = runtime.devices.entry(device_id.to_string()).or_default();
        entry.last_sync_at = Some(Instant::now());
        match &result {
            Ok(outcome) => {
                entry.online = true;
                entry.last_ok_at = Some(chrono::Local::now());
                entry.last_latency_ms = outcome.latency_ms;
                entry.last_error.clear();
                if entry.last_via.is_empty() {
                    entry.last_via = outcome.via.clone();
                }
                if let Some(actual) = outcome.state {
                    let recently_switched = entry.last_switch_at.is_some_and(|t| t.elapsed() < OWN_SWITCH_GRACE);
                    if let Some(prev) = entry.plug_on {
                        if prev != actual && !recently_switched && override_mins > 0 {
                            entry.manual_override_until = Some(Instant::now() + Duration::from_secs(override_mins as u64 * 60));
                            entry.last_action = format!(
                                "Diubah dari luar VoltGuard → {} (otomatis dijeda {override_mins} mnt)",
                                if actual { "ON" } else { "OFF" }
                            );
                            external_change = Some(actual);
                        }
                    }
                    entry.plug_on = Some(actual);
                }
            }
            Err(e) => {
                entry.online = false;
                entry.last_error = e.clone();
            }
        }
    }

    match &result {
        Ok(outcome) => persist_rediscovery(app, device_id, outcome),
        Err(e) => log::debug!("sync {} gagal: {e}", device.name),
    }
    if let Some(actual) = external_change {
        log_activity(app, &device.name, format!("Saklar diubah manual → {}, otomatisasi dijeda", if actual { "ON" } else { "OFF" }), true);
    }
    emit_state(app);
}

fn needs_sync(app: &tauri::AppHandle, device_id: &str) -> bool {
    let state = app.state::<AppState>();
    let runtime = state.runtime.lock().unwrap();
    match runtime.devices.get(device_id) {
        None => true,
        Some(r) => {
            let due = r.last_sync_at.is_none_or(|t| t.elapsed() >= SYNC_INTERVAL);
            let backoff = r.last_failure_at.is_some_and(|t| t.elapsed() < scheduler::FAILURE_BACKOFF);
            due && !backoff
        }
    }
}

fn spawn_automation_tick(app: tauri::AppHandle) {
    tauri::async_runtime::spawn(async move {
        let mut last_minute = String::new();
        loop {
            let battery = battery_monitor::read_battery_status();
            *app.state::<AppState>().battery.lock().unwrap() = battery.clone();

            let (cfg, device_ids) = {
                let state = app.state::<AppState>();
                let cfg = state.config.lock().unwrap().clone();
                let ids = cfg.devices.iter().map(|d| d.id.clone()).collect::<Vec<_>>();
                (cfg, ids)
            };

            for id in &device_ids {
                if needs_sync(&app, id) {
                    sync_device(&app, id).await;
                }
            }

            if let Some(battery) = battery {
                let now = chrono::Local::now();
                let now_hhmm = now.format("%H:%M").to_string();
                let is_new_minute = now_hhmm != last_minute;
                last_minute = now_hhmm.clone();

                for id in &device_ids {
                    let decision = {
                        let state = app.state::<AppState>();
                        let runtime = state.runtime.lock().unwrap();
                        let default = scheduler::DeviceRuntime::default();
                        let dr = runtime.devices.get(id).unwrap_or(&default);
                        scheduler::evaluate_battery_rule(&cfg, dr, battery.percent, cfg.auto_active)
                    };
                    if decision != Decision::None {
                        apply_decision(&app, id, decision, &format!("Baterai {}%", battery.percent)).await;
                        continue;
                    }
                    if is_new_minute {
                        let d = scheduler::evaluate_schedule(&cfg, id, &now_hhmm, now.weekday(), battery.percent);
                        if d != Decision::None {
                            apply_decision(&app, id, d, &format!("Jadwal {now_hhmm}")).await;
                        }
                    }
                }
            }

            emit_state(&app);
            tokio::time::sleep(TICK).await;
        }
    });
}

fn spawn_power_listener(app: tauri::AppHandle) {
    let (tx, rx) = std::sync::mpsc::channel::<power_events::PowerMsg>();
    power_events::start_listener(tx);

    std::thread::spawn(move || {
        while let Ok((event, done)) = rx.recv() {
            match event {
                power_events::PowerEvent::Suspend | power_events::PowerEvent::ShuttingDown => {
                    let (safe_sleep, ids) = {
                        let state = app.state::<AppState>();
                        let cfg = state.config.lock().unwrap();
                        (cfg.safe_sleep, cfg.devices.iter().map(|d| d.id.clone()).collect::<Vec<_>>())
                    };
                    if safe_sleep {
                        let reason = if event == power_events::PowerEvent::Suspend { "Laptop Sleep" } else { "Laptop Shutdown" };
                        tauri::async_runtime::block_on(async {
                            for id in &ids {
                                let _ = switch_device(&app, id, false, reason, None).await;
                            }
                        });
                    }
                }
                power_events::PowerEvent::Resumed => {
                    // Paksa sinkron ulang status & lepas backoff setelah bangun.
                    let state = app.state::<AppState>();
                    let mut runtime = state.runtime.lock().unwrap();
                    for r in runtime.devices.values_mut() {
                        r.last_sync_at = None;
                        r.last_failure_at = None;
                    }
                }
            }
            if let Some(done) = done {
                let _ = done.send(());
            }
        }
    });
}

// ───────────────────────────── Commands ─────────────────────────────

fn persist(cfg: &AppConfig) -> Result<(), String> {
    config::save_config(cfg).map_err(|e| e.to_string())
}

#[tauri::command]
fn get_full_state(state: tauri::State<AppState>) -> StateDto {
    build_state_dto(&state)
}

#[tauri::command]
fn save_config(app: tauri::AppHandle, mut cfg: AppConfig) -> Result<(), String> {
    let state = app.state::<AppState>();
    let autostart_changed = {
        let current = state.config.lock().unwrap();
        config::carry_unreadable_secrets(&current, &mut cfg);
        current.autostart != cfg.autostart
    };
    persist(&cfg)?;
    if autostart_changed {
        autostart::set_enabled(cfg.autostart)?;
    }
    *state.config.lock().unwrap() = cfg;
    emit_state(&app);
    Ok(())
}

fn validate_device(device: &TuyaDevice) -> Result<(), String> {
    if device.device_id.trim().is_empty() {
        return Err("Device ID wajib diisi".into());
    }
    if device.local_key.trim().len() != 16 {
        return Err("Local Key harus 16 karakter (salin persis dari Tuya, tanpa spasi)".into());
    }
    if device.ip.trim().parse::<std::net::IpAddr>().is_err() {
        return Err(format!("IP tidak valid: '{}'", device.ip));
    }
    Ok(())
}

fn normalize_device(mut device: TuyaDevice) -> TuyaDevice {
    device.device_id = device.device_id.trim().to_string();
    device.local_key = device.local_key.trim().to_string();
    device.ip = device.ip.trim().to_string();
    if device.kind.is_empty() {
        device.kind = "plug".into();
    }
    if device.dps_switch == 0 {
        device.dps_switch = if device.kind == "lamp" { 20 } else { 1 };
    }
    device
}

#[tauri::command]
async fn add_device(app: tauri::AppHandle, device: TuyaDevice) -> Result<(), String> {
    let device = normalize_device(device);
    validate_device(&device)?;
    let id = {
        let state = app.state::<AppState>();
        let mut cfg = state.config.lock().unwrap();
        // Device ID sama = perbarui, bukan dobel.
        let id = if let Some(existing) = cfg.devices.iter_mut().find(|d| d.device_id == device.device_id) {
            let id = existing.id.clone();
            *existing = TuyaDevice { id: id.clone(), ..device };
            id
        } else {
            let id = device.id.clone();
            cfg.devices.push(device);
            id
        };
        if cfg.active_device_id.is_none() {
            cfg.active_device_id = Some(id.clone());
        }
        persist(&cfg)?;
        id
    };
    app.state::<AppState>().runtime.lock().unwrap().devices.remove(&id);
    sync_device(&app, &id).await;
    Ok(())
}

#[tauri::command]
fn remove_device(app: tauri::AppHandle, device_id: String) -> Result<(), String> {
    let state = app.state::<AppState>();
    let mut cfg = state.config.lock().unwrap();
    cfg.devices.retain(|d| d.id != device_id);
    cfg.schedules.retain(|s| s.device_id != device_id);
    if cfg.active_device_id.as_deref() == Some(device_id.as_str()) {
        cfg.active_device_id = cfg.devices.first().map(|d| d.id.clone());
    }
    persist(&cfg)?;
    drop(cfg);
    state.runtime.lock().unwrap().devices.remove(&device_id);
    emit_state(&app);
    Ok(())
}

#[tauri::command]
fn set_active_device(app: tauri::AppHandle, device_id: String) -> Result<(), String> {
    let state = app.state::<AppState>();
    let mut cfg = state.config.lock().unwrap();
    if !cfg.devices.iter().any(|d| d.id == device_id) {
        return Err("device tidak ditemukan".into());
    }
    cfg.active_device_id = Some(device_id);
    persist(&cfg)?;
    drop(cfg);
    emit_state(&app);
    Ok(())
}

#[tauri::command]
async fn scan_lan_devices() -> Vec<tuya::discovery::DiscoveredDevice> {
    tokio::task::spawn_blocking(|| tuya::discovery::scan_lan(Duration::from_secs(6)))
        .await
        .unwrap_or_default()
}

#[tauri::command]
fn test_lan_ping(ip: String) -> Result<String, String> {
    let start = Instant::now();
    let addr: std::net::SocketAddr = format!("{}:{}", ip.trim(), tuya::lan::PORT)
        .parse()
        .map_err(|e: std::net::AddrParseError| e.to_string())?;
    std::net::TcpStream::connect_timeout(&addr, Duration::from_secs(2))
        .map_err(|e| format!("gagal konek ke {addr} — {e}"))?;
    Ok(format!("{} ms", start.elapsed().as_millis()))
}

#[derive(Serialize)]
struct TestResult {
    plug_on: Option<bool>,
    latency_ms: Option<u64>,
    ip: String,
    version: String,
}

/// Tes protokol sungguhan (baca status terenkripsi), bukan sekadar ping port.
/// Membuktikan Device ID, Local Key, IP, dan versi semuanya benar.
#[tauri::command]
async fn test_device_connection(device: TuyaDevice) -> Result<TestResult, String> {
    let device = normalize_device(device);
    validate_device(&device)?;
    let outcome = devices::test_device(device.clone()).await?;
    Ok(TestResult {
        plug_on: outcome.state,
        latency_ms: outcome.latency_ms,
        ip: outcome.new_ip.unwrap_or(device.ip),
        version: outcome.new_version.unwrap_or(device.protocol_version),
    })
}

#[tauri::command]
async fn set_plug(app: tauri::AppHandle, device_id: String, on: bool) -> Result<(), String> {
    let mins = app.state::<AppState>().config.lock().unwrap().override_minutes;
    switch_device(&app, &device_id, on, "Manual", Some(mins)).await
}

#[tauri::command]
async fn toggle_plug_manual(app: tauri::AppHandle, device_id: String) -> Result<(), String> {
    let current = {
        let state = app.state::<AppState>();
        let runtime = state.runtime.lock().unwrap();
        runtime.devices.get(&device_id).and_then(|r| r.plug_on).unwrap_or(false)
    };
    set_plug(app, device_id, !current).await
}

#[tauri::command]
async fn refresh_device(app: tauri::AppHandle, device_id: String) -> Result<(), String> {
    {
        let state = app.state::<AppState>();
        let mut runtime = state.runtime.lock().unwrap();
        if let Some(r) = runtime.devices.get_mut(&device_id) {
            r.last_failure_at = None;
        }
    }
    sync_device(&app, &device_id).await;
    Ok(())
}

#[tauri::command]
fn resume_automation(app: tauri::AppHandle, device_id: String) -> Result<(), String> {
    let state = app.state::<AppState>();
    if let Some(r) = state.runtime.lock().unwrap().devices.get_mut(&device_id) {
        r.manual_override_until = None;
        r.last_switch_at = None;
        r.last_attempt_at = None;
        r.last_failure_at = None;
    }
    emit_state(&app);
    Ok(())
}

#[derive(Serialize)]
struct ImportReport {
    region: String,
    total_cloud: usize,
    added: Vec<String>,
    updated: Vec<String>,
    not_found_on_lan: Vec<String>,
}

/// Setup sekali klik: dari Access ID/Secret, ambil SEMUA device + Local Key
/// dari Tuya Cloud, deteksi region otomatis, lalu cocokkan IP & versi lewat
/// scan LAN. Device tipe saklar/plug/lampu langsung ditambahkan.
#[tauri::command]
async fn cloud_import(app: tauri::AppHandle, access_id: String, access_secret: String) -> Result<ImportReport, String> {
    let (access_id, access_secret) = (access_id.trim().to_string(), access_secret.trim().to_string());
    if access_id.is_empty() || access_secret.is_empty() {
        return Err("Access ID dan Access Secret wajib diisi".into());
    }
    let (cloud_res, lan) = tokio::join!(
        tuya::cloud::detect_region_and_list(&access_id, &access_secret),
        tokio::task::spawn_blocking(|| tuya::discovery::scan_lan(Duration::from_secs(7))),
    );
    let (region, cloud_devices) = cloud_res?;
    let lan = lan.unwrap_or_default();

    let mut report = ImportReport {
        region: region.clone(),
        total_cloud: cloud_devices.len(),
        added: vec![],
        updated: vec![],
        not_found_on_lan: vec![],
    };

    let mut new_ids = Vec::new();
    {
        let state = app.state::<AppState>();
        let mut cfg = state.config.lock().unwrap();
        cfg.cloud = Some(CloudConfig { access_id, access_secret, region, stored_secret: None });

        for cd in cloud_devices.iter().filter(|d| d.local_key.len() == 16) {
            let seen = lan.iter().find(|l| l.gw_id == cd.device_id);
            if let Some(existing) = cfg.devices.iter_mut().find(|d| d.device_id == cd.device_id) {
                existing.local_key = cd.local_key.clone();
                existing.key_error = None;
                existing.stored_key = None;
                if let Some(l) = seen {
                    existing.ip = l.ip.clone();
                    existing.protocol_version = l.version.clone();
                }
                report.updated.push(existing.name.clone());
                continue;
            }
            let Some(l) = seen else {
                report.not_found_on_lan.push(cd.name.clone());
                continue;
            };
            let lamp = tuya::cloud::is_light_category(&cd.category);
            let device = TuyaDevice {
                id: format!("dev-{}", cd.device_id),
                name: if cd.name.is_empty() { cd.product_name.clone() } else { cd.name.clone() },
                device_id: cd.device_id.clone(),
                local_key: cd.local_key.clone(),
                ip: l.ip.clone(),
                protocol_version: l.version.clone(),
                dps_switch: if lamp { 20 } else { 1 },
                kind: if lamp { "lamp".into() } else { "plug".into() },
                ..Default::default()
            };
            report.added.push(device.name.clone());
            new_ids.push(device.id.clone());
            cfg.devices.push(device);
        }
        if cfg.active_device_id.is_none() {
            cfg.active_device_id = cfg.devices.first().map(|d| d.id.clone());
        }
        persist(&cfg)?;
    }

    log_activity(
        &app,
        "Setup",
        format!("Impor cloud ({}): {} baru, {} diperbarui", report.region, report.added.len(), report.updated.len()),
        true,
    );
    for id in new_ids {
        sync_device(&app, &id).await;
    }
    emit_state(&app);
    Ok(report)
}

#[tauri::command]
fn add_schedule(app: tauri::AppHandle, item: ScheduleItem) -> Result<(), String> {
    let state = app.state::<AppState>();
    let mut cfg = state.config.lock().unwrap();
    cfg.schedules.push(item);
    cfg.schedules.sort_by(|a, b| a.time.cmp(&b.time));
    persist(&cfg)
}

#[tauri::command]
fn delete_schedule(state: tauri::State<AppState>, id: u64) -> Result<(), String> {
    let mut cfg = state.config.lock().unwrap();
    cfg.schedules.retain(|s| s.id != id);
    persist(&cfg)
}

#[tauri::command]
fn toggle_schedule_item(state: tauri::State<AppState>, id: u64) -> Result<(), String> {
    let mut cfg = state.config.lock().unwrap();
    if let Some(s) = cfg.schedules.iter_mut().find(|s| s.id == id) {
        s.enabled = !s.enabled;
    }
    persist(&cfg)
}


// ───────────────────────────── Diagnostik ─────────────────────────────

#[derive(Serialize)]
struct DiagSummary {
    device_name: String,
    ip: String,
    version: String,
    key_ok: bool,
    key_len: usize,
    key_error: Option<String>,
    active_connections: usize,
    last_ok_at: Option<String>,
    log_dir: String,
    mock_mode: bool,
}

#[derive(Serialize, Default)]
struct DiagResult {
    ok: bool,
    summary: String,
    steps: Vec<String>,
    latency_ms: Option<u64>,
    dps: Option<serde_json::Value>,
}

fn diag_device(app: &tauri::AppHandle, device_id: &str) -> Result<(TuyaDevice, Option<CloudConfig>), String> {
    device_and_cloud(app, device_id).ok_or_else(|| "device tidak ditemukan".to_string())
}

fn take_steps(trace: &tuya::lan::Trace) -> Vec<String> {
    std::mem::take(&mut *trace.lock().unwrap_or_else(|e| e.into_inner()))
}

#[tauri::command]
fn diag_summary(app: tauri::AppHandle, device_id: String) -> Result<DiagSummary, String> {
    let (d, _) = diag_device(&app, &device_id)?;
    let last_ok_at = app
        .state::<AppState>()
        .runtime
        .lock()
        .unwrap()
        .devices
        .get(&device_id)
        .and_then(|r| r.last_ok_at)
        .map(|t| t.format("%d-%m %H:%M:%S").to_string());
    let key_len = d.local_key.trim().chars().count();
    Ok(DiagSummary {
        device_name: d.name.clone(),
        ip: d.ip.clone(),
        version: d.protocol_version.clone(),
        key_ok: d.key_error.is_none() && key_len == 16,
        key_len,
        key_error: d.key_error.clone(),
        active_connections: tuya::lan::active_connections(),
        last_ok_at,
        log_dir: logging::log_dir().display().to_string(),
        mock_mode: d.id == config::MOCK_DEVICE_ID,
    })
}

#[tauri::command]
async fn diag_tcp(app: tauri::AppHandle, device_id: String) -> Result<DiagResult, String> {
    let (d, _) = diag_device(&app, &device_id)?;
    let trace = tuya::lan::Trace::default();
    let t = trace.clone();
    let res = tokio::task::spawn_blocking(move || {
        // Tes TCP tidak butuh key yang valid.
        let key = if d.local_key.trim().len() == 16 { d.local_key.clone() } else { "0000000000000000".into() };
        tuya::lan::LanDevice::new(&d.device_id, &key, &d.ip, &d.protocol_version)?.with_trace(t).tcp_probe()
    })
    .await
    .map_err(|e| e.to_string())?;
    Ok(match res {
        Ok(ms) => DiagResult { ok: true, summary: format!("Port 6668 terbuka, {ms} ms"), steps: take_steps(&trace), latency_ms: Some(ms), dps: None },
        Err(e) => DiagResult { ok: false, summary: format!("[{}] {e}", e.code()), steps: take_steps(&trace), ..Default::default() },
    })
}

#[tauri::command]
async fn diag_query(app: tauri::AppHandle, device_id: String) -> Result<DiagResult, String> {
    let (d, _) = diag_device(&app, &device_id)?;
    let trace = tuya::lan::Trace::default();
    let t = trace.clone();
    let res = tokio::task::spawn_blocking(move || devices::make_lan(&d, &d.ip, &d.protocol_version, Some(t))?.query_status())
        .await
        .map_err(|e| e.to_string())?;
    Ok(match res {
        Ok(r) => DiagResult {
            ok: true,
            summary: format!("DP_QUERY sukses (balasan cmd {}), {} ms", r.reply_cmd, r.latency_ms),
            steps: take_steps(&trace),
            latency_ms: Some(r.latency_ms),
            dps: Some(serde_json::Value::Object(r.dps)),
        },
        Err(e) => DiagResult { ok: false, summary: format!("[{}] {e}", e.code()), steps: take_steps(&trace), ..Default::default() },
    })
}

/// Kirim ON/OFF lewat jalur yang sama dengan tombol utama (state UI ikut
/// berubah), tapi dengan catatan langkah demi langkah.
#[tauri::command]
async fn diag_control(app: tauri::AppHandle, device_id: String, on: bool) -> Result<DiagResult, String> {
    diag_device(&app, &device_id)?;
    let mins = app.state::<AppState>().config.lock().unwrap().override_minutes;
    let trace = tuya::lan::Trace::default();
    let res = switch_device_traced(&app, &device_id, on, "Diagnostik", Some(mins), Some(trace.clone())).await;
    let onoff = if on { "ON" } else { "OFF" };
    Ok(match res {
        Ok(o) => DiagResult {
            ok: true,
            summary: format!(
                "{onoff} sukses via {}; state sekarang {}",
                o.via.to_uppercase(),
                match o.state { Some(true) => "ON", Some(false) => "OFF", None => "tidak dilaporkan" }
            ),
            steps: take_steps(&trace),
            latency_ms: o.latency_ms,
            dps: None,
        },
        Err(e) => DiagResult { ok: false, summary: e, steps: take_steps(&trace), ..Default::default() },
    })
}

#[derive(Serialize)]
struct VersionReport {
    results: Vec<devices::VersionProbe>,
    steps: Vec<String>,
}

#[tauri::command]
async fn diag_versions(app: tauri::AppHandle, device_id: String) -> Result<VersionReport, String> {
    let (d, _) = diag_device(&app, &device_id)?;
    let trace = tuya::lan::Trace::default();
    let results = devices::probe_versions(&d, trace.clone()).await;
    Ok(VersionReport { results, steps: take_steps(&trace) })
}

#[tauri::command]
fn get_logs(min_level: Option<String>) -> Vec<logging::UiLog> {
    logging::recent(min_level.as_deref())
}

#[tauri::command]
fn export_logs() -> Result<String, String> {
    logging::export().map(|p| p.display().to_string()).map_err(|e| e.to_string())
}

#[tauri::command]
fn open_log_folder() -> Result<(), String> {
    use tauri_plugin_opener::OpenerExt;
    let _ = std::fs::create_dir_all(logging::log_dir());
    let app = logging_app().ok_or("app belum siap")?;
    app.opener()
        .open_path(logging::log_dir().display().to_string(), None::<&str>)
        .map_err(|e| e.to_string())
}

static APP_HANDLE: std::sync::OnceLock<tauri::AppHandle> = std::sync::OnceLock::new();

fn logging_app() -> Option<&'static tauri::AppHandle> {
    APP_HANDLE.get()
}

// ───────────────────────────── Mode simulasi ─────────────────────────────

const MOCK_KEY: &str = "mockmockmockmock";

/// `--mock-tuya` (atau env `VOLTGUARD_MOCK_TUYA=1`): jalankan plug palsu di
/// 127.0.0.1 yang membalas persis seperti plug v3.3 asli, dan tambahkan
/// device "Plug Simulasi" (tidak pernah disimpan ke config).
fn mock_requested() -> bool {
    std::env::args().any(|a| a == "--mock-tuya") || std::env::var("VOLTGUARD_MOCK_TUYA").is_ok_and(|v| v == "1")
}

fn start_mock(cfg: &mut AppConfig) {
    let mut key = [0u8; 16];
    key.copy_from_slice(MOCK_KEY.as_bytes());
    let opts = tuya::mock::MockOptions::default();
    let plug = tuya::mock::MockPlug::spawn("127.0.0.1:6668", "mock-device-id", key, opts)
        .or_else(|_| tuya::mock::MockPlug::spawn("127.0.0.1:0", "mock-device-id", key, opts));
    let plug = match plug {
        Ok(p) => p,
        Err(e) => {
            tracing::error!("plug simulasi gagal dijalankan: {e}");
            return;
        }
    };
    let ip = format!("127.0.0.1:{}", plug.port());
    tracing::warn!("MODE SIMULASI: plug palsu aktif di {ip}");
    // Biarkan hidup selama app berjalan.
    std::mem::forget(plug);
    cfg.devices.retain(|d| d.id != config::MOCK_DEVICE_ID);
    cfg.devices.insert(
        0,
        TuyaDevice {
            id: config::MOCK_DEVICE_ID.into(),
            name: "Plug Simulasi".into(),
            device_id: "mock-device-id".into(),
            local_key: MOCK_KEY.into(),
            ip,
            protocol_version: "3.3".into(),
            dps_switch: 1,
            kind: "plug".into(),
            ..Default::default()
        },
    );
    cfg.active_device_id = Some(config::MOCK_DEVICE_ID.into());
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    logging::init();
    let mut cfg = config::load_config();
    if mock_requested() {
        start_mock(&mut cfg);
    }
    if cfg.autostart {
        if let Err(e) = autostart::set_enabled(true) {
            log::warn!("autostart gagal diaktifkan: {e}");
        }
    }

    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .manage(AppState {
            config: Mutex::new(cfg),
            battery: Mutex::new(battery_monitor::read_battery_status()),
            runtime: Mutex::new(RuntimeState::default()),
            activity: Mutex::new(VecDeque::new()),
        })
        .invoke_handler(tauri::generate_handler![
            battery_monitor::get_battery_status,
            get_full_state,
            save_config,
            add_device,
            remove_device,
            set_active_device,
            scan_lan_devices,
            test_lan_ping,
            test_device_connection,
            set_plug,
            toggle_plug_manual,
            refresh_device,
            resume_automation,
            cloud_import,
            add_schedule,
            delete_schedule,
            toggle_schedule_item,
            diag_summary,
            diag_tcp,
            diag_query,
            diag_control,
            diag_versions,
            get_logs,
            export_logs,
            open_log_folder,
        ])
        .setup(|app| {
            let handle = app.handle().clone();
            logging::attach_app(handle.clone());
            let _ = APP_HANDLE.set(handle.clone());
            if autostart::launched_minimized() {
                if let Some(win) = app.get_webview_window("main") {
                    let _ = win.hide();
                }
            }
            tray_manager::setup_tray(&handle)?;
            spawn_automation_tick(handle.clone());
            spawn_power_listener(handle);
            Ok(())
        })
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                // Minimize ke tray alih-alih keluar, supaya otomatisasi tetap jalan.
                window.hide().ok();
                api.prevent_close();
            }
        })
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
