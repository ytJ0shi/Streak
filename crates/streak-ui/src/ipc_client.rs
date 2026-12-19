//! Client for the recorder's named pipe: one JSON line out, one JSON line back, 1 s timeout.

use std::fs::OpenOptions;
use std::io::{BufReader, Write};
use std::sync::mpsc;
use std::time::{Duration, Instant};
use streak_core::ipc::{Request, Response, pipe_name, read_line_capped};

const TIMEOUT: Duration = Duration::from_secs(1);

fn exchange(line: &str) -> Result<String, String> {
    let deadline = Instant::now() + TIMEOUT;
    let name = pipe_name();
    let mut pipe = loop {
        match OpenOptions::new().read(true).write(true).open(&name) {
            Ok(f) => break f,
            // ERROR_PIPE_BUSY (231): all server instances are busy, retry briefly.
            Err(e) if e.raw_os_error() == Some(231) && Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) => return Err(format!("recorder not running ({e})")),
        }
    };
    pipe.write_all(line.as_bytes()).map_err(|e| e.to_string())?;
    pipe.write_all(b"\n").map_err(|e| e.to_string())?;
    let out = read_line_capped(&mut BufReader::new(pipe)).map_err(|e| e.to_string())?;
    Ok(out.unwrap_or_default())
}

pub fn request(req: &Request) -> Result<Response, String> {
    let line = serde_json::to_string(req).map_err(|e| e.to_string())?;
    let (tx, rx) = mpsc::channel();
    // The read blocks without a timeout, so run it on a helper thread and give up after 1 s.
    std::thread::spawn(move || {
        let _ = tx.send(exchange(&line));
    });
    let reply = rx
        .recv_timeout(TIMEOUT + Duration::from_millis(100))
        .map_err(|_| "recorder timed out".to_string())??;
    serde_json::from_str(reply.trim()).map_err(|e| format!("bad reply: {e}"))
}
