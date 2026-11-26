//! Reading and sending SMS without an app on the phone.
//!
//! Reading uses the `content://sms` provider. Sending calls the phone's own `isms` system
//! service as the adb shell user, which holds `SEND_SMS`. The binder transaction codes and
//! argument layouts differ by Android version; see [`IsmsLayout::for_sdk`].

use std::time::{Duration, Instant};

use crate::content::{Query, Row, fetch};
use crate::phone::{Phone, run_ok};
use crate::{Error, Number, Result, Shell, parts, sh_quote};

/// One SMS.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(rename_all = "snake_case")
)]
pub struct Sms {
    /// Row id in the phone's SMS database.
    pub id: i64,
    /// Conversation id; all messages with one contact share it.
    pub thread_id: i64,
    /// The other side, as stored by the phone (a number or a sender name).
    pub address: String,
    /// Time in milliseconds since the Unix epoch (received, or written for sent messages).
    pub date: i64,
    /// Inbox, sent, failed, ...
    pub kind: SmsKind,
    /// Whether it was read on the phone.
    pub read: bool,
    /// Subscription id of the SIM it came in or went out on.
    pub sub_id: Option<i32>,
    /// Radio error code of a failed message.
    pub error_code: Option<i32>,
    /// The text.
    pub body: String,
}

/// The `type` column of an SMS row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(rename_all = "snake_case")
)]
pub enum SmsKind {
    /// Received.
    Inbox,
    /// Sent successfully.
    Sent,
    /// Draft.
    Draft,
    /// Being sent.
    Outbox,
    /// Sending failed.
    Failed,
    /// Waiting to be sent.
    Queued,
    /// A type code this crate does not know.
    Other(i64),
}

impl SmsKind {
    fn from_code(code: i64) -> Self {
        match code {
            1 => Self::Inbox,
            2 => Self::Sent,
            3 => Self::Draft,
            4 => Self::Outbox,
            5 => Self::Failed,
            6 => Self::Queued,
            other => Self::Other(other),
        }
    }
}

const COLUMNS: [&str; 8] = [
    "thread_id",
    "address",
    "date",
    "type",
    "read",
    "sub_id",
    "error_code",
    "body",
];

fn to_sms(row: &Row) -> Result<Sms> {
    let num = |col: &str| -> Result<i64> {
        row.get(col)
            .and_then(|v| v.parse().ok())
            .ok_or_else(|| Error::Parse(format!("SMS {} has no numeric {col}", row.id)))
    };
    let opt = |col: &str| -> Option<i32> {
        row.get(col)
            .and_then(|v| v.parse().ok())
            .filter(|v| *v >= 0)
    };
    Ok(Sms {
        id: row.id,
        thread_id: num("thread_id")?,
        address: row.get("address").unwrap_or_default().to_owned(),
        date: num("date")?,
        kind: SmsKind::from_code(num("type")?),
        read: row.get("read") == Some("1"),
        sub_id: opt("sub_id"),
        error_code: opt("error_code"),
        body: row.get("body").unwrap_or_default().to_owned(),
    })
}

/// How `isms` is called on one Android version.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IsmsLayout {
    /// Transaction code of `sendTextForSubscriber`.
    pub send_text: u32,
    /// Transaction code of `sendMultipartTextForSubscriber`.
    pub send_multipart: u32,
    /// Android 11+ added `callingAttributionTag` and `messageId` arguments.
    pub has_attribution: bool,
}

impl IsmsLayout {
    /// The layout for an Android API level, or `None` if not known.
    ///
    /// Codes come from the method order of AOSP's `ISms.aidl` per release (Android 9, 10, 11,
    /// 12, 12L, 13, 14, 15). SDK 33 is also verified against a Samsung phone's framework.
    #[must_use]
    pub fn for_sdk(sdk: u32) -> Option<Self> {
        match sdk {
            28 | 29 => Some(Self {
                send_text: 6,
                send_multipart: 10,
                has_attribution: false,
            }),
            30..=35 => Some(Self {
                send_text: 5,
                send_multipart: 8,
                has_attribution: true,
            }),
            _ => None,
        }
    }

    /// The `service call isms ...` command that sends `parts` to `to` on SIM `sub_id`.
    /// Null strings are `i32 -1`, a null intent `i32 0`, a null intent list `i32 -1`; the
    /// message is persisted in the phone's SMS database because the shell is not the default
    /// SMS app.
    #[must_use]
    pub fn command(&self, sub_id: i32, to: &str, parts: &[String]) -> String {
        let s16 = |v: &str| format!("s16 {}", sh_quote(v));
        let mut args = vec![format!("i32 {sub_id}"), s16("com.android.shell")];
        if self.has_attribution {
            args.push("i32 -1".into()); // callingAttributionTag
        }
        args.push(s16(to));
        args.push("i32 -1".into()); // service center: default
        let code = if let [single] = parts {
            args.push(s16(single));
            args.push("i32 0 i32 0".into()); // sent + delivery intent
            self.send_text
        } else {
            args.push(format!("i32 {}", parts.len()));
            args.extend(parts.iter().map(|p| s16(p)));
            args.push("i32 -1 i32 -1".into()); // sent + delivery intent lists
            self.send_multipart
        };
        args.push("i32 1".into()); // persistMessageForNonDefaultSmsApp
        if self.has_attribution {
            args.push("i64 0".into()); // messageId
        }
        format!("service call isms {code} {}", args.join(" "))
    }
}

/// Final state of a sent message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(rename_all = "snake_case")
)]
pub enum SendStatus {
    /// The network accepted it.
    Sent,
    /// The radio reported a failure.
    Failed {
        /// Radio error code, if any.
        error_code: Option<i32>,
    },
    /// Still queued when the wait ended; it may still go out.
    Pending,
}

/// Result of [`Phone::send_sms`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(rename_all = "snake_case")
)]
pub struct SendReport {
    /// How it ended.
    pub status: SendStatus,
    /// Number of SMS parts.
    pub parts: usize,
    /// Subscription id of the SIM used.
    pub sub_id: i32,
    /// Row id of the stored message, once it appeared.
    pub id: Option<i64>,
}

impl<S: Shell> Phone<S> {
    /// The newest `limit` messages, newest first.
    ///
    /// # Errors
    /// [`Error::Provider`] if the phone refuses access, [`Error::Adb`] if unreachable.
    pub async fn sms(&self, limit: usize) -> Result<Vec<Sms>> {
        let q = Query::new("content://sms", &COLUMNS)
            .sort(&format!("date DESC LIMIT {limit}"))
            .check_length();
        fetch(self.shell(), &q).await?.iter().map(to_sms).collect()
    }

    /// The newest `limit` messages of one conversation, newest first.
    ///
    /// # Errors
    /// As [`Phone::sms`].
    pub async fn sms_thread(&self, thread_id: i64, limit: usize) -> Result<Vec<Sms>> {
        let q = Query::new("content://sms", &COLUMNS)
            .filter(&format!("thread_id={thread_id}"))
            .sort(&format!("date DESC LIMIT {limit}"))
            .check_length();
        fetch(self.shell(), &q).await?.iter().map(to_sms).collect()
    }

    /// Send `text` to `to`, split into parts if needed, from SIM slot `slot` (or the default
    /// SMS SIM), then wait up to `wait` for the phone to mark it sent or failed.
    ///
    /// # Errors
    /// [`Error::Unsupported`] for an unknown Android version or no usable SIM,
    /// [`Error::Rejected`] if the phone refuses the request, [`Error::Adb`] if unreachable.
    pub async fn send_sms(
        &self,
        to: &str,
        text: &str,
        slot: Option<u32>,
        wait: Duration,
    ) -> Result<SendReport> {
        let layout = IsmsLayout::for_sdk(self.info().sdk).ok_or_else(|| {
            Error::Unsupported(format!(
                "sending SMS on Android {} (SDK {}) is not supported yet",
                self.info().release,
                self.info().sdk
            ))
        })?;
        let sims = self.sims().await?;
        let sim = match slot {
            Some(n) => sims.iter().find(|s| s.slot == n),
            None => sims.iter().find(|s| s.default_sms).or(sims.first()),
        }
        .ok_or_else(|| {
            Error::Unsupported(format!(
                "no active SIM{}",
                slot.map_or(String::new(), |n| format!(" in slot {n}"))
            ))
        })?;
        let country = Some(sim.country.as_str()).filter(|c| !c.is_empty());
        let parts = parts::split(text);
        let before = self.newest_sms_id().await?;

        let reply = run_ok(self.shell(), &layout.command(sim.sub_id, to, &parts)).await?;
        if !reply.contains("Parcel(00000000") {
            return Err(Error::Rejected(reply.trim().to_owned()));
        }

        let target = Number::parse(to, country);
        let deadline = Instant::now() + wait;
        loop {
            let q = Query::new("content://sms", &COLUMNS)
                .filter(&format!("_id>{before} AND type IN (2,4,5,6)"))
                .sort("_id ASC");
            let mine = fetch(self.shell(), &q)
                .await?
                .iter()
                .map(to_sms)
                .collect::<Result<Vec<_>>>()?
                .into_iter()
                .find(|m| Number::parse(&m.address, country) == target);
            let status = match &mine {
                Some(m) if m.kind == SmsKind::Sent => Some(SendStatus::Sent),
                Some(m) if m.kind == SmsKind::Failed => Some(SendStatus::Failed {
                    error_code: m.error_code,
                }),
                _ => None,
            };
            if status.is_some() || Instant::now() >= deadline {
                return Ok(SendReport {
                    status: status.unwrap_or(SendStatus::Pending),
                    parts: parts.len(),
                    sub_id: sim.sub_id,
                    id: mine.map(|m| m.id),
                });
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
    }

    /// Id of the newest SMS row (0 if there is none). One cheap query; use it to poll for news.
    ///
    /// # Errors
    /// As [`Phone::sms`].
    pub async fn newest_sms_id(&self) -> Result<i64> {
        let q = Query::new("content://sms", &[]).sort("_id DESC LIMIT 1");
        Ok(fetch(self.shell(), &q).await?.first().map_or(0, |r| r.id))
    }

    /// Received messages with a row id above `id`, oldest first.
    ///
    /// # Errors
    /// As [`Phone::sms`].
    pub async fn sms_received_after(&self, id: i64) -> Result<Vec<Sms>> {
        let q = Query::new("content://sms", &COLUMNS)
            .filter(&format!("_id>{id} AND type IN (1)"))
            .sort("_id ASC")
            .check_length();
        fetch(self.shell(), &q).await?.iter().map(to_sms).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layouts_per_android_version() {
        assert_eq!(IsmsLayout::for_sdk(27), None);
        assert_eq!(IsmsLayout::for_sdk(28).unwrap().send_text, 6);
        assert_eq!(IsmsLayout::for_sdk(33).unwrap().send_multipart, 8);
        assert_eq!(IsmsLayout::for_sdk(36), None);
    }

    #[test]
    fn single_part_command_on_android_13() {
        let cmd = IsmsLayout::for_sdk(33)
            .unwrap()
            .command(2, "+15550100", &["it's ok".into()]);
        assert_eq!(
            cmd,
            r"service call isms 5 i32 2 s16 'com.android.shell' i32 -1 s16 '+15550100' i32 -1 s16 'it'\''s ok' i32 0 i32 0 i32 1 i64 0"
        );
    }

    #[test]
    fn multipart_command_on_android_10() {
        let cmd =
            IsmsLayout::for_sdk(29)
                .unwrap()
                .command(1, "+15550100", &["a".into(), "b".into()]);
        assert_eq!(
            cmd,
            "service call isms 10 i32 1 s16 'com.android.shell' s16 '+15550100' i32 -1 i32 2 s16 'a' s16 'b' i32 -1 i32 -1 i32 1"
        );
    }
}
