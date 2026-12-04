//! Hardened HTTP control daemon for WSM (`wsmd`).
//!
//! Replaces `src/wsm-runtime/src/wsmd.cpp` security gaps:
//! - Bearer-token authentication + strict `Host` header validation (no `Access-Control-Allow-Origin: *`)
//! - Panic-free `url_decode` (no `std::stoi` crash on `%ZZ`)
//! - Strict guest username allowlist for `deploy-agent` (no PowerShell RCE)
//! - Canonical path containment for `/api/apps/icon` and `/ui/`

use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};

use wsm_security::{
    resolve_safe_path, url_decode, validate_bundle_id, verify_bearer_token, SecurityError,
};

pub const MAX_API_BODY_BYTES: usize = 1024 * 1024; // 1 MiB

#[derive(Debug, Clone)]
pub struct DaemonConfig {
    pub wsm_root: PathBuf,
    pub auth_token: String,
    pub port: u16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpResponse {
    pub status: u16,
    pub reason: &'static str,
    pub content_type: &'static str,
    pub body: Vec<u8>,
}

impl HttpResponse {
    pub fn json(status: u16, reason: &'static str, body: String) -> Self {
        Self {
            status,
            reason,
            content_type: "application/json; charset=utf-8",
            body: body.into_bytes(),
        }
    }

    pub fn text(status: u16, reason: &'static str, msg: &str) -> Self {
        Self {
            status,
            reason,
            content_type: "text/plain; charset=utf-8",
            body: msg.as_bytes().to_vec(),
        }
    }

    pub fn write_to<W: Write>(&self, writer: &mut W) -> io::Result<()> {
        let head = format!(
            "HTTP/1.1 {} {}\r\n\
             Content-Type: {}\r\n\
             Content-Length: {}\r\n\
             X-Content-Type-Options: nosniff\r\n\
             Cache-Control: no-store\r\n\
             Connection: close\r\n\r\n",
            self.status,
            self.reason,
            self.content_type,
            self.body.len()
        );
        writer.write_all(head.as_bytes())?;
        writer.write_all(&self.body)?;
        writer.flush()
    }
}

pub fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out
}

pub fn validate_guest_username(user: &str) -> Result<&str, &'static str> {
    if user.is_empty() || user.len() > 32 {
        return Err("username must be 1..=32 characters");
    }
    if !user
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err("username contains disallowed characters");
    }
    if user.starts_with('-') {
        return Err("username cannot start with '-'");
    }
    Ok(user)
}

fn is_allowed_host(host: Option<&str>, port: u16) -> bool {
    let Some(h) = host else {
        return false;
    };
    let expected_ip = format!("127.0.0.1:{port}");
    let expected_name = format!("localhost:{port}");
    h == "127.0.0.1" || h == "localhost" || h == expected_ip || h == expected_name
}

pub fn parse_query_param<'a>(query: &'a str, key: &str) -> Option<&'a str> {
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == key {
                return Some(v);
            }
        }
    }
    None
}

pub fn handle_http_request<R: BufRead, W: Write>(
    reader: &mut R,
    writer: &mut W,
    cfg: &DaemonConfig,
) -> io::Result<()> {
    let mut request_line = String::new();
    if reader.read_line(&mut request_line)? == 0 {
        return Ok(());
    }
    let parts: Vec<&str> = request_line.trim_end_matches(['\r', '\n']).split_whitespace().collect();
    if parts.len() < 2 {
        return HttpResponse::text(400, "Bad Request", "Bad Request").write_to(writer);
    }
    let method = parts[0];
    let target = parts[1];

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

    if !is_allowed_host(headers.get("host").map(String::as_str), cfg.port) {
        return HttpResponse::text(403, "Forbidden", "Invalid Host header").write_to(writer);
    }

    // Reject cross-origin browser requests instead of emitting Access-Control-Allow-Origin: *
    if let Some(origin) = headers.get("origin") {
        let allowed_origin = format!("http://127.0.0.1:{}", cfg.port);
        if origin != &allowed_origin {
            return HttpResponse::text(403, "Forbidden", "Cross-origin request denied")
                .write_to(writer);
        }
    }

    let content_len: usize = match headers.get("content-length") {
        Some(v) => match v.parse::<usize>() {
            Ok(n) if n <= MAX_API_BODY_BYTES => n,
            Ok(_) => {
                return HttpResponse::text(413, "Payload Too Large", "Too Large").write_to(writer);
            }
            Err(_) => {
                return HttpResponse::text(400, "Bad Request", "Bad Content-Length")
                    .write_to(writer);
            }
        },
        None => 0,
    };

    let mut body = vec![0u8; content_len];
    if content_len > 0 {
        reader.read_exact(&mut body)?;
    }

    let (path, query) = target.split_once('?').unwrap_or((target, ""));

    // All /api/* endpoints require bearer-token authentication.
    if path.starts_with("/api/")
        && !verify_bearer_token(headers.get("authorization").map(String::as_str), &cfg.auth_token)
    {
        return HttpResponse::json(401, "Unauthorized", "{\"error\":\"unauthorized\"}".into())
            .write_to(writer);
    }

    let resp = route_request(method, path, query, &body, cfg);
    resp.write_to(writer)
}

fn route_request(
    method: &str,
    path: &str,
    query: &str,
    body: &[u8],
    cfg: &DaemonConfig,
) -> HttpResponse {
    match (method, path) {
        ("GET", "/api/health") => {
            let root_esc = json_escape(&cfg.wsm_root.to_string_lossy());
            HttpResponse::json(200, "OK", format!("{{\"ok\":true,\"root\":\"{root_esc}\"}}"))
        }
        ("GET", "/api/apps/icon") => handle_icon_request(query, &cfg.wsm_root),
        ("POST", "/api/provision/deploy-agent") => {
            let raw_user = std::str::from_utf8(body).unwrap_or("").trim();
            let user = if raw_user.is_empty() { "wsm" } else { raw_user };
            match validate_guest_username(user) {
                Ok(valid_user) => {
                    let u_esc = json_escape(valid_user);
                    HttpResponse::json(
                        202,
                        "Accepted",
                        format!("{{\"ok\":true,\"guest_user\":\"{u_esc}\"}}"),
                    )
                }
                Err(msg) => {
                    let m_esc = json_escape(msg);
                    HttpResponse::json(400, "Bad Request", format!("{{\"error\":\"{m_esc}\"}}"))
                }
            }
        }
        ("GET", p) if p.starts_with("/ui/") => handle_ui_static(p, &cfg.wsm_root),
        _ => HttpResponse::json(404, "Not Found", "{\"error\":\"not_found\"}".into()),
    }
}

fn handle_icon_request(query: &str, wsm_root: &Path) -> HttpResponse {
    let Some(raw_id) = parse_query_param(query, "id") else {
        return HttpResponse::json(400, "Bad Request", "{\"error\":\"missing_id\"}".into());
    };
    let decoded_id = match url_decode(raw_id) {
        Ok(id) => id,
        Err(_) => return HttpResponse::json(400, "Bad Request", "{\"error\":\"invalid_encoding\"}".into()),
    };
    let valid_id = match validate_bundle_id(&decoded_id) {
        Ok(id) => id,
        Err(_) => return HttpResponse::json(400, "Bad Request", "{\"error\":\"invalid_bundle_id\"}".into()),
    };

    let icons_dir = wsm_root.join("runtime").join("icons");
    let rel = format!("{valid_id}.ico");
    match resolve_safe_path(&icons_dir, &rel) {
        Ok(icon_path) if icon_path.is_file() => match std::fs::read(&icon_path) {
            Ok(bytes) => HttpResponse {
                status: 200,
                reason: "OK",
                content_type: "image/x-icon",
                body: bytes,
            },
            Err(_) => HttpResponse::text(500, "Internal Server Error", "read failed"),
        },
        Ok(_) => HttpResponse::json(404, "Not Found", "{\"error\":\"icon_not_found\"}".into()),
        Err(SecurityError::PathTraversal | SecurityError::AbsolutePathNotAllowed) => {
            HttpResponse::text(403, "Forbidden", "Forbidden")
        }
        Err(_) => HttpResponse::json(404, "Not Found", "{\"error\":\"icon_not_found\"}".into()),
    }
}

fn handle_ui_static(req_path: &str, wsm_root: &Path) -> HttpResponse {
    let ui_dir = wsm_root.join("src").join("wsm-manager");
    let rel = req_path.trim_start_matches("/ui/");
    let rel = if rel.is_empty() { "index.html" } else { rel };
    match resolve_safe_path(&ui_dir, rel) {
        Ok(p) if p.is_file() => match std::fs::read(&p) {
            Ok(bytes) => HttpResponse {
                status: 200,
                reason: "OK",
                content_type: guess_content_type(&p),
                body: bytes,
            },
            Err(_) => HttpResponse::text(500, "Internal Server Error", "read failed"),
        },
        Ok(_) => HttpResponse::text(404, "Not Found", "Not Found"),
        Err(_) => HttpResponse::text(403, "Forbidden", "Forbidden"),
    }
}

fn guess_content_type(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()).unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "js" => "application/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "png" => "image/png",
        "svg" => "image/svg+xml",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(cfg: &DaemonConfig, raw_req: &str) -> String {
        let mut r = BufReader::new(raw_req.as_bytes());
        let mut w = Vec::new();
        handle_http_request(&mut r, &mut w, cfg).unwrap();
        String::from_utf8(w).unwrap()
    }

    #[test]
    fn blocks_cors_unauthenticated_and_rce() {
        let cfg = DaemonConfig {
            wsm_root: std::env::temp_dir(),
            auth_token: "secret-token".into(),
            port: 17421,
        };

        // 1. Cross-origin request from evil website -> 403
        let cors = call(
            &cfg,
            "POST /api/provision/deploy-agent HTTP/1.1\r\nHost: 127.0.0.1:17421\r\nOrigin: https://evil.example\r\n\r\n",
        );
        assert!(cors.starts_with("HTTP/1.1 403"), "got: {cors}");

        // 2. Missing bearer token -> 401
        let unauth = call(
            &cfg,
            "GET /api/health HTTP/1.1\r\nHost: 127.0.0.1:17421\r\n\r\n",
        );
        assert!(unauth.starts_with("HTTP/1.1 401"), "got: {unauth}");

        // 3. Command injection in deploy-agent -> 400 (not executed!)
        let rce = call(
            &cfg,
            "POST /api/provision/deploy-agent HTTP/1.1\r\nHost: 127.0.0.1:17421\r\nAuthorization: Bearer secret-token\r\nContent-Length: 14\r\n\r\nwsm\" & calc.exe",
        );
        assert!(rce.starts_with("HTTP/1.1 400"), "got: {rce}");

        // 4. Malformed %ZZ in url_decode -> 400 (never panics!)
        let bad_hex = call(
            &cfg,
            "GET /api/apps/icon?id=%ZZ HTTP/1.1\r\nHost: 127.0.0.1:17421\r\nAuthorization: Bearer secret-token\r\n\r\n",
        );
        assert!(bad_hex.starts_with("HTTP/1.1 400"), "got: {bad_hex}");

        // 5. Valid health check -> 200 without wildcard CORS
        let ok = call(
            &cfg,
            "GET /api/health HTTP/1.1\r\nHost: 127.0.0.1:17421\r\nAuthorization: Bearer secret-token\r\n\r\n",
        );
        assert!(ok.starts_with("HTTP/1.1 200") && !ok.contains("Access-Control-Allow-Origin: *"));
    }
}
