//! Client for `mod-host`'s text protocol (TCP, default port 5555).
//!
//! Every command is one NUL-terminated message; `mod-host` answers with
//! `resp <code>` (or, for `param_get`, `resp <code> <value>`).  The client
//! keeps one connection open and exposes a blocking request/response pair.
//! A worker thread in the editor owns the client so the UI frame loop never
//! waits on the socket.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

/// Default `mod-host` protocol port (matches `cfgEffects` and `examples/qzn3t`)
pub const MOD_HOST_PORT: u16 = 5555;
/// How long a single command may take before it is treated as a failure
pub const COMMAND_TIMEOUT: Duration = Duration::from_millis(2000);
/// How long to wait for the initial TCP connection
pub const CONNECT_TIMEOUT: Duration = Duration::from_millis(500);

/// `mod-host` response codes (see the table in `cfgEffects`)
pub const ERR_INSTANCE_INVALID: i32 = -1;
pub const ERR_INSTANCE_ALREADY_EXISTS: i32 = -2;
pub const ERR_INSTANCE_NON_EXISTS: i32 = -3;
pub const ERR_INSTANCE_UNLICENSED: i32 = -4;
pub const ERR_LV2_INVALID_URI: i32 = -101;
pub const ERR_LV2_INSTANTIATION: i32 = -102;
pub const ERR_LV2_INVALID_PARAM_SYMBOL: i32 = -103;
pub const ERR_LV2_INVALID_PRESET_URI: i32 = -104;
pub const ERR_LV2_CANT_LOAD_STATE: i32 = -105;
pub const ERR_JACK_CLIENT_CREATION: i32 = -201;
pub const ERR_JACK_CLIENT_ACTIVATION: i32 = -202;
pub const ERR_JACK_CLIENT_DEACTIVATION: i32 = -203;
pub const ERR_JACK_PORT_REGISTER: i32 = -204;
pub const ERR_JACK_PORT_CONNECTION: i32 = -205;
pub const ERR_JACK_PORT_DISCONNECTION: i32 = -206;
pub const ERR_ASSIGNMENT_ALREADY_EXISTS: i32 = -301;
pub const ERR_ASSIGNMENT_INVALID_OP: i32 = -302;
pub const ERR_ASSIGNMENT_LIST_FULL: i32 = -303;
#[allow(dead_code)]
pub const ERR_ASSIGNMENT_FAILED: i32 = -304;
pub const ERR_CONTROL_CHAIN_UNAVAILABLE: i32 = -401;
pub const ERR_LINK_UNAVAILABLE: i32 = -402;
pub const ERR_MEMORY_ALLOCATION: i32 = -901;
pub const ERR_INVALID_OPERATION: i32 = -902;

/// The parsed answer to one command
#[derive(Debug, Clone, PartialEq)]
pub struct Response {
    /// Positive instance number (for `add`) or 0; negative = error code
    pub status: i32,
    /// Present for `param_get`
    pub value: Option<f32>,
    /// The raw message, for error text
    pub raw: String,
}

impl Response {
    pub fn ok(&self) -> bool {
        self.status >= 0
    }
    /// Human-readable text for an error response
    pub fn error_text(&self) -> String {
        let why = match self.status {
            ERR_INSTANCE_INVALID => "instance invalid",
            ERR_INSTANCE_ALREADY_EXISTS => "instance already exists",
            ERR_INSTANCE_NON_EXISTS => "instance does not exist",
            ERR_INSTANCE_UNLICENSED => "instance is not licensed",
            ERR_LV2_INVALID_URI => "plugin not found (invalid URI)",
            ERR_LV2_INSTANTIATION => "plugin failed to instantiate",
            ERR_LV2_INVALID_PARAM_SYMBOL => "invalid parameter symbol",
            ERR_LV2_INVALID_PRESET_URI => "invalid preset",
            ERR_LV2_CANT_LOAD_STATE => "cannot load plugin state",
            ERR_JACK_CLIENT_CREATION => "JACK client creation failed",
            ERR_JACK_CLIENT_ACTIVATION => "JACK client activation failed",
            ERR_JACK_CLIENT_DEACTIVATION => "JACK client deactivation failed",
            ERR_JACK_PORT_REGISTER => "JACK port registration failed",
            ERR_JACK_PORT_CONNECTION => "JACK port connection failed",
            ERR_JACK_PORT_DISCONNECTION => "JACK port disconnection failed",
            ERR_CONTROL_CHAIN_UNAVAILABLE => "control chain unavailable",
            ERR_LINK_UNAVAILABLE => "link unavailable",
            ERR_MEMORY_ALLOCATION => "out of memory",
            ERR_INVALID_OPERATION => "invalid operation",
            _ => "host error",
        };
        format!("{why} (resp {})", self.status)
    }
}

/// Why a request failed
#[derive(Debug, Clone, PartialEq)]
pub enum HostError {
    /// The host could not be reached at all
    Unavailable(String),
    /// The host answered with an error code
    Refused(Response),
    /// The answer could not be understood
    Protocol(String),
}

impl std::fmt::Display for HostError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HostError::Unavailable(e) => write!(f, "mod-host unavailable: {e}"),
            HostError::Refused(r) => write!(f, "{}", r.error_text()),
            HostError::Protocol(e) => write!(f, "mod-host protocol error: {e}"),
        }
    }
}
impl std::error::Error for HostError {}

/// Parse one `mod-host` response message
pub fn parse_response(msg: &str) -> Result<Response, String> {
    let msg = msg.trim_matches(|c: char| c == '\0' || c.is_whitespace());
    if let Some(rest) = msg.strip_prefix("resp ") {
        let mut parts = rest.split_whitespace();
        let status: i32 = parts
            .next()
            .ok_or_else(|| format!("missing status in {msg:?}"))?
            .parse()
            .map_err(|_| format!("bad status in {msg:?}"))?;
        let value = parts.next().and_then(|v| v.parse::<f32>().ok());
        return Ok(Response {
            status,
            value,
            raw: msg.to_string(),
        });
    }
    // Some mod-host builds (and the stock one for JACK errors that happen in
    // the Jack callback) answer with a negative number without the `resp`
    // prefix, e.g. "-205".
    if let Ok(status) = msg.parse::<i32>() {
        return Ok(Response {
            status,
            value: None,
            raw: msg.to_string(),
        });
    }
    // A bare negative integer is an error code without the "resp" prefix
    // (some mod-host builds answer JACK errors this way)
    if let Ok(status) = msg.parse::<i32>() {
        return Ok(Response {
            status,
            value: None,
            raw: msg.to_string(),
        });
    }
    // Protocol-level errors from mod-host are plain text
    Err(match msg {
        "not found" => "command not found",
        "many arguments" => "too many arguments",
        "few arguments" => "too few arguments",
        "invalid argument" => "invalid argument",
        "" => "empty response",
        other => other,
    }
    .to_string())
}

/// A blocking `mod-host` connection
pub struct ModHost {
    stream: TcpStream,
    buf: Vec<u8>,
    addr: String,
}

impl ModHost {
    /// Connect to `addr` (`host:port`), waiting up to [`CONNECT_TIMEOUT`]
    pub fn open(addr: &str) -> Result<Self, HostError> {
        let sa: SocketAddr = addr
            .to_socket_addrs()
            .map_err(|e| HostError::Unavailable(format!("{addr}: {e}")))?
            .next()
            .ok_or_else(|| HostError::Unavailable(format!("{addr}: no address")))?;
        let stream = TcpStream::connect_timeout(&sa, CONNECT_TIMEOUT)
            .map_err(|e| HostError::Unavailable(format!("{addr}: {e}")))?;
        let _ = stream.set_nodelay(true);
        Ok(Self {
            stream,
            buf: Vec::new(),
            addr: addr.to_string(),
        })
    }

    pub fn addr(&self) -> &str {
        &self.addr
    }

    /// Send one command and wait for its response (with a timeout).
    ///
    /// `mod-host` accepts only one client connection at a time (a second
    /// connection blocks in `accept()` until the first closes), so each
    /// request opens a short-lived connection, sends its command, reads the
    /// response and closes again.  A new connection also flushes the server's
    /// idle loop, so a message left over from a timed-out request cannot be
    /// mistaken for the answer to the next one.
    pub fn request(&mut self, cmd: &str) -> Result<Response, HostError> {
        let sa: SocketAddr = self
            .addr
            .to_socket_addrs()
            .map_err(|e| HostError::Unavailable(format!("{}: {e}", self.addr)))?
            .next()
            .ok_or_else(|| HostError::Unavailable(format!("{}: no address", self.addr)))?;
        let mut stream = TcpStream::connect_timeout(&sa, CONNECT_TIMEOUT)
            .map_err(|e| HostError::Unavailable(format!("{}: {e}", self.addr)))?;
        let _ = stream.set_nodelay(true);
        let msg = format!("{cmd}\0");
        stream
            .write_all(msg.as_bytes())
            .map_err(|e| HostError::Unavailable(e.to_string()))?;
        self.stream = stream;
        let result = self.read_response();
        // Close the connection now: mod-host serves one client at a time, so
        // leaving it open would block the next client (the transaction worker)
        let _ = self.stream.shutdown(std::net::Shutdown::Both);
        result
    }


    fn read_response(&mut self) -> Result<Response, HostError> {
        let deadline = Instant::now() + COMMAND_TIMEOUT;
        self.buf.clear();
        self.stream
            .set_read_timeout(Some(COMMAND_TIMEOUT))
            .map_err(|e| HostError::Unavailable(e.to_string()))?;
        loop {
            if let Some(pos) = self.buf.iter().position(|b| *b == 0) {
                let msg = String::from_utf8_lossy(&self.buf[..pos]).to_string();
                self.buf.drain(..=pos);
                return parse_response(&msg).map_err(HostError::Protocol);
            }
            if Instant::now() >= deadline {
                return Err(HostError::Unavailable("timed out waiting for mod-host".into()));
            }
            let mut chunk = [0u8; 512];
            match self.stream.read(&mut chunk) {
                Ok(0) => {
                    return Err(HostError::Unavailable("mod-host closed the connection".into()));
                }
                Ok(n) => self.buf.extend_from_slice(&chunk[..n]),
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    if Instant::now() >= deadline {
                        return Err(HostError::Unavailable(
                            "timed out waiting for mod-host".into(),
                        ));
                    }
                }
                Err(e) => return Err(HostError::Unavailable(e.to_string())),
            }
        }
    }

    // ---- High-level commands ----

    /// `add <uri> <instance>` → instance number (or the error)
    pub fn add(&mut self, uri: &str, instance: u16) -> Result<i32, HostError> {
        let r = self.request(&format!("add {uri} {instance}"))?;
        if r.ok() { Ok(r.status) } else { Err(HostError::Refused(r)) }
    }
    pub fn remove(&mut self, instance: u16) -> Result<(), HostError> {
        let r = self.request(&format!("remove {instance}"))?;
        if r.ok() { Ok(()) } else { Err(HostError::Refused(r)) }
    }
    pub fn param_set(&mut self, instance: u16, symbol: &str, value: f32) -> Result<(), HostError> {
        let r = self.request(&format!("param_set {instance} {symbol} {value}"))?;
        if r.ok() { Ok(()) } else { Err(HostError::Refused(r)) }
    }
    pub fn param_get(&mut self, instance: u16, symbol: &str) -> Result<f32, HostError> {
        let r = self.request(&format!("param_get {instance} {symbol}"))?;
        if r.ok() {
            r.value.ok_or_else(|| HostError::Protocol(format!("no value in {:?}", r.raw)))
        } else {
            Err(HostError::Refused(r))
        }
    }
    pub fn bypass(&mut self, instance: u16, on: bool) -> Result<(), HostError> {
        let r = self.request(&format!("bypass {instance} {}", if on { 1 } else { 0 }))?;
        if r.ok() { Ok(()) } else { Err(HostError::Refused(r)) }
    }
    pub fn connect(&mut self, from: &str, to: &str) -> Result<(), HostError> {
        let r = self.request(&format!("connect {from} {to}"))?;
        if r.ok() { Ok(()) } else { Err(HostError::Refused(r)) }
    }
    pub fn disconnect(&mut self, from: &str, to: &str) -> Result<(), HostError> {
        let r = self.request(&format!("disconnect {from} {to}"))?;
        if r.ok() { Ok(()) } else { Err(HostError::Refused(r)) }
    }
}

/// One request sent to the worker thread
#[derive(Debug)]
pub enum HostRequest {
    Add { uri: String, instance: u16 },
    Remove { instance: u16 },
    ParamSet { instance: u16, symbol: String, value: f32 },
    ParamGet { instance: u16, symbol: String },
    Bypass { instance: u16, on: bool },
    Connect { from: String, to: String },
    Disconnect { from: String, to: String },
    /// Run a whole list; the reply carries the index of the failed op (or
    /// `None` when all succeeded) and its error
    Batch(Vec<HostRequest>),
}

/// A worker that owns the connection and executes requests in order.
/// The UI keeps the `Sender` and polls the `Receiver`; the socket work
/// happens on the worker thread so the frame loop never blocks.
pub struct HostWorker {
    tx: Option<Sender<HostRequest>>,
    rx: Receiver<Result<Response, HostError>>,
    addr: String,
}

impl HostWorker {
    /// Start a worker connecting to `addr` (`host:port`)
    pub fn spawn(addr: &str, extra: impl Fn() + Send + 'static) -> Self {
        let (tx, req_rx) = mpsc::channel::<HostRequest>();
        let (res_tx, rx) = mpsc::channel();
        let addr_string = addr.to_string();
        std::thread::Builder::new()
            .name("mod-host-worker".into())
            .spawn(move || {
                extra();
                let mut conn: Option<ModHost> = ModHost::open(&addr_string).ok();
                while let Ok(req) = req_rx.recv() {
                    match req {
                        HostRequest::Batch(ops) => {
                            for op in ops {
                                let reply = run_one(&mut conn, &addr_string, op);
                                // A refused command (negative resp) stops the
                                // batch; it is still reported
                                let failed = matches!(reply, Err(HostError::Refused(_)));
                                let _ = res_tx.send(reply);
                                if failed {
                                    break;
                                }
                            }
                        }
                        other => {
                            let reply = run_one(&mut conn, &addr_string, other);
                            let _ = res_tx.send(reply);
                        }
                    }
                }
            })
            .expect("spawn mod-host worker");
        Self {
            tx: Some(tx),
            rx,
            addr: addr.to_string(),
        }
    }

    /// Queue a request; returns false if the worker is gone
    pub fn send(&self, req: HostRequest) -> bool {
        self.tx.as_ref().is_some_and(|tx| tx.send(req).is_ok())
    }

    /// Non-blocking poll of finished requests
    pub fn try_recv(&self) -> Option<Result<Response, HostError>> {
        self.rx.try_recv().ok()
    }

    pub fn addr(&self) -> &str {
        &self.addr
    }
}

impl Drop for HostWorker {
    fn drop(&mut self) {
        self.tx.take();
    }
}

fn run_one(
    conn: &mut Option<ModHost>,
    addr: &str,
    req: HostRequest,
) -> Result<Response, HostError> {
    // (Re)connect lazily: a host restarted after a failure is picked up again
    if conn.is_none() {
        *conn = ModHost::open(addr).ok();
    }
    let Some(c) = conn.as_mut() else {
        return Err(HostError::Unavailable(format!(
            "{addr}: connection refused"
        )));
    };
    let result = match req {
        HostRequest::Add { uri, instance } => c.request(&format!("add {uri} {instance}")),
        HostRequest::Remove { instance } => c.request(&format!("remove {instance}")),
        HostRequest::ParamSet {
            instance,
            symbol,
            value,
        } => c.request(&format!("param_set {instance} {symbol} {value}")),
        HostRequest::ParamGet { instance, symbol } => {
            c.request(&format!("param_get {instance} {symbol}"))
        }
        HostRequest::Bypass { instance, on } => {
            c.request(&format!("bypass {instance} {}", if on { 1 } else { 0 }))
        }
        HostRequest::Connect { from, to } => c.request(&format!("connect {from} {to}")),
        HostRequest::Disconnect { from, to } => c.request(&format!("disconnect {from} {to}")),
        HostRequest::Batch(_) => unreachable!("batches are split by the worker"),
    };
    match &result {
        Err(HostError::Unavailable(_)) => *conn = None,
        _ => {}
    }
    // A negative `resp` code is an error for every command (the response
    // format is `resp <code> ...`; `ok()`/`error_text()` decode it)
    let result = result.and_then(|r| if r.ok() { Ok(r) } else { Err(HostError::Refused(r)) });
    result
}

/// A fixed-delay connection helper for tests and offline tooling
pub fn send_once(addr: &str, cmd: &str) -> Result<Response, HostError> {
    let mut c = ModHost::open(addr)?;
    c.request(cmd)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn parse_responses() {
        let r = parse_response("resp 0").unwrap();
        assert!(r.ok());
        assert_eq!(r.status, 0);
        assert_eq!(r.value, None);
        let r = parse_response("resp 7").unwrap();
        assert_eq!(r.status, 7);
        let r = parse_response("resp -103").unwrap();
        assert!(!r.ok());
        assert!(r.error_text().contains("invalid parameter symbol"), "{}", r.error_text());
        let r = parse_response("resp 0 -16.2500").unwrap();
        assert!((r.value.unwrap() + 16.25).abs() < 1e-4);
        assert!(parse_response("few arguments").is_err());
    }

    #[test]
    fn client_round_trip_against_fake_host() {
        // Fake mod-host: answers each NUL-terminated command
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut s) = stream else { continue };
                let mut buf = Vec::new();
                let mut chunk = [0u8; 256];
                loop {
                    let n = match s.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => n,
                    };
                    buf.extend_from_slice(&chunk[..n]);
                    while let Some(pos) = buf.iter().position(|b| *b == 0) {
                        let msg = String::from_utf8_lossy(&buf[..pos]).to_string();
                        buf.drain(..=pos);
                        let reply = if msg == "add bad 1" {
                            "resp -101\0".to_string()
                        } else if msg.starts_with("add ") {
                            let inst = msg.split_whitespace().last().unwrap();
                            format!("resp {inst}\0")
                        } else if msg.starts_with("param_get ") {
                            "resp 0 0.5000\0".to_string()
                        } else if msg == "remove 1" {
                            "resp 0\0".to_string()
                        } else if msg == "bogus" {
                            "not found\0".to_string()
                        } else {
                            "resp 0\0".to_string()
                        };
                        let _ = s.write_all(reply.as_bytes());
                    }
                }
            }
        });
        let mut c = ModHost::open(&addr.to_string()).unwrap();
        assert_eq!(c.add("http://x/p", 5).unwrap(), 5);
        assert!(matches!(c.add("bad", 1), Err(HostError::Refused(_))));
        c.param_set(5, "DRIVE", 0.6).unwrap();
        assert!((c.param_get(5, "DRIVE").unwrap() - 0.5).abs() < 1e-6);
        c.bypass(5, true).unwrap();
        c.connect("a", "b").unwrap();
        c.disconnect("a", "b").unwrap();
        c.remove(5).unwrap();
        assert!(matches!(c.request("bogus"), Err(HostError::Protocol(_))));
    }

    #[test]
    fn unavailable_host_is_an_error_not_a_panic() {
        // A port nobody listens on
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        drop(listener);
        let err = match ModHost::open(&addr) {
            Ok(_) => panic!("connect to a closed port must fail"),
            Err(e) => e,
        };
        assert!(matches!(err, HostError::Unavailable(_)), "{err:?}");
    }

    #[test]
    fn worker_runs_batches_in_order() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let got = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let got2 = got.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut s) = stream else { continue };
                let mut buf = Vec::new();
                let mut chunk = [0u8; 256];
                while let Ok(n) = s.read(&mut chunk) {
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    while let Some(pos) = buf.iter().position(|b| *b == 0) {
                        let msg = String::from_utf8_lossy(&buf[..pos]).to_string();
                        buf.drain(..=pos);
                        got2.lock().unwrap().push(msg.clone());
                        let reply = if msg == "remove 9" { "resp -3" } else { "resp 0" };
                        let _ = s.write_all(format!("{reply}\0").as_bytes());
                    }
                }
            }
        });
        let worker = HostWorker::spawn(&addr, || {});
        assert!(worker.send(HostRequest::Batch(vec![
            HostRequest::Add { uri: "http://x/p".into(), instance: 1 },
            HostRequest::Connect { from: "a".into(), to: "b".into() },
            HostRequest::Remove { instance: 9 },
            HostRequest::Remove { instance: 10 },
        ])));
        let mut results = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(3);
        while results.len() < 3 && Instant::now() < deadline {
            if let Some(r) = worker.try_recv() {
                results.push(r);
            } else {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        assert_eq!(results.len(), 3, "batch stops at the first failure");
        assert!(results[0].is_ok() && results[1].is_ok());
        assert!(matches!(results[2], Err(HostError::Refused(_))), "{:?}", results[2]);
        let sent = got.lock().unwrap().clone();
        assert_eq!(sent, vec!["add http://x/p 1", "connect a b", "remove 9"]);
    }
}
