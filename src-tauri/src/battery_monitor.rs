use serde::Serialize;

#[derive(Serialize, Clone, Debug)]
pub struct BatteryStatus {
    pub percent: u8,
    pub is_charging: bool,
    pub ac_online: bool,
    pub estimated_minutes_remaining: Option<u32>,
    /// `true` kalau nilai ini dari slider simulasi di tab Diagnostik.
    pub simulated: bool,
}

#[cfg(windows)]
pub fn read_battery_status() -> Option<BatteryStatus> {
    use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};

    let mut status = SYSTEM_POWER_STATUS::default();
    unsafe {
        GetSystemPowerStatus(&mut status).ok()?;
    }

    // BatteryLifePercent is 255 when unknown (desktop tanpa baterai)
    if status.BatteryLifePercent == 255 {
        return None;
    }

    // BatteryFlag bit 3 (0x08) = charging
    let is_charging = status.BatteryFlag & 0x08 != 0;
    let ac_online = status.ACLineStatus == 1;

    // BatteryLifeTime dalam detik, u32::MAX kalau unknown
    let estimated_minutes_remaining = if status.BatteryLifeTime == u32::MAX {
        None
    } else {
        Some(status.BatteryLifeTime / 60)
    };

    Some(BatteryStatus {
        percent: status.BatteryLifePercent,
        is_charging,
        ac_online,
        estimated_minutes_remaining,
        simulated: false,
    })
}

#[cfg(not(windows))]
pub fn read_battery_status() -> Option<BatteryStatus> {
    None
}

#[tauri::command]
pub fn get_battery_status() -> Option<BatteryStatus> {
    read_battery_status()
}
