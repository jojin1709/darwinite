//! Security primitives for WSM: path traversal prevention, DOS device name
//! filtering, bundle-ID sanitization, safe URL decoding, and constant-time auth.

use std::fmt;
use std::path::{Component, Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecurityError {
    EmptyInput,
    NullByte,
    AbsolutePathNotAllowed,
    PathTraversal,
    ReservedDeviceName(String),
    InvalidEncoding,
    InvalidIdentifier,
}

impl fmt::Display for SecurityError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyInput => write!(f, "input is empty"),
            Self::NullByte => write!(f, "input contains NUL byte"),
            Self::AbsolutePathNotAllowed => write!(f, "absolute path is not allowed"),
            Self::PathTraversal => write!(f, "path escapes base directory"),
            Self::ReservedDeviceName(name) => write!(f, "reserved Windows device name: {name}"),
            Self::InvalidEncoding => write!(f, "invalid percent-encoding"),
            Self::InvalidIdentifier => write!(f, "invalid bundle or app identifier"),
        }
    }
}

impl std::error::Error for SecurityError {}

/// Returns `true` if `component` is a Windows reserved DOS device name
/// (e.g., `CON`, `NUL`, `COM1`, `LPT9`, `con.txt`, or trailing dots/spaces).
pub fn is_windows_reserved_name(component: &str) -> bool {
    let trimmed = component.trim_end_matches([' ', '.']);
    if trimmed.is_empty() && !component.is_empty() {
        return true;
    }
    let stem = trimmed.split('.').next().unwrap_or("");
    let upper = stem.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

/// Safely resolves `rel_path` inside `base_dir`, preventing:
/// - `..` / prefix escapes (even when `C:\Users\alice\SharedSecret` shares a string prefix with `C:\Users\alice\Shared`)
/// - absolute `rel_path` replacement
/// - symlink escapes (via `canonicalize` on the deepest existing ancestor)
/// - Windows reserved DOS device names (`CON`, `NUL`, `COM1`, etc.)
pub fn resolve_safe_path(base_dir: &Path, rel_path: &str) -> Result<PathBuf, SecurityError> {
    if rel_path.contains('\0') {
        return Err(SecurityError::NullByte);
    }

    let canon_base = base_dir
        .canonicalize()
        .map_err(|_| SecurityError::PathTraversal)?;

    let normalized = rel_path.replace('\\', "/");
    if normalized.starts_with('/') {
        return Err(SecurityError::AbsolutePathNotAllowed);
    }

    let mut clean_rel = PathBuf::new();
    for comp in Path::new(&normalized).components() {
        match comp {
            Component::Normal(seg) => {
                let s = seg.to_str().ok_or(SecurityError::InvalidEncoding)?;
                if is_windows_reserved_name(s) {
                    return Err(SecurityError::ReservedDeviceName(s.to_string()));
                }
                clean_rel.push(seg);
            }
            Component::CurDir => {}
            Component::ParentDir => {
                if !clean_rel.pop() {
                    return Err(SecurityError::PathTraversal);
                }
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err(SecurityError::AbsolutePathNotAllowed);
            }
        }
    }

    let candidate = canon_base.join(&clean_rel);

    // Canonicalize the deepest existing ancestor to catch symlink escapes,
    // then verify component-wise containment (`Path::starts_with`, not string prefix).
    let mut existing = candidate.as_path();
    let mut tail = Vec::new();
    while !existing.exists() {
        if let Some(name) = existing.file_name() {
            tail.push(name.to_os_string());
            existing = existing.parent().ok_or(SecurityError::PathTraversal)?;
        } else {
            return Err(SecurityError::PathTraversal);
        }
    }

    let mut resolved = existing
        .canonicalize()
        .map_err(|_| SecurityError::PathTraversal)?;
    for seg in tail.into_iter().rev() {
        resolved.push(seg);
    }

    if !resolved.starts_with(&canon_base) {
        return Err(SecurityError::PathTraversal);
    }

    Ok(resolved)
}

/// Validates a macOS `CFBundleIdentifier` or filename token before using it in
/// filesystem paths (`icons/<id>.png`) or CLI arguments (`tar.exe`).
pub fn validate_bundle_id(id: &str) -> Result<&str, SecurityError> {
    if id.is_empty() || id.len() > 255 {
        return Err(SecurityError::InvalidIdentifier);
    }
    if id.starts_with('-') || id.starts_with('.') || id.contains("..") {
        return Err(SecurityError::InvalidIdentifier);
    }
    if !id
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
    {
        return Err(SecurityError::InvalidIdentifier);
    }
    if is_windows_reserved_name(id) {
        return Err(SecurityError::ReservedDeviceName(id.to_string()));
    }
    Ok(id)
}

/// Safe percent-decoder that never panics on malformed `%ZZ` or truncated `%A` sequences.
pub fn url_decode(input: &str) -> Result<String, SecurityError> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' => {
                if i + 2 >= bytes.len() {
                    return Err(SecurityError::InvalidEncoding);
                }
                let hi = hex_val(bytes[i + 1]).ok_or(SecurityError::InvalidEncoding)?;
                let lo = hex_val(bytes[i + 2]).ok_or(SecurityError::InvalidEncoding)?;
                let decoded = (hi << 4) | lo;
                if decoded == 0 {
                    return Err(SecurityError::NullByte);
                }
                out.push(decoded);
                i += 3;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            0 => return Err(SecurityError::NullByte),
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8(out).map_err(|_| SecurityError::InvalidEncoding)
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Constant-time byte slice equality for bearer token verification.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

pub fn verify_bearer_token(auth_header: Option<&str>, expected_token: &str) -> bool {
    let Some(header) = auth_header else {
        return false;
    };
    let Some(token) = header.strip_prefix("Bearer ") else {
        return false;
    };
    !expected_token.is_empty() && constant_time_eq(token.as_bytes(), expected_token.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_prefix_sibling_and_traversal() {
        let tmp = std::env::temp_dir().join("wsm_sec_test");
        let base = tmp.join("Shared");
        let secret = tmp.join("SharedSecret");
        std::fs::create_dir_all(&base).unwrap();
        std::fs::create_dir_all(&secret).unwrap();

        // Prefix-sibling escape that bypassed C++ `c.compare(0, b.size(), b) == 0`
        assert_eq!(
            resolve_safe_path(&base, "../SharedSecret/secret.txt"),
            Err(SecurityError::PathTraversal)
        );
        assert_eq!(
            resolve_safe_path(&base, "C:/Windows/System32/cmd.exe"),
            Err(SecurityError::AbsolutePathNotAllowed)
        );
        assert!(matches!(
            resolve_safe_path(&base, "sub/CON.txt"),
            Err(SecurityError::ReservedDeviceName(_))
        ));

        let ok = resolve_safe_path(&base, "docs/readme.txt").unwrap();
        assert!(ok.starts_with(base.canonicalize().unwrap()));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn url_decode_never_panics_on_bad_hex() {
        assert_eq!(url_decode("com.apple.Safari").unwrap(), "com.apple.Safari");
        assert_eq!(url_decode("hello%20world").unwrap(), "hello world");
        assert_eq!(url_decode("%ZZ"), Err(SecurityError::InvalidEncoding));
        assert_eq!(url_decode("%2"), Err(SecurityError::InvalidEncoding));
        assert_eq!(url_decode("a%00b"), Err(SecurityError::NullByte));
    }

    #[test]
    fn bundle_id_validation() {
        assert_eq!(validate_bundle_id("com.apple.Safari").unwrap(), "com.apple.Safari");
        assert_eq!(validate_bundle_id("../evil"), Err(SecurityError::InvalidIdentifier));
        assert_eq!(validate_bundle_id("-rf"), Err(SecurityError::InvalidIdentifier));
        assert_eq!(validate_bundle_id("a/b"), Err(SecurityError::InvalidIdentifier));
    }

    #[test]
    fn bearer_token_verification() {
        assert!(verify_bearer_token(Some("Bearer secret123"), "secret123"));
        assert!(!verify_bearer_token(Some("Bearer wrong"), "secret123"));
        assert!(!verify_bearer_token(None, "secret123"));
        assert!(!verify_bearer_token(Some("Bearer "), ""));
    }
}
