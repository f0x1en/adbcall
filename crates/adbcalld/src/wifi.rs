//! Phones over Wi-Fi: the `wifi.*` methods, and reconnecting remembered addresses.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use adbcall_adb::AdbServer;
use adbcall_core::Shell;
use adbcall_proto::methods as m;
use adbcall_proto::rpc::{RpcError, code};
use serde_json::Value;

use crate::devices::Devices;

/// Port `wifi.enable` puts the phone's adb daemon on.
const PORT: u16 = 5555;

/// Run a `wifi.*` method.
///
/// # Errors
/// [`code::UNSUPPORTED`] without an adb server, [`code::PHONE_ERROR`] with adb's message.
pub async fn handle<S>(
    adb: Option<&AdbServer>,
    devices: &Devices<S>,
    method: &str,
    params: Value,
) -> Result<Value, RpcError>
where
    S: Shell + Send + Sync + 'static,
{
    let adb = adb.ok_or_else(|| RpcError::new(code::UNSUPPORTED, "no adb server"))?;
    let params = if params.is_null() {
        Value::Object(serde_json::Map::new())
    } else {
        params
    };
    let bad = |e: serde_json::Error| RpcError::new(code::INVALID_PARAMS, e.to_string());
    let msg = match method {
        m::WIFI_ENABLE => {
            let p: m::Target = serde_json::from_value(params).map_err(bad)?;
            enable(adb, devices, p.device.as_deref()).await?
        }
        m::WIFI_CONNECT => {
            let p: m::WifiAddress = serde_json::from_value(params).map_err(bad)?;
            let msg = adb.connect_device(&p.address).await.map_err(adb_err)?;
            remember(&p.address);
            msg
        }
        m::WIFI_DISCONNECT => {
            let p: m::WifiAddress = serde_json::from_value(params).map_err(bad)?;
            forget(&p.address);
            adb.disconnect_device(&p.address).await.map_err(adb_err)?
        }
        m::WIFI_PAIR => {
            let p: m::WifiPair = serde_json::from_value(params).map_err(bad)?;
            adb.pair(&p.address, &p.code).await.map_err(adb_err)?
        }
        other => {
            return Err(RpcError::new(
                code::METHOD_NOT_FOUND,
                format!("unknown method {other:?}"),
            ));
        }
    };
    Ok(Value::String(msg))
}

/// Switch a USB phone to adb over TCP and connect to it. Returns the new serial.
async fn enable<S>(
    adb: &AdbServer,
    devices: &Devices<S>,
    serial: Option<&str>,
) -> Result<String, RpcError>
where
    S: Shell + Send + Sync + 'static,
{
    let (serial, phone) = devices.pick_serial(serial).await?;
    let ip = phone
        .wifi_ip()
        .await
        .map_err(|e| RpcError::new(code::PHONE_ERROR, e.to_string()))?
        .ok_or_else(|| RpcError::new(code::REJECTED, "Wi-Fi is off on the phone"))?;
    let addr = format!("{ip}:{PORT}");
    if serial != addr {
        adb.tcpip(&serial, PORT).await.map_err(adb_err)?;
    }
    // adbd restarts on the phone; give it a few seconds
    let mut last = None;
    for _ in 0..6 {
        tokio::time::sleep(Duration::from_secs(1)).await;
        match adb.connect_device(&addr).await {
            Ok(_) => {
                remember(&addr);
                return Ok(addr);
            }
            Err(e) => last = Some(e),
        }
    }
    Err(adb_err(
        last.unwrap_or_else(|| unreachable!("six attempts were made")),
    ))
}

/// Every 10 s, connect remembered addresses that are not connected.
pub async fn keep_connected<S>(adb: AdbServer, devices: Arc<Devices<S>>)
where
    S: Shell + Send + Sync + 'static,
{
    loop {
        tokio::time::sleep(Duration::from_secs(10)).await;
        let known = devices.list().await;
        for addr in remembered() {
            let state = known
                .iter()
                .find(|d| d.serial == addr)
                .map(|d| d.state.as_str());
            if matches!(
                state,
                Some("device" | "second link" | "connecting" | "authorizing")
            ) {
                continue;
            }
            if state == Some("offline") {
                let _ = adb.disconnect_device(&addr).await;
            }
            match adb.connect_device(&addr).await {
                Ok(msg) => tracing::info!(addr, msg, "reconnected over Wi-Fi"),
                Err(e) => tracing::debug!(addr, error = %e, "Wi-Fi phone not reachable"),
            }
        }
    }
}

#[allow(clippy::needless_pass_by_value)] // by value so it can be passed to `map_err` directly
fn adb_err(e: adbcall_adb::Error) -> RpcError {
    RpcError::new(code::PHONE_ERROR, e.to_string())
}

/// `$XDG_STATE_HOME/adbcall/wifi`: one `HOST:PORT` per line.
fn state_file() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))?;
    Some(base.join("adbcall/wifi"))
}

fn remembered() -> Vec<String> {
    state_file()
        .and_then(|f| std::fs::read_to_string(f).ok())
        .map(|s| {
            s.lines()
                .filter(|l| !l.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn save(list: &[String]) {
    let Some(file) = state_file() else { return };
    let write = || -> std::io::Result<()> {
        if let Some(dir) = file.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut text = list.join("\n");
        text.push('\n');
        std::fs::write(&file, text)
    };
    if let Err(e) = write() {
        tracing::warn!(file = %file.display(), error = %e, "cannot save Wi-Fi addresses");
    }
}

fn remember(addr: &str) {
    let mut list = remembered();
    if !list.iter().any(|a| a == addr) {
        list.push(addr.to_owned());
        save(&list);
    }
}

fn forget(addr: &str) {
    let mut list = remembered();
    let before = list.len();
    list.retain(|a| a != addr);
    if list.len() != before {
        save(&list);
    }
}
