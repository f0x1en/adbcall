//! Desktop pieces: the waybar module.

use std::io::Write;
use std::path::Path;
use std::time::Duration;

use adbcall_core::{DeviceInfo, SimSlot};
use adbcall_proto::events::Event;
use adbcall_proto::methods::{self as m, PhoneStatus};
use serde_json::{Value, json};

use crate::cli::rpc;
use crate::client::Client;

/// Battery at or below this is `low`.
const LOW: u8 = 15;

/// Print waybar JSON lines forever: now, on phone events, and every minute. When the daemon
/// or the phone is gone, print a `disconnected` line and try again every 5 s.
pub async fn waybar(socket: &Path, device: Option<&str>, out: &mut dyn Write) {
    loop {
        if let Err(msg) = waybar_session(socket, device, out).await {
            let _ = writeln!(out, "{}", disconnected(&msg));
            let _ = out.flush();
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

async fn waybar_session(
    socket: &Path,
    device: Option<&str>,
    out: &mut dyn Write,
) -> Result<(), String> {
    let mut client = Client::connect(socket).await.map_err(|e| e.to_string())?;
    let _: bool = client
        .call(m::EVENTS_SUBSCRIBE, Value::Null)
        .await
        .map_err(rpc)?;
    let target = json!({ "device": device });
    loop {
        let info: DeviceInfo = client
            .call(m::PHONE_INFO, target.clone())
            .await
            .map_err(rpc)?;
        let status: PhoneStatus = client
            .call(m::PHONE_STATUS, target.clone())
            .await
            .map_err(rpc)?;
        let sims: Vec<SimSlot> = client
            .call(m::SIMS_LIST, target.clone())
            .await
            .map_err(rpc)?;
        let _ = writeln!(out, "{}", waybar_line(&info, &status, &sims));
        let _ = out.flush();
        // wait for something that changes the line, or a minute (unread count, signal)
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        loop {
            match tokio::time::timeout_at(deadline, client.next_event()).await {
                Ok(Ok(Some(Event::NotificationPosted { .. }))) => {}
                Err(_) | Ok(Ok(Some(_))) => break,
                Ok(Ok(None)) => return Err("adbcalld stopped".into()),
                Ok(Err(e)) => return Err(e.to_string()),
            }
        }
    }
}

/// One waybar line: `text` is battery and unread count; `class`, `alt` and `percentage`
/// let the waybar config pick icons and styles.
#[must_use]
pub fn waybar_line(info: &DeviceInfo, status: &PhoneStatus, sims: &[SimSlot]) -> Value {
    let s = &status.status;
    let link = if status.link == "wifi" {
        "Wi-Fi"
    } else {
        "USB"
    };
    let mut text = Vec::new();
    let mut class = Vec::new();
    let mut tooltip = vec![format!("{} over {link}", info.model)];
    if let Some(b) = s.battery {
        text.push(format!("{}%", b.level));
        let charging = if b.charging { ", charging" } else { "" };
        tooltip.push(format!("Battery {}%{charging}", b.level));
        if b.charging {
            class.push("charging");
        } else if b.level <= LOW {
            class.push("low");
        }
    }
    for sim in sims {
        let signal = sim
            .level
            .map_or_else(String::new, |l| format!(", signal {l}/4"));
        tooltip.push(format!(
            "SIM {}: {}, {}{signal}",
            sim.slot + 1,
            sim.carrier,
            sim.network
        ));
    }
    if s.unread_sms > 0 {
        text.push(format!("{} SMS", s.unread_sms));
        tooltip.push(format!("{} unread SMS", s.unread_sms));
        class.push("unread");
    }
    let alt = if class.contains(&"charging") {
        "charging"
    } else {
        "connected"
    };
    json!({
        "text": text.join(" · "),
        "tooltip": tooltip.join("\n"),
        "class": class,
        "alt": alt,
        "percentage": s.battery.map(|b| b.level),
    })
}

/// The line shown when there is no phone: empty text, the reason in the tooltip.
#[must_use]
pub fn disconnected(reason: &str) -> Value {
    json!({
        "text": "",
        "tooltip": format!("No phone: {reason}"),
        "class": ["disconnected"],
        "alt": "disconnected",
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use adbcall_core::status::{Battery, Status};

    fn info() -> DeviceInfo {
        DeviceInfo {
            sdk: 33,
            release: "13".into(),
            manufacturer: "samsung".into(),
            model: "SM-TEST1".into(),
            hw_serial: String::new(),
        }
    }

    fn status(level: u8, charging: bool, unread: u32) -> PhoneStatus {
        PhoneStatus {
            serial: "192.0.2.7:5555".into(),
            link: "wifi".into(),
            status: Status {
                battery: Some(Battery { level, charging }),
                unread_sms: unread,
                sms_app: None,
            },
        }
    }

    #[test]
    fn shows_battery_unread_and_classes() {
        let v = waybar_line(&info(), &status(57, true, 2), &[]);
        assert_eq!(v["text"], "57% · 2 SMS");
        assert_eq!(v["class"], json!(["charging", "unread"]));
        assert_eq!(v["alt"], "charging");
        assert_eq!(v["percentage"], 57);
        assert_eq!(
            v["tooltip"],
            "SM-TEST1 over Wi-Fi\nBattery 57%, charging\n2 unread SMS"
        );
    }

    #[test]
    fn low_battery_and_no_phone() {
        let v = waybar_line(&info(), &status(9, false, 0), &[]);
        assert_eq!(v["text"], "9%");
        assert_eq!(v["class"], json!(["low"]));
        assert_eq!(disconnected("x")["class"], json!(["disconnected"]));
    }
}
