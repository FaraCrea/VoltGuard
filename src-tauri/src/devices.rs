//! Orkestrasi kontrol per device: LAN dulu (cepat, lokal), cari ulang IP
//! kalau device pindah alamat, lalu fallback ke Cloud.

use crate::config::{CloudConfig, TuyaDevice};
use crate::tuya::cloud::CloudClient;
use crate::tuya::discovery;
use crate::tuya::lan::{LanDevice, LanError, LanReply};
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

/// Jalankan operasi LAN; kalau device tidak terjangkau di IP lama, dengarkan
/// broadcast untuk cari IP barunya lalu coba sekali lagi.
async fn lan_with_rediscovery<F>(device: &TuyaDevice, op: F) -> (Result<LanReply, LanError>, Option<String>, Option<String>)
where
    F: Fn(&LanDevice) -> Result<LanReply, LanError> + Send + Sync + Clone + 'static,
{
    let d = device.clone();
    let op1 = op.clone();
    let first = tokio::task::spawn_blocking(move || {
        let lan = LanDevice::new(&d.device_id, &d.local_key, &d.ip, &d.protocol_version)?;
        op1(&lan)
    })
    .await
    .unwrap_or_else(|e| Err(LanError::Protocol(e.to_string())));

    match &first {
        Err(e) if e.is_unreachable() => {}
        _ => return (first, None, None),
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
        let lan = LanDevice::new(&d.device_id, &d.local_key, &ip, &ver)?;
        op(&lan)
    })
    .await
    .unwrap_or_else(|e| Err(LanError::Protocol(e.to_string())));
    (
        second,
        ip_changed.then_some(found.ip),
        ver_changed.then_some(found.version),
    )
}

pub async fn set_switch(device: &TuyaDevice, value: bool, cloud: Option<CloudConfig>) -> Result<Outcome, String> {
    let dps = dps_index(device);
    let (lan, new_ip, new_version) =
        lan_with_rediscovery(device, move |lan| lan.set_dps_bool(dps, value)).await;

    let lan_err = match lan {
        Ok(reply) => {
            let state = reply.dps.get(&dps.to_string()).and_then(|v| v.as_bool()).or(Some(value));
            return Ok(Outcome { via: "lan".into(), latency_ms: Some(reply.latency_ms), state, new_ip, new_version });
        }
        Err(e) => {
            log::warn!("LAN control gagal untuk {}: {e}", device.name);
            e.to_string()
        }
    };

    let Some(cfg) = usable_cloud(&cloud) else {
        return Err(format!("LAN gagal ({lan_err}). Cloud fallback belum diisi."));
    };
    let started = std::time::Instant::now();
    {
        let mut guard = cloud_client(cfg).await;
        let client = guard.as_mut().expect("client cloud");
        client
            .set_switch(&device.device_id, cloud_code(device), value)
            .await
            .map_err(|e| format!("LAN gagal ({lan_err}) & Cloud gagal ({e})"))?;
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
pub async fn query_switch(device: &TuyaDevice, cloud: Option<CloudConfig>) -> Result<Outcome, String> {
    let dps = dps_index(device);
    let (lan, new_ip, new_version) = lan_with_rediscovery(device, |lan| lan.query_status()).await;

    let lan_err = match lan {
        Ok(reply) => {
            let state = reply.dps.get(&dps.to_string()).and_then(|v| v.as_bool());
            return Ok(Outcome { via: "lan".into(), latency_ms: Some(reply.latency_ms), state, new_ip, new_version });
        }
        Err(e) => e.to_string(),
    };

    let Some(cfg) = usable_cloud(&cloud) else {
        return Err(format!("LAN gagal ({lan_err})"));
    };
    let started = std::time::Instant::now();
    let state = {
        let mut guard = cloud_client(cfg).await;
        let client = guard.as_mut().expect("client cloud");
        client
            .get_switch(&device.device_id)
            .await
            .map_err(|e| format!("LAN gagal ({lan_err}) & Cloud gagal ({e})"))?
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
    query_switch(&device, None).await
}
