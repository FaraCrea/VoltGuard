//! Logika murni (tanpa I/O): aturan baterai, cooldown, jadwal harian.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use chrono::Weekday;

use crate::config::AppConfig;

/// Jeda setelah perintah gagal sebelum otomatisasi mencoba lagi, supaya
/// tidak membanjiri jaringan tiap tick saat device mati/offline.
pub const FAILURE_BACKOFF: Duration = Duration::from_secs(45);

#[derive(Default)]
pub struct DeviceRuntime {
    /// `None` = status asli belum diketahui (belum pernah tersinkron).
    pub plug_on: Option<bool>,
    pub online: bool,
    pub last_switch_at: Option<Instant>,
    /// Waktu perintah otomatis terakhir dicoba (sukses maupun gagal).
    pub last_attempt_at: Option<Instant>,
    /// Waktu terakhir plug membalas dengan sukses (perintah atau sync).
    pub last_ok_at: Option<chrono::DateTime<chrono::Local>>,
    pub last_failure_at: Option<Instant>,
    pub last_sync_at: Option<Instant>,
    pub manual_override_until: Option<Instant>,
    pub last_action: String,
    pub last_via: String,
    pub last_error: String,
    pub last_latency_ms: Option<u64>,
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

pub fn override_is_active(runtime: &DeviceRuntime) -> bool {
    matches!(runtime.manual_override_until, Some(until) if Instant::now() < until)
}

fn in_backoff(runtime: &DeviceRuntime) -> bool {
    matches!(runtime.last_failure_at, Some(t) if t.elapsed() < FAILURE_BACKOFF)
}

/// Evaluasi aturan baterai, dipanggil tiap tick oleh background loop.
pub fn evaluate_battery_rule(cfg: &AppConfig, runtime: &DeviceRuntime, battery_percent: u8, auto_active: bool) -> Decision {
    if !auto_active || override_is_active(runtime) || in_backoff(runtime) {
        return Decision::None;
    }
    // Maksimal satu perintah otomatis per cooldown, termasuk percobaan gagal.
    let cooldown = Duration::from_secs(cfg.cooldown_secs as u64);
    if [runtime.last_switch_at, runtime.last_attempt_at].iter().flatten().any(|t| t.elapsed() < cooldown) {
        return Decision::None;
    }
    // Status belum diketahui → tetap kirim perintah (aman, idempoten).
    if battery_percent <= cfg.min_limit && runtime.plug_on != Some(true) {
        Decision::TurnOn
    } else if battery_percent >= cfg.max_limit && runtime.plug_on != Some(false) {
        Decision::TurnOff
    } else {
        Decision::None
    }
}

/// Apakah label hari jadwal berlaku untuk `weekday`.
pub fn day_matches(days: &str, weekday: Weekday) -> bool {
    let weekend = matches!(weekday, Weekday::Sat | Weekday::Sun);
    let d = days.to_lowercase();
    if d.starts_with("sen") || d.contains("kerja") {
        !weekend
    } else if d.starts_with("sab") || d.contains("pekan") {
        weekend
    } else {
        true // "Setiap Hari" atau label lain
    }
}

/// Evaluasi jadwal; dipanggil tiap menit berganti. `now_hhmm` format "HH:MM".
pub fn evaluate_schedule(
    cfg: &AppConfig,
    device_id: &str,
    now_hhmm: &str,
    weekday: Weekday,
    battery_percent: u8,
) -> Decision {
    if !cfg.schedule_enabled {
        return Decision::None;
    }
    let matched = cfg.schedules.iter().find(|s| {
        s.enabled && s.device_id == device_id && s.time == now_hhmm && day_matches(&s.days, weekday)
    });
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ScheduleItem;

    fn cfg() -> AppConfig {
        AppConfig { min_limit: 20, max_limit: 80, cooldown_secs: 60, ..AppConfig::default() }
    }

    #[test]
    fn turns_on_at_low_battery_even_if_state_unknown() {
        let rt = DeviceRuntime::default();
        assert_eq!(evaluate_battery_rule(&cfg(), &rt, 20, true), Decision::TurnOn);
    }

    #[test]
    fn turns_off_when_plug_physically_on_at_startup() {
        // Bug lama: plug_on default false, jadi plug yang sudah ON tidak pernah dimatikan.
        let rt = DeviceRuntime { plug_on: Some(true), ..Default::default() };
        assert_eq!(evaluate_battery_rule(&cfg(), &rt, 85, true), Decision::TurnOff);
    }

    #[test]
    fn no_action_inside_band() {
        let rt = DeviceRuntime { plug_on: Some(true), ..Default::default() };
        assert_eq!(evaluate_battery_rule(&cfg(), &rt, 50, true), Decision::None);
    }

    #[test]
    fn backoff_after_failure() {
        let rt = DeviceRuntime { last_failure_at: Some(Instant::now()), ..Default::default() };
        assert_eq!(evaluate_battery_rule(&cfg(), &rt, 10, true), Decision::None);
    }

    #[test]
    fn failed_attempt_respects_cooldown() {
        let c = AppConfig { cooldown_secs: 120, ..cfg() };
        let rt = DeviceRuntime {
            plug_on: Some(true),
            last_attempt_at: Some(Instant::now() - Duration::from_secs(60)),
            ..Default::default()
        };
        assert_eq!(evaluate_battery_rule(&c, &rt, 95, true), Decision::None);
    }

    #[test]
    fn weekday_filter() {
        assert!(day_matches("Sen–Jum (Kerja)", Weekday::Mon));
        assert!(!day_matches("Sen–Jum (Kerja)", Weekday::Sun));
        assert!(day_matches("Sab–Min (Akhir Pekan)", Weekday::Sat));
        assert!(!day_matches("Sab–Min (Akhir Pekan)", Weekday::Wed));
        assert!(day_matches("Setiap Hari", Weekday::Thu));
    }

    #[test]
    fn schedule_respects_days_and_guard() {
        let mut c = cfg();
        c.schedules.push(ScheduleItem {
            id: 1,
            device_id: "d".into(),
            action: "ON".into(),
            time: "13:00".into(),
            days: "Sen–Jum (Kerja)".into(),
            label: "x".into(),
            enabled: true,
        });
        assert_eq!(evaluate_schedule(&c, "d", "13:00", Weekday::Tue, 50), Decision::TurnOn);
        assert_eq!(evaluate_schedule(&c, "d", "13:00", Weekday::Sat, 50), Decision::None);
        assert_eq!(evaluate_schedule(&c, "d", "13:00", Weekday::Tue, 90), Decision::None);
    }
}
