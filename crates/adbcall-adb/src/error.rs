/// Everything that can go wrong while talking to the adb server or a device.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The TCP connection to the adb server failed or broke.
    #[error("cannot talk to the adb server: {0}")]
    Io(#[from] std::io::Error),

    /// The adb server answered `FAIL` with this message (for example "device 'x' not found").
    #[error("adb server refused the request: {0}")]
    Server(String),

    /// The reply did not follow the adb protocol.
    #[error("unexpected reply from the adb server: {0}")]
    Protocol(String),

    /// The device does not list the `shell_v2` feature (Android 6 and older).
    #[error("device {serial} does not support shell v2 (needs Android 7 or newer)")]
    ShellV2Unsupported {
        /// Serial of the device.
        serial: String,
    },
}

/// `Result` with this crate's [`Error`].
pub type Result<T> = std::result::Result<T, Error>;
