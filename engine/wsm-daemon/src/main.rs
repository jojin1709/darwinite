use std::io::BufReader;
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;

use wsm_daemon::{handle_http_request, DaemonConfig};

fn main() -> std::io::Result<()> {
    let port: u16 = std::env::var("WSM_DAEMON_PORT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(17421);

    let token = std::env::var("WSM_DAEMON_TOKEN").unwrap_or_else(|_| {
        eprintln!("WSM_DAEMON_TOKEN must be set before starting wsm-daemon");
        std::process::exit(2);
    });

    let root = std::env::var("WSM_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("."));

    let cfg = Arc::new(DaemonConfig {
        wsm_root: root,
        auth_token: token,
        port,
    });

    let listener = TcpListener::bind(("127.0.0.1", port))?;
    println!("wsm-daemon listening on http://127.0.0.1:{port}");

    for conn in listener.incoming() {
        match conn {
            Ok(stream) => {
                let c = Arc::clone(&cfg);
                thread::spawn(move || {
                    if let Ok(reader_stream) = stream.try_clone() {
                        let mut reader = BufReader::new(reader_stream);
                        let mut writer = stream;
                        let _ = handle_http_request(&mut reader, &mut writer, &c);
                    }
                });
            }
            Err(e) => eprintln!("accept error: {e}"),
        }
    }
    Ok(())
}
