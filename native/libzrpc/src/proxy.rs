//! Local reverse proxy: 127.0.0.1:<local_port> -> NAS:<remote_port> (HTTPS).
//!
//! The official client's renderer talks HTTP to the local proxy started by
//! libzrpc_start_service; the proxy forwards to the NAS API. Recovered request
//! conventions (mac http_header_generator): `webagent=v2` marker and
//! `rnd=<ts>_<rand>` cache-buster. Upstream uses standard TLS (nas_confirm uses
//! boost.asio.ssl https_client); self-signed NAS certs are accepted.
//!
//! M2: blocking HTTP/1.1 forward. Request and response bodies are streamed
//! verbatim — an upload declares the whole file as Content-Length, so buffering
//! either side would allocate GBs inside the app's process.
//! Streaming/WebSocket (video/events) is upgraded in M5.
//! Real-NAS header/auth behavior is confirmed by capture (task #12).

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use socket2::{Domain, Protocol, Socket, Type};

struct Proxy {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

static PROXIES: OnceLock<Mutex<HashMap<u16, Proxy>>> = OnceLock::new();

fn proxies() -> &'static Mutex<HashMap<u16, Proxy>> {
    PROXIES.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Live connection counts `(lan, tunnel)`.
///
/// The official `get_nas_status` reports `connected=true` / a non-`none`
/// `conn_type` only while a real NAS connection exists — merely starting the
/// local listener keeps it at `none`. Track active handlers to match that.
static ACTIVE: OnceLock<Mutex<(usize, usize)>> = OnceLock::new();

fn active() -> &'static Mutex<(usize, usize)> {
    ACTIVE.get_or_init(|| Mutex::new((0, 0)))
}

/// True once any local connection has been proxied since the services started.
///
/// The desktop UI polls `getProxyStatus` between requests; reporting the route
/// only while a socket happens to be open makes it fall back to the error state
/// ("同局域网连接异常"). A route that has carried traffic is established, so keep
/// reporting it until `stop_all`.
static SEEN: AtomicBool = AtomicBool::new(false);

pub fn active_counts() -> (usize, usize) {
    *active().lock().unwrap()
}

pub fn seen() -> bool {
    SEEN.load(Ordering::Relaxed)
}

pub fn reset_seen() {
    SEEN.store(false, Ordering::Relaxed);
}

/// True while any local proxy listener is registered.
pub fn any_running() -> bool {
    !proxies().lock().unwrap().is_empty()
}

struct ConnGuard {
    remote: bool,
}

impl ConnGuard {
    fn new(remote: bool) -> Self {
        let mut a = active().lock().unwrap();
        if remote {
            a.1 += 1;
        } else {
            a.0 += 1;
        }
        SEEN.store(true, Ordering::Relaxed);
        Self { remote }
    }
}

impl Drop for ConnGuard {
    fn drop(&mut self) {
        let mut a = active().lock().unwrap();
        if self.remote {
            a.1 = a.1.saturating_sub(1);
        } else {
            a.0 = a.0.saturating_sub(1);
        }
    }
}

/// Start (or replace) a proxy on 127.0.0.1:local_port forwarding to target.
/// `target` is like "https://192.168.1.50:5055".
/// Bind 127.0.0.1:<port> with SO_REUSEADDR before listen.
///
/// The app switches from the login proxy to the web proxy in ~5 ms:
/// `libzrpc_stop_all_service()` then `libzrpc_start_service()` on the *same*
/// port (13579). The renderer's keep-alive connections survive the listener
/// close as accepted sockets that still hold 127.0.0.1:13579, so a plain
/// `TcpListener::bind` fails with EADDRINUSE (os error 98) even though nothing
/// is listening any more. The app then never records the proxy host
/// (`global.ApiHost` stays "") and every relative API call — `/syncApi`,
/// `/AppStore`, `/healthcheck` — is sent to 127.0.0.1:80 and fails.
/// Verified on this kernel: without SO_REUSEADDR the rebind fails, with it the
/// rebind succeeds while the old accepted socket is still open.
fn bind_reuse(local_port: u16) -> std::io::Result<TcpListener> {
    let sock = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP))?;
    sock.set_reuse_address(true)?;
    sock.set_nonblocking(true)?;
    sock.bind(&SocketAddr::from(([127, 0, 0, 1], local_port)).into())?;
    sock.listen(128)?;
    Ok(sock.into())
}

/// `bind_reuse` with a short retry budget (the port can still be held for a
/// few ms by a socket the kernel hasn't reaped yet).
fn bind_reuse_retry(local_port: u16) -> std::io::Result<TcpListener> {
    let mut last = None;
    for attempt in 0..6 {
        match bind_reuse(local_port) {
            Ok(l) => return Ok(l),
            Err(e) => {
                if attempt == 0 {
                    crate::ffi::log(&format!(
                        "bind 127.0.0.1:{local_port} busy ({e}), retrying"
                    ));
                }
                last = Some(e);
                std::thread::sleep(Duration::from_millis(40));
            }
        }
    }
    Err(last.unwrap_or_else(|| std::io::Error::other("bind failed")))
}

pub fn start(local_port: u16, target: String) -> std::io::Result<()> {
    stop(local_port);
    let listener = bind_reuse_retry(local_port)?;
    let stop = Arc::new(AtomicBool::new(false));
    let stop2 = stop.clone();
    let log_target = target.clone();
    let thread = std::thread::spawn(move || {
        let client = reqwest::blocking::Client::builder()
            .danger_accept_invalid_certs(true)
            // No total timeout: 4K media streams run for minutes. Only bound
            // connect so a dead NAS still fails fast.
            .connect_timeout(Duration::from_secs(10))
            .timeout(None)
            .build()
            .expect("reqwest client");
        loop {
            if stop2.load(Ordering::Relaxed) {
                break;
            }
            match listener.accept() {
                Ok((stream, _)) => {
                    let client = client.clone();
                    let target = target.clone();
                    std::thread::spawn(move || {
                        let _g = ConnGuard::new(false);
                        let _ = handle(stream, &client, &target);
                    });
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(30));
                }
                Err(_) => break,
            }
        }
    });
    proxies().lock().unwrap().insert(local_port, Proxy { stop, thread: Some(thread) });
    crate::ffi::log(&format!(
        "proxy listening 127.0.0.1:{local_port} -> {log_target}"
    ));
    Ok(())
}

/// Start a local proxy whose upstream is a zrpl relay tunnel (remote NAS).
///
/// Each accepted local connection gets its own tunnel: the local bytes are
/// piped through the encrypted data segments unchanged, so HTTP semantics
/// (keep-alive, streaming, WebSocket) behave like a transparent TCP proxy.
pub fn start_tunnel(local_port: u16, params: crate::relay::ConnectParams) -> std::io::Result<()> {
    stop(local_port);
    let listener = bind_reuse_retry(local_port)?;
    let stop = Arc::new(AtomicBool::new(false));
    let stop2 = stop.clone();
    let nas_id = params.nas_id.clone();
    let params = Arc::new(params);
    let thread = std::thread::spawn(move || loop {
        if stop2.load(Ordering::Relaxed) {
            break;
        }
        match listener.accept() {
            Ok((stream, _)) => {
                let params = params.clone();
                std::thread::spawn(move || {
                    let _g = ConnGuard::new(true);
                    let _ = handle_tunnel(stream, &params);
                });
            }
            Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(30));
            }
            Err(_) => break,
        }
    });
    proxies().lock().unwrap().insert(local_port, Proxy { stop, thread: Some(thread) });
    crate::ffi::log(&format!(
        "tunnel listening 127.0.0.1:{local_port} -> nas {nas_id:?}"
    ));
    Ok(())
}

/// Transparent TCP proxy for non-HTTP NAS services (Syncthing BEP on 22000,
/// MinIO/S3 on 9001, ...). The HTTP forwarder must not be used there: it
/// injects `webagent`/`rnd` query params, which break BEP framing and S3
/// signatures. Bytes are relayed unchanged in both directions.
pub fn start_tcp(local_port: u16, target: String) -> std::io::Result<()> {
    stop(local_port);
    let listener = bind_reuse_retry(local_port)?;
    let stop = Arc::new(AtomicBool::new(false));
    let stop2 = stop.clone();
    let log_target = target.clone();
    let thread = std::thread::spawn(move || loop {
        if stop2.load(Ordering::Relaxed) {
            break;
        }
        match listener.accept() {
            Ok((stream, _)) => {
                let target = target.clone();
                std::thread::spawn(move || {
                    let _g = ConnGuard::new(false);
                    let _ = pipe_tcp(stream, &target);
                });
            }
            Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(30));
            }
            Err(_) => break,
        }
    });
    proxies().lock().unwrap().insert(local_port, Proxy { stop, thread: Some(thread) });
    crate::ffi::log(&format!(
        "tcp proxy listening 127.0.0.1:{local_port} -> {log_target}"
    ));
    Ok(())
}

fn pipe_tcp(local: TcpStream, target: &str) -> std::io::Result<()> {
    let addr = target
        .to_socket_addrs()?
        .next()
        .ok_or_else(|| std::io::Error::other("bad target"))?;
    let upstream = TcpStream::connect_timeout(&addr, Duration::from_secs(10))?;
    let _ = upstream.set_nodelay(true);
    let mut up_read = upstream.try_clone()?;
    let mut up_write = upstream;
    let mut local_read = local.try_clone()?;
    let mut local_write = local;

    let writer = std::thread::spawn(move || {
        let mut buf = [0u8; 16384];
        loop {
            match local_read.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if up_write.write_all(&buf[..n]).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
        let _ = up_write.shutdown(std::net::Shutdown::Write);
    });

    let mut buf = [0u8; 16384];
    loop {
        match up_read.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if local_write.write_all(&buf[..n]).is_err() {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    let _ = local_write.shutdown(std::net::Shutdown::Both);
    let _ = writer.join();
    Ok(())
}

fn handle_tunnel(local: TcpStream, params: &crate::relay::ConnectParams) -> std::io::Result<()> {
    let mut up = match crate::relay::open_tunnel(None, params) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("[libzrpc-native] relay tunnel failed: {e}");
            return Err(e);
        }
    };
    let mut down = up.try_clone()?;
    let mut local_read = local.try_clone()?;
    let mut local_write = local;

    let writer = std::thread::spawn(move || {
        let mut buf = [0u8; 16384];
        loop {
            match local_read.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if up.write_raw(&buf[..n]).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
        up.shutdown();
    });

    loop {
        match down.read_raw() {
            Ok(data) => {
                if data.is_empty() {
                    continue;
                }
                if local_write.write_all(&data).is_err() {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    let _ = local_write.shutdown(std::net::Shutdown::Both);
    let _ = writer.join();
    Ok(())
}

/// Stop a proxy and wait for its listener thread to exit.
///
/// The listener is owned by the thread closure, so returning before the thread
/// exits leaves the socket open. The app calls stop_all_service and then
/// immediately starts the web proxy on the same port; without joining, the new
/// bind hits EADDRINUSE (os error 98).
pub fn stop(local_port: u16) {
    let p = proxies().lock().unwrap().remove(&local_port);
    if let Some(mut p) = p {
        p.stop.store(true, Ordering::Relaxed);
        if let Some(t) = p.thread.take() {
            let _ = t.join();
        }
    }
}

pub fn stop_all() {
    let drained: Vec<Proxy> = {
        let mut map = proxies().lock().unwrap();
        map.drain().map(|(_, p)| p).collect()
    };
    for mut p in drained {
        p.stop.store(true, Ordering::Relaxed);
        if let Some(t) = p.thread.take() {
            let _ = t.join();
        }
    }
}

fn rnd_param() -> String {
    let ms = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis();
    let r = (ms % 10000) as u32;
    format!("{ms}_{r}")
}

/// Ensure the request path carries webagent=v2 and a rnd cache-buster.
fn normalize_path(path: &str) -> String {
    let mut p = path.to_string();
    if !p.contains("webagent=") {
        p += if p.contains('?') { "&" } else { "?" };
        p += "webagent=v2";
    }
    if !p.contains("rnd=") {
        p += if p.contains('?') { "&" } else { "?" };
        p += &format!("rnd={}", rnd_param());
    }
    p
}

/// Exposes exactly `len` bytes of an upload body to reqwest, then EOF.
///
/// The client socket stays open after the body (it is waiting for the response),
/// so the raw stream never reports EOF on its own. Without this bound reqwest
/// keeps polling for more body bytes and the request is never completed.
struct ContentLengthReader<R> {
    inner: R,
    remaining: usize,
    /// Bytes handed to reqwest so far; reported when the upload fails so a
    /// truncated body can be told apart from an upstream-side abort.
    sent: Arc<AtomicU64>,
}

impl<R: Read> Read for ContentLengthReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.remaining == 0 {
            return Ok(0);
        }
        let max = self.remaining.min(buf.len());
        let n = self.inner.read(&mut buf[..max])?;
        if n == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "client closed mid-body",
            ));
        }
        self.remaining -= n;
        self.sent.fetch_add(n as u64, Ordering::Relaxed);
        Ok(n)
    }
}

fn handle(stream: TcpStream, client: &reqwest::blocking::Client, target: &str) -> std::io::Result<()> {
    let mut writer = stream.try_clone()?;
    let mut reader = BufReader::new(stream);

    let mut request_line = String::new();
    reader.read_line(&mut request_line)?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("GET").to_string();
    let raw_path = parts.next().unwrap_or("/").to_string();

    let mut headers = reqwest::header::HeaderMap::new();
    let mut content_length = 0usize;
    loop {
        let mut line = String::new();
        reader.read_line(&mut line)?;
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            let k = k.trim();
            let v = v.trim();
            if k.eq_ignore_ascii_case("content-length") {
                content_length = v.parse().unwrap_or(0);
            }
            // Host is rewritten by reqwest for the upstream; skip hop-by-hop.
            if k.eq_ignore_ascii_case("host")
                || k.eq_ignore_ascii_case("connection")
                || k.eq_ignore_ascii_case("proxy-connection")
            {
                continue;
            }
            if let (Ok(name), Ok(val)) = (
                reqwest::header::HeaderName::from_bytes(k.as_bytes()),
                reqwest::header::HeaderValue::from_str(v),
            ) {
                headers.append(name, val);
            }
        }
    }

    // `/splay/` is the media stream: the official header templates do not
    // inject webagent/rnd there, and extra query params may break seeking.
    let path = if raw_path.starts_with("/splay/") {
        raw_path.clone()
    } else {
        normalize_path(&raw_path)
    };
    let url = format!("{target}{path}");
    let is_head = method.eq_ignore_ascii_case("HEAD");
    let m = reqwest::Method::from_bytes(method.as_bytes()).unwrap_or(reqwest::Method::GET);

    // Uploads (`/v2/file/upload`) declare Content-Length of the whole file, which
    // can be several GB. Buffering that many bytes on the request path is fatal:
    // this library runs inside the Electron main process, where malloc is
    // PartitionAlloc and a failed allocation ends in an unannounced `int3`
    // (OOM_CRASH) that kills the client — no log, exit code 133. Hand the socket
    // to reqwest as a stream so the body is forwarded chunk by chunk.
    let mut req = client.request(m, &url).headers(headers);
    let body_sent = Arc::new(AtomicU64::new(0));
    if content_length > 0 {
        req = req.body(reqwest::blocking::Body::new(ContentLengthReader {
            inner: reader,
            remaining: content_length,
            sent: body_sent.clone(),
        }));
    }
    let resp = req.send();

    match resp {
        Ok(mut resp) => {
            let status = resp.status();
            let mut head = format!(
                "HTTP/1.1 {} {}\r\n",
                status.as_u16(),
                status.canonical_reason().unwrap_or("OK")
            );
            // Preserve status (including 206), Content-Range, ETag,
            // Last-Modified ... but rewrite framing headers ourselves so the
            // body can be streamed without ever buffering it.
            for (k, v) in resp.headers() {
                if k == reqwest::header::TRANSFER_ENCODING
                    || k == reqwest::header::CONNECTION
                    || k == reqwest::header::CONTENT_LENGTH
                {
                    continue;
                }
                if let Ok(vs) = v.to_str() {
                    head += &format!("{}: {}\r\n", k.as_str(), vs);
                }
            }
            let upstream_len = resp
                .headers()
                .get(reqwest::header::CONTENT_LENGTH)
                .and_then(|v| v.to_str().ok())
                .map(|s| s.to_string());
            let chunked = upstream_len.is_none();
            if let Some(len) = &upstream_len {
                head += &format!("content-length: {len}\r\n");
            } else {
                head += "transfer-encoding: chunked\r\n";
            }
            head += "connection: close\r\n\r\n";
            writer.write_all(head.as_bytes())?;
            writer.flush()?;

            if !is_head {
                // Stream the body in 64 KiB slices; never hold it in memory.
                let mut buf = [0u8; 64 * 1024];
                loop {
                    let n = resp.read(&mut buf)?;
                    if n == 0 {
                        break;
                    }
                    if chunked {
                        writer.write_all(format!("{n:x}\r\n").as_bytes())?;
                        writer.write_all(&buf[..n])?;
                        writer.write_all(b"\r\n")?;
                    } else {
                        writer.write_all(&buf[..n])?;
                    }
                    writer.flush()?;
                }
                if chunked {
                    writer.write_all(b"0\r\n\r\n")?;
                }
            }
        }
        Err(e) => {
            // reqwest 只显示 "request or response body error"，看不出是客户端中途
            // 断开、还是上游（NAS）主动断连。把整条 source 链和已转发字节数
            // 一起带出来，日志里才能区分这两种情况。
            let mut chain = e.to_string();
            let mut src = std::error::Error::source(&e);
            while let Some(s) = src {
                chain += " <- ";
                chain += &s.to_string();
                src = s.source();
            }
            let sent = body_sent.load(Ordering::Relaxed);
            crate::ffi::log(&format!(
                "proxy upstream error: {chain} (path={path} content-length={content_length} body-sent={sent})"
            ));
            let msg = serde_json::json!({
                "code": 502,
                "msg": format!("native proxy upstream error: {chain}"),
                "detail": {
                    "path": path,
                    "contentLength": content_length,
                    "bodySent": sent,
                }
            })
            .to_string();
            let head = format!(
                "HTTP/1.1 502 Bad Gateway\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                msg.len()
            );
            writer.write_all(head.as_bytes())?;
            writer.write_all(msg.as_bytes())?;
        }
    }
    writer.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_adds_params() {
        let p = normalize_path("/system/recent");
        assert!(p.contains("webagent=v2"));
        assert!(p.contains("rnd="));
        // idempotent-ish: existing params preserved
        let p2 = normalize_path("/x?webagent=v2&rnd=1");
        assert_eq!(p2.matches("webagent=").count(), 1);
        assert_eq!(p2.matches("rnd=").count(), 1);
    }

    /// End-to-end proxy test against a local mock upstream (no NAS involved).
    #[test]
    fn proxy_forwards_to_mock() {
        // mock upstream HTTP server
        let upstream = TcpListener::bind("127.0.0.1:0").unwrap();
        let uport = upstream.local_addr().unwrap().port();
        let uh = std::thread::spawn(move || {
            if let Ok((mut s, _)) = upstream.accept() {
                let mut r = BufReader::new(s.try_clone().unwrap());
                let mut line = String::new();
                let _ = r.read_line(&mut line);
                // drain headers
                loop {
                    let mut h = String::new();
                    if r.read_line(&mut h).unwrap_or(0) == 0 || h.trim().is_empty() {
                        break;
                    }
                }
                let body = b"{\"ok\":true}";
                let resp = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n",
                    body.len()
                );
                let _ = s.write_all(resp.as_bytes());
                let _ = s.write_all(body);
            }
        });

        let target = format!("http://127.0.0.1:{uport}");
        // pick a free local port
        let probe = TcpListener::bind("127.0.0.1:0").unwrap();
        let lport = probe.local_addr().unwrap().port();
        drop(probe);
        start(lport, target).unwrap();
        std::thread::sleep(Duration::from_millis(100));

        let resp = reqwest::blocking::Client::new()
            .get(format!("http://127.0.0.1:{lport}/system/recent"))
            .send()
            .unwrap();
        assert_eq!(resp.status(), 200);
        assert_eq!(resp.text().unwrap(), "{\"ok\":true}");

        stop(lport);
        let _ = uh.join();
    }

    /// Non-HTTP NAS services (Syncthing BEP 22000 / MinIO 9001) must be relayed
    /// byte-for-byte: the web proxy's query injection would corrupt them.
    #[test]
    fn tcp_proxy_is_transparent() {
        let upstream = TcpListener::bind("127.0.0.1:0").unwrap();
        let uport = upstream.local_addr().unwrap().port();
        let srv = std::thread::spawn(move || {
            if let Ok((mut s, _)) = upstream.accept() {
                let mut buf = [0u8; 4];
                s.read_exact(&mut buf).unwrap();
                assert_eq!(&buf, b"\x00\x01\x02\x03");
                s.write_all(b"\xff\xfe\xfd\xfc").unwrap();
            }
        });
        let lport = free_port();
        start_tcp(lport, format!("127.0.0.1:{uport}")).unwrap();
        let mut cli = TcpStream::connect(("127.0.0.1", lport)).unwrap();
        cli.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        cli.write_all(b"\x00\x01\x02\x03").unwrap();
        let mut buf = [0u8; 4];
        cli.read_exact(&mut buf).unwrap();
        assert_eq!(&buf, b"\xff\xfe\xfd\xfc");
        stop(lport);
        let _ = srv.join();
    }

    /// Read an HTTP head byte-by-byte until CRLFCRLF.
    fn read_head(s: &mut TcpStream) -> String {
        let mut head = Vec::new();
        let mut b = [0u8; 1];
        loop {
            s.read_exact(&mut b).unwrap();
            head.push(b[0]);
            if head.ends_with(b"\r\n\r\n") {
                return String::from_utf8_lossy(&head).to_string();
            }
        }
    }

    fn free_port() -> u16 {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let p = l.local_addr().unwrap().port();
        drop(l);
        p
    }

    /// Regression: the app stops the login proxy and immediately starts the web
    /// proxy on the same port. stop() must release the listener before it
    /// returns, otherwise the rebind fails with EADDRINUSE.
    #[test]
    fn restart_same_port_releases_listener() {
        let lport = free_port();
        start(lport, "http://127.0.0.1:1".into()).unwrap();
        start(lport, "http://127.0.0.1:1".into()).expect("rebind same port");
        stop(lport);
        let probe = TcpListener::bind(("127.0.0.1", lport)).expect("port still held after stop");
        drop(probe);
    }

    /// Regression for the login→web-proxy switch that broke `native.6`:
    /// the renderer's keep-alive connection is still established when the app
    /// calls stop_all_service and immediately start_service on the same port.
    /// The accepted socket alone holds 127.0.0.1:<port>, so a plain bind fails
    /// with EADDRINUSE (os error 98) and the app never learns the proxy host.
    #[test]
    fn restart_after_stop_all_with_live_client() {
        // Upstream that accepts and never answers: keeps `handle()` blocked, so
        // the proxy's accepted socket stays ESTABLISHED across stop_all().
        let upstream = TcpListener::bind("127.0.0.1:0").unwrap();
        let uport = upstream.local_addr().unwrap().port();
        let hold = std::thread::spawn(move || {
            let (s, _) = upstream.accept().unwrap();
            std::thread::sleep(Duration::from_secs(3));
            drop(s);
        });
        let lport = free_port();
        let target = format!("http://127.0.0.1:{uport}");
        start(lport, target.clone()).unwrap();
        let mut cli = TcpStream::connect(("127.0.0.1", lport)).unwrap();
        cli.write_all(b"GET /hold HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
        std::thread::sleep(Duration::from_millis(200));
        stop_all();
        start(lport, target).expect("rebind after stop_all with live client");
        stop(lport);
        drop(cli);
        let _ = hold.join();
    }

    /// 206 must keep Content-Range/ETag/Content-Length and stream (no buffering).
    #[test]
    fn streams_206_and_preserves_range_headers() {
        use std::time::Instant;
        let upstream = TcpListener::bind("127.0.0.1:0").unwrap();
        let uport = upstream.local_addr().unwrap().port();
        let total = 4 * 1024 * 1024usize;
        let first = 64 * 1024usize;

        let srv = std::thread::spawn(move || {
            let (mut s, _) = upstream.accept().unwrap();
            let mut r = BufReader::new(s.try_clone().unwrap());
            let mut line = String::new();
            r.read_line(&mut line).unwrap();
            let mut req = line.clone();
            loop {
                let mut h = String::new();
                if r.read_line(&mut h).unwrap_or(0) == 0 || h.trim().is_empty() {
                    break;
                }
                req.push_str(&h);
            }
            let head = format!(
                "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-{}/{}\r\nContent-Length: {}\r\nETag: \"v1\"\r\nLast-Modified: Wed, 01 Jan 2026 00:00:00 GMT\r\n\r\n",
                total - 1,
                11586518326u64,
                total
            );
            s.write_all(head.as_bytes()).unwrap();
            s.write_all(&vec![0x41u8; first]).unwrap();
            s.flush().unwrap();
            // Hold the rest back: if the proxy buffered, the client cannot get
            // the first chunk before this delay elapses.
            std::thread::sleep(Duration::from_millis(400));
            s.write_all(&vec![0x42u8; total - first]).unwrap();
            s.flush().unwrap();
            req
        });

        let lport = free_port();
        start(lport, format!("http://127.0.0.1:{uport}")).unwrap();
        std::thread::sleep(Duration::from_millis(100));

        let mut c = TcpStream::connect(("127.0.0.1", lport)).unwrap();
        c.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        c.write_all(b"GET /splay/movie.mkv HTTP/1.1\r\nHost: nas\r\nRange: bytes=0-99\r\n\r\n")
            .unwrap();

        let head = read_head(&mut c).to_lowercase();
        assert!(head.starts_with("http/1.1 206"), "{head}");
        assert!(head.contains("content-range: bytes 0-4194303/11586518326"), "{head}");
        assert!(head.contains("etag: \"v1\""));
        assert!(head.contains("last-modified:"));
        assert!(head.contains("content-length: 4194304"));
        assert!(head.contains("connection: close"));

        let t0 = Instant::now();
        let mut head_chunk = vec![0u8; first];
        c.read_exact(&mut head_chunk).unwrap();
        assert!(
            t0.elapsed() < Duration::from_millis(300),
            "first chunk was buffered: {:?}",
            t0.elapsed()
        );
        assert!(head_chunk.iter().all(|&b| b == 0x41));

        let mut rest = vec![0u8; total - first];
        c.read_exact(&mut rest).unwrap();
        assert!(rest.iter().all(|&b| b == 0x42));

        let req = srv.join().unwrap().to_lowercase();
        assert!(req.contains("range: bytes=0-99"), "{req}");
        // /splay/ must not be decorated with webagent/rnd
        assert!(req.contains("/splay/movie.mkv"));
        assert!(!req.contains("webagent="), "{req}");
        assert!(!req.contains("rnd="), "{req}");
        stop(lport);
    }

    /// Chunked upstream (no Content-Length) stays streamable: we re-chunk.
    #[test]
    fn streams_chunked_response() {
        let upstream = TcpListener::bind("127.0.0.1:0").unwrap();
        let uport = upstream.local_addr().unwrap().port();
        let srv = std::thread::spawn(move || {
            let (mut s, _) = upstream.accept().unwrap();
            let mut r = BufReader::new(s.try_clone().unwrap());
            loop {
                let mut h = String::new();
                if r.read_line(&mut h).unwrap_or(0) == 0 || h.trim().is_empty() {
                    break;
                }
            }
            s.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nTransfer-Encoding: chunked\r\n\r\n\
                  5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n",
            )
            .unwrap();
        });

        let lport = free_port();
        start(lport, format!("http://127.0.0.1:{uport}")).unwrap();
        std::thread::sleep(Duration::from_millis(100));

        let mut c = TcpStream::connect(("127.0.0.1", lport)).unwrap();
        c.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        c.write_all(b"GET /v2/file/list HTTP/1.1\r\nHost: nas\r\n\r\n").unwrap();

        let head = read_head(&mut c).to_lowercase();
        assert!(head.contains("transfer-encoding: chunked"), "{head}");
        assert!(!head.contains("content-length"), "{head}");

        let mut body = Vec::new();
        c.read_to_end(&mut body).unwrap();
        let body = String::from_utf8_lossy(&body).to_string();
        // The proxy decodes the upstream chunked body and re-chunks it with
        // its own (64 KiB) framing, so only the payload and a valid terminator
        // are guaranteed — upstream chunk boundaries are not preserved.
        assert!(body.ends_with("0\r\n\r\n"), "{body:?}");
        assert!(body.contains("hello"), "{body:?}");
        assert!(body.contains(" world"), "{body:?}");

        let _ = srv.join();
        stop(lport);
    }

    /// HEAD must not hang or error.
    #[test]
    fn head_request_has_no_body() {
        let upstream = TcpListener::bind("127.0.0.1:0").unwrap();
        let uport = upstream.local_addr().unwrap().port();
        let srv = std::thread::spawn(move || {
            let (mut s, _) = upstream.accept().unwrap();
            let mut r = BufReader::new(s.try_clone().unwrap());
            loop {
                let mut h = String::new();
                if r.read_line(&mut h).unwrap_or(0) == 0 || h.trim().is_empty() {
                    break;
                }
            }
            s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 123\r\n\r\n")
                .unwrap();
        });

        let lport = free_port();
        start(lport, format!("http://127.0.0.1:{uport}")).unwrap();
        std::thread::sleep(Duration::from_millis(100));

        let mut c = TcpStream::connect(("127.0.0.1", lport)).unwrap();
        c.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        c.write_all(b"HEAD /v2/file/list HTTP/1.1\r\nHost: nas\r\n\r\n")
            .unwrap();
        let head = read_head(&mut c).to_lowercase();
        assert!(head.starts_with("http/1.1 200"), "{head}");
        assert!(head.contains("content-length: 123"));
        let mut rest = Vec::new();
        c.read_to_end(&mut rest).unwrap();
        assert!(rest.is_empty(), "HEAD must not carry a body: {rest:?}");

        let _ = srv.join();
        stop(lport);
    }

    /// Regression: upload bodies must be forwarded while the client is still
    /// sending them. Buffering `Content-Length` bytes first is what killed the
    /// client on drag-and-drop upload — a multi-GB file asked for a multi-GB
    /// allocation inside Electron's PartitionAlloc, which crashes with an
    /// unannounced `int3` instead of returning null.
    #[test]
    fn forwards_request_body_without_buffering() {
        use std::sync::mpsc;
        let upstream = TcpListener::bind("127.0.0.1:0").unwrap();
        let uport = upstream.local_addr().unwrap().port();
        let (tx, rx) = mpsc::channel::<usize>();

        let srv = std::thread::spawn(move || {
            let (mut s, _) = upstream.accept().unwrap();
            let mut r = BufReader::new(s.try_clone().unwrap());
            loop {
                let mut h = String::new();
                if r.read_line(&mut h).unwrap_or(0) == 0 || h.trim().is_empty() {
                    break;
                }
            }
            // Announce the first slice as soon as it arrives, before the client
            // has sent the rest of the declared body.
            let mut first = vec![0u8; 64 * 1024];
            r.read_exact(&mut first).unwrap();
            tx.send(first.len()).unwrap();
            let mut rest = vec![0u8; 256 * 1024 - first.len()];
            r.read_exact(&mut rest).unwrap();
            assert!(first.iter().all(|&b| b == 0x5a), "first slice corrupted");
            assert!(rest.iter().all(|&b| b == 0x5a), "rest corrupted");
            s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
                .unwrap();
            s.flush().unwrap();
        });

        let lport = free_port();
        start(lport, format!("http://127.0.0.1:{uport}")).unwrap();
        std::thread::sleep(Duration::from_millis(100));

        let total = 256 * 1024usize;
        let mut c = TcpStream::connect(("127.0.0.1", lport)).unwrap();
        c.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        c.write_all(
            format!(
                "POST /v2/file/upload HTTP/1.1\r\nHost: nas\r\nContent-Length: {total}\r\n\r\n"
            )
            .as_bytes(),
        )
        .unwrap();
        let first = vec![0x5au8; 64 * 1024];
        c.write_all(&first).unwrap();
        c.flush().unwrap();

        // With buffering the upstream sees nothing until all `total` bytes land.
        rx.recv_timeout(Duration::from_secs(3))
            .expect("proxy buffered the request body instead of streaming it");

        c.write_all(&vec![0x5au8; total - first.len()]).unwrap();
        c.flush().unwrap();
        let head = read_head(&mut c).to_lowercase();
        assert!(head.starts_with("http/1.1 200"), "{head}");

        let _ = srv.join();
        stop(lport);
    }
}