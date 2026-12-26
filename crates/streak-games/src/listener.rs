//! Minimal loopback-only HTTP listener for CS2 GSI posts, deriving events from the payloads.
//!
//! One request per connection, served one at a time. Sockets are polled non-blocking so that the overall
//! request deadline and `stop()` are honoured no matter how slowly a client sends.
use crate::{GameEvent, events::Tracker, now_us};
use anyhow::{Context, Result};
use serde_json::Value;
use std::{
    io::{self, Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

/// Request line plus headers, including the blank line.
const MAX_HEADER: usize = 8 * 1024;
/// GSI payloads are a few KB; anything above this is rejected.
const MAX_BODY: usize = 1024 * 1024;
/// Total time a client gets to send one request and take the response.
const DEADLINE: Duration = Duration::from_secs(2);
const POLL: Duration = Duration::from_millis(5);

pub struct Cs2Integration {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Cs2Integration {
    pub fn start(
        port: u16,
        token: String,
        sink: impl Fn(GameEvent) + Send + 'static,
    ) -> Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", port))
            .with_context(|| format!("GSI listener on 127.0.0.1:{port}"))?;
        let addr = listener.local_addr()?;
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = stop.clone();
        let thread = std::thread::Builder::new()
            .name("streak-gsi".into())
            .spawn(move || {
                let mut tracker = Tracker::default();
                for conn in listener.incoming() {
                    if stopping.load(Ordering::SeqCst) {
                        break;
                    }
                    let Ok(conn) = conn else {
                        std::thread::sleep(POLL); // don't spin on a persistent accept error
                        continue;
                    };
                    let Some(body) = serve(conn, &stopping) else {
                        continue;
                    };
                    let ts_us = now_us();
                    let Ok(p) = serde_json::from_slice::<Value>(&body) else {
                        continue;
                    };
                    if p.pointer("/auth/token").and_then(Value::as_str) != Some(token.as_str()) {
                        continue;
                    }
                    for (kind, weapon) in tracker.feed(&p) {
                        sink(GameEvent {
                            game: "CS2",
                            kind,
                            ts_us,
                            detail: None,
                            weapon,
                        });
                    }
                }
            })?;
        Ok(Self {
            addr,
            stop,
            thread: Some(thread),
        })
    }

    pub fn stop(&mut self) {
        let Some(t) = self.thread.take() else {
            return;
        };
        self.stop.store(true, Ordering::SeqCst);
        // Wakes a blocking accept.
        let _ = TcpStream::connect_timeout(&self.addr, Duration::from_millis(500));
        let _ = t.join();
    }
}

impl Drop for Cs2Integration {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Reads one request and answers it. Returns the body of an accepted request.
fn serve(mut conn: TcpStream, stop: &AtomicBool) -> Option<Vec<u8>> {
    conn.set_nonblocking(true).ok()?;
    let mut io = Io {
        conn: &mut conn,
        deadline: Instant::now() + DEADLINE,
        stop,
    };
    let (status, body) = match read_request(&mut io) {
        Ok(body) => ("200 OK", Some(body)),
        Err(Some(status)) => (status, None),
        Err(None) => return None,
    };
    // Respond before the payload is processed.
    let _ = io.write(
        format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes(),
    );
    body
}

struct Io<'a> {
    conn: &'a mut TcpStream,
    deadline: Instant,
    stop: &'a AtomicBool,
}

impl Io<'_> {
    /// Runs `op` until it stops returning `WouldBlock`, the deadline passes or the listener stops.
    fn poll(&mut self, mut op: impl FnMut(&mut TcpStream) -> io::Result<usize>) -> Option<usize> {
        loop {
            if self.stop.load(Ordering::SeqCst) || Instant::now() >= self.deadline {
                return None;
            }
            match op(self.conn) {
                Ok(0) => return None,
                Ok(n) => return Some(n),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => std::thread::sleep(POLL),
                Err(_) => return None,
            }
        }
    }

    fn read(&mut self, buf: &mut [u8]) -> Option<usize> {
        self.poll(|c| c.read(buf))
    }

    fn write(&mut self, mut data: &[u8]) -> Option<()> {
        while !data.is_empty() {
            let n = self.poll(|c| c.write(data))?;
            data = &data[n..];
        }
        Some(())
    }
}

/// `Err(Some(status))` is answered with that status, `Err(None)` just drops the connection.
fn read_request(io: &mut Io) -> Result<Vec<u8>, Option<&'static str>> {
    let mut buf = vec![0; MAX_HEADER];
    let mut len = 0;
    let head_len = loop {
        if len == buf.len() {
            return Err(Some("431 Request Header Fields Too Large"));
        }
        len += io.read(&mut buf[len..]).ok_or(None)?;
        if let Some(i) = buf[..len].windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
    };
    let (body_len, expect_continue) = parse_head(&buf[..head_len]).map_err(Some)?;

    let mut body = buf[head_len..len].to_vec();
    body.truncate(body_len);
    let mut have = body.len();
    if expect_continue && have < body_len {
        io.write(b"HTTP/1.1 100 Continue\r\n\r\n").ok_or(None)?;
    }
    body.resize(body_len, 0);
    while have < body_len {
        have += io.read(&mut body[have..]).ok_or(None)?;
    }
    Ok(body)
}

/// Returns the body length (checked against [`MAX_BODY`]) and whether `100 Continue` was asked for.
fn parse_head(head: &[u8]) -> Result<(usize, bool), &'static str> {
    const BAD: &str = "400 Bad Request";
    let head = std::str::from_utf8(head).map_err(|_| BAD)?;
    let mut body_len = None;
    let mut expect_continue = false;
    // The first line is the request line.
    for line in head.split("\r\n").skip(1).filter(|l| !l.is_empty()) {
        let (name, value) = line.split_once(':').ok_or(BAD)?;
        if name.is_empty() || name.contains(|c: char| c.is_ascii_whitespace()) {
            return Err(BAD);
        }
        let value = value.trim_matches([' ', '\t']);
        if name.eq_ignore_ascii_case("transfer-encoding") {
            return Err("501 Not Implemented");
        } else if name.eq_ignore_ascii_case("content-length") {
            if body_len.is_some() || value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit())
            {
                return Err(BAD);
            }
            // Only digits, so a parse error means overflow.
            body_len = Some(value.parse::<usize>().unwrap_or(usize::MAX));
        } else if name.eq_ignore_ascii_case("expect") {
            expect_continue = value.eq_ignore_ascii_case("100-continue");
        }
    }
    match body_len {
        None => Err("411 Length Required"),
        Some(n) if n > MAX_BODY => Err("413 Content Too Large"),
        Some(n) => Ok((n, expect_continue)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::{self, Receiver};

    fn start() -> (Cs2Integration, u16, Receiver<GameEvent>) {
        let (tx, rx) = mpsc::channel();
        let g = Cs2Integration::start(0, "good".into(), move |e| {
            let _ = tx.send(e);
        })
        .unwrap();
        let port = g.addr.port();
        (g, port, rx)
    }

    fn connect(port: u16) -> TcpStream {
        let s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        s
    }

    fn response(s: &mut TcpStream) -> String {
        let mut r = String::new();
        let _ = s.read_to_string(&mut r);
        r
    }

    fn send(port: u16, request: &str) -> String {
        let mut s = connect(port);
        s.write_all(request.as_bytes()).unwrap();
        response(&mut s)
    }

    fn post(port: u16, body: &str) -> String {
        send(
            port,
            &format!(
                "POST / HTTP/1.1\r\nHost: x\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            ),
        )
    }

    fn payload(token: &str, rk: i64) -> String {
        format!(
            r#"{{"auth":{{"token":"{token}"}},"provider":{{"steamid":"1"}},"player":{{"steamid":"1","state":{{"health":100,"round_kills":{rk},"round_killhs":0}}}}}}"#
        )
    }

    /// A kill by the good token is derived, i.e. the listener still serves.
    fn assert_serves(port: u16, rx: &Receiver<GameEvent>) {
        assert!(post(port, &payload("good", 0)).contains("200"));
        assert!(post(port, &payload("good", 1)).contains("200"));
        let e = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(e.kind, streak_core::clip_policy::EventKind::Kill);
        assert_eq!(e.game, "CS2");
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn valid_post_emits() {
        let (_g, port, rx) = start();
        assert_serves(port, &rx);
    }

    #[test]
    fn wrong_token_ignored() {
        let (_g, port, rx) = start();
        assert!(post(port, &payload("good", 0)).contains("200"));
        assert!(post(port, &payload("bad", 3)).contains("200"));
        assert!(post(port, &payload("good", 0)).contains("200"));
        assert!(rx.try_recv().is_err());
        assert_serves(port, &rx);
    }

    #[test]
    fn bad_framing_rejected() {
        let (_g, port, rx) = start();
        for (headers, status) in [
            ("Content-Length: 5000000", "413"),
            ("Content-Length: 18446744073709551615", "413"),
            ("Content-Length: 999999999999999999999999", "413"),
            ("Content-Length: -1", "400"),
            ("Content-Length: +1", "400"),
            ("Content-Length: ", "400"),
            ("Content-Length : 0", "400"),
            ("Content-Length: 0\r\nContent-Length: 0", "400"),
            ("Host: x", "411"),
            ("Transfer-Encoding: chunked", "501"),
        ] {
            let r = send(port, &format!("POST / HTTP/1.1\r\n{headers}\r\n\r\n"));
            assert!(
                r.starts_with(&format!("HTTP/1.1 {status}")),
                "{headers}: {r}"
            );
        }
        assert_serves(port, &rx);
    }

    #[test]
    fn expect_continue() {
        let (_g, port, _rx) = start();
        let mut s = connect(port);
        s.write_all(b"POST / HTTP/1.1\r\nContent-Length: 2\r\nExpect: 100-continue\r\n\r\n")
            .unwrap();
        let mut interim = [0; 25];
        s.read_exact(&mut interim).unwrap();
        assert_eq!(&interim, b"HTTP/1.1 100 Continue\r\n\r\n");
        s.write_all(b"{}").unwrap();
        assert!(response(&mut s).starts_with("HTTP/1.1 200"));
    }

    #[test]
    fn oversized_header_rejected() {
        let (_g, port, rx) = start();
        let mut s = connect(port);
        // Exactly the cap with no end of headers, so nothing is left unread when the server closes.
        let head = format!("POST / HTTP/1.1\r\nX: {}", "a".repeat(MAX_HEADER));
        s.write_all(&head.as_bytes()[..MAX_HEADER]).unwrap();
        assert!(response(&mut s).starts_with("HTTP/1.1 431"));
        assert_serves(port, &rx);
    }

    #[test]
    fn stalled_body_times_out() {
        let (_g, port, rx) = start();
        let t = Instant::now();
        let r = send(port, "POST / HTTP/1.1\r\nContent-Length: 100\r\n\r\n{");
        assert!(r.is_empty(), "{r}");
        assert!(t.elapsed() < DEADLINE + Duration::from_secs(1));
        assert_serves(port, &rx);
    }

    #[test]
    fn slow_drip_does_not_extend_deadline() {
        let (_g, port, rx) = start();
        let mut s = connect(port);
        s.write_all(b"POST / HTTP/1.1\r\nContent-Length: 1000\r\n\r\n")
            .unwrap();
        s.set_read_timeout(Some(Duration::from_millis(100)))
            .unwrap();
        let t = Instant::now();
        // Drip until the server closes the connection.
        loop {
            assert!(
                t.elapsed() < DEADLINE + Duration::from_secs(1),
                "not closed"
            );
            if s.write_all(b"a").is_err() {
                break;
            }
            match s.read(&mut [0; 64]) {
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) => {}
                _ => break,
            }
        }
        assert_serves(port, &rx);
    }

    #[test]
    fn stop_is_prompt_with_stalled_client() {
        let (mut g, port, _rx) = start();
        let mut s = connect(port);
        s.write_all(b"POST / HTTP/1.1\r\nContent-Length: 100\r\n")
            .unwrap();
        std::thread::sleep(Duration::from_millis(100)); // let the listener pick it up
        let t = Instant::now();
        g.stop();
        assert!(
            t.elapsed() < Duration::from_millis(500),
            "{:?}",
            t.elapsed()
        );
        assert!(TcpListener::bind(("127.0.0.1", port)).is_ok());
    }
}
