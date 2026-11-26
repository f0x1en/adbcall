//! Splitting SMS text into parts the way Android does by default (3GPP TS 23.038, no national
//! language shift tables).
//!
//! Text that fits the GSM 7-bit alphabet costs one septet per character (two for characters
//! of the extension table such as `€` or `{`); a single SMS holds 160 septets, a part of a
//! long SMS 153 (7 septets go to the concatenation header). Any other character switches the
//! whole message to UCS-2: 70 UTF-16 units in one SMS, 67 per part.

/// GSM 7-bit default alphabet (one septet each).
const GSM7_BASIC: &str = "@£$¥èéùìòÇ\nØø\rÅåΔ_ΦΓΛΩΠΨΣΘΞÆæßÉ !\"#¤%&'()*+,-./0123456789:;<=>?\
¡ABCDEFGHIJKLMNOPQRSTUVWXYZÄÖÑÜ§¿abcdefghijklmnopqrstuvwxyzäöñüà";
/// GSM 7-bit extension table (escape + character: two septets each).
const GSM7_EXT: &str = "\u{c}^{}\\[~]|€";

/// How the phone will encode a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Encoding {
    /// GSM 7-bit default alphabet.
    Gsm7,
    /// UCS-2 (UTF-16).
    Ucs2,
}

/// Encoding Android picks for `text`.
#[must_use]
pub fn encoding(text: &str) -> Encoding {
    if text
        .chars()
        .all(|c| GSM7_BASIC.contains(c) || GSM7_EXT.contains(c))
    {
        Encoding::Gsm7
    } else {
        Encoding::Ucs2
    }
}

/// Cost of `c` in the unit of `enc` (septets or UTF-16 units).
fn cost(c: char, enc: Encoding) -> usize {
    match enc {
        Encoding::Gsm7 if GSM7_EXT.contains(c) => 2,
        Encoding::Gsm7 => 1,
        Encoding::Ucs2 => c.len_utf16(),
    }
}

/// Split `text` into the parts of one SMS. One part when it fits a single SMS. A character is
/// never split, so parts may be one unit shorter than the limit.
#[must_use]
pub fn split(text: &str) -> Vec<String> {
    let enc = encoding(text);
    let (single, part) = match enc {
        Encoding::Gsm7 => (160, 153),
        Encoding::Ucs2 => (70, 67),
    };
    if text.chars().map(|c| cost(c, enc)).sum::<usize>() <= single {
        return vec![text.to_owned()];
    }
    let mut parts = Vec::new();
    let (mut cur, mut used) = (String::new(), 0);
    for c in text.chars() {
        let n = cost(c, enc);
        if used + n > part {
            parts.push(std::mem::take(&mut cur));
            used = 0;
        }
        cur.push(c);
        used += n;
    }
    parts.push(cur);
    parts
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn plain_text_uses_gsm7_limits() {
        assert_eq!(split(&"a".repeat(160)).len(), 1);
        let p = split(&"a".repeat(161));
        assert_eq!(p.iter().map(String::len).collect::<Vec<_>>(), [153, 8]);
    }

    #[test]
    fn extension_characters_cost_two_and_stay_whole() {
        assert_eq!(encoding("price: 5€ {ok}"), Encoding::Gsm7);
        assert_eq!(split(&"€".repeat(80)).len(), 1); // 160 septets
        let p = split(&"€".repeat(81)); // 162 septets
        assert_eq!(
            p.iter().map(|s| s.chars().count()).collect::<Vec<_>>(),
            [76, 5]
        ); // 152 + 10
    }

    #[test]
    fn persian_and_emoji_use_ucs2_limits() {
        assert_eq!(encoding("سلام"), Encoding::Ucs2);
        assert_eq!(split(&"س".repeat(70)).len(), 1);
        assert_eq!(
            split(&"س".repeat(71))
                .iter()
                .map(|s| s.chars().count())
                .collect::<Vec<_>>(),
            [67, 4]
        );
        // an emoji is 2 UTF-16 units and is never cut in half: 33 emoji = 66 units per part
        let p = split(&"😀".repeat(40));
        assert_eq!(
            p.iter().map(|s| s.chars().count()).collect::<Vec<_>>(),
            [33, 7]
        );
    }

    #[test]
    fn one_non_gsm_character_switches_the_whole_text() {
        assert_eq!(encoding(&format!("{}ç", "a".repeat(100))), Encoding::Ucs2); // ç is not GSM-7 (Ç is)
        assert_eq!(split(&format!("{}ç", "a".repeat(100))).len(), 2);
    }

    #[test]
    fn empty_text_is_one_empty_part() {
        assert_eq!(split(""), [""]);
    }

    proptest! {
        #[test]
        fn parts_join_back_and_fit(text in "(\\PC|€|\\{|😀|س){0,400}") {
            let parts = split(&text);
            prop_assert_eq!(parts.concat(), text.clone());
            let enc = encoding(&text);
            let limit = match (enc, parts.len()) {
                (Encoding::Gsm7, 1) => 160,
                (Encoding::Gsm7, _) => 153,
                (Encoding::Ucs2, 1) => 70,
                (Encoding::Ucs2, _) => 67,
            };
            for p in &parts {
                prop_assert!(p.chars().map(|c| cost(c, enc)).sum::<usize>() <= limit);
            }
        }
    }
}
