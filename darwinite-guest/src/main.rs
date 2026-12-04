use anyhow::{Context, Result};
use darwinite_proto::{
    constant_time_eq, read_message, write_message, GuestCommand, GuestEnvelope, GuestResponse,
    ProtoError, DEFAULT_GUEST_BIND,
};
use std::env;
use std::fs;
use std::io::BufReader;
use std::net::{TcpListener, TcpStream};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Output};
use std::thread;
use std::time::Duration;

const FS_WATCH_POLL_INTERVAL: Duration = Duration::from_millis(50);

fn main() -> Result<()> {
    let bind_addr = parse_bind_addr();
    let listener = TcpListener::bind(&bind_addr)
        .with_context(|| format!("failed to bind darwinited on {bind_addr}"))?;

    eprintln!("darwinited listening on {bind_addr}");

    thread::spawn(run_fs_ipc_watcher);
    eprintln!("darwinited shared-folder IPC watcher started");

    for stream in listener.incoming() {
        match stream {
            Ok(stream) => {
                thread::spawn(move || {
                    if let Err(err) = handle_client(stream) {
                        eprintln!("client connection error: {err:#}");
                    }
                });
            }
            Err(err) => {
                eprintln!("failed to accept incoming connection: {err}");
            }
        }
    }

    Ok(())
}

fn parse_bind_addr() -> String {
    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--bind" {
            if let Some(addr) = args.next() {
                return addr;
            }
        }
    }
    env::var("DARWINITE_BIND").unwrap_or_else(|_| DEFAULT_GUEST_BIND.to_string())
}

fn run_fs_ipc_watcher() {
    loop {
        for ipc_dir in discover_ipc_dirs() {
            if let Err(err) = process_ipc_dir(&ipc_dir) {
                eprintln!(
                    "shared-folder IPC error in {}: {err:#}",
                    ipc_dir.display()
                );
            }
        }
        thread::sleep(FS_WATCH_POLL_INTERVAL);
    }
}

fn discover_ipc_dirs() -> Vec<PathBuf> {
    if let Some(dir) = env::var_os("DARWINITE_IPC_DIR") {
        if !dir.is_empty() {
            return vec![PathBuf::from(dir)];
        }
    }

    let home = match env::var_os("HOME") {
        Some(h) if !h.is_empty() => PathBuf::from(h),
        _ => return Vec::new(),
    };

    let users_root = home.join("Windows").join("C").join("Users");
    let entries = match fs::read_dir(&users_root) {
        Ok(e) => e,
        Err(_) => return Vec::new(),
    };

    let mut dirs = Vec::new();
    for entry in entries.flatten() {
        let user_path = entry.path();
        if !user_path.is_dir() {
            continue;
        }
        let ipc_dir = user_path.join(".darwinite").join("ipc");
        if ipc_dir.join("inbox").is_dir() {
            dirs.push(ipc_dir);
        }
    }
    dirs
}

fn process_ipc_dir(ipc_dir: &Path) -> Result<()> {
    let inbox = ipc_dir.join("inbox");
    if !inbox.is_dir() {
        return Ok(());
    }

    let outbox = ipc_dir.join("outbox");
    for entry in fs::read_dir(&inbox)?.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let file_name = entry.file_name().to_string_lossy().into_owned();
        let Some(id) = file_name
            .strip_prefix("req_")
            .and_then(|s| s.strip_suffix(".json"))
            .map(ToString::to_string)
        else {
            continue;
        };

        let raw = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(_) => continue,
        };

        // Remove the request file before spawning execution so it is not picked up twice.
        if fs::remove_file(&path).is_err() {
            continue;
        }

        let outbox_clone = outbox.clone();
        thread::spawn(move || {
            let resp = match serde_json::from_slice::<GuestCommand>(&raw) {
                Ok(cmd) => dispatch_command(cmd),
                Err(err) => GuestResponse::Error {
                    message: format!("invalid IPC request JSON: {err}"),
                },
            };
            if let Err(err) = write_fs_response(&outbox_clone, &id, &resp) {
                eprintln!("failed to write IPC response for {id}: {err:#}");
            }
        });
    }

    Ok(())
}

fn write_fs_response(outbox: &Path, id: &str, resp: &GuestResponse) -> Result<()> {
    fs::create_dir_all(outbox)?;
    let tmp_path = outbox.join(format!(".tmp_res_{id}.json"));
    let res_path = outbox.join(format!("res_{id}.json"));
    let payload = serde_json::to_vec(resp)?;
    fs::write(&tmp_path, payload)?;
    fs::rename(&tmp_path, &res_path)?;
    Ok(())
}

fn handle_client(stream: TcpStream) -> Result<()> {
    let mut writer = stream.try_clone()?;
    let mut reader = BufReader::new(stream);

    loop {
        let envelope: GuestEnvelope = match read_message(&mut reader) {
            Ok(env) => env,
            Err(ProtoError::UnexpectedEof) => return Ok(()),
            Err(err) => {
                let resp = GuestResponse::Error {
                    message: format!("invalid request: {err}"),
                };
                let _ = write_message(&mut writer, &resp);
                return Err(err.into());
            }
        };

        let valid_tokens = load_valid_auth_tokens();
        let resp = if is_authorized_token(&envelope.token, &valid_tokens) {
            dispatch_command(envelope.command)
        } else {
            GuestResponse::Error {
                message: "unauthorized: invalid or missing darwinite IPC token".to_string(),
            }
        };
        write_message(&mut writer, &resp)?;
    }
}

fn load_valid_auth_tokens() -> Vec<String> {
    let mut tokens = Vec::new();
    for ipc_dir in discover_ipc_dirs() {
        let token_path = ipc_dir.join("auth.token");
        if let Ok(content) = fs::read_to_string(&token_path) {
            let trimmed = content.trim();
            if !trimmed.is_empty() {
                tokens.push(trimmed.to_string());
            }
        }
    }
    tokens
}

fn is_authorized_token(provided: &str, valid_tokens: &[String]) -> bool {
    let provided = provided.trim();
    if provided.is_empty() || valid_tokens.is_empty() {
        return false;
    }
    valid_tokens
        .iter()
        .any(|expected| constant_time_eq(provided.as_bytes(), expected.as_bytes()))
}

fn dispatch_command(cmd: GuestCommand) -> GuestResponse {
    match cmd {
        GuestCommand::Ping => handle_ping(),
        GuestCommand::OpenApp { name } => handle_open_app(&name),
        GuestCommand::OpenPath { mac_path } => handle_open_path(&mac_path),
        GuestCommand::RunShell { command } => handle_run_shell(&command),
        GuestCommand::GetActiveMenuBar => handle_get_active_menu_bar(),
        GuestCommand::TriggerMenuItem { menu, item } => handle_trigger_menu_item(&menu, &item),
    }
}

fn handle_ping() -> GuestResponse {
    let macos_version = match run_command_capture("sw_vers", &["-productVersion"]) {
        Ok(out) if out.status.success() => {
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        }
        Ok(out) => {
            return GuestResponse::Error {
                message: format_command_failure("sw_vers", &out),
            };
        }
        Err(err) => {
            return GuestResponse::Error {
                message: format!("failed to run sw_vers: {err}"),
            };
        }
    };

    let hostname = match run_command_capture("hostname", &[]) {
        Ok(out) if out.status.success() => {
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        }
        Ok(out) => {
            return GuestResponse::Error {
                message: format_command_failure("hostname", &out),
            };
        }
        Err(err) => {
            return GuestResponse::Error {
                message: format!("failed to run hostname: {err}"),
            };
        }
    };

    GuestResponse::Pong {
        macos_version,
        hostname,
    }
}

fn handle_open_app(name: &str) -> GuestResponse {
    if let Err(reason) = validate_app_name(name) {
        return GuestResponse::Error { message: reason };
    }
    match run_command_capture("open", &["-a", name]) {
        Ok(out) => output_to_response("open -a", &out),
        Err(err) => GuestResponse::Error {
            message: format!("failed to execute open -a '{name}': {err}"),
        },
    }
}

fn handle_open_path(mac_path: &str) -> GuestResponse {
    let home = env::var("HOME").unwrap_or_default();
    let validated = match validate_mac_path(mac_path, &home) {
        Ok(p) => p,
        Err(reason) => return GuestResponse::Error { message: reason },
    };
    match run_command_capture("open", &[&validated]) {
        Ok(out) => output_to_response("open", &out),
        Err(err) => GuestResponse::Error {
            message: format!("failed to execute open '{validated}': {err}"),
        },
    }
}

/// Validate `OpenApp` name: reject leading `-`, `..`, and any characters outside `[A-Za-z0-9 ._-]`.
fn validate_app_name(name: &str) -> std::result::Result<(), String> {
    if name.is_empty() {
        return Err("invalid app name: cannot be empty".to_string());
    }
    if name.starts_with('-') {
        return Err("invalid app name: cannot start with '-'".to_string());
    }
    if name.contains("..") {
        return Err("invalid app name: path traversal ('..') is not allowed".to_string());
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '.' | '_' | '-'))
    {
        return Err("invalid app name: contains disallowed characters".to_string());
    }
    Ok(())
}

/// Validate `OpenPath` and expand `~`, ensuring no null/control chars, no `..`,
/// and that the target stays inside `~/Windows` or `$HOME`.
fn validate_mac_path(mac_path: &str, home: &str) -> std::result::Result<String, String> {
    if mac_path.is_empty() {
        return Err("invalid path: cannot be empty".to_string());
    }
    if mac_path.contains('\0') || mac_path.chars().any(|c| c.is_control()) {
        return Err("invalid path: contains null byte or control characters".to_string());
    }
    if Path::new(mac_path)
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return Err("invalid path: parent directory traversal ('..') is not allowed".to_string());
    }

    let home_trimmed = home.trim_end_matches('/');
    if home_trimmed.is_empty() {
        return Err("invalid path: HOME directory is not set".to_string());
    }

    let expanded = expand_tilde(mac_path, home_trimmed);
    let windows_root = format!("{home_trimmed}/Windows");
    let inside_home = expanded == home_trimmed || expanded.starts_with(&format!("{home_trimmed}/"));
    let inside_windows =
        expanded == windows_root || expanded.starts_with(&format!("{windows_root}/"));

    if !inside_home && !inside_windows {
        return Err("invalid path: path must reside inside ~/Windows or $HOME".to_string());
    }

    // If both exist on disk, verify symlink resolution does not escape $HOME.
    if let (Ok(canon_home), Ok(canon_target)) =
        (fs::canonicalize(home_trimmed), fs::canonicalize(&expanded))
    {
        if !canon_target.starts_with(&canon_home) {
            return Err("invalid path: symlink escapes allowed home directory".to_string());
        }
    }

    Ok(expanded)
}

fn handle_run_shell(command: &str) -> GuestResponse {
    match run_command_capture("/bin/zsh", &["-c", command]) {
        Ok(out) => GuestResponse::Ok {
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        },
        Err(err) => GuestResponse::Error {
            message: format!("failed to execute /bin/zsh -c: {err}"),
        },
    }
}

fn handle_get_active_menu_bar() -> GuestResponse {
    let script = r#"
tell application "System Events"
    set frontApp to first application process whose frontmost is true
    set appName to name of frontApp
    set menuNames to name of every menu bar item of menu bar 1 of frontApp
    set AppleScript's text item delimiters to linefeed
    return appName & linefeed & (menuNames as text)
end tell
"#;

    match run_command_capture("osascript", &["-e", script]) {
        Ok(out) if out.status.success() => {
            let text = String::from_utf8_lossy(&out.stdout);
            let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
            let app_name = lines.next().unwrap_or("Unknown").to_string();
            let menus = lines
                .filter(|l| *l != "missing value")
                .map(ToString::to_string)
                .collect();
            GuestResponse::MenuBar { app_name, menus }
        }
        Ok(out) => GuestResponse::Error {
            message: format_command_failure("osascript", &out),
        },
        Err(err) => GuestResponse::Error {
            message: format!("failed to execute osascript: {err}"),
        },
    }
}

fn handle_trigger_menu_item(menu: &str, item: &str) -> GuestResponse {
    let script = r#"
on run argv
    set menuName to item 1 of argv
    set itemName to item 2 of argv
    tell application "System Events"
        set frontApp to first application process whose frontmost is true
        click menu item itemName of menu menuName of menu bar 1 of frontApp
    end tell
end run
"#;

    match run_command_capture("osascript", &["-e", script, "--", menu, item]) {
        Ok(out) => output_to_response("osascript", &out),
        Err(err) => GuestResponse::Error {
            message: format!("failed to execute osascript: {err}"),
        },
    }
}

fn run_command_capture(program: &str, args: &[&str]) -> std::io::Result<Output> {
    Command::new(program).args(args).output()
}

fn output_to_response(label: &str, out: &Output) -> GuestResponse {
    if out.status.success() {
        GuestResponse::Ok {
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        }
    } else {
        GuestResponse::Error {
            message: format_command_failure(label, out),
        }
    }
}

fn format_command_failure(label: &str, out: &Output) -> String {
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    if stderr.is_empty() {
        format!("{label} exited with status {}", out.status)
    } else {
        format!("{label} failed ({}): {stderr}", out.status)
    }
}

/// Expand a leading `~` or `~/` to `home`.
fn expand_tilde(path: &str, home: &str) -> String {
    if home.is_empty() {
        return path.to_string();
    }
    let home_trimmed = home.trim_end_matches('/');
    if path == "~" {
        home_trimmed.to_string()
    } else if let Some(rest) = path.strip_prefix("~/") {
        format!("{home_trimmed}/{rest}")
    } else {
        path.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn expands_tilde_prefix() {
        assert_eq!(
            expand_tilde("~/Windows/C/Users/Alice/test.txt", "/Users/alice"),
            "/Users/alice/Windows/C/Users/Alice/test.txt"
        );
        assert_eq!(expand_tilde("~", "/Users/alice/"), "/Users/alice");
    }

    #[test]
    fn leaves_non_tilde_paths_untouched() {
        assert_eq!(
            expand_tilde("/Applications/Safari.app", "/Users/alice"),
            "/Applications/Safari.app"
        );
    }

    #[test]
    fn processes_invalid_json_ipc_request_to_error_response() {
        let base = env::temp_dir().join(format!("darwinited_ipc_test_{}", std::process::id()));
        let inbox = base.join("inbox");
        let outbox = base.join("outbox");
        fs::create_dir_all(&inbox).unwrap();
        fs::create_dir_all(&outbox).unwrap();

        let req_path = inbox.join("req_abc123.json");
        fs::write(&req_path, b"{not valid json").unwrap();

        process_ipc_dir(&base).unwrap();

        let res_path = outbox.join("res_abc123.json");
        let deadline = Instant::now() + Duration::from_secs(2);
        while !res_path.exists() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }

        assert!(!req_path.exists());
        let raw = fs::read(&res_path).unwrap();
        let resp: GuestResponse = serde_json::from_slice(&raw).unwrap();
        match resp {
            GuestResponse::Error { message } => {
                assert!(message.contains("invalid IPC request JSON"));
            }
            other => panic!("expected Error response, got {other:?}"),
        }

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn validates_app_names_strictly() {
        assert!(validate_app_name("Safari").is_ok());
        assert!(validate_app_name("System Settings").is_ok());
        assert!(validate_app_name("App_1.2-beta").is_ok());

        assert!(validate_app_name("").is_err());
        assert!(validate_app_name("-e").is_err());
        assert!(validate_app_name("--args").is_err());
        assert!(validate_app_name("../Safari").is_err());
        assert!(validate_app_name("Safari; rm -rf /").is_err());
        assert!(validate_app_name("Safari\n").is_err());
    }

    #[test]
    fn validates_mac_paths_strictly() {
        let home = "/Users/alice";
        assert_eq!(
            validate_mac_path("~/Windows/C/Users/Alice/doc.pdf", home).unwrap(),
            "/Users/alice/Windows/C/Users/Alice/doc.pdf"
        );
        assert_eq!(
            validate_mac_path("/Users/alice/Desktop/notes.txt", home).unwrap(),
            "/Users/alice/Desktop/notes.txt"
        );

        assert!(validate_mac_path("", home).is_err());
        assert!(validate_mac_path("~/Windows/../../etc/passwd", home).is_err());
        assert!(validate_mac_path("/etc/passwd", home).is_err());
        assert!(validate_mac_path("~/Windows/C/file\0.txt", home).is_err());
        assert!(validate_mac_path("~/Windows/C/file\n.txt", home).is_err());
    }

    #[test]
    fn authenticates_tokens_constant_time() {
        let tokens = vec!["a".repeat(64)];
        assert!(is_authorized_token(&"a".repeat(64), &tokens));
        assert!(!is_authorized_token(&"b".repeat(64), &tokens));
        assert!(!is_authorized_token("", &tokens));
        assert!(!is_authorized_token(&"a".repeat(64), &[]));
    }
}
