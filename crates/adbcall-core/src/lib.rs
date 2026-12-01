//! Phone features of adbcall on top of the adb shell.

pub mod calls;
pub mod contacts;
pub mod content;
mod error;
pub mod files;
mod info;
pub mod notifications;
mod number;
pub mod parts;
mod phone;
mod shell;
pub mod sms;
pub mod status;

pub use error::{Error, Result};
pub use info::{DeviceInfo, SimSlot};
pub use number::Number;
pub use phone::Phone;
pub use shell::{AdbDevice, Shell, sh_quote};
