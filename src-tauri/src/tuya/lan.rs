//! Implementasi protokol Tuya LAN (v3.3) berdasarkan spesifikasi publik yang
//! dipakai proyek open-source seperti tuyapi/tinytuya. BELUM pernah diuji ke
//! device fisik — kemungkinan perlu penyesuaian kecil saat tes pertama ke
//! smart plug nyata (lihat README bagian Troubleshooting LAN).
//!
//! v3.4 dan v3.5 pakai negosiasi session key (HMAC-SHA256 + AES-GCM) yang
//! belum diimplementasikan di sini — device dengan versi itu otomatis
//! fallback ke Cloud API (lihat tuya::cloud).

use aes::Aes128;
use ecb::cipher::{BlockDecryptMut, BlockEncryptMut, KeyInit};
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Duration;

type EcbEnc = ecb::Encryptor<Aes128>;
type EcbDec = ecb::Decryptor<Aes128>;

const PREFIX: u32 = 0x0000_55AA;
const SUFFIX: u32 = 0x0000_AA55;
const CMD_CONTROL: u32 = 7;
const CMD_DP_QUERY: u32 = 10;

pub struct LanDevice {
    pub device_id: String,
    pub local_key: [u8; 16],
    pub ip: String,
    pub version: String,
}

#[derive(Debug)]
pub enum LanError {
    UnsupportedVersion(String),
    Io(std::io::Error),
    Protocol(String),
}

impl std::fmt::Display for LanError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LanError::UnsupportedVersion(v) => {
                write!(f, "versi protokol {v} belum didukung lewat LAN, pakai Cloud API")
            }
            LanError::Io(e) => write!(f, "koneksi LAN gagal: {e}"),
            LanError::Protocol(s) => write!(f, "respons device tidak terbaca: {s}"),
        }
    }
}

impl From<std::io::Error> for LanError {
    fn from(e: std::io::Error) -> Self {
        LanError::Io(e)
    }
}

fn pad_key(local_key: &str) -> [u8; 16] {
    let mut key = [0u8; 16];
    let bytes = local_key.as_bytes();
    let n = bytes.len().min(16);
    key[..n].copy_from_slice(&bytes[..n]);
    key
}

fn aes_ecb_encrypt(key: &[u8; 16], data: &[u8]) -> Vec<u8> {
    let enc = EcbEnc::new(key.into());
    enc.encrypt_padded_vec_mut::<aes::cipher::block_padding::Pkcs7>(data)
}

fn aes_ecb_decrypt(key: &[u8; 16], data: &[u8]) -> Option<Vec<u8>> {
    let dec = EcbDec::new(key.into());
    dec.decrypt_padded_vec_mut::<aes::cipher::block_padding::Pkcs7>(data)
        .ok()
}

fn build_packet(seq: u32, cmd: u32, key: &[u8; 16], json_payload: &Value) -> Vec<u8> {
    let payload_str = json_payload.to_string();
    let mut raw = aes_ecb_encrypt(key, payload_str.as_bytes());

    // Header versi "3.3" + 12 byte nol ditambahkan di depan payload terenkripsi
    // untuk perintah CONTROL (sesuai spek LAN v3.3).
    if cmd == CMD_CONTROL {
        let mut with_header = b"3.3".to_vec();
        with_header.extend_from_slice(&[0u8; 12]);
        with_header.append(&mut raw);
        raw = with_header;
    }

    let length = (raw.len() + 8) as u32; // +4 crc32 +4 suffix
    let mut packet = Vec::with_capacity(16 + raw.len() + 8);
    packet.extend_from_slice(&PREFIX.to_be_bytes());
    packet.extend_from_slice(&seq.to_be_bytes());
    packet.extend_from_slice(&cmd.to_be_bytes());
    packet.extend_from_slice(&length.to_be_bytes());
    packet.extend_from_slice(&raw);

    let crc = crc32fast::hash(&packet);
    packet.extend_from_slice(&crc.to_be_bytes());
    packet.extend_from_slice(&SUFFIX.to_be_bytes());
    packet
}

fn parse_response(buf: &[u8], key: &[u8; 16]) -> Result<Value, LanError> {
    if buf.len() < 16 {
        return Err(LanError::Protocol("paket terlalu pendek".into()));
    }
    let length = u32::from_be_bytes([buf[12], buf[13], buf[14], buf[15]]) as usize;
    let payload_end = 16 + length.saturating_sub(8);
    if payload_end > buf.len() {
        return Err(LanError::Protocol("panjang paket tidak cocok".into()));
    }
    let mut payload = &buf[16..payload_end];

    // Beberapa respons punya 4 byte return-code unencrypted di depan payload.
    if payload.len() > 4 && payload[4] == b'{' {
        payload = &payload[4..];
    }
    // Lewati header versi "3.x" + 12 null kalau ada.
    let payload = if payload.len() > 15 && payload[0] == b'3' && payload[1] == b'.' {
        &payload[15..]
    } else {
        payload
    };

    if payload.is_empty() {
        return Ok(json!({}));
    }

    let decrypted = aes_ecb_decrypt(key, payload)
        .ok_or_else(|| LanError::Protocol("dekripsi AES gagal".into()))?;
    serde_json::from_slice(&decrypted)
        .map_err(|e| LanError::Protocol(format!("JSON tidak valid: {e}")))
}

impl LanDevice {
    pub fn new(device_id: &str, local_key: &str, ip: &str, version: &str) -> Self {
        Self {
            device_id: device_id.to_string(),
            local_key: pad_key(local_key),
            ip: ip.to_string(),
            version: version.to_string(),
        }
    }

    fn ensure_supported(&self) -> Result<(), LanError> {
        if self.version == "3.3" {
            Ok(())
        } else {
            Err(LanError::UnsupportedVersion(self.version.clone()))
        }
    }

    fn send(&self, cmd: u32, payload: Value) -> Result<Value, LanError> {
        self.ensure_supported()?;
        let packet = build_packet(1, cmd, &self.local_key, &payload);

        let mut stream = TcpStream::connect((self.ip.as_str(), 6668))?;
        stream.set_read_timeout(Some(Duration::from_secs(3)))?;
        stream.set_write_timeout(Some(Duration::from_secs(3)))?;
        stream.write_all(&packet)?;

        let mut buf = [0u8; 2048];
        let n = stream.read(&mut buf)?;
        parse_response(&buf[..n], &self.local_key)
    }

    /// Baca semua DPS (termasuk status ON/OFF & watt kalau device-nya mendukung).
    pub fn query_status(&self) -> Result<Value, LanError> {
        let payload = json!({ "gwId": self.device_id, "devId": self.device_id });
        self.send(CMD_DP_QUERY, payload)
    }

    /// Set satu DPS boolean, mis. dps=1 untuk switch utama smart plug, dps=20 untuk lampu.
    pub fn set_dps_bool(&self, dps: u8, value: bool) -> Result<Value, LanError> {
        let payload = json!({
            "gwId": self.device_id,
            "devId": self.device_id,
            "uid": self.device_id,
            "t": chrono::Utc::now().timestamp().to_string(),
            "dps": { dps.to_string(): value },
        });
        self.send(CMD_CONTROL, payload)
    }
}
