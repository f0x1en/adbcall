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

    /// A shell command on the phone exited with an error.
    #[error("`{command}` failed with exit code {exit_code}: {stderr}")]
    Command {
        /// The command line.
        command: String,
        /// Its exit code.
        exit_code: u8,
        /// Its stderr, trimmed.
        stderr: String,
    },

    /// The caller passed a value that cannot be used (e.g. a number with letters).
    #[error("invalid input: {0}")]
    Invalid(String),

    /// The phone or Android version cannot do this (yet).
    #[error("not supported: {0}")]
    Unsupported(String),

    /// The phone refused the request; holds the phone's reply.
    #[error("the phone refused: {0}")]
    Rejected(String),

    /// The phone's output did not have the expected shape.
    #[error("cannot parse phone output: {0}")]
    Parse(String),
}

/// `Result` with this crate's [`Error`].
pub type Result<T> = std::result::Result<T, Error>;
