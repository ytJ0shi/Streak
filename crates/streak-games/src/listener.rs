//! tiny_http GSI listener on 127.0.0.1 deriving events from CS2 payloads.
use crate::{GameEvent, events::Tracker, now_us};
use anyhow::{Result, anyhow};
use serde_json::Value;
use std::{io::Read, sync::Arc, thread::JoinHandle};

/// GSI payloads are a few KB; anything above this is rejected.
const MAX_BODY: u64 = 1024 * 1024;

pub struct Cs2Integration {
    server: Arc<tiny_http::Server>,
    thread: Option<JoinHandle<()>>,
}

impl Cs2Integration {
    pub fn start(
        port: u16,
        token: String,
        sink: impl Fn(GameEvent) + Send + 'static,
    ) -> Result<Self> {
        let server = Arc::new(
            tiny_http::Server::http(("127.0.0.1", port))
                .map_err(|e| anyhow!("GSI listener on 127.0.0.1:{port}: {e}"))?,
        );
        let srv = server.clone();
        let thread = std::thread::Builder::new()
            .name("streak-gsi".into())
            .spawn(move || {
                let mut tracker = Tracker::default();
                for mut req in srv.incoming_requests() {
                    if req.body_length().is_some_and(|n| n > MAX_BODY as usize) {
                        let _ = req.respond(tiny_http::Response::empty(413));
                        continue;
                    }
                    let mut body = String::new();
                    let _ = req.as_reader().take(MAX_BODY).read_to_string(&mut body);
                    let ts_us = now_us();
                    let _ = req.respond(tiny_http::Response::empty(200)); // respond immediately
                    let Ok(p) = serde_json::from_str::<Value>(&body) else {
                        continue;
                    };
                    if p.pointer("/auth/token").and_then(Value::as_str) != Some(token.as_str()) {
                        continue;
                    }
                    for kind in tracker.feed(&p) {
                        sink(GameEvent {
                            game: "CS2",
                            kind,
                            ts_us,
                            detail: None,
                        });
                    }
                }
            })?;
        Ok(Self {
            server,
            thread: Some(thread),
        })
    }

    pub fn stop(&mut self) {
        self.server.unblock();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for Cs2Integration {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{Read, Write},
        net::TcpStream,
        sync::mpsc,
        time::Duration,
    };

    fn post(port: u16, body: &str) -> String {
        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        write!(
            s,
            "POST / HTTP/1.1\r\nHost: x\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        let mut r = String::new();
        let _ = s.read_to_string(&mut r);
        r
    }

    fn payload(token: &str, rk: i64) -> String {
        format!(
            r#"{{"auth":{{"token":"{token}"}},"provider":{{"steamid":"1"}},"player":{{"steamid":"1","state":{{"health":100,"round_kills":{rk},"round_killhs":0}}}}}}"#
        )
    }

    #[test]
    fn oversized_body_rejected() {
        let port = crate::pick_port(std::env::temp_dir().as_path(), 39820);
        let (tx, rx) = mpsc::channel();
        let mut g = Cs2Integration::start(port, "good".into(), move |e| {
            let _ = tx.send(e);
        })
        .unwrap();
        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        write!(
            s,
            "POST / HTTP/1.1\r\nHost: x\r\nContent-Length: 5000000\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
        let mut r = String::new();
        let _ = s.read_to_string(&mut r);
        assert!(r.contains("413"), "{r}");
        assert!(rx.try_recv().is_err());
        g.stop();
    }

    #[test]
    fn listener_validates_token_and_emits() {
        let port = crate::pick_port(std::env::temp_dir().as_path(), 39800);
        let (tx, rx) = mpsc::channel();
        let mut g = Cs2Integration::start(port, "good".into(), move |e| {
            let _ = tx.send(e);
        })
        .unwrap();
        assert!(post(port, &payload("good", 0)).contains("200"));
        assert!(post(port, &payload("bad", 3)).contains("200"));
        assert!(post(port, &payload("good", 1)).contains("200"));
        let e = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(e.kind, streak_core::clip_policy::EventKind::Kill);
        assert_eq!(e.game, "CS2");
        assert!(rx.try_recv().is_err());
        g.stop();
    }
}
