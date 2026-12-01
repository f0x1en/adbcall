//! Things about the phone that change often: battery, unread SMS, the default SMS app.

use crate::phone::run_ok;
use crate::{Phone, Result, Shell};

/// Separates the outputs of the commands in [`Phone::status`].
const SPLIT: &str = "@@adbcall-split@@";

/// Battery charge and whether a charger is plugged in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(rename_all = "snake_case")
)]
pub struct Battery {
    /// Percent, 0 to 100.
    pub level: u8,
    /// AC, USB or wireless power is connected.
    pub charging: bool,
}

/// The phone's state now.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(rename_all = "snake_case")
)]
pub struct Status {
    /// `None` if `dumpsys battery` gave no level.
    pub battery: Option<Battery>,
    /// Unread messages in the SMS inbox.
    pub unread_sms: u32,
    /// Package of the default SMS app, e.g. `com.google.android.apps.messaging`.
    pub sms_app: Option<String>,
}

impl<S: Shell> Phone<S> {
    /// Battery, unread SMS count and default SMS app, in one shell call.
    ///
    /// # Errors
    /// [`crate::Error::Adb`] if the phone is unreachable.
    pub async fn status(&self) -> Result<Status> {
        let out = run_ok(
            self.shell(),
            &format!(
                "dumpsys battery; echo {SPLIT}; \
                 content query --uri content://sms/inbox --projection _id --where read=0; \
                 echo {SPLIT}; r=$(cmd role get-role-holders android.app.role.SMS 2>/dev/null); \
                 case \"$r\" in ''|Unknown*) settings get secure sms_default_application;; \
                 *) echo \"$r\";; esac"
            ),
        )
        .await?;
        let split = format!("{SPLIT}\n");
        let mut parts = out.split(&split);
        let (battery, unread, role) = (
            parts.next().unwrap_or_default(),
            parts.next().unwrap_or_default(),
            parts.next().unwrap_or_default(),
        );
        Ok(Status {
            battery: parse_battery(battery),
            unread_sms: count_rows(unread),
            sms_app: role
                .split([';', '\n'])
                .map(str::trim)
                .find(|p| !p.is_empty() && *p != "null")
                .map(str::to_owned),
        })
    }

    /// Battery only (one `dumpsys battery`), for polling.
    ///
    /// # Errors
    /// [`crate::Error::Adb`] if the phone is unreachable.
    pub async fn battery(&self) -> Result<Option<Battery>> {
        Ok(parse_battery(
            &run_ok(self.shell(), "dumpsys battery").await?,
        ))
    }
}

/// `level:` and the three `... powered:` lines of `dumpsys battery`.
fn parse_battery(text: &str) -> Option<Battery> {
    let mut level = None;
    let mut charging = false;
    for line in text.lines() {
        let Some((key, value)) = line.trim().split_once(": ") else {
            continue;
        };
        match key {
            "level" => level = value.parse::<u8>().ok().map(|l| l.min(100)),
            "AC powered" | "USB powered" | "Wireless powered" if value == "true" => charging = true,
            _ => {}
        }
    }
    Some(Battery {
        level: level?,
        charging,
    })
}

/// `content query` prints `Row: N ...` per row, or `No result found.`.
fn count_rows(text: &str) -> u32 {
    let n = text.lines().filter(|l| l.starts_with("Row: ")).count();
    u32::try_from(n).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    const BATTERY: &str = "Current Battery Service state:
  AC powered: false
  USB powered: true
  Wireless powered: false
  Max charging current: 0
  status: 2
  level: 57
  scale: 100
";

    #[test]
    fn reads_level_and_charging() {
        assert_eq!(
            parse_battery(BATTERY),
            Some(Battery {
                level: 57,
                charging: true
            })
        );
        let unplugged = BATTERY.replace("USB powered: true", "USB powered: false");
        assert!(!parse_battery(&unplugged).unwrap().charging);
        assert_eq!(parse_battery("Current Battery Service state:\n"), None);
    }

    #[test]
    fn counts_unread_rows() {
        assert_eq!(count_rows("No result found.\n"), 0);
        assert_eq!(count_rows("Row: 0 _id=12\nRow: 1 _id=15\n"), 2);
    }
}
