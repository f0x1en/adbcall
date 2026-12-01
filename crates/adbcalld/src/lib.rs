//! adbcall daemon: owns the phone connections, tracks phones as they come and go, and serves
//! JSON-RPC (see `adbcall-proto`) on a Unix socket.

pub mod backend;
pub mod demo;
pub mod devices;
pub mod dispatch;
pub mod files;
pub mod server;
pub mod watch;
pub mod wifi;
