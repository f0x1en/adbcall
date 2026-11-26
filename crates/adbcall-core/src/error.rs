/// Errors of the phone features.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Talking to the adb server or device failed.
    #[error(transparent)]
    Adb(#[from] adbcall_adb::Error),

    /// A content provider on the phone refused the request (permission, bad column, ...).
    #[error("content provider {uri} failed: {message}")]
    Provider {
        /// Provider URI, e.g. `content://sms`.
        uri: String,
        /// First lines of the phone's error output.
        message: String,
    },

    /// The phone's output did not have the expected shape.
    #[error("cannot parse phone output: {0}")]
    Parse(String),
}

/// `Result` with this crate's [`Error`].
pub type Result<T> = std::result::Result<T, Error>;
