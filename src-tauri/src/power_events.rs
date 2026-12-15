//! Event power Windows (Sleep/Hibernate/Shutdown/Resume) lewat window
//! tersembunyi + WM_POWERBROADCAST / WM_QUERYENDSESSION.
//!
//! Untuk Sleep & Shutdown, window procedure MENUNGGU (maks ~4 detik) sampai
//! perintah OFF ke plug selesai. Versi lama hanya mengirim event lalu
//! langsung kembali, sehingga Windows sering sudah tidur sebelum perintah
//! jaringan sempat terkirim.

use std::sync::mpsc::SyncSender;
#[cfg(not(windows))]
use std::sync::mpsc::Sender;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PowerEvent {
    Suspend,
    ShuttingDown,
    Resumed,
}

/// Event + kanal "selesai" (diisi untuk event yang harus ditunggu).
pub type PowerMsg = (PowerEvent, Option<SyncSender<()>>);

#[cfg(windows)]
mod win {
    use super::{PowerEvent, PowerMsg};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::{sync_channel, Sender};
    use std::sync::OnceLock;
    use std::time::Duration;
    use windows::core::w;
    use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, PostQuitMessage, RegisterClassW,
        TranslateMessage, CW_USEDEFAULT, MSG, WM_DESTROY, WM_POWERBROADCAST, WM_QUERYENDSESSION, WNDCLASSW,
        WS_OVERLAPPEDWINDOW,
    };

    const PBT_APMSUSPEND: usize = 0x4;
    const PBT_APMRESUMESUSPEND: usize = 0x7;
    const PBT_APMRESUMEAUTOMATIC: usize = 0x12;
    const WAIT_LIMIT: Duration = Duration::from_secs(4);

    static TX: OnceLock<Sender<PowerMsg>> = OnceLock::new();
    static SHUTDOWN_SENT: AtomicBool = AtomicBool::new(false);

    fn send_and_wait(ev: PowerEvent) {
        let Some(tx) = TX.get() else { return };
        let (done_tx, done_rx) = sync_channel(1);
        if tx.send((ev, Some(done_tx))).is_ok() {
            let _ = done_rx.recv_timeout(WAIT_LIMIT);
        }
    }

    unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        match msg {
            WM_POWERBROADCAST => {
                match wparam.0 {
                    PBT_APMSUSPEND => send_and_wait(PowerEvent::Suspend),
                    PBT_APMRESUMEAUTOMATIC | PBT_APMRESUMESUSPEND => {
                        SHUTDOWN_SENT.store(false, Ordering::SeqCst);
                        if let Some(tx) = TX.get() {
                            let _ = tx.send((PowerEvent::Resumed, None));
                        }
                    }
                    _ => {}
                }
                LRESULT(1)
            }
            WM_QUERYENDSESSION => {
                if !SHUTDOWN_SENT.swap(true, Ordering::SeqCst) {
                    send_and_wait(PowerEvent::ShuttingDown);
                }
                LRESULT(1)
            }
            WM_DESTROY => {
                unsafe { PostQuitMessage(0) };
                LRESULT(0)
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }

    pub fn start_listener(tx: Sender<PowerMsg>) {
        let _ = TX.set(tx);
        std::thread::spawn(|| unsafe {
            let hinstance: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
            let class_name = w!("VoltGuardPowerListener");
            let wc = WNDCLASSW {
                lpfnWndProc: Some(wndproc),
                hInstance: hinstance,
                lpszClassName: class_name,
                ..Default::default()
            };
            RegisterClassW(&wc);
            // Top-level window tersembunyi (bukan message-only) supaya ikut
            // menerima broadcast WM_POWERBROADCAST/WM_QUERYENDSESSION.
            let hwnd = CreateWindowExW(
                Default::default(),
                class_name,
                w!("VoltGuard Power Listener"),
                WS_OVERLAPPEDWINDOW,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                None,
                None,
                Some(hinstance),
                None,
            );
            if hwnd.is_err() {
                log::error!("gagal membuat window listener power");
                return;
            }
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).into() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        });
    }
}

#[cfg(windows)]
pub use win::start_listener;

#[cfg(not(windows))]
pub fn start_listener(_tx: Sender<PowerMsg>) {}

