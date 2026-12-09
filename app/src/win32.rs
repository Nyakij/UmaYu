//! Minimal Win32 helpers for the Live 3D dock and the window layout engine: cursor position,
//! window lookup by process id and title, window rect, minimize state, reveal state, per-window
//! and per-monitor DPI, monitor enumeration with work areas, client rect to screen (and back,
//! through frame insets), foreground hand-off/Z-order elevation, and DWM glass/corner styling —
//! no new crates, the User32 functions are already linked via winit/eframe.

/// A raw Win32 window handle, stored as an address (`isize`) so it can live in plain structs.
pub type Hwnd = isize;

/// Bottom-band height (physical px) of the Unity window rect used for hover reveal.
pub const REVEAL_BAND_PX: i32 = 40;

/// The GUI flag the Windows startup entry passes: start in the system tray, no window.
pub const BACKGROUND_ARG: &str = "--background";

/// A second spelling of [`BACKGROUND_ARG`], accepted for people who type it by hand.
pub const BACKGROUND_ARG_ALIAS: &str = "--tray";

/// The name the Windows startup entry is registered under (`HKCU\...\Run` and `StartupApproved`).
pub const STARTUP_VALUE_NAME: &str = "UmaYu";

/// The command line the Windows startup entry carries for `exe`: quoted for paths with spaces,
/// with the `\\?\` prefix `canonicalize` adds stripped, and starting hidden in the tray.
pub fn startup_command(exe: &std::path::Path) -> String {
    let resolved = std::fs::canonicalize(exe).unwrap_or_else(|_| exe.to_path_buf());
    let shown = resolved.display().to_string();
    let shown = shown.strip_prefix(r"\\?\").unwrap_or(shown.as_str());
    format!("\"{shown}\" {BACKGROUND_ARG}")
}

#[cfg(windows)]
mod imp {
    use super::{Hwnd, STARTUP_VALUE_NAME};
    use std::os::raw::{c_char, c_int, c_void};

    const TRUE: c_int = 1;
    const FALSE: c_int = 0;

    /// `GWL_EXSTYLE`: the extended window style bits.
    const GWL_EXSTYLE: c_int = -20;
    /// Unity's preload window bit: never shown in the taskbar/alt-tab.
    const WS_EX_TOOLWINDOW: isize = 0x0000_0080;
    /// Unity's preload window bit: mouse input passes through.
    const WS_EX_TRANSPARENT: isize = 0x0000_0020;
    /// Enables `SetLayeredWindowAttributes`.
    const WS_EX_LAYERED: isize = 0x0008_0000;
    /// `SetLayeredWindowAttributes` flag: `alpha` is the whole-window opacity.
    const LWA_ALPHA: u32 = 0x0000_0002;

    /// `ShowWindow`: restore a minimized window to its previous size and activate it.
    const SW_RESTORE: c_int = 9;
    /// `ShowWindow`: show and activate a window without changing its placement.
    const SW_SHOW: c_int = 5;
    /// `SetWindowPos`: insert the window above every non-topmost window.
    const HWND_TOPMOST: isize = -1;
    /// `SetWindowPos`: clear `WS_EX_TOPMOST` without moving the window in Z-order.
    const HWND_NOTOPMOST: isize = -2;
    /// `SetWindowPos`: keep the current size.
    const SWP_NOSIZE: u32 = 0x0001;
    /// `SetWindowPos`: keep the current position.
    const SWP_NOMOVE: u32 = 0x0002;
    /// `SetWindowPos`: do not activate the window.
    const SWP_NOACTIVATE: u32 = 0x0010;
    /// `SetWindowPos`: show the window.
    const SWP_SHOWWINDOW: u32 = 0x0040;
    /// `SetWindowPos`: keep the window's Z-order untouched.
    const SWP_NOZORDER: u32 = 0x0004;
    /// `ShowWindow`: normal, restored (un-maximized, un-minimized) window.
    const SW_SHOWNORMAL: c_int = 1;
    /// `GWL_STYLE`: the basic window style bits, as opposed to `GWL_EXSTYLE`.
    const GWL_STYLE: c_int = -16;
    /// `GetMonitorInfoW` flag: this monitor is the primary one.
    const MONITORINFOF_PRIMARY: u32 = 0x0000_0001;
    /// `MonitorFromWindow`/`MonitorFromRect`: fall back to the nearest monitor when the window
    /// is outside every monitor (a minimized or dragged-off-screen window).
    const MONITOR_DEFAULTTONEAREST: u32 = 0x0000_0002;
    /// `GetDpiForMonitor`: the effective (scaled) dpi, i.e. what UI is actually rendered at.
    const MDT_EFFECTIVE_DPI: c_int = 0;
    /// `CCHDEVICENAME`: the fixed capacity of `MONITORINFOEXW::szDevice`.
    const DEVICE_NAME_CHARS: usize = 32;

    /// `WM_GETTEXT`: the message `GetWindowTextW` sends to the owning thread.
    const WM_GETTEXT: u32 = 0x000D;
    /// Wait for the target thread to take the message (needed for a title read).
    const SMTO_BLOCK: u32 = 0x0001;
    /// Give up at once when the target thread is not pumping messages.
    const SMTO_ABORTIFHUNG: u32 = 0x0002;
    /// Upper bound (ms) on one cross-thread title read. `GetWindowTextW` blocks until the
    /// owning thread answers, and `wgpu`'s DX12 device window is owned by a thread that never
    /// pumps messages, so an unbounded read freezes the caller (the Race 3D dock hang).
    const TITLE_READ_TIMEOUT_MS: u32 = 40;
    /// Title buffer size in UTF-16 units; a longer title is read truncated, so it simply never
    /// matches a shorter search title.
    const MAX_TITLE_CHARS: usize = 256;

    #[repr(C)]
    struct POINT {
        x: i32,
        y: i32,
    }

    #[repr(C)]
    struct RECT {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }

    /// `MONITORINFOEXW`: one monitor's bounds, work area, primary flag and device name.
    #[repr(C)]
    struct MONITORINFOEXW {
        cb_size: u32,
        monitor_rect: RECT,
        work_rect: RECT,
        flags: u32,
        device_name: [u16; DEVICE_NAME_CHARS],
    }

    unsafe extern "system" {
        fn GetCursorPos(out: *mut POINT) -> c_int;
        fn EnumWindows(
            cb: Option<unsafe extern "system" fn(*mut c_void, isize) -> c_int>,
            lparam: isize,
        ) -> c_int;
        fn EnumDisplayMonitors(
            hdc: *mut c_void,
            clip: *const RECT,
            cb: Option<
                unsafe extern "system" fn(*mut c_void, *mut c_void, *mut RECT, isize) -> c_int,
            >,
            data: isize,
        ) -> c_int;
        fn GetMonitorInfoW(monitor: *mut c_void, info: *mut MONITORINFOEXW) -> c_int;
        fn MonitorFromWindow(hwnd: *mut c_void, flags: u32) -> *mut c_void;
        fn IsZoomed(hwnd: *mut c_void) -> c_int;
        fn AdjustWindowRectEx(rect: *mut RECT, style: u32, menu: c_int, ex_style: u32) -> c_int;
        fn GetWindowThreadProcessId(hwnd: *mut c_void, pid: *mut u32) -> u32;
        fn SendMessageTimeoutW(
            hwnd: *mut c_void,
            msg: u32,
            wparam: usize,
            lparam: isize,
            flags: u32,
            timeout: u32,
            result: *mut usize,
        ) -> isize;
        fn IsWindowVisible(hwnd: *mut c_void) -> c_int;
        fn GetLayeredWindowAttributes(
            hwnd: *mut c_void,
            key: *mut u32,
            alpha: *mut u8,
            flags: *mut u32,
        ) -> c_int;
        fn GetWindowRect(hwnd: *mut c_void, rect: *mut RECT) -> c_int;
        fn GetClientRect(hwnd: *mut c_void, rect: *mut RECT) -> c_int;
        fn ClientToScreen(hwnd: *mut c_void, point: *mut POINT) -> c_int;
        fn SetWindowRgn(hwnd: *mut c_void, hrgn: *mut c_void, redraw: c_int) -> c_int;
        fn IsIconic(hwnd: *mut c_void) -> c_int;
        fn IsWindow(hwnd: *mut c_void) -> c_int;
        fn ShowWindow(hwnd: *mut c_void, cmd: c_int) -> c_int;
        fn SetWindowPos(
            hwnd: *mut c_void,
            insert_after: isize,
            x: c_int,
            y: c_int,
            cx: c_int,
            cy: c_int,
            flags: u32,
        ) -> c_int;
        fn BringWindowToTop(hwnd: *mut c_void) -> c_int;
        fn SetForegroundWindow(hwnd: *mut c_void) -> c_int;
        fn GetForegroundWindow() -> *mut c_void;
        fn AllowSetForegroundWindow(pid: u32) -> c_int;
        #[allow(dead_code)]
        fn GetDpiForWindow(hwnd: *mut c_void) -> u32;
        fn GetModuleHandleA(name: *const c_char) -> *mut c_void;
        fn LoadLibraryA(name: *const c_char) -> *mut c_void;
        fn LoadLibraryW(name: *const u16) -> *mut c_void;
        fn GetProcAddress(module: *mut c_void, name: *const c_char) -> *mut c_void;
        fn LocalFree(mem: *mut c_void) -> *mut c_void;
    }

    /// `user32.dll`, resolved once per process; null only on an impossible failure.
    fn user32() -> *mut c_void {
        static USER32: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
        *USER32.get_or_init(|| unsafe { GetModuleHandleA(c"user32.dll".as_ptr()) } as usize)
            as *mut c_void
    }

    /// A window's title, read with a hard time limit.
    ///
    /// Windows implements `GetWindowTextW` on a window owned by another thread as a synchronous
    /// `WM_GETTEXT` send, so a window whose thread never pumps messages blocks the caller
    /// forever. `SendMessageTimeoutW` returns 0 when the owner does not answer in time, which
    /// the caller treats as "not this window".
    fn window_title(hwnd: *mut c_void) -> Option<String> {
        let mut buf = [0u16; MAX_TITLE_CHARS];
        let mut result = 0usize;
        let delivered = unsafe {
            SendMessageTimeoutW(
                hwnd,
                WM_GETTEXT,
                buf.len(),
                buf.as_mut_ptr() as isize,
                SMTO_BLOCK | SMTO_ABORTIFHUNG,
                TITLE_READ_TIMEOUT_MS,
                &mut result,
            )
        };
        if delivered == 0 {
            return None;
        }
        let len = result.min(buf.len().saturating_sub(1));
        Some(String::from_utf16_lossy(&buf[..len]))
    }

    /// One window style word (`GWL_STYLE` or `GWL_EXSTYLE`); 0 when the API is unavailable.
    fn window_long(hwnd: *mut c_void, index: c_int) -> isize {
        type GetWindowLongPtrFn = unsafe extern "system" fn(*mut c_void, c_int) -> isize;
        let user32 = user32();
        if user32.is_null() {
            return 0;
        }
        let proc = unsafe {
            let p = GetProcAddress(user32, c"GetWindowLongPtrW".as_ptr());
            if p.is_null() {
                GetProcAddress(user32, c"GetWindowLongW".as_ptr())
            } else {
                p
            }
        };
        if proc.is_null() {
            return 0;
        }
        let get: GetWindowLongPtrFn = unsafe { std::mem::transmute(proc) };
        unsafe { get(hwnd, index) }
    }

    /// `GWL_EXSTYLE` bits of a window; 0 when the API is unavailable.
    fn ex_style(hwnd: *mut c_void) -> isize {
        window_long(hwnd, GWL_EXSTYLE)
    }

    /// One monitor as reported by Win32, in physical screen pixels.
    ///
    /// `monitor_rect` is the full display bounds (used for Borderless 3D stages) while `work_rect`
    /// excludes the taskbar and any docked app bar (used for every windowed placement).
    #[derive(Clone, Debug, PartialEq)]
    pub struct RawMonitor {
        /// OS device name such as `\\.\DISPLAY2`; stable across sessions and the key the
        /// preferred-monitor setting is saved under.
        pub device_name: String,
        /// Full display bounds `[left, top, right, bottom]` in physical px, negative coordinates
        /// for a monitor placed left of or above the primary one.
        pub monitor_rect: [i32; 4],
        /// Usable area (excludes taskbar / app bars) `[left, top, right, bottom]` in physical px.
        pub work_rect: [i32; 4],
        /// Effective DPI scale relative to 96 dpi (1.0 = 100%, 1.5 = 150%).
        pub dpi_scale: f32,
        /// Whether Windows flagged this monitor as the primary one.
        pub is_primary: bool,
    }

    /// Reads one monitor through `GetMonitorInfoW`.
    fn monitor_info(monitor: *mut c_void) -> Option<RawMonitor> {
        if monitor.is_null() {
            return None;
        }
        // The struct is plain integers, so a zeroed value is a valid empty MONITORINFOEXW with
        // the required `cbSize` filled in below.
        let mut info: MONITORINFOEXW = unsafe { std::mem::zeroed() };
        info.cb_size = std::mem::size_of::<MONITORINFOEXW>() as u32;
        if unsafe { GetMonitorInfoW(monitor, &mut info) } == FALSE {
            return None;
        }
        let chars = info
            .device_name
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(DEVICE_NAME_CHARS);
        Some(RawMonitor {
            device_name: String::from_utf16_lossy(&info.device_name[..chars]),
            monitor_rect: [
                info.monitor_rect.left,
                info.monitor_rect.top,
                info.monitor_rect.right,
                info.monitor_rect.bottom,
            ],
            work_rect: [
                info.work_rect.left,
                info.work_rect.top,
                info.work_rect.right,
                info.work_rect.bottom,
            ],
            dpi_scale: monitor_dpi_scale(monitor),
            is_primary: info.flags & MONITORINFOF_PRIMARY != 0,
        })
    }

    /// A monitor's effective DPI scale through the dynamically loaded `shcore.dll`; 1.0 when the
    /// library or the call is unavailable (Windows 8.1 API, so 10/11 always have it).
    fn monitor_dpi_scale(monitor: *mut c_void) -> f32 {
        type GetDpiForMonitorFn =
            unsafe extern "system" fn(*mut c_void, c_int, *mut u32, *mut u32) -> i32;
        static SHCORE: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
        let lib = *SHCORE.get_or_init(|| unsafe { LoadLibraryA(c"shcore.dll".as_ptr()) } as usize)
            as *mut c_void;
        if lib.is_null() {
            return 1.0;
        }
        let proc = unsafe { GetProcAddress(lib, c"GetDpiForMonitor".as_ptr()) };
        if proc.is_null() {
            return 1.0;
        }
        let get: GetDpiForMonitorFn = unsafe { std::mem::transmute(proc) };
        let (mut dpi_x, mut dpi_y) = (0u32, 0u32);
        if unsafe { get(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) } != 0 || dpi_x == 0 {
            return 1.0;
        }
        dpi_x as f32 / 96.0
    }

    /// EnumDisplayMonitors callback: append the monitor and keep enumerating.
    unsafe extern "system" fn monitor_proc(
        monitor: *mut c_void,
        _hdc: *mut c_void,
        _clip: *mut RECT,
        data: isize,
    ) -> c_int {
        let out = unsafe { &mut *(data as *mut Vec<RawMonitor>) };
        if let Some(info) = monitor_info(monitor) {
            out.push(info);
        }
        TRUE
    }

    /// `AdjustWindowRectEx(ForDpi)` frame insets for a client of `(width, height)`.
    fn frame_insets(hwnd: *mut c_void, width: i32, height: i32) -> [i32; 4] {
        type AdjustForDpiFn =
            unsafe extern "system" fn(*mut RECT, u32, c_int, u32, u32) -> c_int;
        let style = window_long(hwnd, GWL_STYLE) as u32;
        let ex_style = ex_style(hwnd) as u32;
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: width,
            bottom: height,
        };
        let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
        let mut adjusted = false;
        let user32 = user32();
        if !user32.is_null() {
            let proc = unsafe { GetProcAddress(user32, c"AdjustWindowRectExForDpi".as_ptr()) };
            if !proc.is_null() {
                let adjust: AdjustForDpiFn = unsafe { std::mem::transmute(proc) };
                adjusted = unsafe { adjust(&mut rect, style, FALSE, ex_style, dpi) } != 0;
            }
        }
        if !adjusted {
            adjusted = unsafe { AdjustWindowRectEx(&mut rect, style, FALSE, ex_style) } != 0;
        }
        if !adjusted {
            return [0, 0, 0, 0];
        }
        [
            (-rect.left).max(0),
            (-rect.top).max(0),
            (rect.right - width).max(0),
            (rect.bottom - height).max(0),
        ]
    }

    /// EnumWindows trampoline state: optional pid filter and exact-title filter.
    struct EnumState {
        pid: Option<u32>,
        title: String,
        found: Option<Hwnd>,
    }

    /// EnumWindows callback: record the first visible window matching pid (when given) and
    /// the exact title, then stop enumerating.
    unsafe extern "system" fn enum_proc(hwnd: *mut c_void, lparam: isize) -> c_int {
        let state = unsafe { &mut *(lparam as *mut EnumState) };
        unsafe {
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, &mut pid);
            if let Some(want) = state.pid
                && want != pid
            {
                return TRUE;
            }
            let Some(title) = window_title(hwnd) else {
                return TRUE;
            };
            if title != state.title || IsWindowVisible(hwnd) == FALSE {
                return TRUE;
            }
            state.found = Some(hwnd as Hwnd);
        }
        FALSE
    }

    /// The cursor position in physical screen px, `None` when the API fails.
    pub fn cursor_pos() -> Option<(i32, i32)> {
        let mut pt = POINT { x: 0, y: 0 };
        (unsafe { GetCursorPos(&mut pt) } != 0).then_some((pt.x, pt.y))
    }

    /// Finds a visible top-level window by exact title, optionally restricted to one pid.
    /// First match wins; `None` when there is none.
    pub fn find_window(pid: Option<u32>, title: &str) -> Option<Hwnd> {
        let mut state = EnumState {
            pid,
            title: title.to_string(),
            found: None,
        };
        unsafe { EnumWindows(Some(enum_proc), &mut state as *mut EnumState as isize) };
        state.found
    }

    /// The outer rect (physical screen px) of a window: `(left, top, right, bottom)`.
    pub fn window_rect(hwnd: Hwnd) -> Option<[i32; 4]> {
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        (unsafe { GetWindowRect(hwnd as *mut c_void, &mut rect) } != 0).then_some([
            rect.left,
            rect.top,
            rect.right,
            rect.bottom,
        ])
    }

    /// The inner client rect (physical screen px) of a window: `[left, top, right, bottom]`.
    /// Excludes invisible DWM shadows and window borders so child overlays match the true
    /// rendering viewport.
    pub fn window_client_rect_screen(hwnd: Hwnd) -> Option<[i32; 4]> {
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        if unsafe { GetClientRect(hwnd as *mut c_void, &mut rect) } == 0 {
            return None;
        }
        let mut top_left = POINT {
            x: rect.left,
            y: rect.top,
        };
        let mut bottom_right = POINT {
            x: rect.right,
            y: rect.bottom,
        };
        if unsafe { ClientToScreen(hwnd as *mut c_void, &mut top_left) } == 0
            || unsafe { ClientToScreen(hwnd as *mut c_void, &mut bottom_right) } == 0
        {
            return None;
        }
        if bottom_right.x <= top_left.x || bottom_right.y <= top_left.y {
            return None;
        }
        Some([top_left.x, top_left.y, bottom_right.x, bottom_right.y])
    }

    /// Applies Windows 11 rounded corners + subtle DWM blur-behind / acrylic and OS region clipping
    /// to the dock window handle so its 4 corners are smoothly curved with a glassmorphism effect.
    pub fn apply_dock_glass_and_corners(hwnd: Hwnd, width_px: i32, height_px: i32, radius_px: i32) {
        if hwnd == 0 || !is_window(hwnd) {
            return;
        }

        let mut rect = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        let has_client = unsafe { GetClientRect(hwnd as *mut c_void, &mut rect) } != 0;
        let w = if has_client && rect.right > rect.left {
            rect.right - rect.left
        } else {
            width_px
        };
        let h = if has_client && rect.bottom > rect.top {
            rect.bottom - rect.top
        } else {
            height_px
        };

        // 1. WS_EX_LAYERED + SetLayeredWindowAttributes (alpha = 238 ~93% opacity)
        let user32 = user32();
        if !user32.is_null() {
            type SetWindowLongPtrFn = unsafe extern "system" fn(*mut c_void, c_int, isize) -> isize;
            type SetLayeredWindowAttributesFn =
                unsafe extern "system" fn(*mut c_void, u32, u8, u32) -> c_int;

            let set_long_ptr = unsafe {
                let p = GetProcAddress(user32, c"SetWindowLongPtrW".as_ptr());
                if !p.is_null() {
                    p
                } else {
                    GetProcAddress(user32, c"SetWindowLongW".as_ptr())
                }
            };
            let set_layered_proc =
                unsafe { GetProcAddress(user32, c"SetLayeredWindowAttributes".as_ptr()) };

            if !set_long_ptr.is_null() {
                let set_fn: SetWindowLongPtrFn = unsafe { std::mem::transmute(set_long_ptr) };
                let cur_ex = ex_style(hwnd as *mut c_void);
                if (cur_ex & WS_EX_LAYERED) == 0 {
                    unsafe { set_fn(hwnd as *mut c_void, GWL_EXSTYLE, cur_ex | WS_EX_LAYERED) };
                }
            }
            if !set_layered_proc.is_null() {
                let set_layered: SetLayeredWindowAttributesFn =
                    unsafe { std::mem::transmute(set_layered_proc) };
                unsafe { set_layered(hwnd as *mut c_void, 0, 238, LWA_ALPHA) };
            }
        }

        // 2. DWM Window Corner Preference (Windows 11 hardware anti-aliased corners)
        let mut dwm_corners_applied = false;
        let dwm = unsafe { LoadLibraryA(c"dwmapi.dll".as_ptr()) };
        if !dwm.is_null() {
            type DwmSetWindowAttributeFn =
                unsafe extern "system" fn(*mut c_void, u32, *const c_void, u32) -> i32;
            let proc = unsafe { GetProcAddress(dwm, c"DwmSetWindowAttribute".as_ptr()) };
            if !proc.is_null() {
                let set_attr: DwmSetWindowAttributeFn = unsafe { std::mem::transmute(proc) };
                // DWMWA_WINDOW_CORNER_PREFERENCE = 33, DWMWCP_ROUND = 2
                let corner_pref: u32 = 2;
                let res = unsafe {
                    set_attr(
                        hwnd as *mut c_void,
                        33,
                        &corner_pref as *const u32 as *const c_void,
                        std::mem::size_of::<u32>() as u32,
                    )
                };
                if res == 0 {
                    dwm_corners_applied = true;
                }
            }
        }

        // 3. Fallback OS-level shape clipping via SetWindowRgn for Windows 10
        if !dwm_corners_applied && w > 0 && h > 0 && radius_px > 0 {
            let gdi32 = unsafe { LoadLibraryA(c"gdi32.dll".as_ptr()) };
            if !gdi32.is_null() {
                type CreateRoundRectRgnFn = unsafe extern "system" fn(
                    c_int,
                    c_int,
                    c_int,
                    c_int,
                    c_int,
                    c_int,
                )
                    -> *mut c_void;
                let proc = unsafe { GetProcAddress(gdi32, c"CreateRoundRectRgn".as_ptr()) };
                if !proc.is_null() {
                    let create_rgn: CreateRoundRectRgnFn = unsafe { std::mem::transmute(proc) };
                    let diameter = (radius_px * 2).max(1);
                    let rgn = unsafe { create_rgn(0, 0, w + 1, h + 1, diameter, diameter) };
                    if !rgn.is_null() {
                        unsafe { SetWindowRgn(hwnd as *mut c_void, rgn, TRUE) };
                    }
                }
            }
        }
    }

    /// Whether the window is currently minimized.
    pub fn is_iconic(hwnd: Hwnd) -> bool {
        unsafe { IsIconic(hwnd as *mut c_void) != 0 }
    }

    /// Whether the handle still refers to a live window.
    pub fn is_window(hwnd: Hwnd) -> bool {
        unsafe { IsWindow(hwnd as *mut c_void) != 0 }
    }

    /// Whether the window is genuinely on screen, i.e. not Unity's stealth preload window.
    ///
    /// `UmaYuLiveBootstrap.HideWindowForBackgroundPreload()` never calls `ShowWindow(SW_HIDE)`:
    /// it tags the window `WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_TRANSPARENT` and sets
    /// `LWA_ALPHA = 0`, so `IsWindowVisible` stays true and the client rect stays valid while
    /// nothing is actually drawn. A dock must wait for the revealed window instead.
    pub fn is_window_revealed(hwnd: Hwnd) -> bool {
        unsafe {
            let h = hwnd as *mut c_void;
            if hwnd == 0 || IsWindow(h) == FALSE || IsWindowVisible(h) == FALSE || IsIconic(h) != 0 {
                return false;
            }
            let ex = ex_style(h);
            if ex & (WS_EX_TOOLWINDOW | WS_EX_TRANSPARENT) != 0 {
                return false;
            }
            if ex & WS_EX_LAYERED != 0 {
                let (mut key, mut alpha, mut flags) = (0u32, 0u8, 0u32);
                if GetLayeredWindowAttributes(h, &mut key, &mut alpha, &mut flags) != 0
                    && flags & LWA_ALPHA != 0
                    && alpha == 0
                {
                    return false;
                }
            }
            true
        }
    }

    /// Grants `pid` the right to take the foreground, so a window it reveals later can activate
    /// itself instead of being denied by the Windows foreground lock.
    ///
    /// Best effort by design: Windows only honours the grant while the calling process owns the
    /// foreground, and the Rust reveal coordinator raises the window directly as well, so a
    /// refused call never breaks the reveal.
    pub fn allow_set_foreground(pid: u32) -> bool {
        unsafe { AllowSetForegroundWindow(pid) != FALSE }
    }

    /// The window that currently owns the foreground, `None` when there is none.
    pub fn foreground_window() -> Option<Hwnd> {
        let hwnd = unsafe { GetForegroundWindow() };
        (!hwnd.is_null()).then_some(hwnd as Hwnd)
    }

    /// Raises a stage window above every normal window and hands it the keyboard, without
    /// leaving it permanently topmost.
    ///
    /// Unity reveals its window from a background process, so Windows denies
    /// `SetForegroundWindow` under the foreground lock and the window stays buried behind
    /// whatever the user switched to during the 5–15 s preload. A `HWND_TOPMOST` →
    /// `HWND_NOTOPMOST` pulse re-stacks the window above all normal windows through DWM (which
    /// the lock does not block) and then clears `WS_EX_TOPMOST`, so Alt-Tab and clicking
    /// another app behave normally afterwards.
    ///
    /// Unity's alpha-0 preload window is skipped — raising it would flash an invisible surface —
    /// while a minimized window is restored first. Returns whether a window was raised.
    pub fn bring_window_to_front(hwnd: Hwnd) -> bool {
        if hwnd == 0 || !is_window(hwnd) {
            return false;
        }
        let h = hwnd as *mut c_void;
        let iconic = unsafe { IsIconic(h) != 0 };
        if !iconic && !is_window_revealed(hwnd) {
            return false;
        }
        if !iconic && foreground_window() == Some(hwnd) {
            // Already the active window: re-stacking it would only flicker the DWM frame.
            return true;
        }
        unsafe {
            ShowWindow(h, if iconic { SW_RESTORE } else { SW_SHOW });
            let pulse = SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW | SWP_NOACTIVATE;
            SetWindowPos(h, HWND_TOPMOST, 0, 0, 0, 0, pulse);
            SetWindowPos(h, HWND_NOTOPMOST, 0, 0, 0, 0, pulse);
            BringWindowToTop(h);
            SetForegroundWindow(h);
        }
        true
    }

    /// Every monitor attached to the desktop, primary first and then read left-to-right,
    /// top-to-bottom so the order is stable across calls.
    pub fn enumerate_monitors() -> Vec<RawMonitor> {
        let mut out: Vec<RawMonitor> = Vec::new();
        unsafe {
            EnumDisplayMonitors(
                std::ptr::null_mut(),
                std::ptr::null(),
                Some(monitor_proc),
                &mut out as *mut Vec<RawMonitor> as isize,
            );
        }
        out.sort_by(|a, b| {
            b.is_primary
                .cmp(&a.is_primary)
                .then(a.monitor_rect[1].cmp(&b.monitor_rect[1]))
                .then(a.monitor_rect[0].cmp(&b.monitor_rect[0]))
        });
        out
    }

    /// The OS device name (`\\.\DISPLAY2`) of the monitor currently hosting a window.
    ///
    /// A minimized or partly off-screen window is mapped to its nearest monitor, so a saved
    /// preference is never lost just because the window was tucked into a corner.
    pub fn window_monitor_device(hwnd: Hwnd) -> Option<String> {
        if hwnd == 0 || !is_window(hwnd) {
            return None;
        }
        let monitor =
            unsafe { MonitorFromWindow(hwnd as *mut c_void, MONITOR_DEFAULTTONEAREST) };
        monitor_info(monitor).map(|m| m.device_name)
    }

    /// Whether the window is maximized (`SW_MAXIMIZE` state, not merely resized).
    pub fn is_zoomed(hwnd: Hwnd) -> bool {
        hwnd != 0 && unsafe { IsZoomed(hwnd as *mut c_void) != 0 }
    }

    /// The frame around a window's client area as `[left, top, right, bottom]` physical px,
    /// measured from the live window so a 16:9 client target lands pixel-exact.
    ///
    /// `GetWindowRect` includes the invisible DWM resize border, and applying the same insets
    /// back through `SetWindowPos` cancels them out, which is exactly what keeps the client rect
    /// truthful. A maximized window has different borders, so it reports `None` and the caller
    /// restores it first (or uses `AdjustWindowRectExForDpi`).
    pub fn window_chrome_insets(hwnd: Hwnd) -> Option<[i32; 4]> {
        if hwnd == 0 || !is_window(hwnd) || is_zoomed(hwnd) {
            return None;
        }
        let outer = window_rect(hwnd)?;
        let client = window_client_rect_screen(hwnd)?;
        Some([
            (client[0] - outer[0]).max(0),
            (client[1] - outer[1]).max(0),
            (outer[2] - client[2]).max(0),
            (outer[3] - client[3]).max(0),
        ])
    }

    /// Moves and resizes a window to an exact outer rect `[left, top, right, bottom]` (physical
    /// px) without touching its Z-order, restoring it first when maximized.
    pub fn set_window_outer_rect(hwnd: Hwnd, rect: [i32; 4], activate: bool) -> bool {
        if hwnd == 0 || !is_window(hwnd) {
            return false;
        }
        let width = rect[2] - rect[0];
        let height = rect[3] - rect[1];
        if width <= 0 || height <= 0 {
            return false;
        }
        let h = hwnd as *mut c_void;
        if is_zoomed(hwnd) {
            unsafe { ShowWindow(h, SW_SHOWNORMAL) };
        }
        let mut flags = SWP_NOZORDER;
        if !activate {
            flags |= SWP_NOACTIVATE;
        }
        unsafe { SetWindowPos(h, 0, rect[0], rect[1], width, height, flags) != FALSE }
    }

    /// Resizes a window so its *client* area is exactly `client_rect` (physical px), converting
    /// through the live frame insets — the only way to hit an exact 16:9 render size.
    pub fn set_window_client_rect(hwnd: Hwnd, client_rect: [i32; 4], activate: bool) -> bool {
        if hwnd == 0 || !is_window(hwnd) {
            return false;
        }
        let width = client_rect[2] - client_rect[0];
        let height = client_rect[3] - client_rect[1];
        if width <= 0 || height <= 0 {
            return false;
        }
        let h = hwnd as *mut c_void;
        if is_zoomed(hwnd) {
            unsafe { ShowWindow(h, SW_SHOWNORMAL) };
        }
        let insets = window_chrome_insets(hwnd).unwrap_or_else(|| frame_insets(h, width, height));
        let outer = [
            client_rect[0] - insets[0],
            client_rect[1] - insets[1],
            client_rect[2] + insets[2],
            client_rect[3] + insets[3],
        ];
        set_window_outer_rect(hwnd, outer, activate)
    }

    /// The window's DPI scale relative to 96 dpi (1.0 = 100%); 1.0 on API failure.
    ///
    /// `GetDpiForWindow` is resolved dynamically because it only exists from Windows 10 1607,
    /// and the monitor's effective DPI is the fallback for older builds.
    pub fn dpi_scale(hwnd: Hwnd) -> f32 {
        type GetDpiForWindowFn = unsafe extern "system" fn(*mut c_void) -> u32;
        let user32 = user32();
        if !user32.is_null() {
            let proc = unsafe { GetProcAddress(user32, c"GetDpiForWindow".as_ptr()) };
            if !proc.is_null() {
                let get: GetDpiForWindowFn = unsafe { std::mem::transmute(proc) };
                let dpi = unsafe { get(hwnd as *mut c_void) };
                if dpi != 0 {
                    return dpi as f32 / 96.0;
                }
            }
        }
        if hwnd != 0 && is_window(hwnd) {
            let monitor =
                unsafe { MonitorFromWindow(hwnd as *mut c_void, MONITOR_DEFAULTTONEAREST) };
            return monitor_dpi_scale(monitor);
        }
        1.0
    }

    // -----------------------------------------------------------------------
    // Windows 11 toast notifications: the per-user AppUserModelId identity and the
    // Shell_NotifyIconW balloon used when the WinRT toast path is unavailable.

    /// The AppUserModelId every UmaYu toast is posted under.
    pub const TOAST_APP_ID: &str = "UmaYu.Desktop";

    /// `HKEY_CURRENT_USER`.
    const HKEY_CURRENT_USER: usize = 0x8000_0001;
    /// `KEY_QUERY_VALUE | KEY_SET_VALUE | KEY_CREATE_SUB_KEY`.
    const KEY_WRITE: u32 = 0x0002 | 0x0001 | 0x0004;
    /// `KEY_READ`: `STANDARD_RIGHTS_READ | KEY_QUERY_VALUE | KEY_ENUMERATE_SUB_KEYS | KEY_NOTIFY`.
    const KEY_READ: u32 = 0x0002_0019;
    /// The Win32 registry error for a missing key or value.
    const ERROR_FILE_NOT_FOUND: i32 = 2;
    /// A null-terminated UTF-16 string value.
    const REG_SZ: u32 = 1;
    /// `NIM_ADD` / `NIM_DELETE` for `Shell_NotifyIconW`.
    const NIM_ADD: u32 = 0;
    const NIM_DELETE: u32 = 2;
    /// `NIF_INFO`: the call carries a balloon notification.
    const NIF_INFO: u32 = 0x0000_0010;
    /// `NIIF_NONE`: no icon beside the balloon text.
    const NIIF_NONE: u32 = 0;
    /// `HWND_MESSAGE`: the balloon's owner window exists only to receive messages.
    const HWND_MESSAGE: *mut c_void = -3isize as *mut c_void;

    unsafe extern "system" {
        fn CreateWindowExW(
            ex_style: u32,
            class: *const u16,
            name: *const u16,
            style: u32,
            x: c_int,
            y: c_int,
            width: c_int,
            height: c_int,
            parent: *mut c_void,
            menu: *mut c_void,
            instance: *mut c_void,
            param: *mut c_void,
        ) -> *mut c_void;
        fn DestroyWindow(hwnd: *mut c_void) -> c_int;
    }

    /// `NOTIFYICONDATAW` (x64 layout): the balloon and the icon it is reported through.
    #[repr(C)]
    struct NotifyIconDataW {
        cb_size: u32,
        hwnd: *mut c_void,
        uid: u32,
        flags: u32,
        callback_message: u32,
        hicon: *mut c_void,
        tip: [u16; 128],
        state: u32,
        state_mask: u32,
        info: [u16; 256],
        timeout_or_version: u32,
        info_title: [u16; 64],
        info_flags: u32,
        guid_item: [u8; 16],
        balloon_icon: *mut c_void,
    }

    /// A null-terminated UTF-16 copy of `text`.
    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// Copies `text` into a fixed UTF-16 field, truncating on a character boundary.
    fn fill_wide(field: &mut [u16], text: &str) {
        field.fill(0);
        let mut written = 0;
        for unit in text.encode_utf16() {
            if written + 1 >= field.len() {
                break;
            }
            field[written] = unit;
            written += 1;
        }
    }

    /// A library loaded once per process; null when it cannot be loaded. `LoadLibraryW` takes the
    /// UTF-16 path [`wide`] builds — `LoadLibraryA` would read the first letter only.
    fn load_once(cell: &'static std::sync::OnceLock<usize>, name: &str) -> *mut c_void {
        let path = wide(name);
        *cell.get_or_init(|| unsafe { LoadLibraryW(path.as_ptr()) } as usize) as *mut c_void
    }

    /// `advapi32.dll`, the registry API.
    fn advapi32() -> *mut c_void {
        static LIB: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
        load_once(&LIB, "advapi32.dll")
    }

    /// `shell32.dll`, the shell identity and tray-notification API.
    fn shell32() -> *mut c_void {
        static LIB: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
        load_once(&LIB, "shell32.dll")
    }

    /// Any other library by name, loaded once per process and kept for the process's life:
    /// `crypt32.dll` (DPAPI), `winhttp.dll` (the Claude transport) and whatever else the
    /// security modules resolve their entry points from.
    pub fn library(name: &str) -> *mut c_void {
        static LIBS: std::sync::Mutex<Vec<(String, usize)>> = std::sync::Mutex::new(Vec::new());
        let mut libs = LIBS.lock().unwrap_or_else(|p| p.into_inner());
        if let Some((_, handle)) = libs.iter().find(|(known, _)| known == name) {
            return *handle as *mut c_void;
        }
        let path = wide(name);
        let handle = unsafe { LoadLibraryW(path.as_ptr()) } as usize;
        libs.push((name.to_string(), handle));
        handle as *mut c_void
    }

    /// One exported entry point of a library [`library`] loaded; null when it is missing.
    pub fn symbol(lib: *mut c_void, name: &str) -> *mut c_void {
        let name = std::ffi::CString::new(name).unwrap_or_default();
        if lib.is_null() {
            return std::ptr::null_mut();
        }
        unsafe { GetProcAddress(lib, name.as_ptr()) }
    }

    /// Releases a buffer Windows allocated for us (`CryptProtectData` and friends do).
    pub fn local_free(ptr: *mut c_void) {
        unsafe { LocalFree(ptr) };
    }

    /// `RegCreateKeyExW`: opens (and creates) one subkey of `HKEY_CURRENT_USER`.
    type RegCreateKeyExWFn = unsafe extern "system" fn(
        usize,
        *const u16,
        u32,
        *const u16,
        u32,
        u32,
        *mut c_void,
        *mut usize,
        *mut u32,
    ) -> i32;
    /// `RegOpenKeyExW`: opens one existing subkey of `HKEY_CURRENT_USER`.
    type RegOpenKeyExWFn =
        unsafe extern "system" fn(usize, *const u16, u32, u32, *mut usize) -> i32;
    /// `RegSetValueExW`: writes one value of a key.
    type RegSetValueExWFn =
        unsafe extern "system" fn(usize, *const u16, u32, u32, *const u8, u32) -> i32;
    /// `RegQueryValueExW`: reads one value's type and bytes.
    type RegQueryValueExWFn =
        unsafe extern "system" fn(usize, *const u16, *mut u32, *mut u32, *mut u8, *mut u32) -> i32;
    /// `RegDeleteValueW`: removes one value from a key.
    type RegDeleteValueWFn = unsafe extern "system" fn(usize, *const u16) -> i32;
    /// `RegCloseKey`: releases a key handle.
    type RegCloseKeyFn = unsafe extern "system" fn(usize) -> i32;

    /// The `advapi32.dll` registry entry points, all resolved once per process.
    struct RegApi {
        create: RegCreateKeyExWFn,
        open: RegOpenKeyExWFn,
        set_value: RegSetValueExWFn,
        query: RegQueryValueExWFn,
        delete_value: RegDeleteValueWFn,
        close: RegCloseKeyFn,
    }

    /// The resolved registry API, or an error when `advapi32.dll` is unavailable.
    fn reg_api() -> Result<&'static RegApi, String> {
        static API: std::sync::OnceLock<Option<RegApi>> = std::sync::OnceLock::new();
        API.get_or_init(|| {
            let lib = advapi32();
            if lib.is_null() {
                return None;
            }
            unsafe {
                let create = GetProcAddress(lib, c"RegCreateKeyExW".as_ptr());
                let open = GetProcAddress(lib, c"RegOpenKeyExW".as_ptr());
                let set_value = GetProcAddress(lib, c"RegSetValueExW".as_ptr());
                let query = GetProcAddress(lib, c"RegQueryValueExW".as_ptr());
                let delete_value = GetProcAddress(lib, c"RegDeleteValueW".as_ptr());
                let close = GetProcAddress(lib, c"RegCloseKey".as_ptr());
                if create.is_null()
                    || open.is_null()
                    || set_value.is_null()
                    || query.is_null()
                    || delete_value.is_null()
                    || close.is_null()
                {
                    return None;
                }
                Some(RegApi {
                    create: std::mem::transmute(create),
                    open: std::mem::transmute(open),
                    set_value: std::mem::transmute(set_value),
                    query: std::mem::transmute(query),
                    delete_value: std::mem::transmute(delete_value),
                    close: std::mem::transmute(close),
                })
            }
        })
        .as_ref()
        .ok_or_else(|| "the registry API is unavailable".to_string())
    }

    /// Writes one `REG_SZ` value under `HKCU\<sub_key>`, creating the key when it is missing.
    fn reg_set_string(sub_key: &str, name: &str, value: &str) -> Result<(), String> {
        let api = reg_api()?;
        let key = wide(sub_key);
        let mut handle = 0usize;
        let mut disposition = 0u32;
        let opened = unsafe {
            (api.create)(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                0,
                std::ptr::null(),
                0,
                KEY_WRITE,
                std::ptr::null_mut(),
                &mut handle,
                &mut disposition,
            )
        };
        if opened != 0 {
            return Err(format!("opening HKCU\\{sub_key} failed (code {opened})"));
        }
        let name_w = wide(name);
        let value_w = wide(value);
        let written = unsafe {
            (api.set_value)(
                handle,
                name_w.as_ptr(),
                0,
                REG_SZ,
                value_w.as_ptr() as *const u8,
                (value_w.len() * 2) as u32,
            )
        };
        unsafe { (api.close)(handle) };
        if written != 0 {
            return Err(format!("writing {name} failed (code {written})"));
        }
        Ok(())
    }

    /// Reads one value under `HKCU\<sub_key>` as raw bytes; `Ok(None)` when the key or the value
    /// does not exist.
    fn reg_read(sub_key: &str, name: &str) -> Result<Option<Vec<u8>>, String> {
        let api = reg_api()?;
        let key = wide(sub_key);
        let mut handle = 0usize;
        let opened = unsafe { (api.open)(HKEY_CURRENT_USER, key.as_ptr(), 0, KEY_READ, &mut handle) };
        if opened == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        if opened != 0 {
            return Err(format!("opening HKCU\\{sub_key} failed (code {opened})"));
        }
        let name_w = wide(name);
        let mut kind = 0u32;
        let mut len = 0u32;
        let probe = unsafe {
            (api.query)(
                handle,
                name_w.as_ptr(),
                std::ptr::null_mut(),
                &mut kind,
                std::ptr::null_mut(),
                &mut len,
            )
        };
        if probe != 0 {
            unsafe { (api.close)(handle) };
            return if probe == ERROR_FILE_NOT_FOUND {
                Ok(None)
            } else {
                Err(format!("reading {name} failed (code {probe})"))
            };
        }
        let mut data = vec![0u8; len as usize];
        let read = unsafe {
            (api.query)(
                handle,
                name_w.as_ptr(),
                std::ptr::null_mut(),
                &mut kind,
                data.as_mut_ptr(),
                &mut len,
            )
        };
        unsafe { (api.close)(handle) };
        if read != 0 {
            return Err(format!("reading {name} failed (code {read})"));
        }
        data.truncate(len as usize);
        Ok(Some(data))
    }

    /// Deletes one value under `HKCU\<sub_key>`. A key or value that is already gone is a success,
    /// so switching a setting off never fails on an already-clean registry.
    fn reg_delete_value(sub_key: &str, name: &str) -> Result<(), String> {
        let api = reg_api()?;
        let key = wide(sub_key);
        let mut handle = 0usize;
        let opened = unsafe { (api.open)(HKEY_CURRENT_USER, key.as_ptr(), 0, KEY_WRITE, &mut handle) };
        if opened == ERROR_FILE_NOT_FOUND {
            return Ok(());
        }
        if opened != 0 {
            return Err(format!("opening HKCU\\{sub_key} failed (code {opened})"));
        }
        let name_w = wide(name);
        let deleted = unsafe { (api.delete_value)(handle, name_w.as_ptr()) };
        unsafe { (api.close)(handle) };
        if deleted != 0 && deleted != ERROR_FILE_NOT_FOUND {
            return Err(format!("deleting {name} failed (code {deleted})"));
        }
        Ok(())
    }

    /// Registers the per-user AppUserModelId a toast needs (`HKCU\Software\Classes\AppUserModelId`),
    /// pointing it at the app's display name and cached icon. Rewritten when the icon moves.
    pub fn register_toast_aumid(display_name: &str, icon_path: &str) -> Result<(), String> {
        let key = format!("Software\\Classes\\AppUserModelId\\{TOAST_APP_ID}");
        reg_set_string(&key, "DisplayName", display_name)?;
        if !icon_path.is_empty() {
            reg_set_string(&key, "IconUri", icon_path)?;
        }
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Windows startup: the per-user `Run` entry that opens UmaYu hidden in the tray.

    /// `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`: the per-user login list.
    const STARTUP_RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    /// `HKCU\...\Explorer\StartupApproved\Run`: Windows' own on/off state for a startup entry.
    const STARTUP_APPROVED_KEY: &str =
        r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";

    /// The startup command registered for this user; `None` when there is no entry.
    pub fn startup_registry_read() -> Option<String> {
        let data = reg_read(STARTUP_RUN_KEY, STARTUP_VALUE_NAME).ok().flatten()?;
        let units: Vec<u16> = data
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        let text = String::from_utf16_lossy(&units);
        let text = text.trim_end_matches('\0').trim();
        (!text.is_empty()).then(|| text.to_string())
    }

    /// Registers `exe` to open hidden in the tray at Windows login, replacing any previous entry.
    /// Per-user (`HKCU`), so it never asks for elevation.
    pub fn startup_registry_set(exe: &std::path::Path) -> Result<(), String> {
        reg_set_string(STARTUP_RUN_KEY, STARTUP_VALUE_NAME, &super::startup_command(exe))
    }

    /// Removes the startup entry; an entry that is already gone is a success.
    pub fn startup_registry_remove() -> Result<(), String> {
        reg_delete_value(STARTUP_RUN_KEY, STARTUP_VALUE_NAME)
    }

    /// Whether the user switched the entry off in Windows Settings → Apps → Startup: Windows
    /// records a disabled entry with the low bit of the first `StartupApproved` byte set.
    pub fn startup_task_manager_disabled() -> bool {
        reg_read(STARTUP_APPROVED_KEY, STARTUP_VALUE_NAME)
            .ok()
            .flatten()
            .and_then(|data| data.first().copied())
            .is_some_and(|first| first & 0x01 != 0)
    }

    // -----------------------------------------------------------------------
    // Secrets at rest: DPAPI (`crypt32.dll`) inside Windows Credential Manager
    // (`advapi32.dll`). Nothing here ever writes a plaintext secret to disk.

    /// `CRYPTPROTECT_UI_FORBIDDEN`: never show a prompt; fail instead of blocking a worker.
    const CRYPTPROTECT_UI_FORBIDDEN: u32 = 0x1;
    /// `CRED_TYPE_GENERIC`: an application's own opaque blob.
    const CRED_TYPE_GENERIC: u32 = 1;
    /// `CRED_PERSIST_LOCAL_MACHINE`: the credential travels with this machine, per user.
    const CRED_PERSIST_LOCAL_MACHINE: u32 = 2;
    /// The Win32 error for a credential that is not in the vault.
    const ERROR_NOT_FOUND: i32 = 1168;

    /// A `DATA_BLOB`: a counted byte buffer owned by whoever filled it in.
    #[repr(C)]
    struct DataBlob {
        cb_data: u32,
        pb_data: *mut u8,
    }

    /// `CREDENTIALW` (x64 layout): the credential record `CredWriteW` stores and `CredReadW`
    /// hands back.
    #[repr(C)]
    struct CredentialW {
        flags: u32,
        kind: u32,
        target_name: *mut u16,
        comment: *mut u16,
        last_written: [u32; 2],
        blob_size: u32,
        blob: *mut u8,
        persist: u32,
        attribute_count: u32,
        attributes: *mut c_void,
        target_alias: *mut u16,
        user_name: *mut u16,
    }

    type CryptProtectDataFn = unsafe extern "system" fn(
        *const DataBlob,
        *const u16,
        *const DataBlob,
        *mut c_void,
        *mut c_void,
        u32,
        *mut DataBlob,
    ) -> c_int;
    type CryptUnprotectDataFn = unsafe extern "system" fn(
        *const DataBlob,
        *mut *mut u16,
        *const DataBlob,
        *mut c_void,
        *mut c_void,
        u32,
        *mut DataBlob,
    ) -> c_int;
    type CredWriteWFn = unsafe extern "system" fn(*const CredentialW, u32) -> c_int;
    type CredReadWFn =
        unsafe extern "system" fn(*const u16, u32, u32, *mut *mut CredentialW) -> c_int;
    type CredDeleteWFn = unsafe extern "system" fn(*const u16, u32, u32) -> c_int;
    type CredFreeFn = unsafe extern "system" fn(*mut c_void);

    /// `CryptProtectData` / `CryptUnprotectData`, resolved once.
    fn crypt_api() -> Result<(CryptProtectDataFn, CryptUnprotectDataFn), String> {
        static API: std::sync::OnceLock<Result<(usize, usize), String>> =
            std::sync::OnceLock::new();
        let resolved = API.get_or_init(|| {
            let lib = library("crypt32.dll");
            let protect = symbol(lib, "CryptProtectData");
            let unprotect = symbol(lib, "CryptUnprotectData");
            if protect.is_null() || unprotect.is_null() {
                return Err("DPAPI is unavailable (crypt32.dll)".to_string());
            }
            Ok((protect as usize, unprotect as usize))
        });
        let (protect, unprotect) = resolved.as_ref().map_err(Clone::clone)?;
        Ok(unsafe {
            (
                std::mem::transmute(*protect),
                std::mem::transmute(*unprotect),
            )
        })
    }

    /// The Credential Manager entry points, resolved once.
    fn cred_api() -> Result<(CredWriteWFn, CredReadWFn, CredDeleteWFn, CredFreeFn), String> {
        static API: std::sync::OnceLock<Result<(usize, usize, usize, usize), String>> =
            std::sync::OnceLock::new();
        let resolved = API.get_or_init(|| {
            let lib = library("advapi32.dll");
            let write = symbol(lib, "CredWriteW");
            let read = symbol(lib, "CredReadW");
            let delete = symbol(lib, "CredDeleteW");
            let free = symbol(lib, "CredFree");
            if write.is_null() || read.is_null() || delete.is_null() || free.is_null() {
                return Err("the Windows Credential Manager is unavailable (advapi32.dll)".into());
            }
            Ok((write as usize, read as usize, delete as usize, free as usize))
        });
        let (write, read, delete, free) = resolved.as_ref().map_err(Clone::clone)?;
        Ok(unsafe {
            (
                std::mem::transmute(*write),
                std::mem::transmute(*read),
                std::mem::transmute(*delete),
                std::mem::transmute(*free),
            )
        })
    }

    /// Encrypts `plain` for the current Windows user only, bound to `entropy`: another user
    /// (or another app on this user) cannot decrypt the result.
    pub fn protect_secret(plain: &[u8], entropy: &[u8]) -> Result<Vec<u8>, String> {
        let (protect, _) = crypt_api()?;
        let mut input = plain.to_vec();
        let mut salt = entropy.to_vec();
        let in_blob = DataBlob {
            cb_data: input.len() as u32,
            pb_data: input.as_mut_ptr(),
        };
        let salt_blob = DataBlob {
            cb_data: salt.len() as u32,
            pb_data: salt.as_mut_ptr(),
        };
        let mut out = DataBlob {
            cb_data: 0,
            pb_data: std::ptr::null_mut(),
        };
        let ok = unsafe {
            (protect)(
                &in_blob,
                std::ptr::null(),
                &salt_blob,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        };
        input.fill(0);
        salt.fill(0);
        if ok == FALSE {
            return Err(format!(
                "DPAPI could not encrypt the secret (code {})",
                std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
            ));
        }
        let blob = unsafe { std::slice::from_raw_parts(out.pb_data, out.cb_data as usize) }.to_vec();
        local_free(out.pb_data as *mut c_void);
        Ok(blob)
    }

    /// Decrypts a blob [`protect_secret`] produced, for this Windows user.
    pub fn unprotect_secret(blob: &[u8], entropy: &[u8]) -> Result<Vec<u8>, String> {
        let (_, unprotect) = crypt_api()?;
        let mut input = blob.to_vec();
        let mut salt = entropy.to_vec();
        let in_blob = DataBlob {
            cb_data: input.len() as u32,
            pb_data: input.as_mut_ptr(),
        };
        let salt_blob = DataBlob {
            cb_data: salt.len() as u32,
            pb_data: salt.as_mut_ptr(),
        };
        let mut out = DataBlob {
            cb_data: 0,
            pb_data: std::ptr::null_mut(),
        };
        let ok = unsafe {
            (unprotect)(
                &in_blob,
                std::ptr::null_mut(),
                &salt_blob,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        };
        input.fill(0);
        salt.fill(0);
        if ok == FALSE {
            return Err("this PC could not decrypt the stored secret".to_string());
        }
        let plain =
            unsafe { std::slice::from_raw_parts(out.pb_data, out.cb_data as usize) }.to_vec();
        local_free(out.pb_data as *mut c_void);
        Ok(plain)
    }

    /// Stores (or replaces) one generic credential: `secret` is the raw blob Windows keeps.
    pub fn credential_write(target: &str, user: &str, secret: &[u8]) -> Result<(), String> {
        let (write, _, _, _) = cred_api()?;
        let mut target_w = wide(target);
        let mut user_w = wide(user);
        let mut blob = secret.to_vec();
        let record = CredentialW {
            flags: 0,
            kind: CRED_TYPE_GENERIC,
            target_name: target_w.as_mut_ptr(),
            comment: std::ptr::null_mut(),
            last_written: [0; 2],
            blob_size: blob.len() as u32,
            blob: blob.as_mut_ptr(),
            persist: CRED_PERSIST_LOCAL_MACHINE,
            attribute_count: 0,
            attributes: std::ptr::null_mut(),
            target_alias: std::ptr::null_mut(),
            user_name: user_w.as_mut_ptr(),
        };
        let ok = unsafe { (write)(&record, 0) };
        blob.fill(0);
        if ok == FALSE {
            return Err(format!(
                "Windows Credential Manager refused the key (code {})",
                std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
            ));
        }
        Ok(())
    }

    /// The blob stored under `target`; `Ok(None)` when there is no such credential.
    pub fn credential_read(target: &str) -> Result<Option<Vec<u8>>, String> {
        let (_, read, _, free) = cred_api()?;
        let target_w = wide(target);
        let mut out: *mut CredentialW = std::ptr::null_mut();
        let ok = unsafe { (read)(target_w.as_ptr(), CRED_TYPE_GENERIC, 0, &mut out) };
        if ok == FALSE {
            let code = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
            return if code == ERROR_NOT_FOUND {
                Ok(None)
            } else {
                Err(format!(
                    "Windows Credential Manager could not read the key (code {code})"
                ))
            };
        }
        if out.is_null() {
            return Ok(None);
        }
        let record = unsafe { &*out };
        let blob = unsafe { std::slice::from_raw_parts(record.blob, record.blob_size as usize) }
            .to_vec();
        unsafe { (free)(out as *mut c_void) };
        Ok(Some(blob))
    }

    /// Removes the credential; one that is already gone is a success.
    pub fn credential_delete(target: &str) -> Result<(), String> {
        let (_, _, delete, _) = cred_api()?;
        let target_w = wide(target);
        let ok = unsafe { (delete)(target_w.as_ptr(), CRED_TYPE_GENERIC, 0) };
        if ok == FALSE {
            let code = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
            if code != ERROR_NOT_FOUND {
                return Err(format!(
                    "Windows Credential Manager could not remove the key (code {code})"
                ));
            }
        }
        Ok(())
    }

    /// Tells the shell which AppUserModelId this process's notifications belong to.
    pub fn set_process_app_id() {
        type SetAppIdFn = unsafe extern "system" fn(*const u16) -> i32;
        let lib = shell32();
        if lib.is_null() {
            return;
        }
        let proc = unsafe { GetProcAddress(lib, c"SetCurrentProcessExplicitAppUserModelID".as_ptr()) };
        if proc.is_null() {
            return;
        }
        let set: SetAppIdFn = unsafe { std::mem::transmute(proc) };
        let app_id = wide(TOAST_APP_ID);
        unsafe { set(app_id.as_ptr()) };
    }

    /// Shows a balloon notification through a transient message-only window, the fallback when
    /// the WinRT toast path is blocked. Blocks this (worker) thread while the balloon is up.
    pub fn balloon_notice(title: &str, body: &str) -> Result<(), String> {
        type ShellNotifyIconWFn = unsafe extern "system" fn(u32, *mut NotifyIconDataW) -> c_int;
        let lib = shell32();
        if lib.is_null() {
            return Err("shell32.dll is unavailable".into());
        }
        let proc = unsafe { GetProcAddress(lib, c"Shell_NotifyIconW".as_ptr()) };
        if proc.is_null() {
            return Err("Shell_NotifyIconW is unavailable".into());
        }
        let notify: ShellNotifyIconWFn = unsafe { std::mem::transmute(proc) };
        let window = unsafe {
            CreateWindowExW(
                0,
                wide("STATIC").as_ptr(),
                wide("UmaYu").as_ptr(),
                0,
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        if window.is_null() {
            return Err("could not create the notification window".into());
        }
        let mut data: NotifyIconDataW = unsafe { std::mem::zeroed() };
        data.cb_size = std::mem::size_of::<NotifyIconDataW>() as u32;
        data.hwnd = window;
        data.uid = 1;
        data.flags = NIF_INFO;
        fill_wide(&mut data.tip, "UmaYu");
        fill_wide(&mut data.info, body);
        fill_wide(&mut data.info_title, title);
        data.info_flags = NIIF_NONE;
        let added = unsafe { notify(NIM_ADD, &mut data) };
        if added == FALSE {
            unsafe { DestroyWindow(window) };
            return Err("the shell refused the notification".into());
        }
        // The tray icon the balloon hangs off has to outlive the text on screen.
        std::thread::sleep(std::time::Duration::from_secs(6));
        unsafe { notify(NIM_DELETE, &mut data) };
        unsafe { DestroyWindow(window) };
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Randomness, reparse points and folder permissions.

    /// `FILE_ATTRIBUTE_REPARSE_POINT`: a junction, a symlink or another redirect on disk.
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    /// The invalid handle `GetFileAttributesW` returns.
    const INVALID_FILE_ATTRIBUTES: u32 = u32::MAX;
    /// `BCRYPT_USE_SYSTEM_PREFERRED_RNG`: let the OS pick its own generator.
    const BCRYPT_USE_SYSTEM_PREFERRED_RNG: u32 = 0x0000_0002;
    /// `SE_FILE_OBJECT`: the object a security call applies to.
    const SE_FILE_OBJECT: i32 = 1;
    /// `DACL_SECURITY_INFORMATION`: re-write only the discretionary ACL.
    const DACL_SECURITY_INFORMATION: u32 = 0x0000_0004;
    /// `D:P(A;OICI;FA;;;OW)`: a protected ACL that grants full access to the object's owner only,
    /// inherited by everything created inside a folder. `OW` is Owner Rights, so this holds for
    /// whichever account owns `%APPDATA%\UmaYu\…` without hard-coding a SID.
    const OWNER_ONLY_SDDL: &str = "D:P(A;OICI;FA;;;OW)";
    /// The same, for a single file (no inheritance flags).
    const OWNER_ONLY_FILE_SDDL: &str = "D:P(A;;FA;;;OW)";

    /// `BCryptGenRandom` from `bcrypt.dll`: the OS CSPRNG, straight into `buf`.
    pub fn random_bytes(buf: &mut [u8]) -> Result<(), String> {
        type BCryptGenRandomFn = unsafe extern "system" fn(*mut c_void, *mut u8, u32, u32) -> i32;
        let lib = library("bcrypt.dll");
        let proc = symbol(lib, "BCryptGenRandom");
        if proc.is_null() {
            return Err("bcrypt.dll is unavailable".into());
        }
        let generate: BCryptGenRandomFn = unsafe { std::mem::transmute(proc) };
        let len = u32::try_from(buf.len()).map_err(|_| "buffer too large".to_string())?;
        let status = unsafe {
            generate(
                std::ptr::null_mut(),
                buf.as_mut_ptr(),
                len,
                BCRYPT_USE_SYSTEM_PREFERRED_RNG,
            )
        };
        if status < 0 {
            return Err(format!("BCryptGenRandom failed (0x{status:08x})"));
        }
        Ok(())
    }

    /// Whether `path` is a junction, symlink or another reparse point: such a path can lead
    /// somewhere other than where it claims, so the bridge refuses it.
    pub fn is_reparse_point(path: &std::path::Path) -> bool {
        type GetFileAttributesWFn = unsafe extern "system" fn(*const u16) -> u32;
        let proc = symbol(library("kernel32.dll"), "GetFileAttributesW");
        if proc.is_null() {
            return false;
        }
        let attributes: GetFileAttributesWFn = unsafe { std::mem::transmute(proc) };
        let wide_path = wide(&path.to_string_lossy());
        let attributes = unsafe { attributes(wide_path.as_ptr()) };
        attributes != INVALID_FILE_ATTRIBUTES && attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }

    /// Replaces `path`'s ACL with an owner-only protected one, so other Windows accounts on this
    /// PC cannot read the assistant's key material, bridge or OpenCode data.
    pub fn restrict_path_to_current_user(path: &std::path::Path, sddl: &str) -> Result<(), String> {
        // ConvertStringSecurityDescriptorToSecurityDescriptorW takes four arguments: the SDDL
        // string, its revision, the descriptor it allocates, and a size out-parameter. Declaring
        // only three leaves the fourth register holding garbage and the call writes through it.
        type ConvertFn = unsafe extern "system" fn(*const u16, u32, *mut *mut c_void, *mut u32) -> i32;
        type GetDaclFn =
            unsafe extern "system" fn(*mut c_void, *mut c_int, *mut *mut c_void, *mut c_int) -> i32;
        type SetNamedSecurityInfoWFn = unsafe extern "system" fn(
            *mut u16,
            i32,
            u32,
            *mut c_void,
            *mut c_void,
            *mut c_void,
            *mut c_void,
        ) -> i32;
        let lib = advapi32();
        let convert_proc = symbol(lib, "ConvertStringSecurityDescriptorToSecurityDescriptorW");
        let get_dacl_proc = symbol(lib, "GetSecurityDescriptorDacl");
        let set_proc = symbol(lib, "SetNamedSecurityInfoW");
        if convert_proc.is_null() || get_dacl_proc.is_null() || set_proc.is_null() {
            return Err("advapi32.dll is missing the security API".into());
        }
        let convert: ConvertFn = unsafe { std::mem::transmute(convert_proc) };
        let get_dacl: GetDaclFn = unsafe { std::mem::transmute(get_dacl_proc) };
        let set_info: SetNamedSecurityInfoWFn = unsafe { std::mem::transmute(set_proc) };
        let sddl = wide(sddl);
        let mut descriptor: *mut c_void = std::ptr::null_mut();
        let mut size: u32 = 0;
        // 1 = SDDL_REVISION_1.
        if unsafe { convert(sddl.as_ptr(), 1, &mut descriptor, &mut size) } == 0
            || descriptor.is_null()
        {
            return Err("could not read the security descriptor".into());
        }
        // The DACL lives inside the descriptor's buffer, so the descriptor stays alive until the
        // ACL has been applied and is released afterwards.
        let mut present = 0;
        let mut acl: *mut c_void = std::ptr::null_mut();
        let mut defaulted = 0;
        let ok = unsafe { get_dacl(descriptor, &mut present, &mut acl, &mut defaulted) } != 0;
        if !ok || present == 0 || acl.is_null() {
            local_free(descriptor);
            return Err("the security descriptor has no ACL".into());
        }
        let mut name = wide(&path.to_string_lossy());
        let status = unsafe {
            set_info(
                name.as_mut_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                acl,
                std::ptr::null_mut(),
            )
        };
        local_free(descriptor);
        if status != 0 {
            return Err(format!("could not set the folder's permissions (0x{status:08x})"));
        }
        Ok(())
    }

    /// An owner-only protected ACL on a folder, inherited by everything created inside it.
    pub fn restrict_dir_to_current_user(dir: &std::path::Path) -> Result<(), String> {
        restrict_path_to_current_user(dir, OWNER_ONLY_SDDL)
    }

    /// An owner-only protected ACL on one file.
    pub fn restrict_file_to_current_user(file: &std::path::Path) -> Result<(), String> {
        restrict_path_to_current_user(file, OWNER_ONLY_FILE_SDDL)
    }
}

#[cfg(windows)]
pub use imp::*;

#[cfg(not(windows))]
mod fallback {
    /// A raw Win32 window handle, stored as an address (`isize`) so it can live in plain structs.
    pub type Hwnd = isize;

    /// Bottom-band height (physical px) of the Unity window rect used for hover reveal.
    pub const REVEAL_BAND_PX: i32 = 40;

    /// The cursor position in physical screen px, `None` when the API fails.
    pub fn cursor_pos() -> Option<(i32, i32)> {
        None
    }

    /// Finds a visible top-level window by exact title, optionally restricted to one pid.
    pub fn find_window(_pid: Option<u32>, _title: &str) -> Option<Hwnd> {
        None
    }

    /// The outer rect (physical screen px) of a window: `(left, top, right, bottom)`.
    pub fn window_rect(_hwnd: Hwnd) -> Option<[i32; 4]> {
        None
    }

    /// The inner client rect (physical screen px) of a window: `[left, top, right, bottom]`.
    pub fn window_client_rect_screen(_hwnd: Hwnd) -> Option<[i32; 4]> {
        None
    }

    /// Applies Windows 11 rounded corners + subtle DWM blur-behind / acrylic to the dock window.
    pub fn apply_dock_glass_and_corners(
        _hwnd: Hwnd,
        _width_px: i32,
        _height_px: i32,
        _radius_px: i32,
    ) {
    }

    /// Whether the window is currently minimized.
    pub fn is_iconic(_hwnd: Hwnd) -> bool {
        false
    }

    /// Whether the handle still refers to a live window.
    pub fn is_window(_hwnd: Hwnd) -> bool {
        false
    }

    /// Whether the window is genuinely revealed on screen; never true off Windows.
    pub fn is_window_revealed(_hwnd: Hwnd) -> bool {
        false
    }

    /// Grants `pid` foreground activation rights; never available off Windows.
    pub fn allow_set_foreground(_pid: u32) -> bool {
        false
    }

    /// The window that currently owns the foreground; never available off Windows.
    pub fn foreground_window() -> Option<Hwnd> {
        None
    }

    /// Raises a stage window above all normal windows; never available off Windows.
    pub fn bring_window_to_front(_hwnd: Hwnd) -> bool {
        false
    }

    /// The window's DPI scale relative to 96 dpi (1.0 = 100%); 1.0 on API failure.
    pub fn dpi_scale(_hwnd: Hwnd) -> f32 {
        1.0
    }

    /// One monitor as reported by Win32, in physical screen pixels.
    #[derive(Clone, Debug, PartialEq)]
    pub struct RawMonitor {
        /// OS device name such as `\\.\DISPLAY2`.
        pub device_name: String,
        /// Full display bounds `[left, top, right, bottom]` in physical px.
        pub monitor_rect: [i32; 4],
        /// Usable area (excludes taskbar / app bars) `[left, top, right, bottom]`.
        pub work_rect: [i32; 4],
        /// Effective DPI scale relative to 96 dpi.
        pub dpi_scale: f32,
        /// Whether Windows flagged this monitor as the primary one.
        pub is_primary: bool,
    }

    /// Every attached monitor; the layout engine's synthetic fallback covers the empty case.
    pub fn enumerate_monitors() -> Vec<RawMonitor> {
        Vec::new()
    }

    /// The OS device name of the monitor hosting a window; never available off Windows.
    pub fn window_monitor_device(_hwnd: Hwnd) -> Option<String> {
        None
    }

    /// Whether the window is maximized; never available off Windows.
    pub fn is_zoomed(_hwnd: Hwnd) -> bool {
        false
    }

    /// The frame insets around a window's client area; never available off Windows.
    pub fn window_chrome_insets(_hwnd: Hwnd) -> Option<[i32; 4]> {
        None
    }

    /// Moves and resizes a window to an exact outer rect; never available off Windows.
    pub fn set_window_outer_rect(_hwnd: Hwnd, _rect: [i32; 4], _activate: bool) -> bool {
        false
    }

    /// Resizes a window to an exact client rect; never available off Windows.
    pub fn set_window_client_rect(_hwnd: Hwnd, _client_rect: [i32; 4], _activate: bool) -> bool {
        false
    }

    /// The AppUserModelId every UmaYu toast is posted under.
    pub const TOAST_APP_ID: &str = "UmaYu.Desktop";

    /// Registers the per-user AppUserModelId a toast needs; never available off Windows.
    pub fn register_toast_aumid(_display_name: &str, _icon_path: &str) -> Result<(), String> {
        Err("toast notifications need Windows".into())
    }

    /// Tells the shell which AppUserModelId this process's notifications belong to.
    pub fn set_process_app_id() {}

    /// Shows a balloon notification; never available off Windows.
    pub fn balloon_notice(_title: &str, _body: &str) -> Result<(), String> {
        Err("toast notifications need Windows".into())
    }

    /// The startup command registered for this user; never available off Windows.
    pub fn startup_registry_read() -> Option<String> {
        None
    }

    /// Registers a login startup entry; never available off Windows.
    pub fn startup_registry_set(_exe: &std::path::Path) -> Result<(), String> {
        Err("Windows startup needs Windows".into())
    }

    /// Removes the login startup entry; nothing to remove off Windows.
    pub fn startup_registry_remove() -> Result<(), String> {
        Ok(())
    }

    /// Whether Windows disabled the startup entry; never off Windows.
    pub fn startup_task_manager_disabled() -> bool {
        false
    }

    /// DPAPI is a Windows API; nowhere else can encrypt for this user's vault.
    pub fn protect_secret(_plain: &[u8], _entropy: &[u8]) -> Result<Vec<u8>, String> {
        Err("the Windows Credential Vault needs Windows".into())
    }

    /// DPAPI is a Windows API; there is nothing to decrypt elsewhere.
    pub fn unprotect_secret(_blob: &[u8], _entropy: &[u8]) -> Result<Vec<u8>, String> {
        Err("the Windows Credential Vault needs Windows".into())
    }

    /// The Windows Credential Manager does not exist off Windows.
    pub fn credential_write(_target: &str, _user: &str, _secret: &[u8]) -> Result<(), String> {
        Err("the Windows Credential Vault needs Windows".into())
    }

    /// The Windows Credential Manager does not exist off Windows.
    pub fn credential_read(_target: &str) -> Result<Option<Vec<u8>>, String> {
        Ok(None)
    }

    /// The Windows Credential Manager does not exist off Windows.
    pub fn credential_delete(_target: &str) -> Result<(), String> {
        Ok(())
    }

    /// No dynamic library loading off Windows.
    pub fn library(_name: &str) -> *mut std::os::raw::c_void {
        std::ptr::null_mut()
    }

    /// No dynamic library loading off Windows.
    pub fn symbol(
        _lib: *mut std::os::raw::c_void,
        _name: &str,
    ) -> *mut std::os::raw::c_void {
        std::ptr::null_mut()
    }

    /// Nothing was allocated by Windows off Windows.
    pub fn local_free(_ptr: *mut std::os::raw::c_void) {}

    /// No Windows CSPRNG off Windows.
    pub fn random_bytes(_buf: &mut [u8]) -> Result<(), String> {
        Err("a Windows CSPRNG needs Windows".into())
    }

    /// Nothing is a junction off Windows.
    pub fn is_reparse_point(_path: &std::path::Path) -> bool {
        false
    }

    /// No Windows ACLs off Windows.
    pub fn restrict_path_to_current_user(
        _path: &std::path::Path,
        _sddl: &str,
    ) -> Result<(), String> {
        Err("Windows permissions need Windows".into())
    }

    /// No Windows ACLs off Windows.
    pub fn restrict_dir_to_current_user(_dir: &std::path::Path) -> Result<(), String> {
        Err("Windows permissions need Windows".into())
    }

    /// No Windows ACLs off Windows.
    pub fn restrict_file_to_current_user(_file: &std::path::Path) -> Result<(), String> {
        Err("Windows permissions need Windows".into())
    }
}

#[cfg(not(windows))]
pub use fallback::*;
