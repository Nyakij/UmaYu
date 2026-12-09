//! Single-instance guard: a named kernel mutex keeps a second GUI copy from running, and a
//! tiny TCP channel tells the running copy to bring its window back to the front. No new
//! crates — the Win32 calls are already linked via winit/eframe, the socket is `std::net`.

/// The session-scoped (`Local\`) mutex: one per user session, so two Windows users can each
/// run their own copy.
const MUTEX_NAME: &str = r"Local\UmaYu.SingleInstance";

/// The activate channel: the first instance listens on 127.0.0.1:49619 and a second copy
/// sends it one line, `"show"`. Port 49619 avoids the Unity IPC port (49513) next to it.
const ACTIVATE_PORT: u16 = 49619;

// The mutex handle is intentionally never closed or stored: holding the handle open keeps
// the kernel object alive, and the kernel frees it when the process dies (crash included),
// so there is no stale lock to clean up — a fresh copy can always start after the previous
// one is gone.

#[cfg(windows)]
mod imp {
    use std::os::raw::{c_int, c_void};

    const ERROR_ALREADY_EXISTS: c_int = 183;
    const MB_OK: u32 = 0x0;
    const MB_ICONINFORMATION: u32 = 0x40;
    const MB_ICONWARNING: u32 = 0x30;
    const MB_SETFOREGROUND: u32 = 0x1_0000;
    const MB_TOPMOST: u32 = 0x4_0000;

    unsafe extern "system" {
        fn CreateMutexW(attrs: *mut c_void, initial_owner: c_int, name: *const u16) -> *mut c_void;
        fn GetLastError() -> c_int;
        fn MessageBoxW(
            hwnd: *mut c_void,
            text: *const u16,
            caption: *const u16,
            kind: u32,
        ) -> c_int;
    }

    /// A Rust string as a NUL-terminated UTF-16 buffer for the wide Win32 APIs.
    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    /// True when this copy is the first one: the mutex was fresh. False when another copy
    /// already holds it. A failed creation runs anyway (better than bricking the app).
    pub fn acquire() -> bool {
        let name = wide(super::MUTEX_NAME);
        let handle = unsafe { CreateMutexW(std::ptr::null_mut(), 0, name.as_ptr()) };
        if handle.is_null() {
            return true;
        }
        let exists = unsafe { GetLastError() };
        exists != ERROR_ALREADY_EXISTS
    }

    /// A blocking system message box, OK button, the given icon and the app title.
    pub fn message_box(text: &str, info: bool) {
        let kind = MB_OK
            | MB_SETFOREGROUND
            | MB_TOPMOST
            | if info {
                MB_ICONINFORMATION
            } else {
                MB_ICONWARNING
            };
        let text = wide(text);
        let caption = wide("UmaYu");
        unsafe {
            MessageBoxW(std::ptr::null_mut(), text.as_ptr(), caption.as_ptr(), kind);
        }
    }
}

#[cfg(windows)]
pub use imp::{acquire, message_box};

#[cfg(not(windows))]
pub fn acquire() -> bool {
    true
}

#[cfg(not(windows))]
pub fn message_box(_text: &str, _info: bool) {}

/// Spawns the activate listener on the first instance: a background thread accepts one-line
/// commands on `127.0.0.1:49619` and `"show"` sets the flag the app polls each tick (in
/// `App::logic`). Silent on any failure: without the listener a second copy still gets its
/// mutex refusal and message box, only the auto-show of this window is lost.
pub fn spawn_activate_listener() -> std::sync::Arc<std::sync::atomic::AtomicBool> {
    use std::io::Read;
    use std::net::TcpListener;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    let flag = Arc::new(AtomicBool::new(false));
    let listener_flag = flag.clone();
    let _ = std::thread::Builder::new()
        .name("umayu-activate".into())
        .spawn(move || {
            let Ok(listener) = TcpListener::bind(("127.0.0.1", ACTIVATE_PORT)) else {
                return;
            };
            for stream in listener.incoming() {
                let mut stream = match stream {
                    Ok(s) => s,
                    Err(_) => continue,
                };
                // One short line is all the protocol has; anything else is ignored.
                let mut buf = [0u8; 64];
                let n = stream.read(&mut buf).unwrap_or(0);
                if buf[..n.min(buf.len())].starts_with(b"show") {
                    listener_flag.store(true, Ordering::Relaxed);
                }
            }
        });
    flag
}

/// Tells the already-running copy to show its window: connects to the activate port with a
/// short timeout and sends `"show\n"`. True when the message was delivered.
pub fn notify_existing() -> bool {
    use std::io::Write;
    use std::net::TcpStream;
    use std::time::Duration;

    let addr: std::net::SocketAddr = format!("127.0.0.1:{ACTIVATE_PORT}")
        .parse()
        .expect("valid localhost addr");
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_millis(300)) else {
        return false;
    };
    stream.write_all(b"show\n").is_ok()
}

/// The message a refused second copy shows before exiting: an info icon when the running
/// copy was reached (its window is coming up), a warning when it could not be contacted.
pub fn alert_already_running(signaled: bool) {
    // The app's language comes from settings; resolve it before the UI exists.
    let lang_key = std::env::var("UMALORD_LANG")
        .ok()
        .or_else(|| crate::settings::get("lang").and_then(|v| v.as_str().map(String::from)));
    crate::lang::set(
        lang_key
            .and_then(|k| crate::lang::Lang::from_key(&k))
            .unwrap_or_default(),
    );
    let text = if signaled {
        t!("UmaYu is already running — its window has been brought to the front.")
    } else {
        t!("UmaYu is already running (possibly hidden in the system tray).")
    };
    message_box(&text, signaled);
}
