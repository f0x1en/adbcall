//! Reading the phone's notifications without an app on the phone, from
//! `dumpsys notification --noredact`.
//!
//! That output has no escaping: a text with a newline followed by the exact field indent and
//! `android.x=` looks like the next field. The parser takes field and record boundaries only
//! at their exact indents, which ordinary texts do not hit.

use crate::phone::{Phone, run_ok};
use crate::{Result, Shell};

/// One notification shown on the phone.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(rename_all = "snake_case")
)]
pub struct Notification {
    /// Unique key, e.g. `0|com.example.chat|12|null|10234`.
    pub key: String,
    /// App package.
    pub package: String,
    /// Last post or update, in milliseconds since the Unix epoch.
    pub updated: i64,
    /// Title, if any.
    pub title: Option<String>,
    /// Text: the expanded text if the app set one, else the short text.
    pub text: Option<String>,
    /// Ongoing or foreground service (music, downloads, sync): not news.
    pub ongoing: bool,
    /// Group summary: repeats its group's children.
    pub summary: bool,
}

const FLAG_ONGOING_EVENT: u32 = 0x2;
const FLAG_FOREGROUND_SERVICE: u32 = 0x40;
const FLAG_GROUP_SUMMARY: u32 = 0x200;

const RECORD: &str = "NotificationRecord(";

/// Leading spaces of `line`.
fn indent(line: &str) -> usize {
    line.len() - line.trim_start_matches(' ').len()
}

fn is_record(line: &str) -> bool {
    line.starts_with(' ') && line.trim_start().starts_with(RECORD)
}

impl<S: Shell> Phone<S> {
    /// Notifications on the phone now, newest first as the phone ranks them.
    ///
    /// # Errors
    /// [`crate::Error::Adb`] if the phone is unreachable, [`crate::Error::Command`] if `dumpsys` fails.
    pub async fn notifications(&self) -> Result<Vec<Notification>> {
        // only the live list; the rest of the dump is hundreds of KB of policy and stats
        let out = run_ok(
            self.shell(),
            "dumpsys notification --noredact | sed -n '/^  Notification List:/,/^  [A-Z]/p'",
        )
        .await?;
        Ok(parse_notifications(&out))
    }
}

/// Parse the "Notification List" section of `dumpsys notification --noredact`.
///
/// Indents differ between Android versions (extras fields are 16 spaces deep on Android 13,
/// 10 on Android 11), so the extras indent is taken from the `extras={` line and its first
/// field.
#[must_use]
pub fn parse_notifications(out: &str) -> Vec<Notification> {
    let mut list = Vec::new();
    let mut lines = out.lines().peekable();
    while let Some(line) = lines.next() {
        if !is_record(line) {
            continue;
        }
        let mut n = Notification {
            key: String::new(),
            package: String::new(),
            updated: 0,
            title: None,
            text: None,
            ongoing: false,
            summary: false,
        };
        let (mut text, mut big_text) = (None, None);
        // (closing line, field indent) while inside `extras={ ... }`
        let mut extras: Option<(String, usize)> = None;
        while let Some(line) = lines.next_if(|l| !is_record(l)) {
            if let Some((end, field)) = &extras {
                let (end, field) = (end.clone(), *field);
                if line == end {
                    extras = None;
                    continue;
                }
                if indent(line) != field {
                    continue;
                }
                let Some((name, first)) = line.trim_start().split_once('=') else {
                    continue;
                };
                // a value goes on until the next field or the end of the extras
                let mut value = first.to_owned();
                while let Some(more) =
                    lines.next_if(|l| *l != end && !is_extra_field(l, field) && !is_record(l))
                {
                    value.push('\n');
                    value.push_str(more);
                }
                let value = string_value(&value);
                match name {
                    "android.title" => n.title = value,
                    "android.text" => text = value,
                    "android.bigText" => big_text = value,
                    _ => {}
                }
            } else if line.trim_start() == "extras={" {
                let field = lines.peek().map_or(0, |l| indent(l));
                extras = Some((format!("{}}}", " ".repeat(indent(line))), field));
            } else if let Some(k) = line.trim_start().strip_prefix("key=") {
                k.clone_into(&mut n.key);
                k.split('|')
                    .nth(1)
                    .unwrap_or_default()
                    .clone_into(&mut n.package);
            } else if let Some(f) = line.trim_start().strip_prefix("flags=0x") {
                let f = u32::from_str_radix(f, 16).unwrap_or(0);
                n.ongoing = f & (FLAG_ONGOING_EVENT | FLAG_FOREGROUND_SERVICE) != 0;
                n.summary = f & FLAG_GROUP_SUMMARY != 0;
            } else if let Some(t) = line.trim_start().strip_prefix("mUpdateTimeMs=") {
                n.updated = t
                    .split('(')
                    .next()
                    .and_then(|t| t.parse().ok())
                    .unwrap_or(0);
            }
        }
        n.text = big_text.or(text);
        if !n.key.is_empty() {
            list.push(n);
        }
    }
    list
}

fn is_extra_field(line: &str, field: usize) -> bool {
    indent(line) == field
        && line.trim_start().split_once('=').is_some_and(|(name, _)| {
            !name.is_empty()
                && name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "._".contains(c))
        })
}

/// `String (text)` or `SpannableString (text)` to `text`; `null` and empty to `None`.
fn string_value(v: &str) -> Option<String> {
    let (kind, rest) = v.split_once(" (")?;
    if !kind.ends_with("String") {
        return None;
    }
    Some(rest.strip_suffix(')').unwrap_or(rest).to_owned()).filter(|s| !s.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    // shaped like a real Android 13 dump; texts are made up
    const DUMP: &str = "  Notification List:
    NotificationRecord(0x08fdcfa3: pkg=com.android.shell user=UserHandle{0} id=2020 tag=t importance=3 key=0|com.android.shell|2020|t|2000: Notification(channel=shell_cmd))
      uid=2000 userId=0
      flags=0x0
      key=0|com.android.shell|2020|t|2000
      notification=
            when=1795842809748
            extras={
                android.title=String (T (x) ))
                android.template=String (android.app.Notification$BigTextStyle)
                android.text=String (line one (a)
line two )
    android.fake=String (no))
                android.appInfo=ApplicationInfo (ApplicationInfo{46742a0 com.android.shell})
                android.bigText=null
            }
      mUpdateTimeMs=1795842809748(2026-11-28 08:43:29.748+0330)
    NotificationRecord(0x042d15ea: pkg=org.example.sync user=UserHandle{0} id=1 tag=null importance=2 key=0|org.example.sync|1|null|10062: Notification(channel=x))
      flags=0x6a
      key=0|org.example.sync|1|null|10062
      notification=
            extras={
                android.title=SpannableString (Running)
                android.text=null
                android.bigText=String (Long
text)
            }
      mUpdateTimeMs=1795842779964(2026-11-28 08:42:59.964+0330)
    NotificationRecord(0x1: pkg=org.example.chat user=UserHandle{0} id=3 tag=null importance=3 key=0|org.example.chat|3|null|10100: Notification(channel=x))
      flags=0x210
      key=0|org.example.chat|3|null|10100
      mUpdateTimeMs=5(x)
  TimeoutPendingIntent:
";

    #[test]
    fn parses_android_11_indents() {
        let dump = "  Notification List:
    NotificationRecord(0x0a: pkg=com.android.shell user=UserHandle{0} id=2020 tag=adbcall-ci importance=3 key=0|com.android.shell|2020|adbcall-ci|2000: Notification(channel=shell_cmd))
      uid=2000 userId=0
      key=0|com.android.shell|2020|adbcall-ci|2000
      flags=0x0
      extras={
          android.title=String (adbcall-ci)
          android.text=String (hello
          from ci)
      }
      mUpdateTimeMs=1796150516177
";
        let l = parse_notifications(dump);
        assert_eq!(l.len(), 1);
        assert_eq!(l[0].title.as_deref(), Some("adbcall-ci"));
        assert_eq!(l[0].text.as_deref(), Some("hello\n          from ci"));
        assert_eq!(l[0].updated, 1_796_150_516_177);
    }

    #[test]
    fn parses_records_with_multiline_and_tricky_texts() {
        let l = parse_notifications(DUMP);
        assert_eq!(l.len(), 3);
        assert_eq!(l[0].key, "0|com.android.shell|2020|t|2000");
        assert_eq!(l[0].package, "com.android.shell");
        assert_eq!(l[0].updated, 1_795_842_809_748);
        assert_eq!(l[0].title.as_deref(), Some("T (x) )"));
        assert_eq!(
            l[0].text.as_deref(),
            Some("line one (a)\nline two )\n    android.fake=String (no)")
        );
        assert!(!l[0].ongoing && !l[0].summary);

        assert_eq!(l[1].title.as_deref(), Some("Running"));
        assert_eq!(l[1].text.as_deref(), Some("Long\ntext"));
        assert!(l[1].ongoing && !l[1].summary);

        assert_eq!((l[2].title.as_deref(), l[2].text.as_deref()), (None, None));
        assert!(l[2].summary && !l[2].ongoing);
        assert_eq!(l[2].updated, 5);
    }

    #[test]
    fn empty_list_is_empty() {
        assert_eq!(
            parse_notifications("  Notification List:\n  Snoozed notifications:\n"),
            Vec::new()
        );
    }
}
