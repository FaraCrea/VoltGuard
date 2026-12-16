//! Satu sumber level baterai untuk loop otomatisasi: baterai asli Windows
//! atau nilai simulasi dari slider di tab Diagnostik (untuk tes ON/OFF plug
//! tanpa menunggu baterai sungguhan). Modul ini murni (tanpa Tauri) supaya
//! bisa dites bersama plug palsu.

use std::time::{Duration, Instant};

/// Simulasi mati sendiri setelah 10 menit tanpa perubahan slider.
pub const SIM_TIMEOUT: Duration = Duration::from_secs(10 * 60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BatterySource {
    Real,
    Simulated,
}

/// Satu bacaan baterai, dari mana pun sumbernya.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reading {
    pub percent: u8,
    pub charging: bool,
    pub source: BatterySource,
}

#[derive(Debug, Default, Clone)]
pub struct SimBattery {
    enabled: bool,
    percent: u8,
    charging: bool,
    changed_at: Option<Instant>,
}

impl SimBattery {
    /// Atur simulasi. Mengembalikan `true` kalau status aktif berubah.
    pub fn set(&mut self, enabled: bool, percent: u8, charging: bool) -> bool {
        let toggled = self.enabled != enabled;
        self.enabled = enabled;
        self.percent = percent.min(100);
        self.charging = charging;
        self.changed_at = enabled.then(Instant::now);
        toggled
    }

    /// Matikan simulasi. Mengembalikan `true` kalau sebelumnya aktif.
    pub fn disable(&mut self) -> bool {
        let was = self.enabled;
        self.enabled = false;
        self.changed_at = None;
        was
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }

    pub fn percent(&self) -> u8 {
        self.percent
    }

    pub fn charging(&self) -> bool {
        self.charging
    }

    /// Matikan kalau sudah lewat [`SIM_TIMEOUT`]. `true` = baru saja dimatikan.
    pub fn expire_if_needed(&mut self, now: Instant) -> bool {
        match self.changed_at {
            Some(t) if self.enabled && now.saturating_duration_since(t) >= SIM_TIMEOUT => self.disable(),
            _ => false,
        }
    }

    pub fn remaining_secs(&self, now: Instant) -> u64 {
        match self.changed_at {
            Some(t) if self.enabled => SIM_TIMEOUT.saturating_sub(now.saturating_duration_since(t)).as_secs(),
            _ => 0,
        }
    }

    /// Level baterai yang dibaca loop otomatisasi: nilai simulasi kalau
    /// aktif, selain itu baterai asli (`None` = tidak terbaca).
    pub fn read(&self, real: Option<(u8, bool)>) -> Option<Reading> {
        if self.enabled {
            return Some(Reading { percent: self.percent, charging: self.charging, source: BatterySource::Simulated });
        }
        real.map(|(percent, charging)| Reading { percent, charging, source: BatterySource::Real })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AppConfig;
    use crate::scheduler::{explain_battery_rule, Decision, DeviceRuntime, RuleMode};
    use crate::tuya::lan::LanDevice;
    use crate::tuya::mock::{MockOptions, MockPlug, StatusStyle};
    use serde_json::Value;

    const KEY: &str = "0123456789abcdef";

    #[test]
    fn read_prefers_simulation_and_falls_back_to_real() {
        let mut sim = SimBattery::default();
        assert_eq!(sim.read(Some((63, true))).unwrap().source, BatterySource::Real);
        sim.set(true, 25, false);
        let r = sim.read(Some((63, true))).unwrap();
        assert_eq!((r.percent, r.source), (25, BatterySource::Simulated));
        sim.disable();
        assert_eq!(sim.read(Some((63, true))).unwrap().percent, 63);
        assert_eq!(sim.read(None), None);
    }

    #[test]
    fn simulation_expires_after_timeout() {
        let mut sim = SimBattery::default();
        sim.set(true, 40, false);
        let now = Instant::now();
        assert!(!sim.expire_if_needed(now));
        assert!(sim.expire_if_needed(now + SIM_TIMEOUT));
        assert!(!sim.enabled());
    }

    /// Satu evaluasi seperti di loop otomatisasi: baca baterai lewat sumber
    /// yang sama, putuskan, kirim ke plug, perbarui state dari balasan plug.
    fn evaluate(sim: &SimBattery, real: Option<(u8, bool)>, cfg: &AppConfig, rt: &mut DeviceRuntime, lan: &LanDevice) -> Decision {
        let reading = sim.read(real).unwrap();
        let mode = match reading.source {
            BatterySource::Simulated => RuleMode::Simulated { user_action: true },
            BatterySource::Real => RuleMode::Normal,
        };
        let (d, _why) = explain_battery_rule(cfg, rt, reading.percent, true, mode);
        if d != Decision::None {
            let reply = lan.set_dps_bool(1, d == Decision::TurnOn).unwrap();
            rt.plug_on = reply.dps.get("1").and_then(Value::as_bool);
            // Lewati jeda 2 detik di tes supaya langkah berikutnya bisa langsung jalan.
            rt.last_switch_at = Instant::now().checked_sub(Duration::from_secs(3));
        }
        d
    }

    #[test]
    fn slider_drives_mock_plug_on_and_off() {
        let plug = MockPlug::spawn("127.0.0.1:0", "simdev", *b"0123456789abcdef", MockOptions {
            style: StatusStyle::StatusSeq0,
            split_writes: true,
        })
        .unwrap();
        let lan = LanDevice::new("simdev", KEY, &format!("127.0.0.1:{}", plug.port()), "3.3").unwrap();
        // Cooldown panjang & Tahan Manual aktif: simulasi harus tetap jalan.
        let cfg = AppConfig { min_limit: 30, max_limit: 80, cooldown_secs: 600, ..AppConfig::default() };
        let mut rt = DeviceRuntime {
            manual_override_until: Some(Instant::now() + Duration::from_secs(600)),
            ..Default::default()
        };
        let mut sim = SimBattery::default();
        let on = || plug.state_of("1").and_then(|v| v.as_bool());

        sim.set(true, 50, false);
        assert_eq!(evaluate(&sim, Some((90, true)), &cfg, &mut rt, &lan), Decision::None);
        assert_eq!(plug.connections(), 0, "50% tidak boleh mengirim perintah");

        sim.set(true, 25, false);
        assert_eq!(evaluate(&sim, Some((90, true)), &cfg, &mut rt, &lan), Decision::TurnOn);
        assert_eq!(on(), Some(true));
        assert_eq!(rt.plug_on, Some(true), "state UI ikut berubah");

        sim.set(true, 80, true);
        assert_eq!(evaluate(&sim, Some((90, true)), &cfg, &mut rt, &lan), Decision::TurnOff);
        assert_eq!(on(), Some(false));
        assert_eq!(rt.plug_on, Some(false));

        // Tepat di batas ON.
        sim.set(true, 30, false);
        assert_eq!(evaluate(&sim, Some((90, true)), &cfg, &mut rt, &lan), Decision::TurnOn);
        assert_eq!(on(), Some(true));
        // Tepat di batas OFF.
        sim.set(true, 80, true);
        assert_eq!(evaluate(&sim, Some((90, true)), &cfg, &mut rt, &lan), Decision::TurnOff);
        assert_eq!(on(), Some(false));

        // Simulasi dimatikan: kembali ke baterai asli (55%) dan aturan normal.
        sim.disable();
        let reading = sim.read(Some((55, false))).unwrap();
        assert_eq!((reading.percent, reading.source), (55, BatterySource::Real));
        assert_eq!(evaluate(&sim, Some((55, false)), &cfg, &mut rt, &lan), Decision::None);
        // Baterai asli 10% tapi Tahan Manual aktif: mode normal tidak bertindak.
        assert_eq!(evaluate(&sim, Some((10, false)), &cfg, &mut rt, &lan), Decision::None);
        assert_eq!(on(), Some(false));
    }
}
