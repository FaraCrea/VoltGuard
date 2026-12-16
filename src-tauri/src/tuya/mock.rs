//! Plug Tuya v3.3 palsu untuk tes dan mode `--mock-tuya`.
//!
//! Meniru perilaku plug asli yang terekam lewat proxy: CONTROL (cmd 7)
//! dibalas frame STATUS (cmd 8) dengan **seq 0**, retcode 0, header "3.3"
//! + 12 byte nol, lalu payload AES-ECB. Variasi lain (ack kosong saja, ack lalu
//! status, heartbeat diselipkan) bisa dipilih lewat [`StatusStyle`].

use super::frame::{
    self, FrameReader, CMD_CONTROL, CMD_CONTROL_NEW, CMD_DP_QUERY, CMD_HEART_BEAT, CMD_STATUS,
};
use super::lan::{aes_ecb_decrypt, aes_ecb_encrypt};
use serde_json::{json, Map, Value};
use std::io::{ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug)]
#[cfg_attr(not(test), allow(dead_code))]
pub enum StatusStyle {
    /// Perilaku plug asli: hanya STATUS cmd 8 seq 0.
    StatusSeq0,
    /// Ack cmd 7 kosong saja (state harus diverifikasi lewat DP_QUERY).
    AckOnly,
    /// Ack cmd 7 kosong lalu STATUS cmd 8.
    AckThenStatus,
    /// Heartbeat cmd 9 diselipkan sebelum STATUS cmd 8.
    HeartbeatThenStatus,
}

#[derive(Clone, Copy, Debug)]
pub struct MockOptions {
    pub style: StatusStyle,
    /// Kirim tiap frame dalam dua potongan TCP.
    pub split_writes: bool,
}

impl Default for MockOptions {
    fn default() -> Self {
        Self { style: StatusStyle::StatusSeq0, split_writes: true }
    }
}

struct Shared {
    device_id: String,
    key: [u8; 16],
    opts: MockOptions,
    state: Mutex<Map<String, Value>>,
    stop: AtomicBool,
    /// Per koneksi: (waktu request pertama diterima, waktu balasan terakhir dikirim).
    windows: Mutex<Vec<(Instant, Instant)>>,
    connections: AtomicUsize,
}

pub struct MockPlug {
    port: u16,
    shared: Arc<Shared>,
}

#[cfg_attr(not(test), allow(dead_code))]
impl MockPlug {
    pub fn spawn(bind: &str, device_id: &str, key: [u8; 16], opts: MockOptions) -> std::io::Result<Self> {
        let listener = TcpListener::bind(bind)?;
        listener.set_nonblocking(true)?;
        let port = listener.local_addr()?.port();
        let mut initial = Map::new();
        initial.insert("1".into(), Value::Bool(false));
        initial.insert("19".into(), Value::from(0));
        let shared = Arc::new(Shared {
            device_id: device_id.to_string(),
            key,
            opts,
            state: Mutex::new(initial),
            stop: AtomicBool::new(false),
            windows: Mutex::new(Vec::new()),
            connections: AtomicUsize::new(0),
        });
        let s = shared.clone();
        std::thread::spawn(move || {
            while !s.stop.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let s2 = s.clone();
                        std::thread::spawn(move || serve(stream, s2));
                    }
                    Err(e) if e.kind() == ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(10)),
                    Err(_) => std::thread::sleep(Duration::from_millis(50)),
                }
            }
        });
        Ok(Self { port, shared })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn state_of(&self, dps: &str) -> Option<Value> {
        self.shared.state.lock().unwrap().get(dps).cloned()
    }

    /// Jumlah koneksi terbanyak yang sedang memproses perintah pada saat yang
    /// sama (dihitung dari jendela request→balasan tiap koneksi).
    pub fn max_concurrent(&self) -> usize {
        let w = self.shared.windows.lock().unwrap().clone();
        w.iter()
            .map(|(a, b)| w.iter().filter(|(c, d)| c <= b && a <= d).count())
            .max()
            .unwrap_or(0)
    }

    /// Total koneksi TCP yang pernah diterima.
    pub fn connections(&self) -> usize {
        self.shared.connections.load(Ordering::Relaxed)
    }
}

impl Drop for MockPlug {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
    }
}

fn reply_frame(seq: u32, cmd: u32, json_body: Option<&Value>, with_header: bool, key: &[u8; 16]) -> Vec<u8> {
    let mut payload = 0u32.to_be_bytes().to_vec();
    if let Some(v) = json_body {
        if with_header {
            // Seperti plug asli: 12 byte setelah "3.3" berisi nomor urut, bukan nol.
            let mut h = frame::version_header("3.3");
            h[9..11].copy_from_slice(&[0xb2, 0xe9]);
            h[11..15].copy_from_slice(&seq.max(1).to_be_bytes());
            payload.extend_from_slice(&h);
        }
        payload.extend_from_slice(&aes_ecb_encrypt(key, v.to_string().as_bytes()));
    }
    frame::encode(seq, cmd, &payload)
}

fn send(stream: &mut TcpStream, data: &[u8], split: bool, window: &mut Window) -> std::io::Result<()> {
    // Dicatat SEBELUM menulis: klien baru bisa lanjut setelah menerima ini.
    window.touch();
    if split && data.len() > 12 {
        stream.write_all(&data[..10])?;
        stream.flush()?;
        std::thread::sleep(Duration::from_millis(5));
        stream.write_all(&data[10..])
    } else {
        stream.write_all(data)
    }
}

/// Jendela request→balasan satu koneksi, langsung tercatat di `Shared`.
struct Window {
    shared: Arc<Shared>,
    idx: Option<usize>,
}

impl Window {
    fn start(&mut self) {
        if self.idx.is_none() {
            let now = Instant::now();
            let mut w = self.shared.windows.lock().unwrap();
            w.push((now, now));
            self.idx = Some(w.len() - 1);
        }
    }
    fn touch(&mut self) {
        if let Some(i) = self.idx {
            self.shared.windows.lock().unwrap()[i].1 = Instant::now();
        }
    }
}

fn now_t() -> i64 {
    chrono::Utc::now().timestamp()
}

fn serve(mut stream: TcpStream, s: Arc<Shared>) {
    s.connections.fetch_add(1, Ordering::SeqCst);
    let mut window = Window { shared: s.clone(), idx: None };
    let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
    let mut reader = FrameReader::new();
    let mut buf = [0u8; 2048];
    'conn: while !s.stop.load(Ordering::Relaxed) {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => reader.push(&buf[..n]),
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => continue,
            Err(_) => break,
        }
        while let Some(next) = reader.next_frame() {
            let Ok(req) = next else { continue };
            window.start();
            let plain = if req.body.is_empty() {
                Some(Vec::new())
            } else {
                aes_ecb_decrypt(&s.key, &req.body)
            };
            // Plug asli memutus koneksi kalau payload tidak bisa didekripsi.
            let Some(plain) = plain else { break 'conn };
            let parsed: Value = serde_json::from_slice(&plain).unwrap_or(Value::Null);
            let split = s.opts.split_writes;
            let k = s.key;
            let result = match req.cmd {
                CMD_HEART_BEAT => send(&mut stream, &reply_frame(req.seq, CMD_HEART_BEAT, None, false, &k), split, &mut window),
                CMD_DP_QUERY => {
                    let dps = s.state.lock().unwrap().clone();
                    let body = json!({"devId": s.device_id, "dps": dps});
                    send(&mut stream, &reply_frame(req.seq, CMD_DP_QUERY, Some(&body), false, &k), split, &mut window)
                }
                CMD_CONTROL_NEW => {
                    let dps = s.state.lock().unwrap().clone();
                    let body = json!({"devId": s.device_id, "dps": dps, "t": now_t()});
                    send(&mut stream, &reply_frame(req.seq, CMD_CONTROL_NEW, Some(&body), true, &k), split, &mut window)
                }
                CMD_CONTROL => {
                    let mut changed = Map::new();
                    if let Some(d) = parsed.get("dps").and_then(|d| d.as_object()) {
                        let mut st = s.state.lock().unwrap();
                        for (key, val) in d {
                            st.insert(key.clone(), val.clone());
                            changed.insert(key.clone(), val.clone());
                        }
                    }
                    let status = json!({"devId": s.device_id, "dps": changed, "t": now_t()});
                    let status_frame = reply_frame(0, CMD_STATUS, Some(&status), true, &k);
                    let ack = reply_frame(req.seq, CMD_CONTROL, None, false, &k);
                    let hb = reply_frame(0, CMD_HEART_BEAT, None, false, &k);
                    match s.opts.style {
                        StatusStyle::StatusSeq0 => send(&mut stream, &status_frame, split, &mut window),
                        StatusStyle::AckOnly => send(&mut stream, &ack, split, &mut window),
                        StatusStyle::AckThenStatus => {
                            send(&mut stream, &ack, split, &mut window)
                                .and_then(|_| send(&mut stream, &status_frame, split, &mut window))
                        }
                        StatusStyle::HeartbeatThenStatus => {
                            send(&mut stream, &hb, split, &mut window)
                                .and_then(|_| send(&mut stream, &status_frame, split, &mut window))
                        }
                    }
                }
                _ => Ok(()),
            };
            if result.is_err() {
                break 'conn;
            }
        }
    }
}
