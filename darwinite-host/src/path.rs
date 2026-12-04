use anyhow::{bail, Result};

/// Translate a Windows path (e.g. `C:\Users\Name\file.txt` or `\\?\C:\Users\Name\file.txt`)
/// into WSM's macOS shared path format (`~/Windows/C/Users/Name/file.txt`).
pub fn translate_win_to_mac_path(win_path: &str) -> Result<String> {
    let trimmed = win_path.trim();
    if trimmed.is_empty() {
        bail!("Windows path cannot be empty");
    }

    // Strip extended-length path prefix (`\\?\` or `//?/`).
    let stripped = trimmed
        .strip_prefix(r"\\?\")
        .or_else(|| trimmed.strip_prefix("//?/"))
        .unwrap_or(trimmed);

    if stripped.starts_with(r"UNC\") || stripped.starts_with("UNC/") || stripped.starts_with(r"\\") {
        bail!("UNC network paths cannot be mapped to ~/Windows/<Drive>: {win_path}");
    }

    let bytes = stripped.as_bytes();
    if bytes.len() < 2 || !bytes[0].is_ascii_alphabetic() || bytes[1] != b':' {
        bail!("expected an absolute Windows drive path (e.g. C:\\Users\\...), got: {win_path}");
    }

    let drive = (bytes[0] as char).to_ascii_uppercase();
    let rest = &stripped[2..];
    let normalized_rest = rest
        .replace('\\', "/")
        .trim_start_matches('/')
        .trim_end_matches('/')
        .to_string();

    if normalized_rest.is_empty() {
        Ok(format!("~/Windows/{drive}"))
    } else {
        Ok(format!("~/Windows/{drive}/{normalized_rest}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn translates_standard_windows_path() {
        assert_eq!(
            translate_win_to_mac_path(r"C:\Users\Name\file.txt").unwrap(),
            "~/Windows/C/Users/Name/file.txt"
        );
    }

    #[test]
    fn strips_extended_length_prefix() {
        assert_eq!(
            translate_win_to_mac_path(r"\\?\D:\Projects\darwinite\Cargo.toml").unwrap(),
            "~/Windows/D/Projects/darwinite/Cargo.toml"
        );
    }

    #[test]
    fn uppercases_lowercase_drive_letter() {
        assert_eq!(
            translate_win_to_mac_path(r"c:\temp\log.txt").unwrap(),
            "~/Windows/C/temp/log.txt"
        );
    }

    #[test]
    fn handles_drive_root() {
        assert_eq!(translate_win_to_mac_path(r"C:\").unwrap(), "~/Windows/C");
        assert_eq!(translate_win_to_mac_path("C:").unwrap(), "~/Windows/C");
    }

    #[test]
    fn rejects_relative_and_unc_paths() {
        assert!(translate_win_to_mac_path("relative\\path.txt").is_err());
        assert!(translate_win_to_mac_path(r"\\server\share\file.txt").is_err());
        assert!(translate_win_to_mac_path(r"\\?\UNC\server\share\file.txt").is_err());
    }
}
