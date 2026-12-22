//! Small Win32 helpers: local time, process stats, Ctrl+C handling, console, single instance.

use std::sync::atomic::{AtomicU32, Ordering};
use windows::Win32::Foundation::FILETIME;
use windows::Win32::System::Console::SetConsoleCtrlHandler;
use windows::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Threading::{GetCurrentProcess, GetCurrentThreadId, GetProcessTimes};
use windows::Win32::UI::WindowsAndMessaging::{PostThreadMessageW, WM_APP, WM_QUIT};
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

/// Wakes the main thread's message loop (used by worker threads after posting an event).
pub fn wake_main() {
    let tid = MAIN_THREAD.load(Ordering::Relaxed);
    if tid != 0 {
        // SAFETY: posts a thread message; no memory is shared.
        let _ = unsafe { PostThreadMessageW(tid, WM_APP, Default::default(), Default::default()) };
    }
}

/// Opens a console for `--console` in the windows-subsystem release build.
#[cfg(not(debug_assertions))]
pub fn attach_console() {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::Console::{
        ATTACH_PARENT_PROCESS, AllocConsole, AttachConsole, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE,
        SetStdHandle,
    };
    // SAFETY: console APIs without pointer arguments besides valid handles.
    unsafe {
        if AttachConsole(ATTACH_PARENT_PROCESS).is_err() {
            let _ = AllocConsole();
        }
        if let Ok(f) = std::fs::OpenOptions::new().write(true).open("CONOUT$") {
            let h = HANDLE(f.as_raw_handle());
            let _ = SetStdHandle(STD_OUTPUT_HANDLE, h);
            let _ = SetStdHandle(STD_ERROR_HANDLE, h);
            std::mem::forget(f);
        }
    }
}

/// True if the process has a console window.
pub fn has_console() -> bool {
    // SAFETY: no arguments.
    !unsafe { windows::Win32::System::Console::GetConsoleWindow() }
        .0
        .is_null()
}

/// Opts the process into per-monitor DPI awareness (crisp toast and tray menus).
pub fn set_dpi_aware() {
    use windows::Win32::UI::HiDpi::{
        DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
    };
    // SAFETY: constant argument.
    let _ = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
}

/// Creates the single-instance mutex. Returns false if another instance already owns it.
pub fn acquire_single_instance() -> bool {
    use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError};
    use windows::Win32::System::Threading::CreateMutexW;
    use windows::core::HSTRING;
    // Debug aid for side-by-side test runs.
    if std::env::var_os("STREAK_DEBUG_MULTI").is_some() {
        return true;
    }
    // SAFETY: static name; the handle is intentionally leaked for the process lifetime.
    unsafe {
        match CreateMutexW(
            None,
            false,
            &HSTRING::from(streak_core::ipc::RECORDER_MUTEX),
        ) {
            Ok(_h) => GetLastError() != ERROR_ALREADY_EXISTS,
            Err(_) => true,
        }
    }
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
