//! Protokol Tuya LAN v3.3 (TCP 6668, AES-128-ECB pakai local_key).
//!
//! Perilaku device v3.3 yang ditangani di sini (dicocokkan ke log proxy plug
//! asli dan perilaku tinytuya):
//! - CONTROL (cmd 7) dibalas frame STATUS (cmd 8) **dengan seq 0**, atau ack
//!   cmd 7 berpayload kosong, atau keduanya. Semuanya = SUKSES. Seq balasan
//!   tidak dicocokkan ke seq request.
//! - Payload balasan diawali 4 byte retcode lalu header "3.3" + 12 byte nol.
//!   (Versi lama tidak membuang keduanya, jadi ciphertext 83 byte masuk ke
//!   AES, dekripsi gagal, dan setiap CONTROL dilaporkan "LAN gagal".)
//! - Heartbeat (cmd 9) dan frame lain yang tidak relevan dilewati.
//! - Kalau balasan CONTROL tidak berisi DPS yang diminta (atau berisi nilai
//!   lama), state diverifikasi lewat DP_QUERY di koneksi TCP yang sama.
//!   Koneksi baru hanya dibuka kalau plug sudah menutup yang pertama.
//! - Sebagian device ("device22") menolak DP_QUERY dengan "data unvalid";
//!   query diulang lewat CONTROL_NEW (cmd 13) dengan dps null.
//!
//! Satu device hanya dilayani satu perintah pada satu waktu (lihat
//! [`DeviceLock`]); plug Tuya cuma menerima sedikit koneksi TCP sekaligus.
//!
//! v3.4/v3.5 (negosiasi session key HMAC + AES-GCM) belum didukung lewat LAN;
//! device itu otomatis lewat Cloud API.

use super::frame::{
    self, cmd_name, hex, DecodeError, Frame, FrameReader, CMD_CONTROL, CMD_CONTROL_NEW, CMD_DP_QUERY,
    CMD_HEART_BEAT, CMD_STATUS,
};
use aes::Aes128;
use ecb::cipher::{BlockDecryptMut, BlockEncryptMut, KeyInit};
use serde_json::{json, Map, Value};
use std::collections::HashSet;
use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

type EcbEnc = ecb::Encryptor<Aes128>;
type EcbDec = ecb::Decryptor<Aes128>;

pub const PORT: u16 = 6668;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const REPLY_TIMEOUT: Duration = Duration::from_secs(4);
/// Setelah dapat ack kosong, tunggu sebentar siapa tahu STATUS menyusul.
const STATUS_GRACE: Duration = Duration::from_millis(1200);

static SEQ: AtomicU32 = AtomicU32::new(1);
static ACTIVE_CONNECTIONS: AtomicUsize = AtomicUsize::new(0);

/// Jumlah koneksi TCP ke plug yang sedang terbuka (untuk panel Diagnostik).
pub fn active_connections() -> usize {
    ACTIVE_CONNECTIONS.load(Ordering::Relaxed)
}

struct ConnGuard;
impl ConnGuard {
    fn new() -> Self {
        ACTIVE_CONNECTIONS.fetch_add(1, Ordering::Relaxed);
        ConnGuard
    }
}
impl Drop for ConnGuard {
    fn drop(&mut self) {
        ACTIVE_CONNECTIONS.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Kunci per device: loop otomatis, tombol manual dan panel Diagnostik tidak
/// boleh menembak plug yang sama bersamaan.
struct DeviceLock {
    id: String,
}

fn locks() -> &'static (Mutex<HashSet<String>>, Condvar) {
    static LOCKS: OnceLock<(Mutex<HashSet<String>>, Condvar)> = OnceLock::new();
    LOCKS.get_or_init(|| (Mutex::new(HashSet::new()), Condvar::new()))
}

impl DeviceLock {
    fn acquire(id: &str) -> Self {
        let (set, cv) = locks();
        let mut busy = set.lock().unwrap_or_else(|e| e.into_inner());
        while busy.contains(id) {
            busy = cv.wait(busy).unwrap_or_else(|e| e.into_inner());
        }
        busy.insert(id.to_string());
        DeviceLock { id: id.to_string() }
    }
}

impl Drop for DeviceLock {
    fn drop(&mut self) {
        let (set, cv) = locks();
        set.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.id);
        cv.notify_all();
    }
}

/// Catatan langkah demi langkah untuk panel Diagnostik.
pub type Trace = Arc<Mutex<Vec<String>>>;

pub struct LanDevice {
    pub device_id: String,
    pub local_key: [u8; 16],
    pub ip: String,
    pub port: u16,
    pub version: String,
    pub trace: Option<Trace>,
}

#[derive(Debug)]
pub enum LanError {
    UnsupportedVersion(String),
    /// Local key tidak bisa dipakai (panjang salah / gagal dibaca dari config).
    InvalidKey(String),
    /// Port 6668 menolak koneksi (device ada tapi port tertutup / app lain memegang koneksi).
    Refused,
    /// Gagal connect karena alasan jaringan lain (no route, reset, dsb).
    Network(std::io::Error),
    ConnectTimeout,
    /// Tersambung, tapi tidak ada balasan dalam batas waktu.
    ReplyTimeout,
    /// Hanya menerima frame dengan CRC salah.
    BadCrc,
    /// Payload tidak bisa didekripsi dengan local_key ini.
    BadKey,
    /// Device menutup koneksi sebelum membalas apa pun.
    ClosedEarly,
    /// Device membalas dengan pesan error / retcode bukan 0 / state tidak berubah.
    Device(String),
    /// Ada balasan, tapi bukan yang dikenali sebagai jawaban perintah ini.
    Unrecognized(String),
}

impl LanError {
    /// Error yang menandakan device tidak terjangkau di IP itu (bukan salah key),
    /// jadi layak dicoba cari ulang IP-nya lewat scan LAN.
    pub fn is_unreachable(&self) -> bool {
        matches!(self, LanError::Refused | LanError::Network(_) | LanError::ConnectTimeout)
    }

    /// Kode singkat untuk UI/log.
    pub fn code(&self) -> &'static str {
        match self {
            LanError::UnsupportedVersion(_) => "unsupported_version",
            LanError::InvalidKey(_) => "invalid_key",
            LanError::Refused => "connection_refused",
            LanError::Network(_) => "network",
            LanError::ConnectTimeout => "connect_timeout",
            LanError::ReplyTimeout => "reply_timeout",
            LanError::BadCrc => "bad_crc",
            LanError::BadKey => "bad_key",
            LanError::ClosedEarly => "closed_early",
            LanError::Device(_) => "device_error",
            LanError::Unrecognized(_) => "unrecognized_reply",
        }
    }
}

impl std::fmt::Display for LanError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LanError::UnsupportedVersion(v) => {
                write!(f, "versi protokol {v} belum didukung lewat LAN (hanya 3.3)")
            }
            LanError::InvalidKey(s) => write!(f, "Local Key tidak bisa dipakai: {s}"),
            LanError::Refused => write!(
                f,
                "koneksi ditolak di port 6668 (IP salah, atau app lain seperti Smart Life/tinytuya sedang memegang koneksi)"
            ),
            LanError::Network(e) => write!(f, "jaringan gagal: {e}"),
            LanError::ConnectTimeout => write!(f, "tidak bisa tersambung ke plug (timeout connect, cek IP)"),
            LanError::ReplyTimeout => write!(f, "tersambung, tapi plug tidak membalas (timeout balasan)"),
            LanError::BadCrc => write!(f, "balasan rusak (CRC salah)"),
            LanError::BadKey => write!(f, "balasan tidak bisa didekripsi: Local Key salah"),
            LanError::ClosedEarly => write!(f, "plug menutup koneksi sebelum membalas (biasanya Local Key salah)"),
            LanError::Device(s) => write!(f, "plug menolak perintah: {s}"),
            LanError::Unrecognized(s) => write!(f, "balasan tidak dikenali: {s}"),
        }
    }
}

fn connect_error(e: std::io::Error) -> LanError {
    match e.kind() {
        ErrorKind::ConnectionRefused => LanError::Refused,
        ErrorKind::WouldBlock | ErrorKind::TimedOut => LanError::ConnectTimeout,
        _ => LanError::Network(e),
    }
}

fn io_error(e: std::io::Error) -> LanError {
    match e.kind() {
        ErrorKind::WouldBlock | ErrorKind::TimedOut => LanError::ReplyTimeout,
        _ => LanError::Network(e),
    }
}

/// Hasil satu perintah: DPS yang dilaporkan device (kalau ada) + latensi.
#[derive(Debug, Default, Clone)]
pub struct LanReply {
    pub dps: Map<String, Value>,
    pub latency_ms: u64,
    /// cmd frame yang dianggap jawaban (0 = hanya ack/tidak ada).
    pub reply_cmd: u32,
    /// `true` kalau state dipastikan lewat DP_QUERY setelah CONTROL.
    pub verified_by_query: bool,
}

pub fn aes_ecb_encrypt(key: &[u8; 16], data: &[u8]) -> Vec<u8> {
    EcbEnc::new(key.into()).encrypt_padded_vec_mut::<aes::cipher::block_padding::Pkcs7>(data)
}

pub fn aes_ecb_decrypt(key: &[u8; 16], data: &[u8]) -> Option<Vec<u8>> {
    EcbDec::new(key.into())
        .decrypt_padded_vec_mut::<aes::cipher::block_padding::Pkcs7>(data)
        .ok()
}

/// Local key untuk log: hanya 2 karakter awal & akhir + panjang.
pub fn mask_key(key: &str) -> String {
    let chars: Vec<char> = key.chars().collect();
    if chars.len() < 4 {
        return format!("({} karakter)", chars.len());
    }
    format!("{}{}…{}{} ({} karakter)", chars[0], chars[1], chars[chars.len() - 2], chars[chars.len() - 1], chars.len())
}

/// Isi frame → JSON. Body kosong = `None` (ack tanpa data).
fn decode_body(key: &[u8; 16], body: &[u8]) -> Result<Option<Value>, LanError> {
    if body.is_empty() {
        return Ok(None);
    }
    // Ciphertext bisa saja diawali byte '{' (1 dari 256), jadi coba dekripsi
    // dulu kalau panjangnya kelipatan 16; JSON polos hanya cadangan.
    let plain = if body.len().is_multiple_of(16) {
        match aes_ecb_decrypt(key, body) {
            Some(p) => p,
            None if body[0] == b'{' => body.to_vec(),
            None => return Err(LanError::BadKey),
        }
    } else {
        // JSON polos atau pesan error polos dari device, mis. "json obj data unvalid".
        body.to_vec()
    };
    if body[0] == b'{' && serde_json::from_slice::<Value>(&plain).is_err() {
        if let Ok(v) = serde_json::from_slice::<Value>(body) {
            return Ok(Some(v));
        }
    }
    match serde_json::from_slice::<Value>(&plain) {
        Ok(v) => Ok(Some(v)),
        Err(_) => {
            let text = String::from_utf8_lossy(&plain).trim().to_string();
            if text.chars().any(|c| c.is_control() && c != '\n') || text.contains('\u{FFFD}') {
                // Dekripsi "berhasil" tapi hasilnya sampah: key salah.
                return Err(LanError::BadKey);
            }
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

/// Satu koneksi TCP ke plug. CONTROL dan verifikasi DP_QUERY memakai koneksi
/// yang sama, karena sebagian plug menolak koneksi baru tepat setelah koneksi
/// sebelumnya ditutup.
struct Session {
    stream: TcpStream,
    reader: FrameReader,
    alive: bool,
    _conn: ConnGuard,
}

/// Jeda sebelum membuka koneksi kedua kalau koneksi pertama sudah ditutup plug.
const RECONNECT_DELAY: Duration = Duration::from_millis(400);

/// Status pembacaan satu sesi perintah.
#[derive(Default)]
struct ReadState {
    acked: bool,
    seen: Vec<u32>,
    bad_crc: u32,
}

impl LanDevice {
    pub fn new(device_id: &str, local_key: &str, ip: &str, version: &str) -> Result<Self, LanError> {
        let k = local_key.trim();
        if k.is_empty() {
            return Err(LanError::InvalidKey("kosong (isi ulang atau impor ulang dari Cloud)".into()));
        }
        let bytes = k.as_bytes();
        if bytes.len() != 16 {
            return Err(LanError::InvalidKey(format!("harus 16 karakter, terbaca {}", bytes.len())));
        }
        let mut key = [0u8; 16];
        key.copy_from_slice(bytes);
        // "ip:port" diterima (dipakai plug simulasi); default port 6668.
        let ip = ip.trim();
        let (host, port) = match ip.rsplit_once(':') {
            Some((h, p)) if !h.contains(':') => (h, p.parse().unwrap_or(PORT)),
            _ => (ip, PORT),
        };
        Ok(Self {
            device_id: device_id.trim().to_string(),
            local_key: key,
            ip: host.to_string(),
            port,
            version: version.trim().to_string(),
            trace: None,
        })
    }

    pub fn with_trace(mut self, trace: Trace) -> Self {
        self.trace = Some(trace);
        self
    }

    fn step(&self, msg: String) {
        tracing::debug!(target: "voltguard::tuya", ip = %self.ip, "{msg}");
        if let Some(t) = &self.trace {
            t.lock().unwrap_or_else(|e| e.into_inner()).push(msg);
        }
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
            .to_socket_addrs()
            .map_err(LanError::Network)?
            .next()
            .ok_or_else(|| {
                LanError::Network(std::io::Error::new(ErrorKind::InvalidInput, format!("IP tidak valid: {}", self.ip)))
            })
    }

    fn build(&self, cmd: u32, payload: &Value) -> (u32, Vec<u8>) {
        let mut body = Vec::new();
        // v3.3: header versi untuk semua perintah kecuali query & heartbeat.
        if cmd != CMD_DP_QUERY && cmd != CMD_HEART_BEAT {
            body.extend_from_slice(&frame::version_header("3.3"));
        }
        body.extend_from_slice(&aes_ecb_encrypt(&self.local_key, payload.to_string().as_bytes()));
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        (seq, frame::encode(seq, cmd, &body))
    }

    /// Tes TCP saja: connect ke ip:6668 lalu tutup. Mengembalikan latensi.
    pub fn tcp_probe(&self) -> Result<u64, LanError> {
        let _lock = DeviceLock::acquire(&self.device_id);
        let started = Instant::now();
        let addr = self.addr()?;
        self.step(format!("Connect ke {addr}…"));
        let _conn = ConnGuard::new();
        match TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT).map_err(connect_error) {
            Ok(s) => {
                let ms = elapsed_ms(started);
                self.step(format!("Tersambung dalam {ms} ms"));
                drop(s);
                Ok(ms)
            }
            Err(e) => {
                self.step(format!("Gagal connect: {e}"));
                Err(e)
            }
        }
    }

    /// Buka koneksi TCP ke plug.
    fn open(&self) -> Result<Session, LanError> {
        self.ensure_supported()?;
        let started = Instant::now();
        let addr = self.addr()?;
        self.step(format!("Connect ke {addr}…"));
        let conn = ConnGuard::new();
        let stream = TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT).map_err(|e| {
            let err = connect_error(e);
            self.step(format!("Gagal connect: {err}"));
            err
        })?;
        self.step(format!("Tersambung ({} ms)", elapsed_ms(started)));
        stream.set_nodelay(true).ok();
        stream.set_write_timeout(Some(CONNECT_TIMEOUT)).map_err(io_error)?;
        Ok(Session { stream, reader: FrameReader::new(), alive: true, _conn: conn })
    }

    /// Kirim satu perintah lalu baca frame sampai dapat jawaban yang relevan.
    fn exchange_on(
        &self,
        sess: &mut Session,
        cmd: u32,
        payload: Value,
        accept: &[u32],
        started: Instant,
    ) -> Result<LanReply, LanError> {
        let (seq, packet) = self.build(cmd, &payload);
        tracing::debug!(
            target: "voltguard::tuya",
            "TX ip={} seq={seq} cmd={cmd}({}) len={} payload={payload} hex={}",
            self.ip,
            cmd_name(cmd),
            packet.len(),
            hex(&packet)
        );
        self.step(format!("Kirim cmd {cmd} ({}) seq {seq}, {} byte", cmd_name(cmd), packet.len()));
        if let Err(e) = sess.stream.write_all(&packet) {
            sess.alive = false;
            self.step(format!("Gagal kirim: {e}"));
            return Err(io_error(e));
        }

        let mut buf = [0u8; 2048];
        let mut deadline = Instant::now() + REPLY_TIMEOUT;
        let mut st = ReadState::default();

        loop {
            while let Some(next) = sess.reader.next_frame() {
                let f = match next {
                    Ok(f) => f,
                    Err(DecodeError::BadCrc(raw)) => {
                        st.bad_crc += 1;
                        tracing::debug!(
                            target: "voltguard::tuya",
                            "RX ip={} DITOLAK: CRC32 tidak cocok, len={} hex={}",
                            self.ip,
                            raw.len(),
                            hex(&raw)
                        );
                        self.step(format!("Terima frame {} byte dengan CRC salah, dilewati", raw.len()));
                        continue;
                    }
                    Err(DecodeError::Malformed(why)) => {
                        tracing::debug!(target: "voltguard::tuya", "RX ip={} DITOLAK: {why}", self.ip);
                        self.step(format!("Data rusak dilewati: {why}"));
                        continue;
                    }
                };
                if let Some(reply) = self.handle_frame(&f, accept, &mut st, started)? {
                    return Ok(reply);
                }
                if st.acked {
                    deadline = deadline.min(Instant::now() + STATUS_GRACE);
                }
            }

            let now = Instant::now();
            if now >= deadline {
                return self.finish_without_answer(&st, started, true);
            }
            sess.stream.set_read_timeout(Some(deadline - now)).map_err(io_error)?;
            match sess.stream.read(&mut buf) {
                Ok(0) => {
                    sess.alive = false;
                    self.step("Plug menutup koneksi".into());
                    return self.finish_without_answer(&st, started, false);
                }
                Ok(n) => sess.reader.push(&buf[..n]),
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => continue,
                Err(e) => {
                    sess.alive = false;
                    self.step(format!("Koneksi putus: {e}"));
                    if st.acked {
                        return self.finish_without_answer(&st, started, false);
                    }
                    return Err(io_error(e));
                }
            }
        }
    }

    fn finish_without_answer(&self, st: &ReadState, started: Instant, timed_out: bool) -> Result<LanReply, LanError> {
        if st.acked {
            self.step("Ack diterima tanpa data status".into());
            return Ok(LanReply { latency_ms: elapsed_ms(started), ..Default::default() });
        }
        if !st.seen.is_empty() {
            let cmds: Vec<String> = st.seen.iter().map(|c| format!("{c} ({})", cmd_name(*c))).collect();
            return Err(LanError::Unrecognized(format!("hanya menerima cmd {}", cmds.join(", "))));
        }
        if st.bad_crc > 0 {
            return Err(LanError::BadCrc);
        }
        if timed_out { Err(LanError::ReplyTimeout) } else { Err(LanError::ClosedEarly) }
    }

    /// `Ok(Some)` = jawaban final, `Ok(None)` = lanjut baca.
    fn handle_frame(
        &self,
        f: &Frame,
        accept: &[u32],
        st: &mut ReadState,
        started: Instant,
    ) -> Result<Option<LanReply>, LanError> {
        let decoded = decode_body(&self.local_key, &f.body);
        let payload_txt = match &decoded {
            Ok(Some(v)) => v.to_string(),
            Ok(None) => "(kosong)".into(),
            Err(e) => format!("(tidak terbaca: {e})"),
        };
        tracing::debug!(
            target: "voltguard::tuya",
            "RX ip={} seq={} cmd={}({}) retcode={:?} len={} crc=ok payload={} hex={}",
            self.ip,
            f.seq,
            f.cmd,
            cmd_name(f.cmd),
            f.retcode,
            f.raw.len(),
            payload_txt,
            hex(&f.raw)
        );
        self.step(format!(
            "Terima cmd {} ({}) seq {}, retcode {}, {} byte: {}",
            f.cmd,
            cmd_name(f.cmd),
            f.seq,
            f.retcode.map(|r| r.to_string()).unwrap_or_else(|| "-".into()),
            f.raw.len(),
            payload_txt
        ));

        if f.cmd == CMD_HEART_BEAT {
            return Ok(None);
        }
        if let Some(rc) = f.retcode {
            if rc != 0 {
                let msg = decoded
                    .ok()
                    .flatten()
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| format!("retcode {rc}"));
                return Err(LanError::Device(msg));
            }
        }
        // STATUS (cmd 8) selalu diterima: itu cara plug v3.3 menjawab CONTROL.
        if !accept.contains(&f.cmd) && f.cmd != CMD_STATUS {
            st.seen.push(f.cmd);
            return Ok(None);
        }
        match decoded? {
            None => {
                st.acked = true;
                Ok(None)
            }
            Some(v) => Ok(Some(LanReply {
                dps: extract_dps(&v),
                latency_ms: elapsed_ms(started),
                reply_cmd: f.cmd,
                verified_by_query: false,
            })),
        }
    }

    fn now_t() -> String {
        chrono::Utc::now().timestamp().to_string()
    }

    fn query_on(&self, sess: &mut Session) -> Result<LanReply, LanError> {
        let started = Instant::now();
        let payload = json!({
            "gwId": self.device_id,
            "devId": self.device_id,
            "uid": self.device_id,
            "t": Self::now_t(),
        });
        match self.exchange_on(sess, CMD_DP_QUERY, payload, &[CMD_DP_QUERY], started) {
            Err(LanError::Device(msg)) if msg.contains("unvalid") => {
                self.step("DP_QUERY ditolak (device22), ulang lewat CONTROL_NEW".into());
                let payload = json!({
                    "devId": self.device_id,
                    "uid": self.device_id,
                    "t": Self::now_t(),
                    "dps": { "1": null },
                });
                if !sess.alive {
                    std::thread::sleep(RECONNECT_DELAY);
                    *sess = self.open()?;
                }
                self.exchange_on(sess, CMD_CONTROL_NEW, payload, &[CMD_CONTROL_NEW], started)
            }
            other => other,
        }
    }

    fn query_unlocked(&self) -> Result<LanReply, LanError> {
        let mut sess = self.open()?;
        self.query_on(&mut sess)
    }

    /// DP_QUERY tambahan di koneksi yang masih terbuka; kegagalannya tidak
    /// membatalkan hasil CONTROL yang sudah terkonfirmasi.
    fn query_on_alive(&self, sess: &mut Session) -> Option<LanReply> {
        if !sess.alive {
            return None;
        }
        match self.query_on(sess) {
            Ok(q) => Some(q),
            Err(e) => {
                self.step(format!("DP_QUERY setelah CONTROL tidak terbaca ({e}), pakai balasan CONTROL"));
                None
            }
        }
    }

    /// Verifikasi lewat koneksi yang sama; kalau plug sudah menutupnya, buka
    /// koneksi baru sekali setelah jeda singkat.
    fn verify_query(&self, sess: Option<&mut Session>) -> Result<LanReply, LanError> {
        if let Some(sess) = sess {
            if sess.alive {
                match self.query_on(sess) {
                    Err(e @ (LanError::ClosedEarly | LanError::Network(_))) => {
                        self.step(format!("Koneksi pertama tidak bisa dipakai lagi ({e}), buka koneksi baru"));
                    }
                    other => return other,
                }
            }
        }
        std::thread::sleep(RECONNECT_DELAY);
        self.query_unlocked()
    }

    /// Baca semua DPS (status ON/OFF, watt kalau device mendukung).
    pub fn query_status(&self) -> Result<LanReply, LanError> {
        let _lock = DeviceLock::acquire(&self.device_id);
        self.query_unlocked()
    }

    /// Set satu DPS boolean (mis. 1 = switch smart plug, 20 = lampu).
    ///
    /// Kalau balasan CONTROL tidak memuat DPS itu (ack kosong) atau balasannya
    /// janggal, state diverifikasi dengan DP_QUERY: state sesuai = sukses.
    pub fn set_dps_bool(&self, dps: u8, value: bool) -> Result<LanReply, LanError> {
        let _lock = DeviceLock::acquire(&self.device_id);
        let started = Instant::now();
        let key = dps.to_string();
        let payload = json!({
            "gwId": self.device_id,
            "devId": self.device_id,
            "uid": self.device_id,
            "t": Self::now_t(),
            "dps": { key.clone(): value },
        });
        let mut sess = self.open()?;
        let control = self.exchange_on(&mut sess, CMD_CONTROL, payload, &[CMD_CONTROL, CMD_STATUS, CMD_CONTROL_NEW], started);
        let on_off = |b: bool| if b { "ON" } else { "OFF" };

        let original_err = match control {
            Ok(reply) => match reply.dps.get(&key).and_then(|v| v.as_bool()) {
                Some(actual) if actual == value => {
                    self.step(format!("Plug melaporkan DPS {key} = {}, cek ulang lewat DP_QUERY…", on_off(actual)));
                    // Selalu baca state terbaru dari plug supaya UI tidak memakai state basi.
                    return Ok(match self.query_on_alive(&mut sess) {
                        Some(q) => match q.dps.get(&key).and_then(|v| v.as_bool()) {
                            Some(now) if now != value => {
                                return Err(LanError::Device(format!(
                                    "DP_QUERY menunjukkan DPS {key} = {} setelah diperintah {}",
                                    on_off(now),
                                    on_off(value)
                                )));
                            }
                            Some(_) => {
                                self.step(format!("Terverifikasi: DPS {key} = {}", on_off(value)));
                                LanReply { dps: q.dps, latency_ms: elapsed_ms(started), reply_cmd: reply.reply_cmd, verified_by_query: true }
                            }
                            None => reply,
                        },
                        None => reply,
                    });
                }
                // Bisa jadi laporan status lama yang terkirim duluan: pastikan dulu.
                Some(actual) => Some(LanError::Device(format!(
                    "DPS {key} tetap {} setelah diperintah {}",
                    on_off(actual),
                    on_off(value)
                ))),
                None => None, // ack tanpa DPS → verifikasi
            },
            // Error yang tidak bisa dibantu verifikasi.
            Err(
                e @ (LanError::UnsupportedVersion(_)
                | LanError::InvalidKey(_)
                | LanError::Refused
                | LanError::Network(_)
                | LanError::ConnectTimeout
                | LanError::BadKey),
            ) => return Err(e),
            Err(e) => Some(e),
        };

        self.step("Verifikasi state lewat DP_QUERY…".into());
        match self.verify_query(Some(&mut sess)) {
            Ok(q) => match q.dps.get(&key).and_then(|v| v.as_bool()) {
                Some(actual) if actual == value => {
                    self.step(format!("Terverifikasi: DPS {key} = {}", on_off(actual)));
                    Ok(LanReply {
                        dps: q.dps,
                        latency_ms: elapsed_ms(started),
                        reply_cmd: q.reply_cmd,
                        verified_by_query: true,
                    })
                }
                Some(actual) => Err(original_err.unwrap_or_else(|| {
                    LanError::Device(format!("DPS {key} tetap {} setelah diperintah {}", on_off(actual), on_off(value)))
                })),
                None => match original_err {
                    Some(e) => Err(e),
                    None => Ok(LanReply { latency_ms: elapsed_ms(started), ..Default::default() }),
                },
            },
            Err(qe) => {
                self.step(format!("Verifikasi gagal: {qe}"));
                match original_err {
                    Some(e) => Err(e),
                    // Ack diterima, verifikasi tidak bisa: anggap sukses (seperti tinytuya).
                    None => Ok(LanReply { latency_ms: elapsed_ms(started), ..Default::default() }),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::mock::{MockOptions, MockPlug, StatusStyle};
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
                let mut h = frame::version_header("3.3");
                h[9..15].copy_from_slice(&[0xb2, 0xe9, 0, 0, 0, 1]);
                payload.extend_from_slice(&h);
            }
            payload.extend_from_slice(&aes_ecb_encrypt(&key(), b));
        }
        frame::encode(0, cmd, &payload)
    }

    /// Plug palsu sekali pakai: membalas satu perintah dengan `replies`.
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

    fn dev(port: u16, id: &str) -> LanDevice {
        let mut d = LanDevice::new(id, KEY, "127.0.0.1", "3.3").unwrap();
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
    fn rejects_bad_local_key() {
        assert!(matches!(LanDevice::new("d", "short", "1.2.3.4", "3.3"), Err(LanError::InvalidKey(_))));
        assert!(matches!(LanDevice::new("d", "", "1.2.3.4", "3.3"), Err(LanError::InvalidKey(_))));
    }

    #[test]
    fn key_is_masked() {
        assert_eq!(mask_key("0123456789abcdef"), "01…ef (16 karakter)");
        assert!(!mask_key("0123456789abcdef").contains("2345"));
    }

    /// Bug lapangan: plug membalas CONTROL hanya dengan STATUS cmd 8 seq 0.
    #[test]
    fn control_ok_when_device_replies_status_only() {
        let (port, h) = fake_plug(vec![device_frame(CMD_STATUS, Some(br#"{"dps":{"1":true},"t":1}"#), true)]);
        let reply = dev(port, "a1").set_dps_bool(1, true).unwrap();
        h.join().unwrap();
        assert_eq!(reply.dps.get("1"), Some(&Value::Bool(true)));
        assert_eq!(reply.reply_cmd, CMD_STATUS);
    }

    #[test]
    fn control_ok_with_empty_ack_then_status() {
        let (port, h) = fake_plug(vec![
            device_frame(CMD_CONTROL, None, true),
            device_frame(CMD_STATUS, Some(br#"{"dps":{"1":false},"t":1}"#), true),
        ]);
        let reply = dev(port, "a2").set_dps_bool(1, false).unwrap();
        h.join().unwrap();
        assert_eq!(reply.dps.get("1"), Some(&Value::Bool(false)));
    }

    #[test]
    fn control_reports_mismatch() {
        let (port, h) = fake_plug(vec![device_frame(CMD_STATUS, Some(br#"{"dps":{"1":false}}"#), true)]);
        let err = dev(port, "a3").set_dps_bool(1, true).unwrap_err();
        h.join().unwrap();
        assert!(matches!(err, LanError::Device(_)));
    }

    #[test]
    fn query_reads_status_without_header() {
        let (port, h) = fake_plug(vec![device_frame(CMD_DP_QUERY, Some(br#"{"dps":{"1":true,"20":2301}}"#), false)]);
        let reply = dev(port, "a4").query_status().unwrap();
        h.join().unwrap();
        assert_eq!(reply.dps.get("1"), Some(&Value::Bool(true)));
    }

    #[test]
    fn wrong_key_gives_bad_key_error() {
        let (port, h) = fake_plug(vec![device_frame(CMD_STATUS, Some(br#"{"dps":{"1":true}}"#), true)]);
        let mut d = dev(port, "a5");
        d.local_key = *b"ffffffffffffffff";
        let err = d.set_dps_bool(1, true).unwrap_err();
        h.join().unwrap();
        assert!(matches!(err, LanError::BadKey), "{err:?}");
    }

    #[test]
    fn refused_is_distinguished() {
        let port = {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        let err = dev(port, "a6").query_status().unwrap_err();
        assert!(matches!(err, LanError::Refused), "{err:?}");
        assert!(err.is_unreachable());
    }

    #[test]
    fn closed_without_reply_is_distinguished() {
        let (port, h) = fake_plug(vec![]);
        let err = dev(port, "a7").query_status().unwrap_err();
        h.join().unwrap();
        assert!(matches!(err, LanError::ClosedEarly | LanError::Network(_)), "{err:?}");
    }

    // ---- Integrasi dengan plug simulasi (perilaku plug asli v3.3) ----

    fn mock(style: StatusStyle) -> MockPlug {
        MockPlug::spawn("127.0.0.1:0", "mockdev", key(), MockOptions { style, split_writes: true }).unwrap()
    }

    fn run_on_off(style: StatusStyle, id: &str) {
        let plug = mock(style);
        let d = dev(plug.port(), id);
        d.set_dps_bool(1, true).unwrap();
        assert_eq!(d.query_status().unwrap().dps.get("1"), Some(&Value::Bool(true)));
        d.set_dps_bool(1, false).unwrap();
        assert_eq!(d.query_status().unwrap().dps.get("1"), Some(&Value::Bool(false)));
        assert_eq!(plug.state_of("1"), Some(Value::Bool(false)));
    }

    #[test]
    fn mock_status_seq0_like_real_plug() {
        run_on_off(StatusStyle::StatusSeq0, "m1");
    }

    #[test]
    fn mock_ack_only_is_verified_by_query() {
        let plug = mock(StatusStyle::AckOnly);
        let d = dev(plug.port(), "m2");
        let r = d.set_dps_bool(1, true).unwrap();
        assert!(r.verified_by_query);
        assert_eq!(r.dps.get("1"), Some(&Value::Bool(true)));
        // CONTROL dan verifikasi lewat satu koneksi TCP yang sama.
        assert_eq!(plug.connections(), 1);
    }

    #[test]
    fn ciphertext_starting_with_brace_is_decrypted() {
        // Cari JSON yang ciphertext-nya kebetulan diawali '{'.
        // Blok AES pertama harus berubah-ubah, jadi "t" ditaruh di depan.
        let (plain, cipher) = (100_000..400_000)
            .map(|t| format!(r#"{{"t":{t},"dps":{{"1":true}}}}"#))
            .map(|p| {
                let c = aes_ecb_encrypt(&key(), p.as_bytes());
                (p, c)
            })
            .find(|(_, c)| c[0] == b'{')
            .unwrap();
        let v = decode_body(&key(), &cipher).unwrap().unwrap();
        assert_eq!(v, serde_json::from_str::<Value>(&plain).unwrap());
    }

    #[test]
    fn verify_reconnects_when_plug_closes_after_ack() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let h = std::thread::spawn(move || {
            // Koneksi 1: ack kosong lalu ditutup.
            let (mut s, _) = listener.accept().unwrap();
            let mut tmp = [0u8; 1024];
            let _ = s.read(&mut tmp).unwrap();
            s.write_all(&device_frame(CMD_CONTROL, None, false)).unwrap();
            drop(s);
            // Koneksi 2: jawab DP_QUERY.
            let (mut s, _) = listener.accept().unwrap();
            let _ = s.read(&mut tmp).unwrap();
            s.write_all(&device_frame(CMD_DP_QUERY, Some(br#"{"dps":{"1":true}}"#), false)).unwrap();
            std::thread::sleep(Duration::from_millis(50));
        });
        let r = dev(port, "rc").set_dps_bool(1, true).unwrap();
        h.join().unwrap();
        assert!(r.verified_by_query);
        assert_eq!(r.dps.get("1"), Some(&Value::Bool(true)));
    }

    #[test]
    fn stale_status_then_query_confirms() {
        // Plug mengirim laporan lama (OFF) dulu, tapi DP_QUERY menunjukkan ON.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let h = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut tmp = [0u8; 1024];
            let _ = s.read(&mut tmp).unwrap();
            s.write_all(&device_frame(CMD_STATUS, Some(br#"{"dps":{"1":false}}"#), true)).unwrap();
            let _ = s.read(&mut tmp).unwrap();
            s.write_all(&device_frame(CMD_DP_QUERY, Some(br#"{"dps":{"1":true}}"#), false)).unwrap();
            std::thread::sleep(Duration::from_millis(50));
        });
        let r = dev(port, "st").set_dps_bool(1, true).unwrap();
        h.join().unwrap();
        assert!(r.verified_by_query);
    }

    #[test]
    fn mock_heartbeat_then_status() {
        run_on_off(StatusStyle::HeartbeatThenStatus, "m3");
    }

    #[test]
    fn mock_ack_then_status() {
        run_on_off(StatusStyle::AckThenStatus, "m4");
    }

    #[test]
    fn trace_records_steps() {
        let plug = mock(StatusStyle::StatusSeq0);
        let trace: Trace = Default::default();
        let d = dev(plug.port(), "m5").with_trace(trace.clone());
        d.set_dps_bool(1, true).unwrap();
        let steps = trace.lock().unwrap().join("\n");
        assert!(steps.contains("Kirim cmd 7 (CONTROL)"), "{steps}");
        assert!(steps.contains("Terima cmd 8 (STATUS) seq 0"), "{steps}");
        assert!(!steps.contains(KEY));
    }

    #[test]
    fn same_device_commands_are_serialized() {
        let plug = mock(StatusStyle::StatusSeq0);
        let port = plug.port();
        let hs: Vec<_> = (0..4)
            .map(|i| std::thread::spawn(move || dev(port, "m6").set_dps_bool(1, i % 2 == 0).map(|_| ())))
            .collect();
        for h in hs {
            h.join().unwrap().unwrap();
        }
        assert!(plug.max_concurrent() <= 1, "koneksi bersamaan: {}", plug.max_concurrent());
    }
}
