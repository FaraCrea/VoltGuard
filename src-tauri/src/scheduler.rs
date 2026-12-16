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

/// Dari mana level baterai datang dan siapa yang memicu evaluasi.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuleMode {
    /// Baterai asli: cooldown, Tahan Manual dan jeda setelah gagal berlaku.
    Normal,
    /// Baterai simulasi (tes ON/OFF): cooldown dan Tahan Manual dilewati,
    /// tapi tetap minimal [`SIM_MIN_GAP`] antar perintah. `user_action` =
    /// dipicu slider; evaluasi tick biasa tetap menghormati jeda setelah gagal.
    Simulated { user_action: bool },
}

/// Jarak minimal antar perintah di mode simulasi baterai.
pub const SIM_MIN_GAP: Duration = Duration::from_secs(2);

fn last_command_at(runtime: &DeviceRuntime) -> Option<Instant> {
    [runtime.last_switch_at, runtime.last_attempt_at].into_iter().flatten().max()
}

/// Evaluasi aturan baterai beserta alasannya (untuk panel Diagnostik & log).
pub fn explain_battery_rule(
    cfg: &AppConfig,
    runtime: &DeviceRuntime,
    battery_percent: u8,
    auto_active: bool,
    mode: RuleMode,
) -> (Decision, String) {
    if !auto_active {
        return (Decision::None, "otomatisasi mati (Mode Manual)".into());
    }
    match mode {
        RuleMode::Normal => {
            if override_is_active(runtime) {
                return (Decision::None, "Tahan Manual masih aktif".into());
            }
            if in_backoff(runtime) {
                return (Decision::None, "jeda sebentar setelah perintah gagal".into());
            }
            // Maksimal satu perintah otomatis per cooldown, termasuk percobaan gagal.
            let cooldown = Duration::from_secs(cfg.cooldown_secs as u64);
            if let Some(t) = last_command_at(runtime).filter(|t| t.elapsed() < cooldown) {
                let left = cooldown.saturating_sub(t.elapsed()).as_secs();
                return (Decision::None, format!("cooldown, {left} detik lagi"));
            }
        }
        RuleMode::Simulated { user_action } => {
            if !user_action && in_backoff(runtime) {
                return (Decision::None, "jeda sebentar setelah perintah gagal".into());
            }
            if last_command_at(runtime).is_some_and(|t| t.elapsed() < SIM_MIN_GAP) {
                return (Decision::None, "jeda minimal 2 detik antar perintah".into());
            }
        }
    }
    let (min, max, p) = (cfg.min_limit, cfg.max_limit, battery_percent);
    // Status belum diketahui → tetap kirim perintah (aman, idempoten).
    if p <= min {
        if runtime.plug_on == Some(true) {
            (Decision::None, format!("baterai {p}% ≤ batas ON {min}%, plug sudah ON"))
        } else {
            (Decision::TurnOn, format!("baterai {p}% ≤ batas ON {min}%"))
        }
    } else if p >= max {
        if runtime.plug_on == Some(false) {
            (Decision::None, format!("baterai {p}% ≥ batas OFF {max}%, plug sudah OFF"))
        } else {
            (Decision::TurnOff, format!("baterai {p}% ≥ batas OFF {max}%"))
        }
    } else {
        (Decision::None, format!("baterai {p}% di antara batas ON {min}% dan OFF {max}%"))
    }
}

/// Evaluasi aturan baterai asli, dipanggil tiap tick oleh background loop.
#[cfg_attr(not(test), allow(dead_code))]
pub fn evaluate_battery_rule(cfg: &AppConfig, runtime: &DeviceRuntime, battery_percent: u8, auto_active: bool) -> Decision {
    explain_battery_rule(cfg, runtime, battery_percent, auto_active, RuleMode::Normal).0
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

/// Cari jadwal PC (shutdown/restart/sleep) yang cocok persis di menit ini.
pub fn matching_pc_schedule<'a>(
    cfg: &'a AppConfig,
    now_hhmm: &str,
    weekday: Weekday,
) -> Option<&'a crate::config::PcScheduleItem> {
    cfg.pc_schedules
        .iter()
        .find(|s| s.enabled && s.time == now_hhmm && day_matches(&s.days, weekday))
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

    #[test]
    fn simulation_skips_cooldown_and_manual_hold_but_keeps_2s_gap() {
        let c = AppConfig { cooldown_secs: 600, ..cfg() };
        let sim = RuleMode::Simulated { user_action: true };
        let mut rt = DeviceRuntime {
            last_switch_at: Instant::now().checked_sub(Duration::from_secs(5)),
            manual_override_until: Some(Instant::now() + Duration::from_secs(600)),
            ..Default::default()
        };
        assert_eq!(evaluate_battery_rule(&c, &rt, 10, true), Decision::None);
        assert_eq!(explain_battery_rule(&c, &rt, 10, true, sim).0, Decision::TurnOn);
        rt.last_attempt_at = Some(Instant::now());
        let (d, why) = explain_battery_rule(&c, &rt, 10, true, sim);
        assert_eq!(d, Decision::None);
        assert!(why.contains("2 detik"));
    }

    #[test]
    fn explain_gives_reason_between_limits() {
        let (d, why) = explain_battery_rule(&cfg(), &DeviceRuntime::default(), 50, true, RuleMode::Normal);
        assert_eq!(d, Decision::None);
        assert!(why.contains("di antara"));
        let (_, why) = explain_battery_rule(&cfg(), &DeviceRuntime::default(), 50, false, RuleMode::Normal);
        assert!(why.contains("otomatisasi mati"));
    }

}
