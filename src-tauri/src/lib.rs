mod battery_monitor;
mod config;
mod devices;
mod power_events;
mod scheduler;
mod tray_manager;
mod tuya;

use battery_monitor::BatteryStatus;
use config::{AppConfig, ScheduleItem, TuyaDevice};
use scheduler::{Decision, RuntimeState};
use serde::Serialize;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tauri::{Emitter, Manager};

struct AppState {
    config: Mutex<AppConfig>,
    battery: Mutex<Option<BatteryStatus>>,
    runtime: Mutex<RuntimeState>,
}

#[derive(Serialize, Clone)]
struct DeviceRuntimeDto {
    device_id: String,
    plug_on: bool,
    manual_override_active: bool,
    manual_override_remaining_secs: u64,
    last_action: String,
    last_via: String,
}

#[derive(Serialize, Clone)]
struct StateDto {
    battery: Option<BatteryStatus>,
    config: AppConfig,
    devices_runtime: Vec<DeviceRuntimeDto>,
}

fn build_state_dto(state: &AppState) -> StateDto {
    let cfg = state.config.lock().unwrap().clone();
    let battery = state.battery.lock().unwrap().clone();
    let runtime = state.runtime.lock().unwrap();

    let devices_runtime = cfg
        .devices
        .iter()
        .map(|d| {
            let r = runtime.devices.get(&d.id);
            let (plug_on, override_active, remaining, last_action, last_via) = match r {
                Some(r) => {
                    let remaining = r
                        .manual_override_until
                        .map(|until| until.saturating_duration_since(Instant::now()).as_secs())
                        .unwrap_or(0);
                    (
                        r.plug_on,
                        scheduler::override_is_active(r),
                        remaining,
                        r.last_action.clone(),
                        r.last_via.clone(),
                    )
                }
                None => (false, false, 0, String::new(), String::new()),
            };
            DeviceRuntimeDto {
                device_id: d.id.clone(),
                plug_on,
                manual_override_active: override_active,
                manual_override_remaining_secs: remaining,
                last_action,
                last_via,
            }
        })
        .collect();

    StateDto { battery, config: cfg, devices_runtime }
}

fn emit_state(app: &tauri::AppHandle) {
    let state = app.state::<AppState>();
    let dto = build_state_dto(&state);
    let _ = app.emit("voltguard-state", dto);
}

fn cloud_tuple(cfg: &AppConfig) -> Option<(String, String, String)> {
    cfg.cloud
        .as_ref()
        .map(|c| (c.access_id.clone(), c.access_secret.clone(), c.region.clone()))
}

async fn apply_decision(app: &tauri::AppHandle, device_id: &str, decision: Decision, reason: &str) {
    if decision == Decision::None {
        return;
    }
    let target = decision == Decision::TurnOn;

    let (device, cloud) = {
        let state = app.state::<AppState>();
        let cfg = state.config.lock().unwrap();
        let Some(device) = cfg.devices.iter().find(|d| d.id == device_id).cloned() else {
            return;
        };
        (device, cloud_tuple(&cfg))
    };

    let result = devices::set_switch(&device, target, cloud).await;

    let state = app.state::<AppState>();
    let mut runtime = state.runtime.lock().unwrap();
    let entry = runtime.devices.entry(device_id.to_string()).or_default();
    match result {
        Ok(via) => {
            entry.plug_on = target;
            entry.last_switch_at = Some(Instant::now());
            entry.last_action = format!("{reason} ({})", if target { "ON" } else { "OFF" });
            entry.last_via = via;
        }
        Err(e) => {
            log::error!("Gagal set switch {device_id}: {e}");
            entry.last_action = format!("Gagal: {e}");
        }
    }
    drop(runtime);
    emit_state(app);
}

fn spawn_automation_tick(app: tauri::AppHandle) {
    tauri::async_runtime::spawn(async move {
        let mut last_minute = String::new();
        loop {
            tokio::time::sleep(Duration::from_secs(7)).await;

            let battery = battery_monitor::read_battery_status();
            {
                let state = app.state::<AppState>();
                *state.battery.lock().unwrap() = battery.clone();
            }

            let Some(battery) = battery else {
                emit_state(&app);
                continue;
            };

            let now_hhmm = chrono::Local::now().format("%H:%M").to_string();
            let is_new_minute = now_hhmm != last_minute;
            last_minute = now_hhmm.clone();

            let (cfg, device_ids, auto_active) = {
                let state = app.state::<AppState>();
                let cfg = state.config.lock().unwrap();
                (cfg.clone(), cfg.devices.iter().map(|d| d.id.clone()).collect::<Vec<_>>(), cfg.auto_active)
            };

            for device_id in device_ids {
                let decision = {
                    let state = app.state::<AppState>();
                    let runtime = state.runtime.lock().unwrap();
                    let default = scheduler::DeviceRuntime::default();
                    let dr = runtime.devices.get(&device_id).unwrap_or(&default);
                    scheduler::evaluate_battery_rule(&cfg, dr, battery.percent, auto_active)
                };
                if decision != Decision::None {
                    apply_decision(&app, &device_id, decision, &format!("Otomatis baterai {}%", battery.percent)).await;
                    continue;
                }

                if is_new_minute {
                    let sched_decision = scheduler::evaluate_schedule(&cfg, &device_id, &now_hhmm, battery.percent);
                    if sched_decision != Decision::None {
                        apply_decision(&app, &device_id, sched_decision, &format!("Jadwal {now_hhmm}")).await;
                    }
                }
            }

            emit_state(&app);
        }
    });
}

fn spawn_power_listener(app: tauri::AppHandle) {
    let (tx, rx) = std::sync::mpsc::channel::<power_events::PowerEvent>();
    power_events::start_listener(tx);

    tauri::async_runtime::spawn(async move {
        loop {
            let event = rx.try_recv();
            if let Ok(_ev) = event {
                let safe_sleep = {
                    let state = app.state::<AppState>();
                    state.config.lock().unwrap().safe_sleep
                };
                if safe_sleep {
                    let device_ids = {
                        let state = app.state::<AppState>();
                        state.config.lock().unwrap().devices.iter().map(|d| d.id.clone()).collect::<Vec<_>>()
                    };
                    for id in device_ids {
                        apply_decision(&app, &id, Decision::TurnOff, "Laptop Sleep/Shutdown").await;
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    });
}

#[tauri::command]
fn get_full_state(state: tauri::State<AppState>) -> StateDto {
    build_state_dto(&state)
}

#[tauri::command]
fn save_config(state: tauri::State<AppState>, cfg: AppConfig) -> Result<(), String> {
    config::save_config(&cfg).map_err(|e| e.to_string())?;
    *state.config.lock().unwrap() = cfg;
    Ok(())
}

#[tauri::command]
fn add_device(state: tauri::State<AppState>, device: TuyaDevice) -> Result<(), String> {
    let mut cfg = state.config.lock().unwrap();
    cfg.devices.push(device);
    config::save_config(&cfg).map_err(|e| e.to_string())
}

#[tauri::command]
fn remove_device(state: tauri::State<AppState>, device_id: String) -> Result<(), String> {
    let mut cfg = state.config.lock().unwrap();
    cfg.devices.retain(|d| d.id != device_id);
    config::save_config(&cfg).map_err(|e| e.to_string())
}

#[tauri::command]
async fn scan_lan_devices() -> Vec<tuya::discovery::DiscoveredDevice> {
    tokio::task::spawn_blocking(|| tuya::discovery::scan_lan(Duration::from_secs(4)))
        .await
        .unwrap_or_default()
}

#[tauri::command]
fn test_lan_ping(ip: String) -> Result<String, String> {
    let start = Instant::now();
    std::net::TcpStream::connect_timeout(
        &format!("{ip}:6668").parse().map_err(|e: std::net::AddrParseError| e.to_string())?,
        Duration::from_secs(2),
    )
    .map_err(|e| format!("gagal konek ke {ip}:6668 — {e}"))?;
    Ok(format!("{} ms", start.elapsed().as_millis()))
}

#[tauri::command]
async fn toggle_plug_manual(app: tauri::AppHandle, device_id: String) -> Result<(), String> {
    let (current, override_minutes) = {
        let state = app.state::<AppState>();
        let cfg = state.config.lock().unwrap();
        let runtime = state.runtime.lock().unwrap();
        let plug_on = runtime.devices.get(&device_id).map(|r| r.plug_on).unwrap_or(false);
        (plug_on, cfg.override_minutes)
    };
    let target = !current;

    let (device, cloud) = {
        let state = app.state::<AppState>();
        let cfg = state.config.lock().unwrap();
        let Some(device) = cfg.devices.iter().find(|d| d.id == device_id).cloned() else {
            return Err("device tidak ditemukan".into());
        };
        (device, cloud_tuple(&cfg))
    };

    let result = devices::set_switch(&device, target, cloud).await;

    let state = app.state::<AppState>();
    let mut runtime = state.runtime.lock().unwrap();
    let entry = runtime.devices.entry(device_id.clone()).or_default();
    match result {
        Ok(via) => {
            entry.plug_on = target;
            entry.last_switch_at = Some(Instant::now());
            entry.manual_override_until = Some(Instant::now() + Duration::from_secs(override_minutes as u64 * 60));
            entry.last_action = format!("Manual {} (tahan {} mnt)", if target { "ON" } else { "OFF" }, override_minutes);
            entry.last_via = via;
            drop(runtime);
            emit_state(&app);
            Ok(())
        }
        Err(e) => Err(e),
    }
}

#[tauri::command]
fn add_schedule(state: tauri::State<AppState>, item: ScheduleItem) -> Result<(), String> {
    let mut cfg = state.config.lock().unwrap();
    cfg.schedules.push(item);
    cfg.schedules.sort_by(|a, b| a.time.cmp(&b.time));
    config::save_config(&cfg).map_err(|e| e.to_string())
}

#[tauri::command]
fn delete_schedule(state: tauri::State<AppState>, id: u64) -> Result<(), String> {
    let mut cfg = state.config.lock().unwrap();
    cfg.schedules.retain(|s| s.id != id);
    config::save_config(&cfg).map_err(|e| e.to_string())
}

#[tauri::command]
fn toggle_schedule_item(state: tauri::State<AppState>, id: u64) -> Result<(), String> {
    let mut cfg = state.config.lock().unwrap();
    if let Some(s) = cfg.schedules.iter_mut().find(|s| s.id == id) {
        s.enabled = !s.enabled;
    }
    config::save_config(&cfg).map_err(|e| e.to_string())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .manage(AppState {
            config: Mutex::new(config::load_config()),
            battery: Mutex::new(battery_monitor::read_battery_status()),
            runtime: Mutex::new(RuntimeState::default()),
        })
        .invoke_handler(tauri::generate_handler![
            battery_monitor::get_battery_status,
            get_full_state,
            save_config,
            add_device,
            remove_device,
            scan_lan_devices,
            test_lan_ping,
            toggle_plug_manual,
            add_schedule,
            delete_schedule,
            toggle_schedule_item,
        ])
        .setup(|app| {
            let handle = app.handle().clone();
            tray_manager::setup_tray(&handle)?;
            spawn_automation_tick(handle.clone());
            spawn_power_listener(handle);
            Ok(())
        })
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                // Minimize to tray alih-alih keluar, biar otomatisasi tetap jalan.
                window.hide().ok();
                api.prevent_close();
            }
        })
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
