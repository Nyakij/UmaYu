//! Early Windows process hardening against DLL sideloading, legacy extension-point
//! injection, unauthorized cross-process memory reads, and automatic OS crash dumps.
//!
//! All Win32 APIs are resolved dynamically from `System32` via [`crate::win32::library`].
//! `ProcessSignaturePolicy` and `ProcessDynamicCodePolicy` are intentionally omitted so
//! vendor GPU (`wgpu`/DX12/Vulkan) drivers and shader JITs continue working normally.

use std::sync::OnceLock;

/// Current-user access mask kept on the hardened process kernel object:
/// `PROCESS_TERMINATE` (0x0001) | `SYNCHRONIZE` (0x0010_0000) |
/// `PROCESS_QUERY_LIMITED_INFORMATION` (0x1000).
/// Strips `PROCESS_VM_READ`, `PROCESS_VM_WRITE`, `PROCESS_VM_OPERATION`,
/// `PROCESS_CREATE_THREAD`, `PROCESS_DUP_HANDLE`, `WRITE_DAC`, and `DELETE`.
#[cfg(windows)]
const HARDENED_USER_PROCESS_ACCESS_MASK: u32 = 0x0010_1001;

/// Outcome of applying an individual startup hardening defense.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MitigationState {
    Applied,
    Skipped(String),
    Unsupported(u32),
    Failed(u32),
}

impl MitigationState {
    pub fn is_applied(&self) -> bool {
        matches!(self, Self::Applied)
    }
}

/// Snapshot of local and remote debugger attachment checks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct DebuggerStatus {
    pub local_debugger: bool,
    pub remote_debugger: bool,
}

/// Secret-free diagnostic snapshot of all startup process-hardening controls.
#[derive(Clone, Debug)]
pub struct ProcessHardeningReport {
    pub dll_search_order: MitigationState,
    pub image_load_policy: MitigationState,
    pub extension_point_disable: MitigationState,
    pub redirection_trust: MitigationState,
    pub process_dacl: MitigationState,
    pub error_mode_wer_suppressed: MitigationState,
}

impl ProcessHardeningReport {
    /// Number of startup process-hardening controls actively enforced.
    pub fn active_count(&self) -> usize {
        [
            &self.dll_search_order,
            &self.image_load_policy,
            &self.extension_point_disable,
            &self.redirection_trust,
            &self.process_dacl,
            &self.error_mode_wer_suppressed,
        ]
        .into_iter()
        .filter(|state| state.is_applied())
        .count()
    }

    pub fn total_count(&self) -> usize {
        6
    }
}

static HARDENING_REPORT: OnceLock<ProcessHardeningReport> = OnceLock::new();

/// Applies early process hardening exactly once per process lifetime.
/// Call at the top of `main()` before GUI/wgpu initialization.
pub fn apply_startup_hardening() -> &'static ProcessHardeningReport {
    HARDENING_REPORT.get_or_init(apply_startup_hardening_impl)
}

pub fn current_report() -> ProcessHardeningReport {
    apply_startup_hardening().clone()
}

pub fn detect_debugger_attached() -> DebuggerStatus {
    #[cfg(windows)]
    {
        use std::os::raw::{c_int, c_void};
        type IsDebuggerPresentFn = unsafe extern "system" fn() -> c_int;
        type GetCurrentProcessFn = unsafe extern "system" fn() -> *mut c_void;
        type CheckRemoteFn = unsafe extern "system" fn(*mut c_void, *mut c_int) -> c_int;

        let k32 = crate::win32::library("kernel32.dll");
        let local_debugger = {
            let p = crate::win32::symbol(k32, "IsDebuggerPresent");
            if p.is_null() {
                false
            } else {
                let f: IsDebuggerPresentFn = unsafe { std::mem::transmute(p) };
                unsafe { f() != 0 }
            }
        };
        let remote_debugger = {
            let gp = crate::win32::symbol(k32, "GetCurrentProcess");
            let cr = crate::win32::symbol(k32, "CheckRemoteDebuggerPresent");
            if gp.is_null() || cr.is_null() {
                false
            } else {
                let get_proc: GetCurrentProcessFn = unsafe { std::mem::transmute(gp) };
                let check_remote: CheckRemoteFn = unsafe { std::mem::transmute(cr) };
                let mut flag: c_int = 0;
                unsafe { check_remote(get_proc(), &mut flag) != 0 && flag != 0 }
            }
        };
        DebuggerStatus {
            local_debugger,
            remote_debugger,
        }
    }
    #[cfg(not(windows))]
    {
        DebuggerStatus::default()
    }
}

#[cfg(windows)]
fn apply_startup_hardening_impl() -> ProcessHardeningReport {
    let debugger_at_startup = detect_debugger_attached();
    let dll_search_order = lock_dll_search_order();
    let (image_load_policy, extension_point_disable, redirection_trust) =
        apply_mitigation_policies();
    let process_dacl = harden_process_dacl(debugger_at_startup.local_debugger);
    let error_mode_wer_suppressed = suppress_error_dialogs_and_wer();

    ProcessHardeningReport {
        dll_search_order,
        image_load_policy,
        extension_point_disable,
        redirection_trust,
        process_dacl,
        error_mode_wer_suppressed,
    }
}

#[cfg(not(windows))]
fn apply_startup_hardening_impl() -> ProcessHardeningReport {
    ProcessHardeningReport {
        dll_search_order: MitigationState::Unsupported(0),
        image_load_policy: MitigationState::Unsupported(0),
        extension_point_disable: MitigationState::Unsupported(0),
        redirection_trust: MitigationState::Unsupported(0),
        process_dacl: MitigationState::Unsupported(0),
        error_mode_wer_suppressed: MitigationState::Unsupported(0),
    }
}

#[cfg(windows)]
fn last_os_code() -> u32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0) as u32
}

#[cfg(windows)]
fn lock_dll_search_order() -> MitigationState {
    use std::os::raw::c_int;
    const LOAD_LIBRARY_SEARCH_SYSTEM32: u32 = 0x0000_0800;
    type SetDefaultDllDirsFn = unsafe extern "system" fn(u32) -> c_int;
    type SetDllDirWFn = unsafe extern "system" fn(*const u16) -> c_int;

    let k32 = crate::win32::library("kernel32.dll");
    let set_default_proc = crate::win32::symbol(k32, "SetDefaultDllDirectories");
    let set_dir_proc = crate::win32::symbol(k32, "SetDllDirectoryW");
    if set_default_proc.is_null() || set_dir_proc.is_null() {
        return MitigationState::Unsupported(0);
    }
    let set_default: SetDefaultDllDirsFn = unsafe { std::mem::transmute(set_default_proc) };
    let set_dir: SetDllDirWFn = unsafe { std::mem::transmute(set_dir_proc) };
    if unsafe { set_default(LOAD_LIBRARY_SEARCH_SYSTEM32) } == 0 {
        return MitigationState::Failed(last_os_code());
    }
    let empty: [u16; 1] = [0];
    if unsafe { set_dir(empty.as_ptr()) } == 0 {
        return MitigationState::Failed(last_os_code());
    }
    MitigationState::Applied
}

#[cfg(windows)]
fn apply_mitigation_policies() -> (MitigationState, MitigationState, MitigationState) {
    use std::os::raw::{c_int, c_void};
    const PROCESS_EXTENSION_POINT_DISABLE_POLICY: i32 = 6;
    const PROCESS_IMAGE_LOAD_POLICY: i32 = 10;
    const PROCESS_REDIRECTION_TRUST_POLICY: i32 = 16;
    const IMAGE_LOAD_FLAGS: u32 = 0b0111; // NoRemote | NoLowMandatoryLabel | PreferSystem32
    const EXTENSION_DISABLE_FLAGS: u32 = 0b0001;
    const REDIRECTION_TRUST_FLAGS: u32 = 0b0001;
    const ERROR_NOT_SUPPORTED: u32 = 50;
    const ERROR_INVALID_PARAMETER: u32 = 87;

    type SetPolicyFn = unsafe extern "system" fn(i32, *const c_void, usize) -> c_int;
    let proc = crate::win32::symbol(
        crate::win32::library("kernel32.dll"),
        "SetProcessMitigationPolicy",
    );
    if proc.is_null() {
        return (
            MitigationState::Unsupported(0),
            MitigationState::Unsupported(0),
            MitigationState::Unsupported(0),
        );
    }
    let set_policy: SetPolicyFn = unsafe { std::mem::transmute(proc) };

    let image_load = {
        let flags = IMAGE_LOAD_FLAGS;
        let ok = unsafe {
            set_policy(
                PROCESS_IMAGE_LOAD_POLICY,
                (&flags as *const u32).cast(),
                std::mem::size_of::<u32>(),
            )
        };
        if ok != 0 {
            MitigationState::Applied
        } else {
            MitigationState::Failed(last_os_code())
        }
    };

    let extension_disable = {
        let flags = EXTENSION_DISABLE_FLAGS;
        let ok = unsafe {
            set_policy(
                PROCESS_EXTENSION_POINT_DISABLE_POLICY,
                (&flags as *const u32).cast(),
                std::mem::size_of::<u32>(),
            )
        };
        if ok != 0 {
            MitigationState::Applied
        } else {
            MitigationState::Failed(last_os_code())
        }
    };

    let redirection_trust = {
        let flags = REDIRECTION_TRUST_FLAGS;
        let ok = unsafe {
            set_policy(
                PROCESS_REDIRECTION_TRUST_POLICY,
                (&flags as *const u32).cast(),
                std::mem::size_of::<u32>(),
            )
        };
        if ok != 0 {
            MitigationState::Applied
        } else {
            let code = last_os_code();
            if code == ERROR_INVALID_PARAMETER || code == ERROR_NOT_SUPPORTED {
                MitigationState::Unsupported(code)
            } else {
                MitigationState::Failed(code)
            }
        }
    };

    (image_load, extension_disable, redirection_trust)
}

#[cfg(windows)]
fn harden_process_dacl(local_debugger_present: bool) -> MitigationState {
    use std::os::raw::{c_int, c_void};
    const SE_KERNEL_OBJECT: i32 = 6;
    const DACL_SECURITY_INFORMATION: u32 = 0x0000_0004;
    const PROTECTED_DACL_SECURITY_INFORMATION: u32 = 0x8000_0000;

    if cfg!(debug_assertions) && local_debugger_present {
        return MitigationState::Skipped("debug_debugger_attached".to_string());
    }
    let Some(user_sid) = crate::win32::current_user_sid() else {
        return MitigationState::Failed(last_os_code());
    };

    type GetCurrentProcessFn = unsafe extern "system" fn() -> *mut c_void;
    type ConvertFn =
        unsafe extern "system" fn(*const u16, u32, *mut *mut c_void, *mut u32) -> c_int;
    type GetDaclFn =
        unsafe extern "system" fn(*mut c_void, *mut c_int, *mut *mut c_void, *mut c_int) -> c_int;
    type SetSecurityInfoFn = unsafe extern "system" fn(
        *mut c_void,
        i32,
        u32,
        *mut c_void,
        *mut c_void,
        *mut c_void,
        *mut c_void,
    ) -> u32;

    let k32 = crate::win32::library("kernel32.dll");
    let adv = crate::win32::library("advapi32.dll");
    let gp = crate::win32::symbol(k32, "GetCurrentProcess");
    let cp = crate::win32::symbol(adv, "ConvertStringSecurityDescriptorToSecurityDescriptorW");
    let dp = crate::win32::symbol(adv, "GetSecurityDescriptorDacl");
    let sp = crate::win32::symbol(adv, "SetSecurityInfo");
    if gp.is_null() || cp.is_null() || dp.is_null() || sp.is_null() {
        return MitigationState::Unsupported(0);
    }
    let get_process: GetCurrentProcessFn = unsafe { std::mem::transmute(gp) };
    let convert: ConvertFn = unsafe { std::mem::transmute(cp) };
    let get_dacl: GetDaclFn = unsafe { std::mem::transmute(dp) };
    let set_info: SetSecurityInfoFn = unsafe { std::mem::transmute(sp) };

    let sddl_w: Vec<u16> = format!(
        "D:P(A;;{HARDENED_USER_PROCESS_ACCESS_MASK:#010x};;;{user_sid})(A;;GA;;;SY)\0"
    )
    .encode_utf16()
    .collect();
    let mut sd: *mut c_void = std::ptr::null_mut();
    let mut sd_len = 0u32;
    if unsafe { convert(sddl_w.as_ptr(), 1, &mut sd, &mut sd_len) } == 0 || sd.is_null() {
        return MitigationState::Failed(last_os_code());
    }
    let mut present: c_int = 0;
    let mut defaulted: c_int = 0;
    let mut dacl: *mut c_void = std::ptr::null_mut();
    let ok = unsafe { get_dacl(sd, &mut present, &mut dacl, &mut defaulted) } != 0;
    let state = if !ok || present == 0 || dacl.is_null() {
        MitigationState::Failed(last_os_code())
    } else {
        let status = unsafe {
            set_info(
                get_process(),
                SE_KERNEL_OBJECT,
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                dacl,
                std::ptr::null_mut(),
            )
        };
        if status == 0 {
            MitigationState::Applied
        } else {
            MitigationState::Failed(status)
        }
    };
    crate::win32::local_free(sd);
    state
}

#[cfg(windows)]
fn suppress_error_dialogs_and_wer() -> MitigationState {
    const SEM_FAILCRITICALERRORS: u32 = 0x0001;
    const SEM_NOGPFAULTERRORBOX: u32 = 0x0002;
    const WER_FAULT_REPORTING_FLAG_NOHEAP: u32 = 0x0001;
    const WER_FAULT_REPORTING_NO_UI: u32 = 0x0020;

    type GetErrorModeFn = unsafe extern "system" fn() -> u32;
    type SetErrorModeFn = unsafe extern "system" fn(u32) -> u32;
    type WerSetFlagsFn = unsafe extern "system" fn(u32) -> i32;

    let k32 = crate::win32::library("kernel32.dll");
    let get_mode_p = crate::win32::symbol(k32, "GetErrorMode");
    let set_mode_p = crate::win32::symbol(k32, "SetErrorMode");
    if get_mode_p.is_null() || set_mode_p.is_null() {
        return MitigationState::Unsupported(0);
    }
    let get_mode: GetErrorModeFn = unsafe { std::mem::transmute(get_mode_p) };
    let set_mode: SetErrorModeFn = unsafe { std::mem::transmute(set_mode_p) };
    unsafe {
        let existing = get_mode();
        set_mode(existing | SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX);
    }
    let wer_p = crate::win32::symbol(k32, "WerSetFlags");
    if !wer_p.is_null() {
        let wer_set: WerSetFlagsFn = unsafe { std::mem::transmute(wer_p) };
        unsafe {
            let _ = wer_set(WER_FAULT_REPORTING_FLAG_NOHEAP | WER_FAULT_REPORTING_NO_UI);
        }
    }
    MitigationState::Applied
}
