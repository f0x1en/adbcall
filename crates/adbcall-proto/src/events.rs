//! Events the daemon pushes to subscribed clients as JSON-RPC notifications.

use adbcall_core::calls::CallState;
use adbcall_core::notifications::Notification as PhoneNotification;
use adbcall_core::sms::Sms;
use adbcall_core::status::Battery;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::rpc::{Notification, VERSION};

/// One event. The notification's `method` is the event name, its `params` the payload.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "method", content = "params")]
pub enum Event {
    /// A phone became ready (connected and authorized).
    #[serde(rename = "device.added")]
    DeviceAdded {
        /// adb serial.
        serial: String,
        /// Model, if adb reports it.
        model: Option<String>,
    },
    /// A phone went away or stopped being ready.
    #[serde(rename = "device.removed")]
    DeviceRemoved {
        /// adb serial.
        serial: String,
    },
    /// A new incoming SMS.
    #[serde(rename = "sms.received")]
    SmsReceived {
        /// adb serial.
        serial: String,
        /// The message.
        sms: Sms,
    },
    /// The call state of a SIM slot changed (ringing, off-hook, idle).
    #[serde(rename = "call.state")]
    CallStateChanged {
        /// adb serial.
        serial: String,
        /// SIM slot.
        slot: u32,
        /// New state.
        state: CallState,
    },
    /// Battery level or charging changed (checked about once a minute).
    #[serde(rename = "battery.changed")]
    BatteryChanged {
        /// adb serial.
        serial: String,
        /// New battery state.
        battery: Battery,
    },
    /// A notification appeared or changed on the phone (not ongoing ones or group summaries).
    #[serde(rename = "notification.posted")]
    NotificationPosted {
        /// adb serial.
        serial: String,
        /// The notification.
        notification: PhoneNotification,
    },
}

impl Event {
    /// This event as a notification.
    ///
    /// # Panics
    /// Never: every variant serializes to an object with `method` and `params`.
    #[must_use]
    pub fn to_notification(&self) -> Notification {
        let mut v = serde_json::to_value(self).expect("events always serialize");
        Notification {
            jsonrpc: VERSION.into(),
            method: v["method"].as_str().unwrap_or_default().to_owned(),
            params: v.get_mut("params").map(Value::take).unwrap_or_default(),
        }
    }

    /// Read an event from a notification.
    ///
    /// # Errors
    /// If the method is not an event or the payload does not match it.
    pub fn from_notification(n: &Notification) -> Result<Self, serde_json::Error> {
        serde_json::from_value(serde_json::json!({"method": n.method, "params": n.params}))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn events_round_trip_through_notifications() {
        let e = Event::CallStateChanged {
            serial: "FAKE0001".into(),
            slot: 0,
            state: CallState::Ringing {
                number: Some("+15550100".into()),
            },
        };
        let n = e.to_notification();
        assert_eq!(n.method, "call.state");
        assert_eq!(
            n.params,
            json!({"serial":"FAKE0001","slot":0,"state":{"ringing":{"number":"+15550100"}}})
        );
        assert_eq!(Event::from_notification(&n).unwrap(), e);
    }

    #[test]
    fn unknown_events_are_errors() {
        let n = Notification {
            jsonrpc: VERSION.into(),
            method: "nope".into(),
            params: json!({}),
        };
        assert!(Event::from_notification(&n).is_err());
    }
}
