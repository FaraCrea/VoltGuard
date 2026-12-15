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
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct CloudConfig {
    pub access_id: String,
    pub access_secret: String,
    pub region: String, // "cn" | "us" | "eu" | "in"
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

    pub fn unprotect(stored: &str) -> String {
        if let Some(plain) = stored.strip_prefix("plain:") {
            return plain.to_string();
        }
        let Some(b64) = stored.strip_prefix("dpapi:") else {
            return stored.to_string();
        };
        let Ok(bytes) = STANDARD.decode(b64) else {
            return String::new();
        };
        unsafe {
            let mut input = CRYPT_INTEGER_BLOB {
                cbData: bytes.len() as u32,
                pbData: bytes.as_ptr() as *mut u8,
            };
            let mut output = CRYPT_INTEGER_BLOB::default();
            let ok = CryptUnprotectData(&mut input, None, None, None, None, 0, &mut output);
            if ok.is_err() {
                return String::new();
            }
            let out_bytes =
                std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
            let _ = LocalFree(Some(HLOCAL(output.pbData as *mut core::ffi::c_void)));
            String::from_utf8_lossy(&out_bytes).to_string()
        }
    }
}

#[cfg(not(windows))]
mod dpapi {
    pub fn protect(plaintext: &str) -> String {
        format!("plain:{plaintext}")
    }
    pub fn unprotect(stored: &str) -> String {
        stored.strip_prefix("plain:").unwrap_or(stored).to_string()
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
    for d in cfg.devices.iter_mut() {
        d.local_key = dpapi::unprotect(&d.local_key);
    }
    if let Some(c) = cfg.cloud.as_mut() {
        c.access_secret = dpapi::unprotect(&c.access_secret);
    }
    cfg
}

pub fn save_config(cfg: &AppConfig) -> std::io::Result<()> {
    let dir = config_dir();
    fs::create_dir_all(&dir)?;

    let mut to_write = cfg.clone();
    for d in to_write.devices.iter_mut() {
        d.local_key = dpapi::protect(&d.local_key);
    }
    if let Some(c) = to_write.cloud.as_mut() {
        c.access_secret = dpapi::protect(&c.access_secret);
    }

    let json = serde_json::to_string_pretty(&to_write)?;
    // Tulis ke file sementara lalu rename, supaya config tidak korup kalau
    // laptop mati/sleep tepat saat menyimpan.
    let tmp = config_path().with_extension("json.tmp");
    fs::write(&tmp, json)?;
    fs::rename(tmp, config_path())
}
