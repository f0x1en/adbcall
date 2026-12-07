//! Method names and their parameters. Every method that acts on a phone takes an optional
//! `device` (adb serial); without it the daemon uses the only connected phone.
//!
//! | method | params | result |
//! |---|---|---|
//! | `devices.list` | – | `[DeviceSummary]` |
//! | `phone.info` | [`Target`] | `DeviceInfo` |
//! | `phone.status` | [`Target`] | [`PhoneStatus`] |
//! | `sims.list` | [`Target`] | `[SimSlot]` |
//! | `sms.list` | [`SmsList`] | `[Sms]` |
//! | `sms.thread` | [`SmsThread`] | `[Sms]` |
//! | `sms.send` | [`SmsSend`] | `SendReport` |
//! | `calls.list` | [`Limit`] | `[Call]` |
//! | `calls.state` | [`Target`] | `[CallState]` |
//! | `calls.dial` | [`Dial`] | `null` |
//! | `calls.answer` | [`Target`] | `null` |
//! | `calls.hang_up` | [`Target`] | `bool` (a call was ended) |
//! | `contacts.list` | [`Target`] | `[Contact]` |
//! | `contacts.add` | [`ContactAdd`] | `Contact` |
//! | `contacts.edit` | [`ContactEdit`] | `Contact` |
//! | `contacts.delete` | [`ContactDelete`] | `null` |
//! | `notifications.list` | [`Target`] | `[Notification]` |
//! | `wifi.enable` | [`Target`] | `string` (the phone's new `HOST:PORT` serial) |
//! | `wifi.connect` | [`WifiAddress`] | `string` (adb's message) |
//! | `wifi.disconnect` | [`WifiAddress`] | `string` (adb's message) |
//! | `wifi.pair` | [`WifiPair`] | `string` (adb's message) |
//! | `files.send` | [`FileSend`] | `string` (path on the phone) |
//! | `photos.pull` | [`PhotosPull`] | [`PhotosReport`] |
//! | `url.open` | [`UrlOpen`] | `null` |
//! | `events.subscribe` | – | `true`; events then arrive as notifications |

use adbcall_core::contacts::{Contact, Store};
use adbcall_core::status::Status;
use serde::{Deserialize, Serialize};

/// `devices.list`
pub const DEVICES_LIST: &str = "devices.list";
/// `phone.info`
pub const PHONE_INFO: &str = "phone.info";
/// `phone.status`
pub const PHONE_STATUS: &str = "phone.status";
/// `sims.list`
pub const SIMS_LIST: &str = "sims.list";
/// `sms.list`
pub const SMS_LIST: &str = "sms.list";
/// `sms.thread`
pub const SMS_THREAD: &str = "sms.thread";
/// `sms.send`
pub const SMS_SEND: &str = "sms.send";
/// `calls.list`
pub const CALLS_LIST: &str = "calls.list";
/// `calls.state`
pub const CALLS_STATE: &str = "calls.state";
/// `calls.dial`
pub const CALLS_DIAL: &str = "calls.dial";
/// `calls.answer`
pub const CALLS_ANSWER: &str = "calls.answer";
/// `calls.hang_up`
pub const CALLS_HANG_UP: &str = "calls.hang_up";
/// `contacts.list`
pub const CONTACTS_LIST: &str = "contacts.list";
/// `contacts.add`
pub const CONTACTS_ADD: &str = "contacts.add";
/// `contacts.edit`
pub const CONTACTS_EDIT: &str = "contacts.edit";
/// `contacts.delete`
pub const CONTACTS_DELETE: &str = "contacts.delete";
/// `notifications.list`
pub const NOTIFICATIONS_LIST: &str = "notifications.list";
/// `wifi.enable`
pub const WIFI_ENABLE: &str = "wifi.enable";
/// `wifi.connect`
pub const WIFI_CONNECT: &str = "wifi.connect";
/// `wifi.disconnect`
pub const WIFI_DISCONNECT: &str = "wifi.disconnect";
/// `wifi.pair`
pub const WIFI_PAIR: &str = "wifi.pair";
/// `files.send`
pub const FILES_SEND: &str = "files.send";
/// `photos.pull`
pub const PHOTOS_PULL: &str = "photos.pull";
/// `url.open`
pub const URL_OPEN: &str = "url.open";
/// `events.subscribe`
pub const EVENTS_SUBSCRIBE: &str = "events.subscribe";

/// A phone known to the daemon.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceSummary {
    /// adb serial.
    pub serial: String,
    /// adb state, e.g. `device`, `unauthorized`.
    pub state: String,
    /// Model as reported by adb, if known.
    pub model: Option<String>,
}

/// `phone.status` result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PhoneStatus {
    /// adb serial of the phone.
    pub serial: String,
    /// `usb` or `wifi`.
    pub link: String,
    /// Battery, unread SMS, default SMS app.
    #[serde(flatten)]
    pub status: Status,
}

/// Which phone; `None` = the only connected one.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Target {
    /// adb serial.
    #[serde(default)]
    pub device: Option<String>,
}

/// `wifi.connect`, `wifi.disconnect`
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WifiAddress {
    /// `HOST:PORT`, e.g. `192.168.1.20:5555`.
    pub address: String,
}

/// `files.send`: copy a file from this PC to the phone's Download folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileSend {
    /// adb serial.
    #[serde(default)]
    pub device: Option<String>,
    /// Absolute path of the file on this PC.
    pub path: String,
}

/// `photos.pull`: copy new camera photos and videos to a folder on this PC.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PhotosPull {
    /// adb serial.
    #[serde(default)]
    pub device: Option<String>,
    /// Absolute folder on this PC; created if missing.
    pub dir: String,
}

/// `photos.pull` result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PhotosReport {
    /// File names copied this time.
    pub copied: Vec<String>,
    /// Files already in the folder with the same size.
    pub skipped: usize,
}

/// `url.open`: open a link on the phone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UrlOpen {
    /// adb serial.
    #[serde(default)]
    pub device: Option<String>,
    /// The link, e.g. `https://example.org`.
    pub url: String,
}

/// `wifi.pair`
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WifiPair {
    /// `HOST:PORT` shown next to the pairing code on the phone.
    pub address: String,
    /// The six-digit pairing code.
    pub code: String,
}

/// A phone and a row limit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Limit {
    /// adb serial.
    #[serde(default)]
    pub device: Option<String>,
    /// Most rows to return.
    #[serde(default = "default_limit")]
    pub limit: usize,
}

fn default_limit() -> usize {
    100
}

/// `sms.list`
pub type SmsList = Limit;

/// `sms.thread`
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SmsThread {
    /// adb serial.
    #[serde(default)]
    pub device: Option<String>,
    /// Conversation id from an `Sms`.
    pub thread_id: i64,
    /// Most messages to return.
    #[serde(default = "default_limit")]
    pub limit: usize,
}

/// `sms.send`
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SmsSend {
    /// adb serial.
    #[serde(default)]
    pub device: Option<String>,
    /// Number to send to.
    pub to: String,
    /// The text; long texts are sent as one multipart message.
    pub text: String,
    /// SIM slot (from 0); default: the phone's SMS SIM.
    #[serde(default)]
    pub slot: Option<u32>,
    /// Seconds to wait for sent/failed; default 30.
    #[serde(default = "default_wait")]
    pub wait_secs: u64,
}

fn default_wait() -> u64 {
    30
}

/// `calls.dial`
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Dial {
    /// adb serial.
    #[serde(default)]
    pub device: Option<String>,
    /// Number to call.
    pub number: String,
    /// SIM slot (from 0); default: the phone's calling SIM.
    #[serde(default)]
    pub slot: Option<u32>,
}

/// `contacts.add`
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContactAdd {
    /// adb serial.
    #[serde(default)]
    pub device: Option<String>,
    /// SIM or phone storage.
    pub store: Store,
    /// Name.
    pub name: String,
    /// Number.
    pub number: String,
    /// More numbers for the same contact (phone storage only).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub more_numbers: Vec<String>,
}

/// `contacts.edit`
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContactEdit {
    /// adb serial.
    #[serde(default)]
    pub device: Option<String>,
    /// The contact as returned by `contacts.list`.
    pub contact: Contact,
    /// New name.
    pub name: String,
    /// New number.
    pub number: String,
}

/// `contacts.delete`
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContactDelete {
    /// adb serial.
    #[serde(default)]
    pub device: Option<String>,
    /// The contact as returned by `contacts.list`.
    pub contact: Contact,
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn defaults_fill_optional_params() {
        let l: Limit = serde_json::from_value(json!({})).unwrap();
        assert_eq!((l.device, l.limit), (None, 100));
        let s: SmsSend = serde_json::from_value(json!({"to": "+15550100", "text": "hi"})).unwrap();
        assert_eq!((s.slot, s.wait_secs), (None, 30));
    }

    #[test]
    fn typos_in_params_are_errors_not_silently_ignored() {
        assert!(serde_json::from_value::<Limit>(json!({"limt": 5})).is_err());
        assert!(serde_json::from_value::<Dial>(json!({"number": "1", "slott": 1})).is_err());
    }

    #[test]
    fn stores_and_contacts_use_snake_case() {
        let a: ContactAdd =
            serde_json::from_value(json!({"store": "sim", "name": "A", "number": "1"})).unwrap();
        assert_eq!(a.store, Store::Sim);
    }
}
