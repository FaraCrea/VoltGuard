//! Dengarkan event power Windows (Sleep/Hibernate/Shutdown) lewat window
//! tersembunyi + WM_POWERBROADCAST, sesuai spek D di prompt proyek.
//! Hanya aktif di Windows; di platform lain `start_listener` jadi no-op.

#[cfg(windows)]
mod win {
    use std::sync::OnceLock;
    use std::sync::mpsc::Sender;
    use windows::core::w;
    use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, PostQuitMessage,
        RegisterClassW, TranslateMessage, CW_USEDEFAULT, MSG, WM_DESTROY, WM_ENDSESSION,
        WM_POWERBROADCAST, WM_QUERYENDSESSION, WNDCLASSW, WS_OVERLAPPEDWINDOW,
    };

    pub static SUSPEND_TX: OnceLock<Sender<PowerEvent>> = OnceLock::new();

    #[derive(Debug, Clone, Copy)]
    pub enum PowerEvent {
        Suspend,
        ShuttingDown,
    }

    unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        match msg {
            WM_POWERBROADCAST => {
                // PBT_APMSUSPEND = 4
                if wparam.0 == 4 {
                    if let Some(tx) = SUSPEND_TX.get() {
                        let _ = tx.send(PowerEvent::Suspend);
                    }
                }
                LRESULT(1)
            }
            WM_QUERYENDSESSION | WM_ENDSESSION => {
                if let Some(tx) = SUSPEND_TX.get() {
                    let _ = tx.send(PowerEvent::ShuttingDown);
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

    pub fn start_listener(tx: Sender<PowerEvent>) {
        let _ = SUSPEND_TX.set(tx);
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
pub use win::{start_listener, PowerEvent};

#[cfg(not(windows))]
#[derive(Debug, Clone, Copy)]
pub enum PowerEvent {
    Suspend,
    ShuttingDown,
}

#[cfg(not(windows))]
pub fn start_listener(_tx: std::sync::mpsc::Sender<PowerEvent>) {}
