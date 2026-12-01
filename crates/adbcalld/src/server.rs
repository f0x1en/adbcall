//! The Unix-socket server: one task per connection, one task per request.

use std::future::Future;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use adbcall_proto::codec::{self, CodecError};
use adbcall_proto::events::Event;
use adbcall_proto::methods::EVENTS_SUBSCRIBE;
use adbcall_proto::rpc::{Request, Response, RpcError, VERSION, code};
use serde_json::Value;
use tokio::io::BufReader;
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{broadcast, mpsc};

use crate::backend::Backend;
use crate::devices::{Devices, Watch};
use crate::watch::pollers;
use crate::{dispatch, wifi};

/// Run the daemon on `socket` until `shutdown` completes, then remove the socket file.
/// With `poll`, each ready phone is polled at that interval for new SMS and call changes.
///
/// # Errors
/// If another daemon already listens on `socket`, or the socket cannot be created.
pub async fn serve<B: Backend>(
    backend: Arc<B>,
    socket: &Path,
    poll: Option<Duration>,
    shutdown: impl Future<Output = ()>,
) -> io::Result<()> {
    let listener = bind(socket).await?;
    let (events, _) = broadcast::channel(256);
    let watch: Watch<B::Shell> = match poll {
        Some(every) => pollers(events.clone(), every),
        None => Arc::new(|_, _| Vec::new()),
    };
    let devices = Arc::new(Devices::new(events.clone(), watch));

    let (tx, mut rx) = mpsc::channel(16);
    let tracker = {
        let backend = backend.clone();
        tokio::spawn(async move { backend.track(tx).await })
    };
    let updater = {
        let (backend, devices) = (backend.clone(), devices.clone());
        tokio::spawn(async move {
            while let Some(list) = rx.recv().await {
                devices.update(backend.as_ref(), list).await;
            }
        })
    };
    let keeper = backend
        .adb()
        .map(|adb| tokio::spawn(crate::wifi::keep_connected(adb.clone(), devices.clone())));
    tracing::info!(socket = %socket.display(), "listening");

    tokio::pin!(shutdown);
    let result = loop {
        tokio::select! {
            () = &mut shutdown => break Ok(()),
            accepted = listener.accept() => match accepted {
                Ok((stream, _)) => {
                    tokio::spawn(connection(stream, backend.clone(), devices.clone(), events.clone()));
                }
                Err(e) => break Err(e),
            },
        }
    };
    tracker.abort();
    updater.abort();
    if let Some(k) = keeper {
        k.abort();
    }
    let _ = std::fs::remove_file(socket);
    tracing::info!("stopped");
    result
}

/// Bind `socket` with owner-only permissions, replacing a stale socket file but never a live one.
async fn bind(socket: &Path) -> io::Result<UnixListener> {
    if socket.exists() {
        if UnixStream::connect(socket).await.is_ok() {
            return Err(io::Error::new(
                io::ErrorKind::AddrInUse,
                format!("another adbcalld is running on {}", socket.display()),
            ));
        }
        std::fs::remove_file(socket)?;
    }
    let listener = UnixListener::bind(socket)?;
    std::fs::set_permissions(socket, std::fs::Permissions::from_mode(0o600))?;
    Ok(listener)
}

async fn connection<B: Backend>(
    stream: UnixStream,
    backend: Arc<B>,
    devices: Arc<Devices<B::Shell>>,
    events: broadcast::Sender<Event>,
) {
    let (read, mut write) = stream.into_split();
    let mut read = BufReader::new(read);
    let (out, mut out_rx) = mpsc::channel::<Value>(64);
    let writer = tokio::spawn(async move {
        while let Some(msg) = out_rx.recv().await {
            if codec::write(&mut write, &msg).await.is_err() {
                break;
            }
        }
    });
    let mut forwarder: Option<tokio::task::JoinHandle<()>> = None;

    loop {
        let line = match codec::read(&mut read).await {
            Ok(Some(line)) => line,
            Ok(None) | Err(CodecError::Io(_)) => break,
            Err(e) => {
                let _ = out
                    .send(response(Response::err(
                        None,
                        RpcError::new(code::INVALID_REQUEST, e.to_string()),
                    )))
                    .await;
                break; // the stream is out of sync after a bad frame
            }
        };
        let request = match read_request(&line) {
            Ok(r) => r,
            Err(e) => {
                let _ = out.send(response(Response::err(None, e))).await;
                continue;
            }
        };
        if request.method == EVENTS_SUBSCRIBE {
            if forwarder.is_none() {
                forwarder = Some(tokio::spawn(forward(events.subscribe(), out.clone())));
            }
            if let Some(id) = request.id {
                let _ = out
                    .send(response(Response::ok(Some(id), Value::Bool(true))))
                    .await;
            }
            continue;
        }
        let (backend, devices, out) = (backend.clone(), devices.clone(), out.clone());
        tokio::spawn(async move {
            let result = if request.method.starts_with("wifi.") {
                wifi::handle(backend.adb(), &devices, &request.method, request.params).await
            } else if request.method == adbcall_proto::methods::FILES_SEND {
                crate::files::send(backend.adb(), &devices, request.params).await
            } else if request.method == adbcall_proto::methods::PHOTOS_PULL {
                crate::files::pull_photos(backend.adb(), &devices, request.params).await
            } else {
                dispatch::handle(&devices, &request.method, request.params).await
            };
            if let Some(id) = request.id {
                let r = match result {
                    Ok(v) => Response::ok(Some(id), v),
                    Err(e) => Response::err(Some(id), e),
                };
                let _ = out.send(response(r)).await;
            }
        });
    }
    if let Some(f) = forwarder {
        f.abort();
    }
    drop(out);
    let _ = writer.await;
}

fn read_request(line: &str) -> Result<Request, RpcError> {
    let value: Value =
        serde_json::from_str(line).map_err(|e| RpcError::new(code::PARSE_ERROR, e.to_string()))?;
    let request: Request = serde_json::from_value(value)
        .map_err(|e| RpcError::new(code::INVALID_REQUEST, e.to_string()))?;
    if request.jsonrpc != VERSION {
        return Err(RpcError::new(
            code::INVALID_REQUEST,
            "jsonrpc must be \"2.0\"",
        ));
    }
    Ok(request)
}

fn response(r: Response) -> Value {
    serde_json::to_value(r).unwrap_or(Value::Null)
}

async fn forward(mut events: broadcast::Receiver<Event>, out: mpsc::Sender<Value>) {
    loop {
        match events.recv().await {
            Ok(event) => {
                let n = serde_json::to_value(event.to_notification()).unwrap_or(Value::Null);
                if out.send(n).await.is_err() {
                    return;
                }
            }
            Err(broadcast::error::RecvError::Lagged(n)) => {
                tracing::warn!(missed = n, "client too slow, events dropped");
            }
            Err(broadcast::error::RecvError::Closed) => return,
        }
    }
}
