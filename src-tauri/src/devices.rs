//! Orkestrasi kontrol per device: LAN dulu (cepat, lokal), cari ulang IP
//! kalau device pindah alamat, lalu fallback ke Cloud.

use crate::config::{CloudConfig, TuyaDevice};
use crate::tuya::cloud::CloudClient;
use crate::tuya::discovery;
use crate::tuya::lan::{LanDevice, LanError, LanReply, Trace};
use serde::Serialize;
use std::sync::OnceLock;
use std::time::Duration;
use tokio::sync::Mutex;

/// Client cloud disimpan supaya token tidak diminta ulang tiap perintah.
static CLOUD: OnceLock<Mutex<Option<CloudClient>>> = OnceLock::new();

/// Ambil client cloud bersama (dibuat ulang kalau kredensial berubah).
async fn cloud_client(cfg: &CloudConfig) -> tokio::sync::MutexGuard<'static, Option<CloudClient>> {
    let lock = CLOUD.get_or_init(|| Mutex::new(None));
    let mut guard = lock.lock().await;
    let reuse = matches!(&*guard, Some(c) if c.same_credentials(&cfg.access_id, &cfg.access_secret, &cfg.region));
    if !reuse {
        *guard = Some(CloudClient::new(&cfg.access_id, &cfg.access_secret, &cfg.region));
    }
    guard
}

#[derive(Debug, Clone, Default)]
pub struct Outcome {
    /// "lan" | "cloud"
    pub via: String,
    pub latency_ms: Option<u64>,
    /// Status switch yang dilaporkan device (kalau ada).
    pub state: Option<bool>,
    /// IP baru kalau device ditemukan pindah alamat lewat scan LAN.
    pub new_ip: Option<String>,
    /// Versi protokol yang terdeteksi dari broadcast (kalau berubah).
    pub new_version: Option<String>,
}

fn dps_index(device: &TuyaDevice) -> u8 {
    if device.dps_switch > 0 {
        device.dps_switch
    } else if device.kind == "lamp" {
        20
    } else {
        1
    }
}

fn cloud_code(device: &TuyaDevice) -> &'static str {
    if device.kind == "lamp" { "switch_led" } else { "switch_1" }
}

fn usable_cloud(cloud: &Option<CloudConfig>) -> Option<&CloudConfig> {
    cloud
        .as_ref()
        .filter(|c| !c.access_id.trim().is_empty() && !c.access_secret.trim().is_empty())
}

/// Buat klien LAN; error jelas kalau Local Key gagal dibaca dari config.
pub fn make_lan(d: &TuyaDevice, ip: &str, version: &str, trace: Option<Trace>) -> Result<LanDevice, LanError> {
    if let Some(e) = &d.key_error {
        return Err(LanError::InvalidKey(e.clone()));
    }
    let lan = LanDevice::new(&d.device_id, &d.local_key, ip, version)?;
    tracing::debug!(
        target: "voltguard::tuya",
        "device \"{}\" ip={ip} v{version} key={}",
        d.name,
        crate::tuya::lan::mask_key(&d.local_key)
    );
    Ok(match trace {
        Some(t) => lan.with_trace(t),
        None => lan,
    })
}

/// Jalankan operasi LAN; kalau device tidak terjangkau di IP lama, dengarkan
/// broadcast untuk cari IP barunya lalu coba sekali lagi.
async fn lan_with_rediscovery<F>(
    device: &TuyaDevice,
    trace: Option<Trace>,
    op: F,
) -> (Result<LanReply, LanError>, Option<String>, Option<String>)
where
    F: Fn(&LanDevice) -> Result<LanReply, LanError> + Send + Sync + Clone + 'static,
{
    let d = device.clone();
    let op1 = op.clone();
    let t1 = trace.clone();
    let first = tokio::task::spawn_blocking(move || {
        let lan = make_lan(&d, &d.ip, &d.protocol_version, t1)?;
        op1(&lan)
    })
    .await
    .unwrap_or_else(|e| Err(LanError::Unrecognized(e.to_string())));

    match &first {
        Err(e) if e.is_unreachable() => {}
        _ => return (first, None, None),
    }

    if device.id == crate::config::MOCK_DEVICE_ID {
        return (first, None, None);
    }
    if let Some(t) = &trace {
        t.lock().unwrap_or_else(|e| e.into_inner()).push("Plug tidak terjangkau, mencari IP baru lewat broadcast (7 detik)…".into());
    }
    let id = device.device_id.clone();
    let found = tokio::task::spawn_blocking(move || discovery::find_device(&id, Duration::from_secs(7)))
        .await
        .ok()
        .flatten();
    let Some(found) = found else { return (first, None, None) };

    let ip_changed = found.ip != device.ip;
    let ver_changed = found.version != device.protocol_version;
    if !ip_changed && !ver_changed {
        return (first, None, None);
    }
    log::info!("{} ditemukan di {} (v{})", device.name, found.ip, found.version);
    let d = device.clone();
    let (ip, ver) = (found.ip.clone(), found.version.clone());
    let second = tokio::task::spawn_blocking(move || {
        let lan = make_lan(&d, &ip, &ver, trace)?;
        op(&lan)
    })
    .await
    .unwrap_or_else(|e| Err(LanError::Unrecognized(e.to_string())));
    (
        second,
        ip_changed.then_some(found.ip),
        ver_changed.then_some(found.version),
    )
}

pub async fn set_switch(
    device: &TuyaDevice,
    value: bool,
    cloud: Option<CloudConfig>,
    trace: Option<Trace>,
) -> Result<Outcome, String> {
    let dps = dps_index(device);
    let (lan, new_ip, new_version) =
        lan_with_rediscovery(device, trace, move |lan| lan.set_dps_bool(dps, value)).await;

    let lan_err = match lan {
        Ok(reply) => {
            if reply.verified_by_query {
                log::info!("{}: balasan CONTROL tanpa DPS, state dipastikan lewat DP_QUERY", device.name);
            }
            let state = reply.dps.get(&dps.to_string()).and_then(|v| v.as_bool()).or(Some(value));
            return Ok(Outcome { via: "lan".into(), latency_ms: Some(reply.latency_ms), state, new_ip, new_version });
        }
        Err(e) => {
            log::warn!("LAN control gagal untuk {} [{}]: {e}", device.name, e.code());
            e.to_string()
        }
    };

    let Some(cfg) = usable_cloud(&cloud) else {
        return Err(format!("LAN: {lan_err}. (Info: Cloud fallback belum diisi, jadi tidak dicoba.)"));
    };
    let started = std::time::Instant::now();
    {
        let mut guard = cloud_client(cfg).await;
        let client = guard.as_mut().expect("client cloud");
        client
            .set_switch(&device.device_id, cloud_code(device), value)
            .await
            .map_err(|e| format!("LAN: {lan_err}. Cloud juga gagal: {e}"))?;
    }
    Ok(Outcome {
        via: "cloud".into(),
        latency_ms: Some(started.elapsed().as_millis() as u64),
        state: Some(value),
        new_ip,
        new_version,
    })
}

/// Baca status switch asli dari device (LAN, lalu Cloud).
pub async fn query_switch(device: &TuyaDevice, cloud: Option<CloudConfig>, trace: Option<Trace>) -> Result<Outcome, String> {
    let dps = dps_index(device);
    let (lan, new_ip, new_version) = lan_with_rediscovery(device, trace, |lan| lan.query_status()).await;

    let lan_err = match lan {
        Ok(reply) => {
            let state = reply.dps.get(&dps.to_string()).and_then(|v| v.as_bool());
            return Ok(Outcome { via: "lan".into(), latency_ms: Some(reply.latency_ms), state, new_ip, new_version });
        }
        Err(e) => e.to_string(),
    };

    let Some(cfg) = usable_cloud(&cloud) else {
        return Err(format!("LAN: {lan_err}"));
    };
    let started = std::time::Instant::now();
    let state = {
        let mut guard = cloud_client(cfg).await;
        let client = guard.as_mut().expect("client cloud");
        client
            .get_switch(&device.device_id)
            .await
            .map_err(|e| format!("LAN: {lan_err}. Cloud juga gagal: {e}"))?
    };
    Ok(Outcome {
        via: "cloud".into(),
        latency_ms: Some(started.elapsed().as_millis() as u64),
        state,
        new_ip,
        new_version,
    })
}

/// Tes langsung dengan parameter dari form (sebelum disimpan).
pub async fn test_device(device: TuyaDevice) -> Result<Outcome, String> {
    query_switch(&device, None, None).await
}

#[derive(Serialize, Clone, Debug)]
pub struct VersionProbe {
    pub version: String,
    pub ok: bool,
    pub detail: String,
}

/// Panel Diagnostik: cek versi protokol mana yang cocok dengan plug ini.
///
/// v3.1 dan v3.3 memakai format DP_QUERY yang sama, jadi query yang berhasil
/// membuktikan key & koneksi untuk keduanya; kontrol LAN hanya untuk 3.3.
/// v3.4/v3.5 belum didukung lewat LAN; versi yang dilaporkan plug sendiri
/// diambil dari broadcast UDP.
pub async fn probe_versions(device: &TuyaDevice, trace: Trace) -> Vec<VersionProbe> {
    let push = |t: &Trace, m: String| t.lock().unwrap_or_else(|e| e.into_inner()).push(m);
    push(&trace, "Mendengarkan broadcast UDP plug (6 detik)…".into());
    let id = device.device_id.clone();
    let broadcast = tokio::task::spawn_blocking(move || discovery::find_device(&id, Duration::from_secs(6)))
        .await
        .ok()
        .flatten();
    let reported = broadcast.as_ref().map(|b| b.version.clone());
    match &broadcast {
        Some(b) => push(&trace, format!("Broadcast: plug di {} melaporkan versi {}", b.ip, b.version)),
        None => push(&trace, "Tidak ada broadcast dari plug ini (wajar kalau beda subnet/VLAN)".into()),
    }

    let d = device.clone();
    let t = trace.clone();
    let ip = broadcast.as_ref().map(|b| b.ip.clone()).unwrap_or_else(|| device.ip.clone());
    let query = tokio::task::spawn_blocking(move || make_lan(&d, &ip, "3.3", Some(t))?.query_status())
        .await
        .unwrap_or_else(|e| Err(LanError::Unrecognized(e.to_string())));

    let mut out = Vec::new();
    for v in ["3.1", "3.3", "3.4", "3.5"] {
        let claimed = reported.as_deref() == Some(v);
        let mark = if claimed { " Plug melaporkan versi ini." } else { "" };
        let probe = match (v, &query) {
            ("3.3", Ok(r)) => VersionProbe {
                version: v.into(),
                ok: true,
                detail: format!("Query & kontrol LAN didukung. DPS: {}.{mark}", serde_json::Value::Object(r.dps.clone())),
            },
            ("3.1", Ok(_)) => VersionProbe {
                version: v.into(),
                ok: claimed,
                detail: format!("Format query sama dengan 3.3 dan berhasil; kontrol LAN v3.1 belum didukung.{mark}"),
            },
            ("3.1" | "3.3", Err(e)) => VersionProbe { version: v.into(), ok: false, detail: format!("{e}.{mark}") },
            _ => VersionProbe {
                version: v.into(),
                ok: false,
                detail: if claimed {
                    format!("Belum didukung lewat LAN; plug ini melaporkan v{v}, jadi kontrol harus lewat Cloud.")
                } else {
                    "Belum didukung lewat LAN (perlu negosiasi session key).".into()
                },
            },
        };
        out.push(probe);
    }
    out
}
