use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use adbcall_adb::AdbServer;
use adbcalld::backend::AdbBackend;
use adbcalld::demo::DemoBackend;
use tracing_subscriber::EnvFilter;

const USAGE: &str = "usage: adbcalld [--socket PATH] [--adb HOST:PORT] [--demo]

  --socket PATH   Unix socket to serve (default: $XDG_RUNTIME_DIR/adbcall.sock)
  --adb HOST:PORT adb server (default: 127.0.0.1:5037)
  --demo          serve a made-up phone instead (try adbcall without a phone)

Logging: RUST_LOG=adbcalld=debug for more detail.";

fn args() -> Result<(PathBuf, SocketAddr, bool), String> {
    let mut socket =
        std::env::var_os("XDG_RUNTIME_DIR").map(|d| PathBuf::from(d).join("adbcall.sock"));
    let mut adb: SocketAddr = ([127, 0, 0, 1], 5037).into();
    let mut demo = false;
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--socket" => socket = Some(it.next().ok_or("--socket needs a path")?.into()),
            "--adb" => {
                let v = it.next().ok_or("--adb needs HOST:PORT")?;
                adb = v.parse().map_err(|_| format!("bad --adb address {v:?}"))?;
            }
            "--demo" => demo = true,
            "-h" | "--help" => return Err(String::new()),
            other => return Err(format!("unknown argument {other:?}")),
        }
    }
    let socket = socket.ok_or("XDG_RUNTIME_DIR is not set; pass --socket")?;
    Ok((socket, adb, demo))
}

#[tokio::main]
async fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("adbcalld=info")),
        )
        .with_writer(std::io::stderr)
        .with_ansi(std::io::IsTerminal::is_terminal(&std::io::stderr())) // plain text for journald
        .init();
    let (socket, adb, demo) = match args() {
        Ok(a) => a,
        Err(msg) => {
            if !msg.is_empty() {
                eprintln!("adbcalld: {msg}");
            }
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    let shutdown = async {
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("SIGTERM handler");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = term.recv() => {}
        }
    };
    let poll = Some(std::time::Duration::from_secs(2));
    let result = if demo {
        tracing::info!("demo mode: a made-up phone, no adb");
        adbcalld::server::serve(Arc::new(DemoBackend::new()), &socket, poll, shutdown).await
    } else {
        let backend = Arc::new(AdbBackend {
            adb: AdbServer::new(adb),
        });
        adbcalld::server::serve(backend, &socket, poll, shutdown).await
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("adbcalld: {e}");
            ExitCode::FAILURE
        }
    }
}
