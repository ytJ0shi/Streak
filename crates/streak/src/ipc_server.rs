//! Named-pipe server for the UI (`streak_core::ipc`): one thread per client, newline-delimited JSON.
//! Requests are executed on the main thread (which owns all recorder state); client threads just wait for the reply.

use std::fs::File;
use std::io::{BufReader, Read, Write};
use std::os::windows::io::FromRawHandle;
use std::sync::mpsc::{Sender, channel};
use std::time::Duration;
use streak_core::ipc::{Request, Response, pipe_name, read_line_capped};
use windows::Win32::Foundation::{ERROR_PIPE_CONNECTED, HANDLE, HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows::Win32::Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
    PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
};
use windows::core::HSTRING;

/// A request plus the channel for its reply; handled on the main thread.
pub struct IpcMsg {
    pub req: Request,
    pub reply: Sender<Response>,
}

const REPLY_TIMEOUT: Duration = Duration::from_secs(10);
/// Only SYSTEM and the pipe owner (the current user) may connect.
const SDDL: &str = "D:P(A;;GA;;;SY)(A;;GA;;;OW)";

fn create_instance(first: bool) -> std::io::Result<File> {
    let mut sd = PSECURITY_DESCRIPTOR::default();
    // SAFETY: SDDL is a valid string; sd receives a LocalAlloc'd descriptor that is freed below.
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            &HSTRING::from(SDDL),
            SDDL_REVISION_1,
            &mut sd,
            None,
        )
    }
    .map_err(std::io::Error::other)?;
    let sa = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: sd.0,
        bInheritHandle: false.into(),
    };
    // SAFETY: the name and attributes are valid for the duration of the call.
    let h = unsafe {
        CreateNamedPipeW(
            &HSTRING::from(pipe_name()),
            if first {
                PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE
            } else {
                PIPE_ACCESS_DUPLEX
            },
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            PIPE_UNLIMITED_INSTANCES,
            64 * 1024,
            64 * 1024,
            0,
            Some(&sa),
        )
    };
    // SAFETY: sd was allocated by the conversion call above; the pipe keeps its own copy.
    unsafe { LocalFree(Some(HLOCAL(sd.0))) };
    if h == HANDLE(-1isize as *mut _) || h.is_invalid() {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: h is a freshly created, owned pipe handle.
    Ok(unsafe { File::from_raw_handle(h.0) })
}

fn connect(pipe: &File) -> bool {
    use std::os::windows::io::AsRawHandle;
    let h = HANDLE(pipe.as_raw_handle());
    // SAFETY: h is a valid pipe handle; blocking connect (no OVERLAPPED).
    match unsafe { ConnectNamedPipe(h, None) } {
        Ok(()) => true,
        Err(e) => e.code() == ERROR_PIPE_CONNECTED.to_hresult(),
    }
}

/// Starts the accept loop on a background thread.
pub fn spawn(tx: Sender<IpcMsg>) {
    let _ = std::thread::Builder::new()
        .name("ipc-accept".into())
        .spawn(move || {
            let mut next = match create_instance(true) {
                Ok(p) => p,
                Err(e) => {
                    tracing::error!("ipc: creating pipe failed (name taken by another process?): {e}");
                    return;
                }
            };
            tracing::info!("ipc: listening on {}", pipe_name());
            loop {
                let ok = connect(&next);
                let cur = next;
                next = match create_instance(false) {
                    Ok(p) => p,
                    Err(e) => {
                        tracing::error!("ipc: creating pipe failed: {e}");
                        return;
                    }
                };
                if !ok {
                    continue;
                }
                let tx = tx.clone();
                let _ = std::thread::Builder::new()
                    .name("ipc-client".into())
                    .spawn(move || {
                        let Ok(w) = cur.try_clone() else { return };
                        serve(cur, w, |req| forward(&tx, req));
                    });
            }
        });
}

fn forward(tx: &Sender<IpcMsg>, req: Request) -> Response {
    let (reply, rx) = channel();
    if tx.send(IpcMsg { req, reply }).is_err() {
        return err("Streak is shutting down");
    }
    crate::sys::wake_main();
    rx.recv_timeout(REPLY_TIMEOUT)
        .unwrap_or_else(|_| err("Streak did not respond"))
}

fn err(m: &str) -> Response {
    Response::Error { message: m.into() }
}

/// Reads request lines from `r`, answers each with one line on `w`, until EOF.
pub fn serve(r: impl Read, mut w: impl Write, dispatch: impl Fn(Request) -> Response) {
    let mut r = BufReader::new(r);
    while let Ok(Some(line)) = read_line_capped(&mut r) {
        if line.trim().is_empty() {
            continue;
        }
        let resp = match serde_json::from_str::<Request>(&line) {
            Ok(req) => dispatch(req),
            Err(e) => err(&format!("bad request: {e}")),
        };
        let Ok(mut s) = serde_json::to_string(&resp) else {
            return;
        };
        s.push('\n');
        if w.write_all(s.as_bytes()).and_then(|()| w.flush()).is_err() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn serves_lines_and_rejects_garbage() {
        let input = b"{\"type\":\"set_paused\",\"paused\":true}\nnope\n{\"type\":\"save_clip\"}\n";
        let mut out = Vec::new();
        serve(Cursor::new(&input[..]), &mut out, |r| match r {
            Request::SetPaused { paused: true } => Response::Ok,
            _ => err("x"),
        });
        let lines: Vec<&str> = std::str::from_utf8(&out).unwrap().lines().collect();
        assert_eq!(lines[0], r#"{"type":"ok"}"#);
        assert!(lines[1].contains("bad request"));
        assert!(lines[2].contains("\"error\""));
    }
}
