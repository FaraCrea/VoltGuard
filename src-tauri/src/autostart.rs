//! Jalankan VoltGuard otomatis saat login Windows (HKCU\...\Run), tanpa
//! hak admin. App dibuka dengan `--minimized` supaya langsung diam di tray.

pub const MINIMIZED_FLAG: &str = "--minimized";

#[cfg(windows)]
pub fn set_enabled(enabled: bool) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";

    let mut cmd = std::process::Command::new("reg");
    if enabled {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let value = format!("\"{}\" {MINIMIZED_FLAG}", exe.display());
        cmd.args(["add", KEY, "/v", "VoltGuard", "/t", "REG_SZ", "/d", &value, "/f"]);
    } else {
        cmd.args(["delete", KEY, "/v", "VoltGuard", "/f"]);
    }
    let out = cmd.creation_flags(CREATE_NO_WINDOW).output().map_err(|e| e.to_string())?;
    // `reg delete` gagal kalau entri memang belum ada; itu bukan masalah.
    if out.status.success() || !enabled {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

#[cfg(not(windows))]
pub fn set_enabled(_enabled: bool) -> Result<(), String> {
    Ok(())
}

pub fn launched_minimized() -> bool {
    std::env::args().any(|a| a == MINIMIZED_FLAG)
}
