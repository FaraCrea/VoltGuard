//! Log aplikasi: file bergulir di `%APPDATA%\VoltGuard\logs\voltguard.log`
//! (5 file × 2 MB) + buffer di memori yang di-stream ke panel Diagnostik.
//!
//! Level default: `info` untuk semua, `debug` untuk VoltGuard (termasuk log
//! protokol Tuya: hex frame penuh + payload terdekripsi). Bisa diubah lewat
//! env `VOLTGUARD_LOG`, mis. `VOLTGUARD_LOG=trace`.
//!
//! Local key TIDAK pernah ditulis ke log; modul LAN hanya mencatat frame
//! (yang terenkripsi) dan payload hasil dekripsi.

use serde::Serialize;
use std::cell::Cell;
use std::collections::VecDeque;
use crate::log_rotate::{SizeRotatingWriter, LOG_FILE};
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use tauri::{AppHandle, Emitter};
use tracing::field::{Field, Visit};
use tracing::{Event, Level, Subscriber};
use tracing_subscriber::layer::{Context, SubscriberExt};
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{EnvFilter, Layer};

pub const LOG_EVENT: &str = "voltguard-log";
const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_FILES: usize = 5;
const UI_BUFFER: usize = 2000;

static APP: OnceLock<AppHandle> = OnceLock::new();
static BUFFER: OnceLock<Mutex<VecDeque<UiLog>>> = OnceLock::new();
static GUARD: OnceLock<tracing_appender::non_blocking::WorkerGuard> = OnceLock::new();
static DIR: OnceLock<PathBuf> = OnceLock::new();

thread_local! {
    /// Cegah rekursi kalau emit ke UI sendiri menghasilkan log.
    static IN_UI_LAYER: Cell<bool> = const { Cell::new(false) };
}

#[derive(Serialize, Clone, Debug)]
pub struct UiLog {
    pub time: String,
    pub level: String,
    pub target: String,
    pub message: String,
}

pub fn log_dir() -> PathBuf {
    DIR.get_or_init(|| {
        let mut d = dirs::config_dir().unwrap_or_else(std::env::temp_dir);
        d.push("VoltGuard");
        d.push("logs");
        d
    })
    .clone()
}

fn buffer() -> &'static Mutex<VecDeque<UiLog>> {
    BUFFER.get_or_init(|| Mutex::new(VecDeque::with_capacity(UI_BUFFER)))
}

#[derive(Default)]
struct MessageVisitor {
    message: String,
    fields: String,
}

impl Visit for MessageVisitor {
    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "message" {
            self.message = value.to_string();
        } else {
            self.fields.push_str(&format!(" {}={}", field.name(), value));
        }
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            self.message = format!("{value:?}");
        } else if !field.name().starts_with("log.") {
            self.fields.push_str(&format!(" {}={:?}", field.name(), value));
        }
    }
}

/// Layer yang menyimpan log ke buffer memori dan mengirimnya ke UI.
struct UiLayer;

impl<S: Subscriber> Layer<S> for UiLayer {
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        if IN_UI_LAYER.with(|f| f.replace(true)) {
            return;
        }
        let meta = event.metadata();
        let mut v = MessageVisitor::default();
        event.record(&mut v);
        // Log dari crate `log` membawa target asli di field log.target.
        let entry = UiLog {
            time: chrono::Local::now().format("%H:%M:%S%.3f").to_string(),
            level: meta.level().to_string(),
            target: meta.target().to_string(),
            message: format!("{}{}", v.message, v.fields),
        };
        {
            let mut b = buffer().lock().unwrap_or_else(|e| e.into_inner());
            b.push_back(entry.clone());
            while b.len() > UI_BUFFER {
                b.pop_front();
            }
        }
        if let Some(app) = APP.get() {
            let _ = app.emit(LOG_EVENT, &entry);
        }
        IN_UI_LAYER.with(|f| f.set(false));
    }
}

/// Pasang subscriber global. Aman dipanggil sekali di awal `run()`.
pub fn init() {
    let filter = EnvFilter::try_from_env("VOLTGUARD_LOG")
        .unwrap_or_else(|_| EnvFilter::new("info,tauri_app_lib=debug,voltguard=debug"));

    let dir = log_dir();
    let file_layer = match SizeRotatingWriter::new(&dir, MAX_FILE_BYTES, MAX_FILES) {
        Ok(writer) => {
            let (nb, guard) = tracing_appender::non_blocking(writer);
            let _ = GUARD.set(guard);
            Some(tracing_subscriber::fmt::layer().with_ansi(false).with_writer(nb).with_target(true))
        }
        Err(e) => {
            eprintln!("log file tidak bisa dibuat di {}: {e}", dir.display());
            None
        }
    };

    let result = tracing_subscriber::registry()
        .with(filter)
        .with(file_layer)
        .with(UiLayer)
        .with(cfg!(debug_assertions).then(|| tracing_subscriber::fmt::layer().with_target(true)))
        .try_init();
    if let Err(e) = result {
        eprintln!("logger sudah terpasang: {e}");
    }
    tracing::info!(dir = %dir.display(), version = env!("CARGO_PKG_VERSION"), "VoltGuard mulai");
}

/// Sambungkan stream log ke jendela app (dipanggil di `setup`).
pub fn attach_app(app: AppHandle) {
    let _ = APP.set(app);
}

/// Isi buffer log di memori, opsional disaring level minimum.
pub fn recent(min_level: Option<&str>) -> Vec<UiLog> {
    let min = min_level.and_then(|l| l.parse::<Level>().ok());
    buffer()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .filter(|e| match (min, e.level.parse::<Level>()) {
            // Di tracing, Level lebih "verbose" bernilai lebih besar.
            (Some(m), Ok(l)) => l <= m,
            _ => true,
        })
        .cloned()
        .collect()
}

/// Gabungkan semua file log (terlama dulu) ke satu file teks di folder
/// Downloads (atau folder log kalau Downloads tidak ada). Mengembalikan path.
pub fn export() -> io::Result<PathBuf> {
    let dir = log_dir();
    let out_dir = dirs::download_dir().unwrap_or_else(|| dir.clone());
    fs::create_dir_all(&out_dir)?;
    let out = out_dir.join(format!("VoltGuard-log-{}.txt", chrono::Local::now().format("%Y%m%d-%H%M%S")));
    let mut f = File::create(&out)?;
    for n in (1..MAX_FILES).rev() {
        if let Ok(data) = fs::read(dir.join(format!("{LOG_FILE}.{n}"))) {
            f.write_all(&data)?;
        }
    }
    if let Ok(data) = fs::read(dir.join(LOG_FILE)) {
        f.write_all(&data)?;
    }
    Ok(out)
}

