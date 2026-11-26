//! Phone features of adbcall on top of the adb shell.

pub mod content;
mod error;
mod shell;

pub use error::{Error, Result};
pub use shell::{AdbDevice, Shell, sh_quote};
