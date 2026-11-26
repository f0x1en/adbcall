//! Phone features of adbcall on top of the adb shell.

pub mod content;
mod error;
mod info;
mod number;
mod phone;
mod shell;

pub use error::{Error, Result};
pub use info::{DeviceInfo, SimSlot};
pub use number::Number;
pub use phone::Phone;
pub use shell::{AdbDevice, Shell, sh_quote};
