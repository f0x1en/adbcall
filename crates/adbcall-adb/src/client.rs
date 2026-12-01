use std::net::SocketAddr;

use tokio::net::TcpStream;

use crate::devices::{Device, parse_devices};
use crate::shell::{ShellOutput, read_output};
use crate::{Error, Result, wire};

/// Handle to an adb server. Cheap to clone; every call opens its own connection, as adb expects.
#[derive(Debug, Clone)]
pub struct AdbServer {
    addr: SocketAddr,
}

impl Default for AdbServer {
    /// The standard local server at `127.0.0.1:5037`.
    fn default() -> Self {
        Self::new(SocketAddr::from(([127, 0, 0, 1], 5037)))
    }
}

impl AdbServer {
    /// Server at `addr`.
    #[must_use]
    pub fn new(addr: SocketAddr) -> Self {
        Self { addr }
    }

    async fn connect(&self) -> Result<TcpStream> {
        Ok(TcpStream::connect(self.addr).await?)
    }

    /// One host request whose `OKAY` is followed by a length-prefixed string.
    async fn host_query(&self, payload: &str) -> Result<String> {
        let mut stream = self.connect().await?;
        wire::request(&mut stream, payload).await?;
        wire::read_string(&mut stream).await
    }

    /// Protocol version of the adb server (41 for current platform-tools).
    ///
    /// # Errors
    /// [`Error::Io`] if the server is not running.
    pub async fn version(&self) -> Result<u32> {
        let hex = self.host_query("host:version").await?;
        u32::from_str_radix(&hex, 16).map_err(|_| Error::Protocol(format!("bad version {hex:?}")))
    }

    /// All devices the server knows, in any state.
    ///
    /// # Errors
    /// [`Error::Io`] if the server is not running, [`Error::Protocol`] on a malformed reply.
    pub async fn devices(&self) -> Result<Vec<Device>> {
        parse_devices(&self.host_query("host:devices-l").await?)
    }

    /// Features the device and server both support, such as `shell_v2`.
    ///
    /// # Errors
    /// [`Error::Server`] if no device has this serial.
    pub async fn features(&self, serial: &str) -> Result<Vec<String>> {
        let list = self
            .host_query(&format!("host-serial:{serial}:features"))
            .await?;
        Ok(list
            .split(',')
            .filter(|f| !f.is_empty())
            .map(str::to_owned)
            .collect())
    }

    /// Connect the server to a phone over the network (`HOST:PORT`), as `adb connect` does.
    /// Returns adb's message, e.g. `connected to 192.168.1.20:5555`.
    ///
    /// # Errors
    /// [`Error::Server`] with adb's message if the connection failed.
    pub async fn connect_device(&self, addr: &str) -> Result<String> {
        check_reply(self.host_query(&format!("host:connect:{addr}")).await?)
    }

    /// Drop a network connection to a phone, as `adb disconnect` does.
    ///
    /// # Errors
    /// [`Error::Server`] if the server has no such connection.
    pub async fn disconnect_device(&self, addr: &str) -> Result<String> {
        check_reply(self.host_query(&format!("host:disconnect:{addr}")).await?)
    }

    /// Pair with a phone's wireless debugging (Android 11+), as `adb pair` does. `addr` is
    /// the `HOST:PORT` shown next to the pairing code on the phone.
    ///
    /// # Errors
    /// [`Error::Server`] with adb's message if pairing failed (wrong code, port expired).
    pub async fn pair(&self, addr: &str, code: &str) -> Result<String> {
        check_reply(self.host_query(&format!("host:pair:{code}:{addr}")).await?)
    }

    /// Make the phone's adb daemon listen on TCP `port`, as `adb tcpip` does. The phone's
    /// USB connection drops for a moment while adbd restarts. Lasts until the phone reboots.
    ///
    /// # Errors
    /// [`Error::Server`] if no device has this serial.
    pub async fn tcpip(&self, serial: &str, port: u16) -> Result<String> {
        let mut stream = self.connect().await?;
        wire::request(&mut stream, &format!("host:transport:{serial}")).await?;
        wire::request(&mut stream, &format!("tcpip:{port}")).await?;
        let mut out = Vec::new();
        tokio::io::AsyncReadExt::read_to_end(&mut stream, &mut out).await?;
        let text = String::from_utf8_lossy(&out).trim().to_owned();
        if text.starts_with("restarting") {
            Ok(text)
        } else {
            Err(Error::Server(text))
        }
    }

    /// Start watching devices. The tracker yields the full device list now and after every
    /// change (plugged in, unplugged, authorized, ...).
    ///
    /// # Errors
    /// [`Error::Io`] if the server is not running.
    pub async fn track_devices(&self) -> Result<DeviceTracker> {
        let mut stream = self.connect().await?;
        wire::request(&mut stream, "host:track-devices-l").await?;
        Ok(DeviceTracker { stream })
    }

    /// Copy `data` to the file `remote` on the device (created or replaced, with `mode`),
    /// as `adb push` does. Returns the number of bytes sent.
    ///
    /// # Errors
    /// [`Error::Server`] with the device's message if it cannot write there.
    pub async fn push(
        &self,
        serial: &str,
        data: impl tokio::io::AsyncRead + Unpin,
        remote: &str,
        mode: u32,
    ) -> Result<u64> {
        let mut stream = self.connect().await?;
        wire::request(&mut stream, &format!("host:transport:{serial}")).await?;
        wire::request(&mut stream, "sync:").await?;
        let mtime = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| u32::try_from(d.as_secs()).unwrap_or(u32::MAX));
        crate::sync::send(&mut stream, data, remote, mode, mtime).await
    }

    /// Copy the device file `remote` into `out`, as `adb pull` does. Returns the number of
    /// bytes copied.
    ///
    /// # Errors
    /// [`Error::Server`] with the device's message if the file cannot be read.
    pub async fn pull(
        &self,
        serial: &str,
        remote: &str,
        out: &mut (impl tokio::io::AsyncWrite + Unpin),
    ) -> Result<u64> {
        let mut stream = self.connect().await?;
        wire::request(&mut stream, &format!("host:transport:{serial}")).await?;
        wire::request(&mut stream, "sync:").await?;
        crate::sync::recv(&mut stream, remote, out).await
    }

    /// Run `command` on the device with the shell v2 protocol (separate stdout, stderr and
    /// a real exit code). The command runs in `sh` on the phone, without a terminal.
    ///
    /// # Errors
    /// [`Error::ShellV2Unsupported`] on Android 6 and older, [`Error::Server`] if no device
    /// has this serial.
    pub async fn shell(&self, serial: &str, command: &str) -> Result<ShellOutput> {
        // shortcut: asks for features on every call (one extra round trip); cache per device
        // once the daemon keeps long-lived device handles
        if !self.features(serial).await?.iter().any(|f| f == "shell_v2") {
            return Err(Error::ShellV2Unsupported {
                serial: serial.to_owned(),
            });
        }
        let mut stream = self.connect().await?;
        wire::request(&mut stream, &format!("host:transport:{serial}")).await?;
        wire::request(&mut stream, &format!("shell,v2,raw:{command}")).await?;
        read_output(&mut stream).await
    }
}

/// adb answers `connect`, `disconnect` and `pair` with `OKAY` even when they fail; the
/// message tells.
fn check_reply(text: String) -> Result<String> {
    let lower = text.to_ascii_lowercase();
    if ["failed", "cannot", "unable", "error", "no such"]
        .iter()
        .any(|w| lower.starts_with(w))
    {
        Err(Error::Server(text))
    } else {
        Ok(text)
    }
}

/// Live device list from `host:track-devices-l`. See [`AdbServer::track_devices`].
#[derive(Debug)]
pub struct DeviceTracker {
    stream: TcpStream,
}

impl DeviceTracker {
    /// Wait for the next device list. The first call returns the current list at once.
    ///
    /// # Errors
    /// [`Error::Io`] when the adb server stops (the tracker cannot be resumed; start a new one).
    pub async fn next(&mut self) -> Result<Vec<Device>> {
        parse_devices(&wire::read_string(&mut self.stream).await?)
    }
}
