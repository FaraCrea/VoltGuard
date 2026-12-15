//! Auto-scan device Tuya di jaringan lokal lewat UDP broadcast discovery.
//! Port 6666 = broadcast polos (device lama), port 6667 = broadcast
//! terenkripsi (device baru) pakai kunci universal Tuya (BUKAN local_key
//! per-device — kunci ini sama untuk semua device, cuma dipakai broadcast
//! discovery, bukan buat kontrol ON/OFF).

use aes::Aes128;
use ecb::cipher::{BlockDecryptMut, KeyInit};
use serde::Serialize;
use std::net::UdpSocket;
use std::time::{Duration, Instant};

type EcbDec = ecb::Decryptor<Aes128>;

const UDP_DISCOVERY_KEY: &[u8; 16] = b"yGAdlopoPVldABfn";

#[derive(Serialize, Clone, Debug)]
pub struct DiscoveredDevice {
    pub ip: String,
    pub gw_id: String,
    pub version: String,
    pub product_key: String,
}

fn try_decrypt_broadcast(data: &[u8]) -> Option<Vec<u8>> {
    let dec = EcbDec::new(UDP_DISCOVERY_KEY.into());
    dec.decrypt_padded_vec_mut::<aes::cipher::block_padding::Pkcs7>(data)
        .ok()
}

fn parse_broadcast(raw: &[u8], encrypted: bool) -> Option<DiscoveredDevice> {
    let json_bytes = if encrypted {
        // 16 byte pertama biasanya header, sisanya payload AES-ECB.
        let payload = if raw.len() > 16 { &raw[16..] } else { raw };
        try_decrypt_broadcast(payload)?
    } else {
        raw.to_vec()
    };
    let v: serde_json::Value = serde_json::from_slice(&json_bytes).ok()?;
    Some(DiscoveredDevice {
        ip: v.get("ip")?.as_str()?.to_string(),
        gw_id: v.get("gwId")?.as_str().unwrap_or_default().to_string(),
        version: v.get("version")?.as_str().unwrap_or("3.3").to_string(),
        product_key: v.get("productKey").and_then(|x| x.as_str()).unwrap_or_default().to_string(),
    })
}

/// Dengarkan broadcast selama `duration`, kembalikan semua device yang kedengaran.
pub fn scan_lan(duration: Duration) -> Vec<DiscoveredDevice> {
    let mut found = Vec::new();

    let sockets: Vec<(UdpSocket, bool)> = [(6666u16, false), (6667u16, true)]
        .into_iter()
        .filter_map(|(port, encrypted)| {
            let sock = UdpSocket::bind(("0.0.0.0", port)).ok()?;
            sock.set_read_timeout(Some(Duration::from_millis(300))).ok()?;
            Some((sock, encrypted))
        })
        .collect();

    let deadline = Instant::now() + duration;
    let mut buf = [0u8; 2048];

    while Instant::now() < deadline {
        for (sock, encrypted) in &sockets {
            if let Ok((n, _addr)) = sock.recv_from(&mut buf) {
                if let Some(dev) = parse_broadcast(&buf[..n], *encrypted) {
                    if !found.iter().any(|d: &DiscoveredDevice| d.gw_id == dev.gw_id) {
                        found.push(dev);
                    }
                }
            }
        }
    }

    found
}
