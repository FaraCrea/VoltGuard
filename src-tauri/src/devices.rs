use crate::config::TuyaDevice;
use crate::tuya::{cloud::CloudClient, lan::LanDevice};

/// Coba LAN dulu (prioritas, ~latensi puluhan ms), fallback ke Cloud kalau
/// LAN gagal/timeout atau versi protokolnya belum didukung modul LAN.
pub async fn set_switch(
    device: &TuyaDevice,
    value: bool,
    cloud: Option<(String, String, String)>, // (access_id, access_secret, region)
) -> Result<String, String> {
    let lan_dev = LanDevice::new(&device.device_id, &device.local_key, &device.ip, &device.protocol_version);
    let lan_result = tokio::task::spawn_blocking(move || lan_dev.set_dps_bool(1, value))
        .await
        .map_err(|e| e.to_string());

    match lan_result {
        Ok(Ok(_)) => return Ok("lan".to_string()),
        Ok(Err(e)) => log::warn!("LAN control gagal untuk {}: {e}", device.name),
        Err(e) => log::warn!("LAN task gagal untuk {}: {e}", device.name),
    }

    if let Some((access_id, access_secret, region)) = cloud {
        let dps_code = if device.kind == "lamp" { "switch_led" } else { "switch_1" };
        let mut client = CloudClient::new(&access_id, &access_secret, &region);
        client
            .set_switch(&device.device_id, dps_code, value)
            .await
            .map_err(|e| format!("LAN gagal & Cloud juga gagal: {e}"))?;
        return Ok("cloud".to_string());
    }

    Err("LAN gagal dan Cloud fallback belum dikonfigurasi".to_string())
}
