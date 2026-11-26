//! A JSON-RPC client for adbcalld.

use std::io;
use std::path::{Path, PathBuf};

use adbcall_proto::codec;
use adbcall_proto::events::Event;
use adbcall_proto::rpc::{Id, Incoming, Request, RpcError};
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio::io::BufReader;
use tokio::net::UnixStream;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};

/// Why a call failed.
#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    /// Nothing listens on the socket.
    #[error("adbcalld is not running ({}); start it with: systemctl --user start adbcalld", .0.display())]
    NotRunning(PathBuf),
    /// The daemon answered with an error.
    #[error("{}", .0.message)]
    Rpc(RpcError),
    /// The connection broke or sent something unexpected.
    #[error("talking to adbcalld failed: {0}")]
    Broken(String),
}

/// One connection to the daemon.
#[derive(Debug)]
pub struct Client {
    read: BufReader<OwnedReadHalf>,
    write: OwnedWriteHalf,
    next: i64,
    /// Events that arrived while waiting for a response.
    pending: Vec<Event>,
}

impl Client {
    /// Connect to the daemon's socket.
    ///
    /// # Errors
    /// [`ClientError::NotRunning`] if no daemon listens there.
    pub async fn connect(socket: &Path) -> Result<Self, ClientError> {
        let stream = UnixStream::connect(socket)
            .await
            .map_err(|e| match e.kind() {
                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused => {
                    ClientError::NotRunning(socket.to_owned())
                }
                _ => ClientError::Broken(e.to_string()),
            })?;
        let (read, write) = stream.into_split();
        Ok(Self {
            read: BufReader::new(read),
            write,
            next: 1,
            pending: Vec::new(),
        })
    }

    /// Call `method` and decode its result.
    ///
    /// # Errors
    /// [`ClientError::Rpc`] if the daemon reports an error, [`ClientError::Broken`] otherwise.
    pub async fn call<T: DeserializeOwned>(
        &mut self,
        method: &str,
        params: Value,
    ) -> Result<T, ClientError> {
        let id = self.next;
        self.next += 1;
        codec::write(&mut self.write, &Request::new(Id::Num(id), method, params))
            .await
            .map_err(|e| ClientError::Broken(e.to_string()))?;
        loop {
            match self.incoming().await? {
                Incoming::Response(r) if r.id == Some(Id::Num(id)) => {
                    let value = r.into_result().map_err(ClientError::Rpc)?;
                    return serde_json::from_value(value)
                        .map_err(|e| ClientError::Broken(format!("unexpected result: {e}")));
                }
                Incoming::Response(_) => {}
                Incoming::Notification(n) => {
                    if let Ok(e) = Event::from_notification(&n) {
                        self.pending.push(e);
                    }
                }
            }
        }
    }

    /// The next event (after `events.subscribe`); `None` when the daemon closes the connection.
    ///
    /// # Errors
    /// [`ClientError::Broken`] if the connection fails.
    pub async fn next_event(&mut self) -> Result<Option<Event>, ClientError> {
        if !self.pending.is_empty() {
            return Ok(Some(self.pending.remove(0)));
        }
        loop {
            match self.incoming_or_end().await? {
                None => return Ok(None),
                Some(Incoming::Notification(n)) => {
                    if let Ok(e) = Event::from_notification(&n) {
                        return Ok(Some(e));
                    }
                }
                Some(Incoming::Response(_)) => {}
            }
        }
    }

    async fn incoming(&mut self) -> Result<Incoming, ClientError> {
        self.incoming_or_end()
            .await?
            .ok_or_else(|| ClientError::Broken("adbcalld closed the connection".into()))
    }

    async fn incoming_or_end(&mut self) -> Result<Option<Incoming>, ClientError> {
        let Some(line) = codec::read(&mut self.read)
            .await
            .map_err(|e| ClientError::Broken(e.to_string()))?
        else {
            return Ok(None);
        };
        Incoming::parse(&line)
            .map(Some)
            .map_err(|e| ClientError::Broken(format!("bad message: {e}")))
    }
}
