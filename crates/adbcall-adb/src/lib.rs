//! Async client for the adb server protocol.
//!
//! Talks to the `adb` server (normally `127.0.0.1:5037`) directly over TCP instead of spawning
//! the `adb` binary for every command.
//!
//! ```no_run
//! # async fn demo() -> adbcall_adb::Result<()> {
//! let adb = adbcall_adb::AdbServer::default();
//! for dev in adb.devices().await? {
//!     let out = adb.shell(&dev.serial, "getprop ro.product.model").await?;
//!     println!("{}: {}", dev.serial, out.stdout_lossy().trim());
//! }
//! # Ok(())
//! # }
//! ```

mod client;
mod devices;
mod error;
mod shell;
mod sync;
mod wire;

pub use client::{AdbServer, DeviceTracker};
pub use devices::{Device, DeviceState, parse_devices};
pub use error::{Error, Result};
pub use shell::ShellOutput;
