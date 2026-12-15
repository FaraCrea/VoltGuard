//! Auto-scan device Tuya di jaringan lokal lewat broadcast UDP.
//!
//! Device Tuya memancarkan frame 55AA tiap ~5 detik:
//! - port 6666: JSON polos (firmware lama v3.1)
//! - port 6667: JSON terenkripsi AES-ECB (v3.2–v3.4)
//!
//! Kunci broadcast 6667 = MD5("yGAdlopoPVldABfn"), sama untuk semua device
//! (bukan local_key). Versi lama memakai string itu langsung sebagai kunci
//! dan memotong frame di offset yang salah, jadi scan selalu kosong.

use super::frame::FrameReader;
use aes::Aes128;
use ecb::cipher::{BlockDecryptMut, KeyInit};
use serde::Serialize;
use std::net::UdpSocket;
use std::time::{Duration, Instant};

type EcbDec = ecb::Decryptor<Aes128>;

/// MD5("yGAdlopoPVldABfn") = 6c1ec8e2bb9bb59ab50b0daf649b410a
const UDP_KEY: [u8; 16] = [
    0x6c, 0x1e, 0xc8, 0xe2, 0xbb, 0x9b, 0xb5, 0x9a, 0xb5, 0x0b, 0x0d, 0xaf, 0x64, 0x9b, 0x41, 0x0a,
];

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct DiscoveredDevice {
    pub ip: String,
    pub gw_id: String,
    pub version: String,
    pub product_key: String,
}

fn decrypt(data: &[u8]) -> Option<Vec<u8>> {
    EcbDec::new((&UDP_KEY).into())
        .decrypt_padded_vec_mut::<aes::cipher::block_padding::Pkcs7>(data)
        .ok()
}

/// Ubah satu datagram broadcast jadi `DiscoveredDevice`.
pub fn parse_broadcast(raw: &[u8]) -> Option<DiscoveredDevice> {
    let mut reader = FrameReader::new();
    reader.push(raw);
    let body = match reader.next_frame() {
        Some(Ok(f)) => f.body,
        // Bukan frame 55AA: anggap payload mentah.
        _ => raw.to_vec(),
    };
    let json_bytes = if body.first() == Some(&b'{') { body } else { decrypt(&body)? };
    let v: serde_json::Value = serde_json::from_slice(&json_bytes).ok()?;
    let gw_id = v.get("gwId").or_else(|| v.get("devId"))?.as_str()?.to_string();
    Some(DiscoveredDevice {
        ip: v.get("ip")?.as_str()?.to_string(),
        gw_id,
        version: v.get("version").and_then(|x| x.as_str()).unwrap_or("3.3").to_string(),
        product_key: v.get("productKey").and_then(|x| x.as_str()).unwrap_or_default().to_string(),
    })
}

fn open_sockets() -> Vec<UdpSocket> {
    [6666u16, 6667]
        .into_iter()
        .filter_map(|port| {
            let sock = UdpSocket::bind(("0.0.0.0", port))
                .map_err(|e| log::warn!("tidak bisa listen UDP {port}: {e}"))
                .ok()?;
            sock.set_read_timeout(Some(Duration::from_millis(200))).ok()?;
            Some(sock)
        })
        .collect()
}

/// Dengarkan broadcast selama `duration`. Kalau `stop_at` diisi, berhenti
/// begitu device dengan gwId itu terdengar.
fn listen(duration: Duration, stop_at: Option<&str>) -> Vec<DiscoveredDevice> {
    let sockets = open_sockets();
    let mut found: Vec<DiscoveredDevice> = Vec::new();
    if sockets.is_empty() {
        return found;
    }
    let deadline = Instant::now() + duration;
    let mut buf = [0u8; 2048];

    while Instant::now() < deadline {
        for sock in &sockets {
            let Ok((n, _)) = sock.recv_from(&mut buf) else { continue };
            let Some(dev) = parse_broadcast(&buf[..n]) else { continue };
            if found.iter().any(|d| d.gw_id == dev.gw_id) {
                continue;
            }
            let hit = stop_at == Some(dev.gw_id.as_str());
            found.push(dev);
            if hit {
                return found;
            }
        }
    }
    found
}

/// Scan semua device yang terdengar selama `duration`.
pub fn scan_lan(duration: Duration) -> Vec<DiscoveredDevice> {
    listen(duration, None)
}

/// Cari satu device berdasarkan Device ID (dipakai saat IP device berubah).
pub fn find_device(device_id: &str, timeout: Duration) -> Option<DiscoveredDevice> {
    listen(timeout, Some(device_id)).into_iter().find(|d| d.gw_id == device_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tuya::frame;
    use ecb::cipher::BlockEncryptMut;

    fn encrypt(data: &[u8]) -> Vec<u8> {
        ecb::Encryptor::<Aes128>::new((&UDP_KEY).into())
            .encrypt_padded_vec_mut::<aes::cipher::block_padding::Pkcs7>(data)
    }

    const JSON: &[u8] = br#"{"ip":"192.168.1.11","gwId":"bf1234567890abcdefgh","active":2,"encrypt":true,"productKey":"abc","version":"3.3"}"#;

    #[test]
    fn parses_encrypted_6667_broadcast() {
        let mut payload = 0u32.to_be_bytes().to_vec();
        payload.extend_from_slice(&encrypt(JSON));
        let pkt = frame::encode(0, 0x13, &payload);
        let d = parse_broadcast(&pkt).unwrap();
        assert_eq!(d.ip, "192.168.1.11");
        assert_eq!(d.gw_id, "bf1234567890abcdefgh");
        assert_eq!(d.version, "3.3");
    }

    #[test]
    fn parses_plain_6666_broadcast() {
        let mut payload = 0u32.to_be_bytes().to_vec();
        payload.extend_from_slice(JSON);
        let pkt = frame::encode(0, 0x12, &payload);
        assert_eq!(parse_broadcast(&pkt).unwrap().ip, "192.168.1.11");
    }
}
