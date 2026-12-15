//! Protokol Tuya LAN v3.3 (TCP 6668, AES-128-ECB pakai local_key).
//!
//! Perilaku device v3.3 yang ditangani di sini (dicocokkan ke log plug asli
//! dan perilaku tinytuya):
//! - CONTROL (cmd 7) bisa dibalas ack kosong cmd 7, frame STATUS cmd 8 berisi
//!   DPS baru, atau keduanya dalam satu/dua `read()`. Cmd 8 dengan retcode 0
//!   = SUKSES. (Versi lama cuma membaca satu `read()` dan tidak membuang
//!   retcode + header "3.3", jadi balasan cmd 8 selalu dianggap error.)
//! - Payload balasan diawali 4 byte retcode lalu header "3.3" + 12 byte nol.
//! - Sebagian device ("device22") menolak DP_QUERY dengan "data unvalid";
//!   query diulang lewat CONTROL_NEW (cmd 13) dengan dps null.
//!
//! v3.4/v3.5 (negosiasi session key HMAC + AES-GCM) belum didukung, device
//! itu otomatis lewat Cloud API.

use super::frame::{
    self, Frame, FrameReader, CMD_CONTROL, CMD_CONTROL_NEW, CMD_DP_QUERY, CMD_HEART_BEAT, CMD_STATUS,
};
use aes::Aes128;
use ecb::cipher::{BlockDecryptMut, BlockEncryptMut, KeyInit};
use serde_json::{json, Map, Value};
use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

type EcbEnc = ecb::Encryptor<Aes128>;
type EcbDec = ecb::Decryptor<Aes128>;

pub const PORT: u16 = 6668;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const REPLY_TIMEOUT: Duration = Duration::from_secs(4);
/// Setelah dapat ack kosong, tunggu sebentar siapa tahu STATUS menyusul.
const STATUS_GRACE: Duration = Duration::from_millis(1200);

static SEQ: AtomicU32 = AtomicU32::new(1);

pub struct LanDevice {
    pub device_id: String,
    pub local_key: [u8; 16],
    pub ip: String,
    pub port: u16,
    pub version: String,
}

#[derive(Debug)]
pub enum LanError {
    UnsupportedVersion(String),
    InvalidKey,
    Io(std::io::Error),
    Timeout,
    Device(String),
    Protocol(String),
}

impl LanError {
    /// Error yang menandakan device tidak terjangkau di IP itu (bukan salah key),
    /// jadi layak dicoba cari ulang IP-nya lewat scan LAN.
    pub fn is_unreachable(&self) -> bool {
        matches!(self, LanError::Io(_) | LanError::Timeout)
    }
}

impl std::fmt::Display for LanError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LanError::UnsupportedVersion(v) => {
                write!(f, "versi protokol {v} belum didukung lewat LAN, pakai Cloud API")
            }
            LanError::InvalidKey => write!(f, "Local Key harus 16 karakter"),
            LanError::Io(e) => write!(f, "koneksi LAN gagal: {e}"),
            LanError::Timeout => write!(f, "device tidak membalas (timeout)"),
            LanError::Device(s) => write!(f, "device menolak perintah: {s}"),
            LanError::Protocol(s) => write!(f, "respons device tidak terbaca: {s}"),
        }
    }
}

impl From<std::io::Error> for LanError {
    fn from(e: std::io::Error) -> Self {
        match e.kind() {
            ErrorKind::WouldBlock | ErrorKind::TimedOut => LanError::Timeout,
            _ => LanError::Io(e),
        }
    }
}

/// Hasil satu perintah: DPS yang dilaporkan device (kalau ada) + latensi.
#[derive(Debug, Default, Clone)]
pub struct LanReply {
    pub dps: Map<String, Value>,
    pub latency_ms: u64,
}

fn aes_ecb_encrypt(key: &[u8; 16], data: &[u8]) -> Vec<u8> {
    EcbEnc::new(key.into()).encrypt_padded_vec_mut::<aes::cipher::block_padding::Pkcs7>(data)
}

fn aes_ecb_decrypt(key: &[u8; 16], data: &[u8]) -> Option<Vec<u8>> {
    EcbDec::new(key.into())
        .decrypt_padded_vec_mut::<aes::cipher::block_padding::Pkcs7>(data)
        .ok()
}

/// Isi frame → JSON. Body kosong = `None` (ack tanpa data).
fn decode_body(key: &[u8; 16], body: &[u8]) -> Result<Option<Value>, LanError> {
    if body.is_empty() {
        return Ok(None);
    }
    let plain = if body[0] == b'{' {
        body.to_vec()
    } else if body.len() % 16 == 0 {
        aes_ecb_decrypt(key, body)
            .ok_or_else(|| LanError::Protocol("dekripsi AES gagal (Local Key salah?)".into()))?
    } else {
        // Pesan error polos dari device, mis. "json obj data unvalid".
        body.to_vec()
    };
    match serde_json::from_slice::<Value>(&plain) {
        Ok(v) => Ok(Some(v)),
        Err(_) => {
            let text = String::from_utf8_lossy(&plain).trim().to_string();
            Err(LanError::Device(if text.is_empty() { "balasan kosong".into() } else { text }))
        }
    }
}

fn extract_dps(v: &Value) -> Map<String, Value> {
    v.get("dps")
        .or_else(|| v.get("data").and_then(|d| d.get("dps")))
        .and_then(|d| d.as_object())
        .cloned()
        .unwrap_or_default()
}

fn elapsed_ms(started: Instant) -> u64 {
    started.elapsed().as_millis() as u64
}

impl LanDevice {
    pub fn new(device_id: &str, local_key: &str, ip: &str, version: &str) -> Result<Self, LanError> {
        let bytes = local_key.trim().as_bytes();
        if bytes.len() != 16 {
            return Err(LanError::InvalidKey);
        }
        let mut key = [0u8; 16];
        key.copy_from_slice(bytes);
        Ok(Self {
            device_id: device_id.trim().to_string(),
            local_key: key,
            ip: ip.trim().to_string(),
            port: PORT,
            version: version.trim().to_string(),
        })
    }

    fn ensure_supported(&self) -> Result<(), LanError> {
        if self.version == "3.3" {
            Ok(())
        } else {
            Err(LanError::UnsupportedVersion(self.version.clone()))
        }
    }

    fn addr(&self) -> Result<SocketAddr, LanError> {
        (self.ip.as_str(), self.port)
            .to_socket_addrs()?
            .next()
            .ok_or_else(|| LanError::Protocol(format!("IP tidak valid: {}", self.ip)))
    }

    fn build(&self, cmd: u32, payload: &Value) -> Vec<u8> {
        let mut body = Vec::new();
        // v3.3: header versi untuk semua perintah kecuali query & heartbeat.
        if cmd != CMD_DP_QUERY && cmd != CMD_HEART_BEAT {
            body.extend_from_slice(&frame::version_header("3.3"));
        }
        body.extend_from_slice(&aes_ecb_encrypt(&self.local_key, payload.to_string().as_bytes()));
        frame::encode(SEQ.fetch_add(1, Ordering::Relaxed), cmd, &body)
    }

    /// Kirim satu perintah lalu baca frame sampai dapat jawaban yang relevan.
    fn exchange(&self, cmd: u32, payload: Value, accept: &[u32]) -> Result<LanReply, LanError> {
        self.ensure_supported()?;
        let started = Instant::now();
        let mut stream = TcpStream::connect_timeout(&self.addr()?, CONNECT_TIMEOUT)?;
        stream.set_nodelay(true).ok();
        stream.set_write_timeout(Some(CONNECT_TIMEOUT))?;
        stream.write_all(&self.build(cmd, &payload))?;

        let mut reader = FrameReader::new();
        let mut buf = [0u8; 2048];
        let mut deadline = started + REPLY_TIMEOUT;
        let mut acked = false;

        loop {
            while let Some(next) = reader.next_frame() {
                let f = match next {
                    Ok(f) => f,
                    Err(e) => {
                        log::warn!("frame rusak dari {} dilewati: {e:?}", self.ip);
                        continue;
                    }
                };
                if let Some(reply) = self.handle_frame(&f, accept, &mut acked, started)? {
                    return Ok(reply);
                }
                if acked {
                    deadline = deadline.min(Instant::now() + STATUS_GRACE);
                }
            }

            let now = Instant::now();
            if now >= deadline {
                return if acked {
                    Ok(LanReply { dps: Map::new(), latency_ms: elapsed_ms(started) })
                } else {
                    Err(LanError::Timeout)
                };
            }
            stream.set_read_timeout(Some(deadline - now))?;
            match stream.read(&mut buf) {
                Ok(0) => {
                    return if acked {
                        Ok(LanReply { dps: Map::new(), latency_ms: elapsed_ms(started) })
                    } else {
                        Err(LanError::Protocol("koneksi ditutup device sebelum membalas".into()))
                    };
                }
                Ok(n) => reader.push(&buf[..n]),
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => continue,
                Err(e) => return Err(e.into()),
            }
        }
    }

    /// `Ok(Some)` = jawaban final, `Ok(None)` = lanjut baca.
    fn handle_frame(
        &self,
        f: &Frame,
        accept: &[u32],
        acked: &mut bool,
        started: Instant,
    ) -> Result<Option<LanReply>, LanError> {
        if f.cmd == CMD_HEART_BEAT {
            return Ok(None);
        }
        if let Some(rc) = f.retcode {
            if rc != 0 {
                let msg = decode_body(&self.local_key, &f.body)
                    .ok()
                    .flatten()
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| format!("retcode {rc}"));
                return Err(LanError::Device(msg));
            }
        }
        // STATUS (cmd 8) selalu diterima: itu cara plug v3.3 menjawab CONTROL.
        if !accept.contains(&f.cmd) && f.cmd != CMD_STATUS {
            log::debug!("frame cmd {} dari {} diabaikan", f.cmd, self.ip);
            return Ok(None);
        }
        match decode_body(&self.local_key, &f.body)? {
            None => {
                *acked = true;
                Ok(None)
            }
            Some(v) => Ok(Some(LanReply { dps: extract_dps(&v), latency_ms: elapsed_ms(started) })),
        }
    }

    fn now_t() -> String {
        chrono::Utc::now().timestamp().to_string()
    }

    /// Baca semua DPS (status ON/OFF, watt kalau device mendukung).
    pub fn query_status(&self) -> Result<LanReply, LanError> {
        let payload = json!({
            "gwId": self.device_id,
            "devId": self.device_id,
            "uid": self.device_id,
            "t": Self::now_t(),
        });
        match self.exchange(CMD_DP_QUERY, payload, &[CMD_DP_QUERY]) {
            Err(LanError::Device(msg)) if msg.contains("unvalid") => {
                let payload = json!({
                    "devId": self.device_id,
                    "uid": self.device_id,
                    "t": Self::now_t(),
                    "dps": { "1": null },
                });
                self.exchange(CMD_CONTROL_NEW, payload, &[CMD_CONTROL_NEW])
            }
            other => other,
        }
    }

    /// Set satu DPS boolean (mis. 1 = switch smart plug, 20 = lampu).
    pub fn set_dps_bool(&self, dps: u8, value: bool) -> Result<LanReply, LanError> {
        let payload = json!({
            "gwId": self.device_id,
            "devId": self.device_id,
            "uid": self.device_id,
            "t": Self::now_t(),
            "dps": { dps.to_string(): value },
        });
        let reply = self.exchange(CMD_CONTROL, payload, &[CMD_CONTROL])?;
        if let Some(actual) = reply.dps.get(&dps.to_string()).and_then(|v| v.as_bool()) {
            if actual != value {
                return Err(LanError::Device(format!(
                    "DPS {dps} tetap {} setelah diperintah {}",
                    if actual { "ON" } else { "OFF" },
                    if value { "ON" } else { "OFF" }
                )));
            }
        }
        Ok(reply)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    const KEY: &str = "0123456789abcdef";

    fn key() -> [u8; 16] {
        let mut k = [0u8; 16];
        k.copy_from_slice(KEY.as_bytes());
        k
    }

    fn device_frame(cmd: u32, json_body: Option<&[u8]>, with_header: bool) -> Vec<u8> {
        let mut payload = 0u32.to_be_bytes().to_vec();
        if let Some(b) = json_body {
            if with_header {
                payload.extend_from_slice(&frame::version_header("3.3"));
            }
            payload.extend_from_slice(&aes_ecb_encrypt(&key(), b));
        }
        frame::encode(0, cmd, &payload)
    }

    /// Plug palsu di localhost yang membalas satu perintah dengan `replies`.
    fn fake_plug(replies: Vec<Vec<u8>>) -> (u16, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let h = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut tmp = [0u8; 1024];
            let _ = s.read(&mut tmp).unwrap();
            for r in replies {
                s.write_all(&r).unwrap();
                std::thread::sleep(Duration::from_millis(30));
            }
        });
        (port, h)
    }

    fn dev(port: u16) -> LanDevice {
        let mut d = LanDevice::new("dev", KEY, "127.0.0.1", "3.3").unwrap();
        d.port = port;
        d
    }

    #[test]
    fn decodes_encrypted_status_body() {
        let cipher = aes_ecb_encrypt(&key(), br#"{"devId":"x","dps":{"1":true,"19":123},"t":1}"#);
        let v = decode_body(&key(), &cipher).unwrap().unwrap();
        assert_eq!(extract_dps(&v).get("1"), Some(&Value::Bool(true)));
    }

    #[test]
    fn plaintext_device_error_is_reported() {
        let err = decode_body(&key(), b"json obj data unvalid").unwrap_err();
        assert!(matches!(err, LanError::Device(m) if m.contains("unvalid")));
    }

    #[test]
    fn rejects_short_local_key() {
        assert!(matches!(LanDevice::new("d", "short", "1.2.3.4", "3.3"), Err(LanError::InvalidKey)));
    }

    /// Bug lapangan: plug membalas CONTROL hanya dengan STATUS cmd 8.
    #[test]
    fn control_ok_when_device_replies_status_only() {
        let (port, h) = fake_plug(vec![device_frame(CMD_STATUS, Some(br#"{"dps":{"1":true},"t":1}"#), true)]);
        let reply = dev(port).set_dps_bool(1, true).unwrap();
        h.join().unwrap();
        assert_eq!(reply.dps.get("1"), Some(&Value::Bool(true)));
    }

    #[test]
    fn control_ok_with_empty_ack_then_status() {
        let (port, h) = fake_plug(vec![
            device_frame(CMD_CONTROL, None, true),
            device_frame(CMD_STATUS, Some(br#"{"dps":{"1":false},"t":1}"#), true),
        ]);
        let reply = dev(port).set_dps_bool(1, false).unwrap();
        h.join().unwrap();
        assert_eq!(reply.dps.get("1"), Some(&Value::Bool(false)));
    }

    #[test]
    fn control_ok_with_empty_ack_only() {
        let (port, h) = fake_plug(vec![device_frame(CMD_CONTROL, None, true)]);
        let reply = dev(port).set_dps_bool(1, true).unwrap();
        h.join().unwrap();
        assert!(reply.dps.is_empty());
    }

    #[test]
    fn control_reports_mismatch() {
        let (port, h) = fake_plug(vec![device_frame(CMD_STATUS, Some(br#"{"dps":{"1":false}}"#), true)]);
        let err = dev(port).set_dps_bool(1, true).unwrap_err();
        h.join().unwrap();
        assert!(matches!(err, LanError::Device(_)));
    }

    #[test]
    fn query_reads_status_without_header() {
        let (port, h) = fake_plug(vec![device_frame(CMD_DP_QUERY, Some(br#"{"dps":{"1":true,"20":2301}}"#), false)]);
        let reply = dev(port).query_status().unwrap();
        h.join().unwrap();
        assert_eq!(reply.dps.get("1"), Some(&Value::Bool(true)));
    }

    #[test]
    fn wrong_key_gives_clear_error() {
        let (port, h) = fake_plug(vec![device_frame(CMD_STATUS, Some(br#"{"dps":{"1":true}}"#), true)]);
        let mut d = dev(port);
        d.local_key = *b"ffffffffffffffff";
        let err = d.set_dps_bool(1, true).unwrap_err();
        h.join().unwrap();
        assert!(matches!(err, LanError::Protocol(_) | LanError::Device(_)));
    }
}
