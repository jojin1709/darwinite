//! Hardened, zero-UAF WebDAV server for WSM shared folders.
//!
//! Replaces `src/wsm-runtime/src/webdav_server.cpp` with:
//! - Safe path canonicalization & DOS-device filtering (`wsm_security`)
//! - Constant-time bearer-token authentication
//! - Bounded request bodies (no 20 GB RAM exhaustion)
//! - Tracked worker threads joined cleanly on `stop()` (no detached-thread UAF)

use std::collections::HashMap;
use std::fs;
use std::io::{self, BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use wsm_security::{resolve_safe_path, url_decode, verify_bearer_token, SecurityError};

#[derive(Debug, Clone)]
pub struct WebDavConfig {
    pub bind_addr: SocketAddr,
    pub root_dir: PathBuf,
    pub auth_token: String,
    pub max_body_bytes: usize,
    pub io_timeout: Duration,
}

impl WebDavConfig {
    pub fn new(root_dir: PathBuf, auth_token: String) -> Self {
        Self {
            bind_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
            root_dir,
            auth_token,
            max_body_bytes: 16 * 1024 * 1024,
            io_timeout: Duration::from_secs(10),
        }
    }
}

pub struct WebDavServer {
    addr: SocketAddr,
    running: Arc<AtomicBool>,
    workers: Arc<Mutex<Vec<JoinHandle<()>>>>,
    acceptor: Option<JoinHandle<()>>,
}

impl WebDavServer {
    pub fn start(config: WebDavConfig) -> io::Result<Self> {
        if config.auth_token.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "auth_token must not be empty",
            ));
        }
        let listener = TcpListener::bind(config.bind_addr)?;
        listener.set_nonblocking(true)?;
        let addr = listener.local_addr()?;

        let running = Arc::new(AtomicBool::new(true));
        let workers: Arc<Mutex<Vec<JoinHandle<()>>>> = Arc::new(Mutex::new(Vec::new()));
        let cfg = Arc::new(config);

        let r_clone = Arc::clone(&running);
        let w_clone = Arc::clone(&workers);
        let acceptor = thread::spawn(move || accept_loop(listener, cfg, r_clone, w_clone));

        Ok(Self {
            addr,
            running,
            workers,
            acceptor: Some(acceptor),
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    /// Signals shutdown, unblocks the acceptor, and joins all active worker threads.
    pub fn stop(&mut self) {
        self.running.store(false, Ordering::SeqCst);
        // Nudge non-blocking/blocking accept if needed
        let _ = TcpStream::connect_timeout(&self.addr, Duration::from_millis(50));
        if let Some(handle) = self.acceptor.take() {
            let _ = handle.join();
        }
        let handles = {
            let mut guard = self.workers.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut *guard)
        };
        for h in handles {
            let _ = h.join();
        }
    }
}

impl Drop for WebDavServer {
    fn drop(&mut self) {
        self.stop();
    }
}

fn accept_loop(
    listener: TcpListener,
    cfg: Arc<WebDavConfig>,
    running: Arc<AtomicBool>,
    workers: Arc<Mutex<Vec<JoinHandle<()>>>>,
) {
    while running.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((stream, _peer)) => {
                if !running.load(Ordering::SeqCst) {
                    break;
                }
                let c = Arc::clone(&cfg);
                let handle = thread::spawn(move || {
                    let _ = handle_client(stream, &c);
                });
                let mut guard = workers.lock().unwrap_or_else(|e| e.into_inner());
                guard.retain(|h| !h.is_finished());
                guard.push(handle);
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(15));
            }
            Err(_) => break,
        }
    }
}

fn handle_client(stream: TcpStream, cfg: &WebDavConfig) -> io::Result<()> {
    stream.set_read_timeout(Some(cfg.io_timeout))?;
    stream.set_write_timeout(Some(cfg.io_timeout))?;

    let mut reader = BufReader::new(stream.try_clone()?);
    let mut writer = stream;
    handle_http_stream(&mut reader, &mut writer, cfg)
}

/// Processes a single HTTP/WebDAV request over any `BufRead` + `Write` stream.
pub fn handle_http_stream<R: BufRead, W: Write>(
    reader: &mut R,
    writer: &mut W,
    cfg: &WebDavConfig,
) -> io::Result<()> {
    let mut request_line = String::new();
    if reader.read_line(&mut request_line)? == 0 {
        return Ok(());
    }
    let parts: Vec<&str> = request_line.trim_end_matches(['\r', '\n']).split_whitespace().collect();
    if parts.len() < 2 {
        return write_response(writer, 400, "Bad Request", &[], b"Bad Request");
    }
    let method = parts[0];
    let raw_target = parts[1].split('?').next().unwrap_or("/");

    let mut headers = HashMap::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            break;
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }

    if !verify_bearer_token(headers.get("authorization").map(String::as_str), &cfg.auth_token) {
        return write_response(
            writer,
            401,
            "Unauthorized",
            &[("WWW-Authenticate", "Bearer realm=\"WSM\"")],
            b"Unauthorized",
        );
    }

    let content_len: usize = match headers.get("content-length") {
        Some(v) => match v.parse::<usize>() {
            Ok(n) if n <= cfg.max_body_bytes => n,
            Ok(_) => return write_response(writer, 413, "Payload Too Large", &[], b"Too Large"),
            Err(_) => return write_response(writer, 400, "Bad Request", &[], b"Bad Content-Length"),
        },
        None => 0,
    };

    let mut body = vec![0u8; content_len];
    if content_len > 0 {
        reader.read_exact(&mut body)?;
    }

    let decoded_target = match url_decode(raw_target) {
        Ok(s) => s,
        Err(_) => return write_response(writer, 400, "Bad Request", &[], b"Invalid URL"),
    };
    let rel = decoded_target.trim_start_matches('/');
    let resolved = match resolve_safe_path(&cfg.root_dir, rel) {
        Ok(p) => p,
        Err(SecurityError::PathTraversal | SecurityError::AbsolutePathNotAllowed | SecurityError::ReservedDeviceName(_)) => {
            return write_response(writer, 403, "Forbidden", &[], b"Forbidden");
        }
        Err(_) => return write_response(writer, 400, "Bad Request", &[], b"Invalid Path"),
    };

    match method {
        "OPTIONS" => write_response(
            writer,
            200,
            "OK",
            &[
                ("DAV", "1"),
                ("Allow", "OPTIONS, GET, HEAD, PUT, DELETE, MKCOL, PROPFIND"),
            ],
            b"",
        ),
        "GET" | "HEAD" => handle_get(writer, &resolved, method == "HEAD"),
        "PUT" => handle_put(writer, &resolved, &body),
        "DELETE" => handle_delete(writer, &resolved),
        "MKCOL" => handle_mkcol(writer, &resolved),
        "PROPFIND" => handle_propfind(writer, &resolved, raw_target),
        _ => write_response(writer, 405, "Method Not Allowed", &[], b"Method Not Allowed"),
    }
}

fn handle_get<W: Write>(writer: &mut W, path: &Path, head_only: bool) -> io::Result<()> {
    if !path.is_file() {
        return write_response(writer, 404, "Not Found", &[], b"Not Found");
    }
    let data = fs::read(path)?;
    let len_str = data.len().to_string();
    let payload = if head_only { &[][..] } else { &data[..] };
    write_response(
        writer,
        200,
        "OK",
        &[("Content-Length", &len_str)],
        payload,
    )
}

fn handle_put<W: Write>(writer: &mut W, path: &Path, body: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let existed = path.exists();
    fs::write(path, body)?;
    if existed {
        write_response(writer, 204, "No Content", &[], b"")
    } else {
        write_response(writer, 201, "Created", &[], b"")
    }
}

fn handle_delete<W: Write>(writer: &mut W, path: &Path) -> io::Result<()> {
    if !path.exists() {
        return write_response(writer, 404, "Not Found", &[], b"Not Found");
    }
    if path.is_dir() {
        fs::remove_dir_all(path)?;
    } else {
        fs::remove_file(path)?;
    }
    write_response(writer, 204, "No Content", &[], b"")
}

fn handle_mkcol<W: Write>(writer: &mut W, path: &Path) -> io::Result<()> {
    if path.exists() {
        return write_response(writer, 405, "Method Not Allowed", &[], b"Exists");
    }
    fs::create_dir_all(path)?;
    write_response(writer, 201, "Created", &[], b"")
}

fn handle_propfind<W: Write>(writer: &mut W, path: &Path, href: &str) -> io::Result<()> {
    if !path.exists() {
        return write_response(writer, 404, "Not Found", &[], b"Not Found");
    }
    let escaped_href = href
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    let is_dir = path.is_dir();
    let resource_type = if is_dir { "<D:collection/>" } else { "" };
    let size = if is_dir {
        0
    } else {
        path.metadata().map(|m| m.len()).unwrap_or(0)
    };
    let xml = format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\
         <D:multistatus xmlns:D=\"DAV:\">\
         <D:response><D:href>{escaped_href}</D:href>\
         <D:propstat><D:prop>\
         <D:resourcetype>{resource_type}</D:resourcetype>\
         <D:getcontentlength>{size}</D:getcontentlength>\
         </D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat>\
         </D:response></D:multistatus>"
    );
    write_response(
        writer,
        207,
        "Multi-Status",
        &[("Content-Type", "application/xml; charset=utf-8")],
        xml.as_bytes(),
    )
}

fn write_response<W: Write>(
    writer: &mut W,
    code: u16,
    reason: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> io::Result<()> {
    let mut head = format!("HTTP/1.1 {code} {reason}\r\nConnection: close\r\n");
    let mut has_len = false;
    for (k, v) in headers {
        if k.eq_ignore_ascii_case("content-length") {
            has_len = true;
        }
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    if !has_len {
        head.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    head.push_str("\r\n");
    writer.write_all(head.as_bytes())?;
    if !body.is_empty() {
        writer.write_all(body)?;
    }
    writer.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dispatch(cfg: &WebDavConfig, req: &str) -> String {
        let mut reader = BufReader::new(req.as_bytes());
        let mut out = Vec::new();
        handle_http_stream(&mut reader, &mut out, cfg).unwrap();
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn webdav_auth_traversal_and_roundtrip() {
        let tmp = std::env::temp_dir().join("wsm_webdav_test");
        let root = tmp.join("Shared");
        let secret = tmp.join("SharedSecret");
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&secret).unwrap();
        fs::write(secret.join("secret.txt"), b"top-secret").unwrap();

        let cfg = WebDavConfig::new(root.clone(), "tok-123".to_string());

        // 1. Missing auth -> 401
        let unauth = dispatch(&cfg, "GET /hello.txt HTTP/1.1\r\nHost: localhost\r\n\r\n");
        assert!(unauth.starts_with("HTTP/1.1 401"), "got: {unauth}");

        // 2. Prefix-sibling traversal -> 403
        let trav = dispatch(
            &cfg,
            "GET /../SharedSecret/secret.txt HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer tok-123\r\n\r\n",
        );
        assert!(trav.starts_with("HTTP/1.1 403"), "got: {trav}");

        // 3. DOS device name -> 403
        let dos = dispatch(
            &cfg,
            "GET /CON.txt HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer tok-123\r\n\r\n",
        );
        assert!(dos.starts_with("HTTP/1.1 403"), "got: {dos}");

        // 4. PUT -> GET -> PROPFIND -> DELETE roundtrip
        let put = dispatch(
            &cfg,
            "PUT /note.txt HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer tok-123\r\nContent-Length: 5\r\n\r\nhello",
        );
        assert!(put.starts_with("HTTP/1.1 201"), "got: {put}");

        let get = dispatch(
            &cfg,
            "GET /note.txt HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer tok-123\r\n\r\n",
        );
        assert!(get.starts_with("HTTP/1.1 200") && get.ends_with("hello"), "got: {get}");

        let prop = dispatch(
            &cfg,
            "PROPFIND /note.txt HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer tok-123\r\n\r\n",
        );
        assert!(prop.starts_with("HTTP/1.1 207") && prop.contains("<D:getcontentlength>5</D:getcontentlength>"));

        let del = dispatch(
            &cfg,
            "DELETE /note.txt HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer tok-123\r\n\r\n",
        );
        assert!(del.starts_with("HTTP/1.1 204"), "got: {del}");

        let _ = fs::remove_dir_all(&tmp);
    }
}
