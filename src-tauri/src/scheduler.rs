use std::collections::HashMap;
use std::time::Instant;

use crate::config::AppConfig;

#[derive(Default)]
pub struct DeviceRuntime {
    pub plug_on: bool,
    pub last_switch_at: Option<Instant>,
    pub manual_override_until: Option<Instant>,
    pub last_action: String,
    pub last_via: String,
}

#[derive(Default)]
pub struct RuntimeState {
    pub devices: HashMap<String, DeviceRuntime>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    TurnOn,
    TurnOff,
    None,
}

/// Evaluasi aturan baterai murni (tanpa I/O), dipanggil tiap tick oleh background loop.
pub fn evaluate_battery_rule(
    cfg: &AppConfig,
    runtime: &DeviceRuntime,
    battery_percent: u8,
    auto_active: bool,
) -> Decision {
    if !auto_active {
        return Decision::None;
    }
    if let Some(until) = runtime.manual_override_until {
        if Instant::now() < until {
            return Decision::None;
        }
    }
    if let Some(last) = runtime.last_switch_at {
        if last.elapsed().as_secs() < cfg.cooldown_secs as u64 {
            return Decision::None;
        }
    }

    if battery_percent <= cfg.min_limit && !runtime.plug_on {
        Decision::TurnOn
    } else if battery_percent >= cfg.max_limit && runtime.plug_on {
        Decision::TurnOff
    } else {
        Decision::None
    }
}

/// Evaluasi jadwal: dipanggil tiap menit berganti. `now_hhmm` format "HH:MM".
pub fn evaluate_schedule(
    cfg: &AppConfig,
    device_id: &str,
    now_hhmm: &str,
    battery_percent: u8,
) -> Decision {
    if !cfg.schedule_enabled {
        return Decision::None;
    }
    let matched = cfg
        .schedules
        .iter()
        .find(|s| s.enabled && s.device_id == device_id && s.time == now_hhmm);

    let Some(item) = matched else {
        return Decision::None;
    };

    if item.action == "ON" {
        if cfg.battery_priority_guard && battery_percent >= cfg.max_limit {
            Decision::None // ditahan, jangan overcharge
        } else {
            Decision::TurnOn
        }
    } else {
        Decision::TurnOff
    }
}

pub fn override_is_active(runtime: &DeviceRuntime) -> bool {
    matches!(runtime.manual_override_until, Some(until) if Instant::now() < until)
}
