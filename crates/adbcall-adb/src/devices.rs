//! Parsing of `host:devices-l` and `host:track-devices-l` replies.

use crate::{Error, Result};

/// A phone (or emulator) known to the adb server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Device {
    /// adb serial, e.g. `R58T40LYT5N` or `192.168.1.20:5555` for Wi-Fi.
    pub serial: String,
    /// Connection state.
    pub state: DeviceState,
    /// `product:` field.
    pub product: Option<String>,
    /// `model:` field, with spaces shown as `_` by adb.
    pub model: Option<String>,
    /// `device:` field.
    pub device: Option<String>,
    /// `transport_id:` field.
    pub transport_id: Option<u64>,
}

/// Connection state as reported by the adb server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeviceState {
    /// Connected and authorized: commands work.
    Device,
    /// Connected, but USB debugging is not yet allowed on the phone.
    Unauthorized,
    /// Waiting for the user to allow USB debugging.
    Authorizing,
    /// Known but not responding.
    Offline,
    /// Being connected.
    Connecting,
    /// The PC user lacks permission for the USB device (udev rules).
    NoPermissions,
    /// Booted into recovery.
    Recovery,
    /// Booted into the bootloader.
    Bootloader,
    /// In sideload mode.
    Sideload,
    /// A state this crate does not know yet.
    Other(String),
}

impl DeviceState {
    fn parse(word: &str) -> Self {
        match word {
            "device" => Self::Device,
            "unauthorized" => Self::Unauthorized,
            "authorizing" => Self::Authorizing,
            "offline" => Self::Offline,
            "connecting" => Self::Connecting,
            "recovery" => Self::Recovery,
            "bootloader" => Self::Bootloader,
            "sideload" => Self::Sideload,
            other => Self::Other(other.to_owned()),
        }
    }
}

/// Parse the text of a `devices-l` reply, one device per line.
///
/// # Errors
/// [`Error::Protocol`] if a line has a serial but no state.
pub fn parse_devices(text: &str) -> Result<Vec<Device>> {
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .map(parse_line)
        .collect()
}

fn parse_line(line: &str) -> Result<Device> {
    let bad = || Error::Protocol(format!("bad device line {line:?}"));
    let mut words = line.split_whitespace();
    let serial = words.next().ok_or_else(bad)?.to_owned();
    let rest = line.trim_start()[serial.len()..].trim_start();
    // "no permissions" is the one state with a space, followed by an explanation in parentheses
    let (state, rest) = if let Some(after) = rest.strip_prefix("no permissions") {
        (DeviceState::NoPermissions, after)
    } else {
        let word = rest.split_whitespace().next().ok_or_else(bad)?;
        (DeviceState::parse(word), &rest[word.len()..])
    };
    let mut dev = Device {
        serial,
        state,
        product: None,
        model: None,
        device: None,
        transport_id: None,
    };
    for word in rest.split_whitespace() {
        match word.split_once(':') {
            Some(("product", v)) => dev.product = Some(v.to_owned()),
            Some(("model", v)) => dev.model = Some(v.to_owned()),
            Some(("device", v)) => dev.device = Some(v.to_owned()),
            Some(("transport_id", v)) => dev.transport_id = v.parse().ok(),
            _ => {} // usb:3-2, words of the "no permissions" explanation, future fields
        }
    }
    Ok(dev)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_usb_device_line() {
        let devs = parse_devices(
            "FAKE0001               device usb:3-2 product:fakeprod model:Pixel_Test device:fake transport_id:7\n",
        )
        .unwrap();
        assert_eq!(
            devs,
            vec![Device {
                serial: "FAKE0001".into(),
                state: DeviceState::Device,
                product: Some("fakeprod".into()),
                model: Some("Pixel_Test".into()),
                device: Some("fake".into()),
                transport_id: Some(7),
            }]
        );
    }

    #[test]
    fn parses_wifi_serials_and_several_states() {
        let devs = parse_devices(
            "192.168.1.20:5555 device product:p model:M device:d transport_id:1\n\
             FAKE0002 unauthorized usb:1-1 transport_id:2\n\
             FAKE0003 offline transport_id:3\n",
        )
        .unwrap();
        assert_eq!(devs[0].serial, "192.168.1.20:5555");
        assert_eq!(devs[1].state, DeviceState::Unauthorized);
        assert_eq!(devs[1].model, None);
        assert_eq!(devs[2].state, DeviceState::Offline);
    }

    #[test]
    fn handles_the_no_permissions_state_with_its_explanation() {
        let devs = parse_devices(
            "FAKE0004 no permissions (missing udev rules? user is in the plugdev group); see [http://developer.android.com/tools/device.html] usb:1-2 transport_id:9\n",
        )
        .unwrap();
        assert_eq!(devs[0].state, DeviceState::NoPermissions);
        assert_eq!(devs[0].transport_id, Some(9));
    }

    #[test]
    fn empty_reply_means_no_devices_and_unknown_states_are_kept() {
        assert_eq!(parse_devices("").unwrap(), Vec::new());
        let devs = parse_devices("FAKE0005 rescue transport_id:4\n").unwrap();
        assert_eq!(devs[0].state, DeviceState::Other("rescue".into()));
    }

    #[test]
    fn a_serial_without_state_is_a_protocol_error() {
        assert!(matches!(
            parse_devices("FAKE0006\n"),
            Err(Error::Protocol(_))
        ));
    }
}
