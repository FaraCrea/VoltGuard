use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;

fn default_version() -> String {
    "3.3".into()
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct TuyaDevice {
    pub id: String,
    pub name: String,
    pub device_id: String,
    /// Local key, disimpan ter-enkripsi DPAPI (base64) di disk, plaintext di memori runtime.
    pub local_key: String,
    pub ip: String,
    #[serde(default = "default_version")]
    pub protocol_version: String,
    /// Nomor DPS saklar (1 = smart plug, 20 = lampu). 0 = tentukan dari `kind`.
    #[serde(default)]
    pub dps_switch: u8,
    #[serde(default)]
    pub kind: String, // "plug" | "lamp"
    /// Alasan local_key tidak bisa dibaca dari config (mis. DPAPI gagal).
    /// Tidak disimpan; dipakai untuk pesan error yang jelas.
    #[serde(skip_deserializing, skip_serializing_if = "Option::is_none")]
    pub key_error: Option<String>,
    /// Nilai mentah ("dpapi:…") yang gagal didekripsi, disimpan ulang apa
    /// adanya supaya key lama tidak tertimpa string kosong.
    #[serde(skip)]
    pub stored_key: Option<String>,
}

/// ID device simulasi (`--mock-tuya`); tidak pernah ditulis ke config.
pub const MOCK_DEVICE_ID: &str = "mock-plug";

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct CloudConfig {
    pub access_id: String,
    pub access_secret: String,
    pub region: String, // "cn" | "us" | "eu" | "in"
    #[serde(skip)]
    pub stored_secret: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct ScheduleItem {
    pub id: u64,
    pub device_id: String,
    pub action: String, // "ON" | "OFF"
    pub time: String,   // "HH:MM"
    pub days: String,
    pub label: String,
    pub enabled: bool,
}

/// Jadwal aksi daya PC (bukan device Tuya) — shutdown/restart/sleep terjadwal.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct PcScheduleItem {
    pub id: u64,
    pub action: String, // "shutdown" | "restart" | "sleep"
    pub time: String,   // "HH:MM"
    pub days: String,
    pub label: String,
    pub enabled: bool,
    /// Beri peringatan N menit sebelum eksekusi lewat notifikasi (0 = langsung).
    #[serde(default)]
    pub warn_minutes: u32,
}

/// `serde(default)` supaya config lama tetap terbaca saat field baru
/// ditambahkan (sebelumnya config gagal parse → reset ke default → daftar
/// device hilang saat disimpan ulang).
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct AppConfig {
    pub devices: Vec<TuyaDevice>,
    /// Device yang tampil & dikontrol di kartu utama UI.
    pub active_device_id: Option<String>,
    /// Jalankan otomatis saat Windows login (diam di tray).
    pub autostart: bool,
    pub cloud: Option<CloudConfig>,
    pub auto_active: bool,
    pub min_limit: u8,
    pub max_limit: u8,
    pub cooldown_secs: u32,
    pub override_minutes: u32,
    pub safe_sleep: bool,
    pub schedule_enabled: bool,
    pub battery_priority_guard: bool,
    pub schedules: Vec<ScheduleItem>,
    #[serde(default)]
    pub pc_schedules: Vec<PcScheduleItem>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            devices: vec![],
            active_device_id: None,
            autostart: true,
            cloud: None,
            auto_active: true,
            min_limit: 25,
            max_limit: 80,
            cooldown_secs: 60,
            override_minutes: 30,
            safe_sleep: true,
            schedule_enabled: true,
            battery_priority_guard: true,
            schedules: vec![],
            pc_schedules: vec![],
        }
    }
}

fn config_dir() -> PathBuf {
    let mut dir = dirs::config_dir().expect("AppData tidak ditemukan");
    dir.push("VoltGuard");
    dir
}

fn config_path() -> PathBuf {
    let mut p = config_dir();
    p.push("config.json");
    p
}

// DPAPI: enkripsi/dekripsi per-user, tanpa password tambahan. Cuma jalan di Windows
// dan cuma bisa didekripsi di akun Windows yang sama (laptop yang sama).
#[cfg(windows)]
mod dpapi {
    use base64::{engine::general_purpose::STANDARD, Engine};
    use windows::Win32::Foundation::{HLOCAL, LocalFree};
    use windows::Win32::Security::Cryptography::{
        CryptProtectData, CryptUnprotectData, CRYPT_INTEGER_BLOB,
    };

    pub fn protect(plaintext: &str) -> String {
        unsafe {
            let mut input = CRYPT_INTEGER_BLOB {
                cbData: plaintext.len() as u32,
                pbData: plaintext.as_ptr() as *mut u8,
            };
            let mut output = CRYPT_INTEGER_BLOB::default();
            let ok = CryptProtectData(&mut input, None, None, None, None, 0, &mut output);
            if ok.is_err() {
                return format!("plain:{plaintext}");
            }
            let bytes =
                std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
            let _ = LocalFree(Some(HLOCAL(output.pbData as *mut core::ffi::c_void)));
            format!("dpapi:{}", STANDARD.encode(bytes))
        }
    }

    pub fn unprotect(stored: &str) -> Result<String, String> {
        if let Some(plain) = stored.strip_prefix("plain:") {
            return Ok(plain.to_string());
        }
        let Some(b64) = stored.strip_prefix("dpapi:") else {
            return Ok(stored.to_string());
        };
        let Ok(bytes) = STANDARD.decode(b64) else {
            return Err("isi dpapi: rusak (bukan base64)".into());
        };
        unsafe {
            let mut input = CRYPT_INTEGER_BLOB {
                cbData: bytes.len() as u32,
                pbData: bytes.as_ptr() as *mut u8,
            };
            let mut output = CRYPT_INTEGER_BLOB::default();
            let ok = CryptUnprotectData(&mut input, None, None, None, None, 0, &mut output);
            if let Err(e) = ok {
                return Err(format!(
                    "dekripsi DPAPI gagal ({e}); config ini dibuat di akun/laptop Windows lain. Isi ulang Local Key atau impor ulang dari Cloud"
                ));
            }
            let out_bytes =
                std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
            let _ = LocalFree(Some(HLOCAL(output.pbData as *mut core::ffi::c_void)));
            String::from_utf8(out_bytes).map_err(|_| "hasil dekripsi DPAPI bukan teks".to_string())
        }
    }
}

#[cfg(not(windows))]
mod dpapi {
    pub fn protect(plaintext: &str) -> String {
        format!("plain:{plaintext}")
    }
    pub fn unprotect(stored: &str) -> Result<String, String> {
        if stored.starts_with("dpapi:") {
            return Err("key terenkripsi DPAPI hanya bisa dibaca di Windows yang menyimpannya".into());
        }
        Ok(stored.strip_prefix("plain:").unwrap_or(stored).to_string())
    }
}

pub fn load_config() -> AppConfig {
    let path = config_path();
    let Ok(raw) = fs::read_to_string(&path) else {
        return AppConfig::default();
    };
    let mut cfg: AppConfig = match serde_json::from_str(&raw) {
        Ok(c) => c,
        Err(e) => {
            log::error!("config.json tidak terbaca ({e}); disimpan cadangan sebelum pakai default");
            let _ = fs::copy(&path, path.with_extension("json.bak"));
            return AppConfig::default();
        }
    };
    decode_secrets(&mut cfg);
    migrate(&mut cfg);
    cfg
}

/// Buka local_key / access_secret (format `plain:` atau `dpapi:`). Kalau gagal,
/// key dikosongkan di memori, alasan disimpan di `key_error`, dan nilai mentah
/// disimpan supaya tidak tertimpa saat config ditulis ulang.
fn decode_secrets(cfg: &mut AppConfig) {
    for d in cfg.devices.iter_mut() {
        match dpapi::unprotect(&d.local_key) {
            Ok(k) => {
                d.local_key = k;
                d.key_error = None;
            }
            Err(e) => {
                log::error!("Local Key {} tidak terbaca: {e}", d.name);
                d.stored_key = Some(std::mem::take(&mut d.local_key));
                d.key_error = Some(e);
            }
        }
    }
    if let Some(c) = cfg.cloud.as_mut() {
        if let Err(e) = dpapi::unprotect(&c.access_secret).map(|s| c.access_secret = s) {
            log::error!("Access Secret Cloud tidak terbaca: {e}");
            c.stored_secret = Some(std::mem::take(&mut c.access_secret));
        }
    }
}

/// Rapikan config lama tanpa mengubah formatnya: buang device ganda
/// (device_id sama) dan device simulasi yang tidak sengaja tersimpan.
pub fn migrate(cfg: &mut AppConfig) {
    let mut seen = std::collections::HashSet::new();
    let before = cfg.devices.len();
    cfg.devices.retain(|d| d.id != MOCK_DEVICE_ID && seen.insert(d.device_id.trim().to_string()));
    if cfg.devices.len() != before {
        log::warn!("{} entri device ganda/simulasi dibuang dari config", before - cfg.devices.len());
    }
    if let Some(active) = &cfg.active_device_id {
        if !cfg.devices.iter().any(|d| &d.id == active) {
            cfg.active_device_id = cfg.devices.first().map(|d| d.id.clone());
        }
    }
}

/// Config dari UI tidak membawa key mentah yang gagal didekripsi (field itu
/// tidak dikirim ke UI). Bawa dari config di memori supaya menyimpan
/// pengaturan lain tidak menghapus key lama.
pub fn carry_unreadable_secrets(old: &AppConfig, new: &mut AppConfig) {
    for d in new.devices.iter_mut() {
        if !d.local_key.trim().is_empty() {
            continue;
        }
        if let Some(o) = old.devices.iter().find(|o| o.id == d.id) {
            d.stored_key = o.stored_key.clone();
            d.key_error = o.key_error.clone();
        }
    }
    if let (Some(n), Some(o)) = (new.cloud.as_mut(), old.cloud.as_ref()) {
        if n.access_secret.trim().is_empty() {
            n.stored_secret = o.stored_secret.clone();
        }
    }
}

pub fn save_config(cfg: &AppConfig) -> std::io::Result<()> {
    let dir = config_dir();
    fs::create_dir_all(&dir)?;

    let mut to_write = cfg.clone();
    to_write.devices.retain(|d| d.id != MOCK_DEVICE_ID);
    if to_write.active_device_id.as_deref() == Some(MOCK_DEVICE_ID) {
        to_write.active_device_id = to_write.devices.first().map(|d| d.id.clone());
    }
    for d in to_write.devices.iter_mut() {
        d.key_error = None;
        d.local_key = match (&d.stored_key, d.local_key.is_empty()) {
            // Key lama gagal dibaca dan belum diganti user: tulis ulang apa adanya.
            (Some(raw), true) => raw.clone(),
            _ => dpapi::protect(&d.local_key),
        };
    }
    if let Some(c) = to_write.cloud.as_mut() {
        c.access_secret = match (&c.stored_secret, c.access_secret.is_empty()) {
            (Some(raw), true) => raw.clone(),
            _ => dpapi::protect(&c.access_secret),
        };
    }

    let json = serde_json::to_string_pretty(&to_write)?;
    // Tulis ke file sementara lalu rename, supaya config tidak korup kalau
    // laptop mati/sleep tepat saat menyimpan.
    let tmp = config_path().with_extension("json.tmp");
    fs::write(&tmp, json)?;
    fs::rename(tmp, config_path())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dev(id: &str, device_id: &str, key: &str) -> TuyaDevice {
        TuyaDevice { id: id.into(), device_id: device_id.into(), local_key: key.into(), ..Default::default() }
    }

    #[test]
    fn plain_prefix_is_read() {
        let mut cfg = AppConfig { devices: vec![dev("a", "x", "plain:0123456789abcdef")], ..Default::default() };
        decode_secrets(&mut cfg);
        assert_eq!(cfg.devices[0].local_key, "0123456789abcdef");
        assert!(cfg.devices[0].key_error.is_none());
    }

    #[cfg(not(windows))]
    #[test]
    fn unreadable_dpapi_key_gives_error_and_is_preserved() {
        let mut cfg = AppConfig { devices: vec![dev("a", "x", "dpapi:QUJD")], ..Default::default() };
        decode_secrets(&mut cfg);
        let d = &cfg.devices[0];
        assert!(d.local_key.is_empty());
        assert!(d.key_error.is_some());
        assert_eq!(d.stored_key.as_deref(), Some("dpapi:QUJD"));
    }

    #[test]
    fn duplicates_and_mock_are_dropped() {
        let mut cfg = AppConfig {
            devices: vec![dev("a", "x", ""), dev("b", " x ", ""), dev(MOCK_DEVICE_ID, "m", ""), dev("c", "y", "")],
            active_device_id: Some("b".into()),
            ..Default::default()
        };
        migrate(&mut cfg);
        let ids: Vec<_> = cfg.devices.iter().map(|d| d.id.as_str()).collect();
        assert_eq!(ids, vec!["a", "c"]);
        assert_eq!(cfg.active_device_id.as_deref(), Some("a"));
    }

    #[test]
    fn old_config_without_new_fields_still_parses() {
        let raw = r#"{"devices":[{"id":"1","name":"P","device_id":"d","local_key":"plain:k","ip":"1.2.3.4"}],"cloud":{"access_id":"a","access_secret":"plain:s","region":"sg"}}"#;
        let cfg: AppConfig = serde_json::from_str(raw).unwrap();
        assert_eq!(cfg.devices[0].protocol_version, "3.3");
        assert_eq!(cfg.cooldown_secs, 60);
    }

    #[test]
    fn saving_from_ui_keeps_unreadable_key() {
        let mut old = AppConfig::default();
        old.devices.push(TuyaDevice {
            id: "1".into(),
            device_id: "d".into(),
            stored_key: Some("dpapi:QUJD".into()),
            key_error: Some("DPAPI gagal".into()),
            ..Default::default()
        });
        // Bentuk config setelah bolak-balik lewat UI (JSON).
        let json = serde_json::to_string(&old).unwrap();
        let mut from_ui: AppConfig = serde_json::from_str(&json).unwrap();
        assert!(from_ui.devices[0].stored_key.is_none());
        carry_unreadable_secrets(&old, &mut from_ui);
        assert_eq!(from_ui.devices[0].stored_key.as_deref(), Some("dpapi:QUJD"));
        assert!(from_ui.devices[0].key_error.is_some());
    }

}
