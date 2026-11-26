//! Phone number normalization, so `+989131234567`, `09131234567` and `9131234567` match.

use std::fmt;

use phonenumber::Mode;
use phonenumber::country::Id;

/// A phone number or sender in a form that compares correctly.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(rename_all = "snake_case")
)]
pub enum Number {
    /// A valid number in E.164 form, e.g. `+989131234567`.
    E164(String),
    /// Anything else, kept as given: sender names (`MCI`), short codes (`10001`), junk.
    Raw(String),
}

impl Number {
    /// Normalize `raw` as dialled in the country `country` (ISO 3166 code such as `ir`,
    /// usually the SIM's country). Without a country only `+`-prefixed numbers are normalized.
    #[must_use]
    pub fn parse(raw: &str, country: Option<&str>) -> Self {
        let trimmed = raw.trim();
        let id = country.and_then(|c| c.to_ascii_uppercase().parse::<Id>().ok());
        match phonenumber::parse(id, trimmed) {
            Ok(n) if phonenumber::is_valid(&n) => {
                Self::E164(n.format().mode(Mode::E164).to_string())
            }
            _ => Self::Raw(trimmed.to_owned()),
        }
    }

    /// The text to dial or send to.
    #[must_use]
    pub fn as_str(&self) -> &str {
        match self {
            Self::E164(s) | Self::Raw(s) => s,
        }
    }
}

impl fmt::Display for Number {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::Number;

    #[test]
    fn national_and_international_forms_match() {
        // synthetic Iranian mobile number (091x prefix), Iranian SIM
        let a = Number::parse("+989131234567", Some("ir"));
        let b = Number::parse("09131234567", Some("ir"));
        let c = Number::parse("0913 123 4567", Some("IR"));
        assert_eq!(a, Number::E164("+989131234567".into()));
        assert_eq!(a, b);
        assert_eq!(b, c);
    }

    #[test]
    fn country_decides_national_numbers() {
        // 555-0100 range is reserved for fiction in the US
        assert_eq!(
            Number::parse("(201) 555-0123", Some("us")),
            Number::E164("+12015550123".into())
        );
        assert_eq!(
            Number::parse("09131234567", None),
            Number::Raw("09131234567".into())
        );
    }

    #[test]
    fn senders_and_short_codes_stay_as_text() {
        assert_eq!(Number::parse("MCI", Some("ir")), Number::Raw("MCI".into()));
        assert_eq!(
            Number::parse(" 10001 ", Some("ir")),
            Number::Raw("10001".into())
        );
        assert_eq!(Number::parse("", Some("ir")), Number::Raw(String::new()));
    }
}
