//! Human output: aligned plain text, bold/dim only on a terminal and without `NO_COLOR`.

use std::collections::HashMap;

use adbcall_core::calls::CallKind;
use adbcall_core::contacts::Contact;
use adbcall_core::notifications::Notification;
use adbcall_core::{Number, SimSlot};

/// Text styling; a no-op when color is off.
#[derive(Debug, Clone, Copy)]
pub struct Style {
    /// Whether to emit ANSI bold/dim.
    pub color: bool,
}

impl Style {
    /// `s` in bold.
    #[must_use]
    pub fn bold(self, s: &str) -> String {
        if self.color {
            format!("\x1b[1m{s}\x1b[0m")
        } else {
            s.to_owned()
        }
    }

    /// `s` dimmed.
    #[must_use]
    pub fn dim(self, s: &str) -> String {
        if self.color {
            format!("\x1b[2m{s}\x1b[0m")
        } else {
            s.to_owned()
        }
    }
}

/// `MM-DD HH:MM` in the local time zone, from milliseconds since the Unix epoch.
#[must_use]
pub fn when(ms: i64) -> String {
    jiff::Timestamp::from_millisecond(ms).map_or_else(
        |_| "?".into(),
        |t| {
            t.to_zoned_datetime(jiff::tz::TimeZone::system())
                .strftime("%m-%d %H:%M")
                .to_string()
        },
    )
}

/// `1m05s`
#[must_use]
pub fn duration(secs: u64) -> String {
    format!("{}m{:02}s", secs / 60, secs % 60)
}

/// `s` cut to `width` characters and padded with spaces to exactly `width`.
#[must_use]
pub fn fit(s: &str, width: usize) -> String {
    let cut: String = s.chars().take(width).collect();
    format!("{cut:<width$}")
}

/// Title and text of a notification on one line.
#[must_use]
pub fn notification_line(n: &Notification) -> String {
    [n.title.as_deref(), n.text.as_deref()]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(": ")
        .replace('\n', " ")
}

/// Short word for a call log entry.
#[must_use]
pub fn call_kind(kind: &CallKind) -> &'static str {
    match kind {
        CallKind::Incoming => "in",
        CallKind::Outgoing => "out",
        CallKind::Missed => "missed",
        CallKind::Rejected => "rejected",
        CallKind::Blocked => "blocked",
        CallKind::Voicemail => "voicemail",
        CallKind::AnsweredExternally => "elsewhere",
        CallKind::Other(_) => "?",
    }
}

/// The country to read local numbers in: the SMS SIM's, else the first SIM's.
#[must_use]
pub fn sms_country(sims: &[SimSlot]) -> Option<String> {
    sims.iter()
        .find(|s| s.default_sms)
        .or(sims.first())
        .map(|s| s.country.clone())
        .filter(|c| !c.is_empty())
}

/// Contact names by normalized number, so `0913...` and `+98913...` show the same name.
#[derive(Debug, Default)]
pub struct Names {
    country: Option<String>,
    by_number: HashMap<Number, String>,
}

impl Names {
    /// Index `contacts`, normalizing with the SIM `country`.
    #[must_use]
    pub fn new(contacts: &[Contact], country: Option<String>) -> Self {
        let by_number = contacts
            .iter()
            .map(|c| (Number::parse(&c.number, country.as_deref()), c.name.clone()))
            .collect();
        Self { country, by_number }
    }

    /// The contact name for `number`, or the number itself.
    #[must_use]
    pub fn of(&self, number: &str) -> String {
        if number.is_empty() {
            return "(hidden)".into();
        }
        self.by_number
            .get(&Number::parse(number, self.country.as_deref()))
            .cloned()
            .unwrap_or_else(|| number.to_owned())
    }

    /// The SIM country used for normalization.
    #[must_use]
    pub fn country(&self) -> Option<&str> {
        self.country.as_deref()
    }
}

#[cfg(test)]
mod tests {
    use adbcall_core::contacts::ContactSource;

    use super::*;

    #[test]
    fn names_match_any_number_form() {
        let c = Contact {
            source: ContactSource::Sim { index: Some(1) },
            name: "Ali Test".into(),
            number: "09131234567".into(),
            numbers_in_contact: 1,
        };
        let names = Names::new(&[c], Some("ir".into()));
        assert_eq!(names.of("+989131234567"), "Ali Test");
        assert_eq!(names.of("+15550100"), "+15550100");
        assert_eq!(names.of(""), "(hidden)");
    }

    #[test]
    fn fit_pads_and_cuts_by_characters() {
        assert_eq!(fit("ab", 4), "ab  ");
        assert_eq!(fit("سلام دنیا", 4), "سلام");
        assert_eq!(duration(65), "1m05s");
    }

    #[test]
    fn style_is_plain_without_color() {
        assert_eq!(Style { color: false }.bold("x"), "x");
        assert_eq!(Style { color: true }.dim("x"), "\x1b[2mx\x1b[0m");
    }
}
