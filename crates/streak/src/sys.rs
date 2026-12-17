//! Small Win32 helpers: local time, process stats, Ctrl+C handling, notification sound.

use std::sync::atomic::{AtomicU32, Ordering};
use windows::Win32::Foundation::FILETIME;
use windows::Win32::System::Console::SetConsoleCtrlHandler;
use windows::Win32::System::Diagnostics::Debug::MessageBeep;
use windows::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Threading::{GetCurrentProcess, GetCurrentThreadId, GetProcessTimes};
use windows::Win32::UI::WindowsAndMessaging::{MB_ICONASTERISK, PostThreadMessageW, WM_QUIT};
use windows::core::BOOL;

static MAIN_THREAD: AtomicU32 = AtomicU32::new(0);

/// Local time formatted as `YYYY-MM-DD_HH-MM-SS`, safe for file names.
pub fn local_timestamp() -> String {
    // SAFETY: plain query without arguments.
    let t = unsafe { GetLocalTime() };
    format!(
        "{:04}-{:02}-{:02}_{:02}-{:02}-{:02}",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond
    )
}

/// Total CPU time (kernel + user) of this process in 100 ns units.
pub fn process_cpu_100ns() -> u64 {
    let (mut c, mut e, mut k, mut u) = (
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
    );
    // SAFETY: valid out pointers; the pseudo handle needs no closing.
    let ok = unsafe { GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut k, &mut u) };
    if ok.is_err() {
        return 0;
    }
    let f = |t: FILETIME| (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
    f(k) + f(u)
}

/// Working set of this process in bytes.
pub fn working_set_bytes() -> usize {
    let mut pmc = PROCESS_MEMORY_COUNTERS {
        cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        ..Default::default()
    };
    // SAFETY: pmc is a valid, correctly sized out structure.
    let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut pmc, pmc.cb) };
    if ok.as_bool() { pmc.WorkingSetSize } else { 0 }
}

/// Short system sound signalling a successful save.
pub fn beep_ok() {
    // SAFETY: no pointers involved.
    let _ = unsafe { MessageBeep(MB_ICONASTERISK) };
}

unsafe extern "system" fn ctrl_handler(_ty: u32) -> BOOL {
    let tid = MAIN_THREAD.load(Ordering::Relaxed);
    if tid != 0 {
        // SAFETY: posts a thread message; no memory is shared.
        let _ = unsafe { PostThreadMessageW(tid, WM_QUIT, Default::default(), Default::default()) };
    }
    BOOL::from(true)
}

/// Makes Ctrl+C / console close post `WM_QUIT` to the calling (main) thread.
pub fn install_ctrl_handler() {
    // SAFETY: GetCurrentThreadId has no preconditions; the handler is a valid extern fn.
    unsafe {
        MAIN_THREAD.store(GetCurrentThreadId(), Ordering::Relaxed);
        if let Err(e) = SetConsoleCtrlHandler(Some(ctrl_handler), true) {
            tracing::warn!("SetConsoleCtrlHandler failed: {e}");
        }
    }
}
