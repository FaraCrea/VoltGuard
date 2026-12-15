//! Writer file log yang berputar berdasarkan ukuran (dipakai `logging`).

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

pub const LOG_FILE: &str = "voltguard.log";

/// Writer yang memutar file saat melewati `max_bytes`:
/// voltguard.log → voltguard.log.1 → … → voltguard.log.{max_files-1} (dibuang).
pub struct SizeRotatingWriter {
    dir: PathBuf,
    max_bytes: u64,
    max_files: usize,
    file: Option<File>,
    written: u64,
}

impl SizeRotatingWriter {
    pub fn new(dir: &Path, max_bytes: u64, max_files: usize) -> io::Result<Self> {
        fs::create_dir_all(dir)?;
        let path = dir.join(LOG_FILE);
        let file = OpenOptions::new().create(true).append(true).open(&path)?;
        let written = file.metadata().map(|m| m.len()).unwrap_or(0);
        Ok(Self { dir: dir.to_path_buf(), max_bytes, max_files: max_files.max(1), file: Some(file), written })
    }

    fn rotated(&self, n: usize) -> PathBuf {
        self.dir.join(format!("{LOG_FILE}.{n}"))
    }

    fn rotate(&mut self) -> io::Result<()> {
        // Di Windows file yang masih terbuka tidak bisa di-rename: tutup dulu.
        if let Some(mut f) = self.file.take() {
            let _ = f.flush();
        }
        let current = self.dir.join(LOG_FILE);
        let last = self.max_files - 1;
        if last == 0 {
            let _ = fs::remove_file(&current);
        } else {
            let _ = fs::remove_file(self.rotated(last));
            for n in (1..last).rev() {
                let _ = fs::rename(self.rotated(n), self.rotated(n + 1));
            }
            let _ = fs::rename(&current, self.rotated(1));
        }
        self.file = Some(OpenOptions::new().create(true).append(true).open(&current)?);
        self.written = 0;
        Ok(())
    }
}

impl Write for SizeRotatingWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.written > 0 && self.written + buf.len() as u64 > self.max_bytes {
            if let Err(e) = self.rotate() {
                eprintln!("rotasi log gagal: {e}");
            }
        }
        if self.file.is_none() {
            self.file = Some(OpenOptions::new().create(true).append(true).open(self.dir.join(LOG_FILE))?);
        }
        let n = self.file.as_mut().expect("file log terbuka").write(buf)?;
        self.written += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        match self.file.as_mut() {
            Some(f) => f.flush(),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotates_and_keeps_max_files() {
        let dir = std::env::temp_dir().join(format!("vg-log-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let mut w = SizeRotatingWriter::new(&dir, 100, 3).unwrap();
        for i in 0..20 {
            writeln!(w, "baris log nomor {i:03} xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx").unwrap();
        }
        w.flush().unwrap();
        assert!(dir.join(LOG_FILE).exists());
        assert!(dir.join(format!("{LOG_FILE}.1")).exists());
        assert!(dir.join(format!("{LOG_FILE}.2")).exists());
        assert!(!dir.join(format!("{LOG_FILE}.3")).exists());
        for name in [LOG_FILE.to_string(), format!("{LOG_FILE}.1")] {
            assert!(fs::metadata(dir.join(name)).unwrap().len() <= 100);
        }
        let _ = fs::remove_dir_all(&dir);
    }
}
