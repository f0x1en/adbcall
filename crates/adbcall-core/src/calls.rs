//! Call log, call state, dialing, answering and hanging up.
//!
//! Dialing goes straight to Telecom's `UserCallActivity` (the default dialer may stop at its
//! own screen). Answer and hang-up call the `telecom` system service as the adb shell user,
//! which holds `ANSWER_PHONE_CALLS` and `MODIFY_PHONE_STATE`; codes differ by Android version,
//! see [`TelecomLayout::for_sdk`].

use std::time::{Duration, Instant};

use crate::content::{Query, Row, fetch};
use crate::phone::{Phone, parcel_ok, parcel_words, run_ok};
use crate::{Error, Result, Shell, sh_quote};

/// Telecom's connection service for SIM calls; its phone-account ids are subscription ids.
const SIM_CONNECTION_SERVICE: &str =
    "com.android.phone/com.android.services.telephony.TelephonyConnectionService";

/// One call log entry.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(rename_all = "snake_case")
)]
pub struct Call {
    /// Row id in the phone's call log.
    pub id: i64,
    /// The other side's number as stored (may be empty for hidden numbers).
    pub number: String,
    /// Start time in milliseconds since the Unix epoch.
    pub date: i64,
    /// Length in seconds.
    pub duration: u64,
    /// Incoming, outgoing, missed, ...
    pub kind: CallKind,
    /// Phone account id of the SIM (the subscription id for SIM calls).
    pub account: Option<String>,
}

/// The `type` column of a call log row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(rename_all = "snake_case")
)]
pub enum CallKind {
    /// Answered incoming call.
    Incoming,
    /// Outgoing call.
    Outgoing,
    /// Missed.
    Missed,
    /// Voicemail.
    Voicemail,
    /// Rejected by the user.
    Rejected,
    /// Blocked.
    Blocked,
    /// Answered on another device.
    AnsweredExternally,
    /// A type code this crate does not know.
    Other(i64),
}

impl CallKind {
    fn from_code(code: i64) -> Self {
        match code {
            1 => Self::Incoming,
            2 => Self::Outgoing,
            3 => Self::Missed,
            4 => Self::Voicemail,
            5 => Self::Rejected,
            6 => Self::Blocked,
            7 => Self::AnsweredExternally,
            other => Self::Other(other),
        }
    }
}

fn to_call(row: &Row) -> Result<Call> {
    let num = |col: &str| -> Result<i64> {
        row.get(col)
            .and_then(|v| v.parse().ok())
            .ok_or_else(|| Error::Parse(format!("call {} has no numeric {col}", row.id)))
    };
    Ok(Call {
        id: row.id,
        number: row.get("number").unwrap_or_default().to_owned(),
        date: num("date")?,
        duration: u64::try_from(num("duration")?).unwrap_or(0),
        kind: CallKind::from_code(num("type")?),
        account: row
            .get("subscription_id")
            .filter(|a| !a.is_empty())
            .map(str::to_owned),
    })
}

/// Call state of one SIM slot.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(rename_all = "snake_case")
)]
pub enum CallState {
    /// No call.
    Idle,
    /// A call is ringing.
    Ringing {
        /// Caller's number, if shown.
        number: Option<String>,
    },
    /// A call is dialing, active or on hold.
    OffHook,
}

/// Call state per slot from `dumpsys telephony.registry` (one `Phone Id=N` section per slot).
pub(crate) fn parse_call_states(registry: &str) -> Vec<CallState> {
    registry
        .split("Phone Id=")
        .skip(1)
        .map(|section| {
            let get = |key: &str| {
                section
                    .lines()
                    .find_map(|l| l.trim().strip_prefix(key).map(str::to_owned))
            };
            match get("mCallState=").as_deref() {
                Some("1") => CallState::Ringing {
                    number: get("mCallIncomingNumber=").filter(|n| !n.is_empty()),
                },
                Some("2") => CallState::OffHook,
                _ => CallState::Idle,
            }
        })
        .collect()
}

/// The default outgoing phone account id from `dumpsys telecom`, if one is set.
pub(crate) fn parse_default_outgoing(telecom: &str) -> Option<String> {
    let line = telecom
        .lines()
        .find_map(|l| l.trim().strip_prefix("defaultOutgoing:"))?;
    // `ComponentInfo{pkg/cls}, 2, UserHandle{0}[0]`, or `null` when the phone asks every time
    let (_, rest) = line.split_once("}, ")?;
    Some(rest.split(',').next()?.trim().to_owned())
}

/// Telecom service transaction codes on one Android version.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TelecomLayout {
    /// `endCall(String callingPackage)`.
    pub end_call: u32,
    /// `acceptRingingCall(String callingPackage)`.
    pub accept_ringing_call: u32,
}

impl TelecomLayout {
    /// Codes from the method order of AOSP's `ITelecomService.aidl` (Android 9 to 15);
    /// SDK 33 is also verified against a Samsung phone's framework.
    #[must_use]
    pub fn for_sdk(sdk: u32) -> Option<Self> {
        let (end_call, accept_ringing_call) = match sdk {
            28 | 29 => (30, 31),
            30 => (31, 32),
            31 | 32 => (33, 34),
            33 | 34 => (34, 35),
            35 => (35, 36),
            _ => return None,
        };
        Some(Self {
            end_call,
            accept_ringing_call,
        })
    }
}

/// `tel:` URI for `number`; only dialable characters are allowed.
fn tel_uri(number: &str) -> Result<String> {
    let n: String = number
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .collect();
    if n.is_empty() || !n.chars().all(|c| c.is_ascii_digit() || "+*#,;".contains(c)) {
        return Err(Error::Invalid(format!("not a dialable number: {number:?}")));
    }
    Ok(format!("tel:{}", n.replace('#', "%23")))
}

impl<S: Shell> Phone<S> {
    /// The newest `limit` call log entries, newest first.
    ///
    /// # Errors
    /// [`Error::Provider`] if the phone refuses access, [`Error::Adb`] if unreachable.
    pub async fn calls(&self, limit: usize) -> Result<Vec<Call>> {
        let q = Query::new(
            "content://call_log/calls",
            &["date", "duration", "type", "subscription_id", "number"],
        )
        .sort(&format!("date DESC LIMIT {limit}"));
        fetch(self.shell(), &q).await?.iter().map(to_call).collect()
    }

    /// Call state of each SIM slot, in slot order.
    ///
    /// # Errors
    /// [`Error::Adb`] if the phone is unreachable.
    pub async fn call_states(&self) -> Result<Vec<CallState>> {
        Ok(parse_call_states(
            &run_ok(self.shell(), "dumpsys telephony.registry").await?,
        ))
    }

    /// Place a call to `number`, from SIM slot `slot` or the phone's default calling SIM.
    ///
    /// A slot override briefly makes that SIM the phone's default calling SIM, dials, and
    /// restores the previous default once the call is under way (or after 3 s).
    ///
    /// # Errors
    /// [`Error::Invalid`] for a number with non-dialable characters, [`Error::Unsupported`]
    /// for an unknown slot or a phone set to ask for the SIM on each call, [`Error::Rejected`]
    /// if the phone refuses or the previous default could not be restored.
    pub async fn dial(&self, number: &str, slot: Option<u32>) -> Result<()> {
        let uri = tel_uri(number)?;
        let Some(slot) = slot else {
            return self.start_call(&uri).await;
        };
        let sims = self.sims().await?;
        let sub = sims
            .iter()
            .find(|s| s.slot == slot)
            .ok_or_else(|| Error::Unsupported(format!("no active SIM in slot {slot}")))?
            .sub_id
            .to_string();
        let before = self.default_outgoing().await?.ok_or_else(|| {
            Error::Unsupported(
                "the phone asks for the SIM on each call; choose it on the phone".into(),
            )
        })?;
        if before == sub {
            return self.start_call(&uri).await;
        }
        self.set_default_outgoing(&sub).await?;
        let placed = self.start_call(&uri).await;
        if placed.is_ok() {
            let deadline = Instant::now() + Duration::from_secs(3);
            while Instant::now() < deadline
                && !self.call_states().await?.contains(&CallState::OffHook)
            {
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }
        self.set_default_outgoing(&before).await?;
        if self.default_outgoing().await?.as_deref() != Some(before.as_str()) {
            return Err(Error::Rejected(format!(
                "could not restore the default calling SIM (account {before})"
            )));
        }
        placed
    }

    /// Answer the ringing call. Does nothing if no call rings.
    ///
    /// # Errors
    /// [`Error::Unsupported`] on an unknown Android version, [`Error::Rejected`] if refused.
    pub async fn answer(&self) -> Result<()> {
        let code = self.telecom()?.accept_ringing_call;
        // telephony reports ringing before telecom has screened the call, and telecom
        // ignores an answer until then; so try again while it still rings. Where telecom
        // still ignores it (seen on Android 15 emulators), press the call key, which the
        // system answers with as itself.
        for i in 0..30 {
            if i < 10 {
                self.telecom_call(code).await?;
            } else {
                run_ok(self.shell(), "input keyevent KEYCODE_CALL").await?;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
            let states = self.call_states().await?;
            if !states
                .iter()
                .any(|s| matches!(s, CallState::Ringing { .. }))
            {
                return Ok(());
            }
        }
        Err(Error::Rejected(
            "the call kept ringing after answering".into(),
        ))
    }

    /// End the active or ringing call. Returns whether a call was ended.
    ///
    /// # Errors
    /// As [`Phone::answer`].
    pub async fn hang_up(&self) -> Result<bool> {
        let code = self.telecom()?.end_call;
        // a boolean reply is `Parcel(00000000 0000000N ...)`: no exception, then the value
        let reply = self.telecom_call(code).await?;
        Ok(parcel_words(&reply).get(1) == Some(&"00000001"))
    }

    fn telecom(&self) -> Result<TelecomLayout> {
        TelecomLayout::for_sdk(self.info().sdk).ok_or_else(|| {
            Error::Unsupported(format!(
                "answering and ending calls on Android {} (SDK {}) is not supported yet",
                self.info().release,
                self.info().sdk
            ))
        })
    }

    async fn telecom_call(&self, code: u32) -> Result<String> {
        let reply = run_ok(
            self.shell(),
            &format!(
                "service call telecom {code} s16 {}",
                sh_quote("com.android.shell")
            ),
        )
        .await?;
        if parcel_ok(&reply) {
            Ok(reply)
        } else {
            Err(Error::Rejected(reply.trim().to_owned()))
        }
    }

    async fn start_call(&self, uri: &str) -> Result<()> {
        let out = run_ok(
            self.shell(),
            &format!(
                "am start -n com.android.server.telecom/.components.UserCallActivity \
                 -a android.intent.action.CALL -d {}",
                sh_quote(uri)
            ),
        )
        .await?;
        if out.contains("Error") {
            return Err(Error::Rejected(out.trim().to_owned()));
        }
        Ok(())
    }

    async fn default_outgoing(&self) -> Result<Option<String>> {
        Ok(parse_default_outgoing(
            &run_ok(self.shell(), "dumpsys telecom").await?,
        ))
    }

    async fn set_default_outgoing(&self, account: &str) -> Result<()> {
        let out = run_ok(
            self.shell(),
            &format!(
                "telecom set-user-selected-outgoing-phone-account {SIM_CONNECTION_SERVICE} {} 0",
                sh_quote(account)
            ),
        )
        .await?;
        if out.starts_with("Success") {
            Ok(())
        } else {
            Err(Error::Rejected(out.trim().to_owned()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn telecom_codes_per_android_version() {
        assert_eq!(TelecomLayout::for_sdk(27), None);
        assert_eq!(TelecomLayout::for_sdk(29).unwrap().end_call, 30);
        assert_eq!(TelecomLayout::for_sdk(33).unwrap().accept_ringing_call, 35);
        assert_eq!(TelecomLayout::for_sdk(35).unwrap().end_call, 35);
        assert_eq!(TelecomLayout::for_sdk(36), None);
    }

    #[test]
    fn tel_uris_are_dialable_only() {
        assert_eq!(tel_uri("+98 913-123 4567").unwrap(), "tel:+989131234567");
        assert_eq!(tel_uri("*140#").unwrap(), "tel:*140%23");
        assert!(matches!(tel_uri("; reboot"), Err(Error::Invalid(_))));
        assert!(matches!(tel_uri(""), Err(Error::Invalid(_))));
    }

    #[test]
    fn reads_default_outgoing_account() {
        let dump = "  defaultOutgoing: ComponentInfo{com.android.phone/com.android.services.telephony.TelephonyConnectionService}, 2, UserHandle{0}[0]\n";
        assert_eq!(parse_default_outgoing(dump).as_deref(), Some("2"));
        assert_eq!(parse_default_outgoing("  defaultOutgoing: null\n"), None);
        assert_eq!(parse_default_outgoing(""), None);
    }

    #[test]
    fn reads_call_states_per_slot() {
        let reg = "  Phone Id=0\n    mCallState=1\n    mCallIncomingNumber=+15550100\n  Phone Id=1\n    mCallState=2\n    mCallIncomingNumber=\n";
        assert_eq!(
            parse_call_states(reg),
            [
                CallState::Ringing {
                    number: Some("+15550100".into())
                },
                CallState::OffHook
            ]
        );
    }
}
