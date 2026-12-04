use serde::{Deserialize, Serialize};
use std::io::{BufRead, Write};
use thiserror::Error;

/// Default TCP port used by `darwinited` and `darwinite`.
pub const DEFAULT_PORT: u16 = 49221;

/// Default host address for `darwinite` to connect to `darwinited`.
pub const DEFAULT_HOST_ADDR: &str = "127.0.0.1:49221";

/// Default bind address for `darwinited` inside the macOS guest.
pub const DEFAULT_GUEST_BIND: &str = "0.0.0.0:49221";

/// Protocol-level errors when encoding or decoding newline-delimited JSON messages.
#[derive(Debug, Error)]
pub enum ProtoError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("unexpected EOF while reading message")]
    UnexpectedEof,
}

/// Commands sent from the Windows host (`darwinite`) to the macOS guest (`darwinited`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum GuestCommand {
    Ping,
    OpenApp { name: String },
    OpenPath { mac_path: String },
    RunShell { command: String },
    GetActiveMenuBar,
    TriggerMenuItem { menu: String, item: String },
}

/// Responses sent from the macOS guest (`darwinited`) back to the Windows host (`darwinite`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum GuestResponse {
    Pong {
        macos_version: String,
        hostname: String,
    },
    Ok {
        stdout: String,
        stderr: String,
    },
    MenuBar {
        app_name: String,
        menus: Vec<String>,
    },
    Error {
        message: String,
    },
}

/// Serialize a message as a single newline-delimited JSON line and write it to `writer`.
pub fn write_message<W: Write, T: Serialize>(writer: &mut W, msg: &T) -> Result<(), ProtoError> {
    let mut json = serde_json::to_string(msg)?;
    json.push('\n');
    writer.write_all(json.as_bytes())?;
    writer.flush()?;
    Ok(())
}

/// Read a single newline-delimited JSON message from `reader`.
pub fn read_message<R: BufRead, T: for<'de> Deserialize<'de>>(
    reader: &mut R,
) -> Result<T, ProtoError> {
    let mut line = String::new();
    let bytes = reader.read_line(&mut line)?;
    if bytes == 0 {
        return Err(ProtoError::UnexpectedEof);
    }
    let msg = serde_json::from_str(line.trim_end_matches(&['\r', '\n'][..]))?;
    Ok(msg)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn roundtrip_commands() {
        let commands = vec![
            GuestCommand::Ping,
            GuestCommand::OpenApp {
                name: "Safari".to_string(),
            },
            GuestCommand::OpenPath {
                mac_path: "~/Windows/C/Users/Alice/notes.txt".to_string(),
            },
            GuestCommand::RunShell {
                command: "ls -la".to_string(),
            },
            GuestCommand::GetActiveMenuBar,
            GuestCommand::TriggerMenuItem {
                menu: "File".to_string(),
                item: "New Window".to_string(),
            },
        ];

        for cmd in commands {
            let mut buf = Vec::new();
            write_message(&mut buf, &cmd).unwrap();
            assert!(buf.ends_with(b"\n"));
            let mut cursor = Cursor::new(buf);
            let decoded: GuestCommand = read_message(&mut cursor).unwrap();
            assert_eq!(cmd, decoded);
        }
    }

    #[test]
    fn roundtrip_responses() {
        let responses = vec![
            GuestResponse::Pong {
                macos_version: "15.2".to_string(),
                hostname: "wsm-mac.local".to_string(),
            },
            GuestResponse::Ok {
                stdout: "hello\n".to_string(),
                stderr: String::new(),
            },
            GuestResponse::MenuBar {
                app_name: "Finder".to_string(),
                menus: vec!["Apple".into(), "Finder".into(), "File".into()],
            },
            GuestResponse::Error {
                message: "permission denied".to_string(),
            },
        ];

        for resp in responses {
            let mut buf = Vec::new();
            write_message(&mut buf, &resp).unwrap();
            let mut cursor = Cursor::new(buf);
            let decoded: GuestResponse = read_message(&mut cursor).unwrap();
            assert_eq!(resp, decoded);
        }
    }
}
