//! `files.send`: copy a file from this PC to the phone over adb sync.

use std::path::Path;

use adbcall_adb::AdbServer;
use adbcall_core::Shell;
use adbcall_proto::methods as m;
use adbcall_proto::rpc::{RpcError, code};
use serde_json::Value;

use crate::devices::Devices;

/// Where sent files land on the phone.
const DOWNLOAD: &str = "/sdcard/Download";

/// Copy the file to the phone's Download folder and tell its media library. Returns the
/// path on the phone.
///
/// # Errors
/// [`code::INVALID_INPUT`] for a missing or relative path, [`code::PHONE_ERROR`] with adb's
/// message if the copy fails, [`code::UNSUPPORTED`] without an adb server.
pub async fn send<S>(
    adb: Option<&AdbServer>,
    devices: &Devices<S>,
    params: Value,
) -> Result<Value, RpcError>
where
    S: Shell + Send + Sync + 'static,
{
    let adb = adb.ok_or_else(|| RpcError::new(code::UNSUPPORTED, "no adb server"))?;
    let p: m::FileSend = serde_json::from_value(params)
        .map_err(|e| RpcError::new(code::INVALID_PARAMS, e.to_string()))?;
    let path = Path::new(&p.path);
    let invalid = |msg: String| RpcError::new(code::INVALID_INPUT, msg);
    if !path.is_absolute() {
        return Err(invalid(format!("{} is not an absolute path", p.path)));
    }
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| invalid(format!("{} has no file name", p.path)))?;
    let file = tokio::fs::File::open(path)
        .await
        .map_err(|e| invalid(format!("cannot read {}: {e}", p.path)))?;
    let (serial, phone) = devices.pick_serial(p.device.as_deref()).await?;
    let remote = format!("{DOWNLOAD}/{name}");
    adb.push(&serial, file, &remote, 0o644)
        .await
        .map_err(|e| RpcError::new(code::PHONE_ERROR, e.to_string()))?;
    if let Err(e) = phone.scan_file(&remote).await {
        tracing::debug!(remote, error = %e, "media scan failed");
    }
    tracing::info!(remote, "file sent");
    Ok(Value::String(remote))
}
