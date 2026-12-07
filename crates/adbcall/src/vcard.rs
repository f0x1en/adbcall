//! vCard files for `contacts export` and `contacts import`: a name and phone numbers per card.
//! Writes vCard 3.0; reads 2.1 (Android's own export, with quoted-printable names), 3.0 and 4.0.

use std::fmt::Write as _;

/// One contact in a vCard file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Card {
    /// Display name.
    pub name: String,
    /// Phone numbers, first one first.
    pub numbers: Vec<String>,
}

/// `cards` as a vCard 3.0 file.
#[must_use]
pub fn write(cards: &[Card]) -> String {
    let mut out = String::new();
    for c in cards {
        let name = escape(&c.name);
        out.push_str("BEGIN:VCARD\r\nVERSION:3.0\r\n");
        let _ = write!(out, "FN:{name}\r\nN:;{name};;;\r\n");
        for n in &c.numbers {
            let _ = write!(out, "TEL;TYPE=CELL:{}\r\n", escape(n));
        }
        out.push_str("END:VCARD\r\n");
    }
    out
}

/// The cards in `text` that have at least one number. A card without a name is named after
/// its first number.
#[must_use]
pub fn parse(text: &str) -> Vec<Card> {
    let mut cards = Vec::new();
    let mut fn_name = None;
    let mut n_name = None;
    let mut numbers = Vec::new();
    for line in logical_lines(text) {
        let Some((head, value)) = line.split_once(':') else {
            continue;
        };
        let mut parts = head.split(';');
        let prop = parts.next().unwrap_or_default();
        // "item1.TEL" groups: the group does not matter here
        let prop = prop.rsplit('.').next().unwrap_or(prop).to_ascii_uppercase();
        let qp = parts.any(|p| p.to_ascii_uppercase().contains("QUOTED-PRINTABLE"));
        let value = if qp {
            decode_qp(value)
        } else {
            value.to_owned()
        };
        match prop.as_str() {
            "BEGIN" => {
                fn_name = None;
                n_name = None;
                numbers.clear();
            }
            "FN" => fn_name = Some(unescape(&value)),
            "N" => {
                // family;given;middle;prefix;suffix -> "prefix given middle family suffix"
                let f: Vec<String> = split_unescaped(&value, ';');
                let at = |i: usize| f.get(i).map_or("", String::as_str);
                let joined = [at(3), at(1), at(2), at(0), at(4)]
                    .into_iter()
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join(" ");
                n_name = Some(joined);
            }
            "TEL" => {
                let n = unescape(&value).trim().to_owned();
                if !n.is_empty() && !numbers.contains(&n) {
                    numbers.push(n);
                }
            }
            "END" => {
                if let Some(first) = numbers.first() {
                    let name = [fn_name.take(), n_name.take()]
                        .into_iter()
                        .flatten()
                        .map(|s| s.trim().to_owned())
                        .find(|s| !s.is_empty())
                        .unwrap_or_else(|| first.clone());
                    cards.push(Card {
                        name,
                        numbers: std::mem::take(&mut numbers),
                    });
                }
            }
            _ => {}
        }
    }
    cards
}

/// Lines with folding undone: a leading space or tab continues the line before (3.0/4.0),
/// and a quoted-printable value ending in `=` continues on the next line (2.1).
fn logical_lines(text: &str) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    let mut soft_break = false;
    for raw in text.lines() {
        let raw = raw.trim_end_matches('\r');
        if let Some(last) = lines.last_mut() {
            if soft_break {
                last.pop(); // the '='
                last.push_str(raw.trim_start());
                soft_break = qp_continues(last);
                continue;
            }
            if let Some(rest) = raw.strip_prefix([' ', '\t']) {
                last.push_str(rest);
                continue;
            }
        }
        if raw.is_empty() {
            continue;
        }
        lines.push(raw.to_owned());
        soft_break = qp_continues(raw);
    }
    lines
}

fn qp_continues(line: &str) -> bool {
    line.ends_with('=')
        && line
            .split_once(':')
            .is_some_and(|(head, _)| head.to_ascii_uppercase().contains("QUOTED-PRINTABLE"))
}

/// Quoted-printable bytes (`=D8=B9`) to text, read as UTF-8.
fn decode_qp(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'=' {
            let hex = s
                .get(i + 1..i + 3)
                .and_then(|h| u8::from_str_radix(h, 16).ok());
            if let Some(byte) = hex {
                out.push(byte);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn escape(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace(';', "\\;")
        .replace(',', "\\,")
        .replace('\n', "\\n")
}

fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n' | 'N') => out.push(' '),
                Some(other) => out.push(other),
                None => {}
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Split at `sep` where it is not escaped, then unescape each part.
fn split_unescaped(s: &str, sep: char) -> Vec<String> {
    let mut parts = Vec::new();
    let mut cur = String::new();
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            cur.push(c);
            if let Some(n) = chars.next() {
                cur.push(n);
            }
        } else if c == sep {
            parts.push(unescape(&cur));
            cur.clear();
        } else {
            cur.push(c);
        }
    }
    parts.push(unescape(&cur));
    parts
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card(name: &str, numbers: &[&str]) -> Card {
        Card {
            name: name.into(),
            numbers: numbers.iter().map(|n| (*n).to_owned()).collect(),
        }
    }

    #[test]
    fn written_cards_read_back_the_same() {
        let cards = vec![
            card("Ali; Reza, Jr", &["+989121234567", "021 555"]),
            card("علی", &["09121234567"]),
        ];
        assert_eq!(parse(&write(&cards)), cards);
    }

    #[test]
    fn reads_android_21_export_with_quoted_printable_and_soft_breaks() {
        let text = "BEGIN:VCARD\r\nVERSION:2.1\r\n\
            N;CHARSET=UTF-8;ENCODING=QUOTED-PRINTABLE:;=D8=B9=D9=84=DB=8C;;;\r\n\
            FN;CHARSET=UTF-8;ENCODING=QUOTED-PRINTABLE:=D8=B9=D9=84=\r\n=DB=8C\r\n\
            TEL;CELL:0912 123 4567\r\nTEL;HOME:021-555\r\nEND:VCARD\r\n";
        assert_eq!(
            parse(text),
            vec![card("علی", &["0912 123 4567", "021-555"])]
        );
    }

    #[test]
    fn uses_n_without_fn_folded_lines_and_skips_cards_without_numbers() {
        let text = "BEGIN:VCARD\nVERSION:3.0\nN:Doe;Jane;;Dr.;\nitem1.TEL;TYPE=work:+1 55\n 5 0199\nEND:VCARD\n\
            BEGIN:VCARD\nVERSION:3.0\nFN:No Number\nEND:VCARD\n\
            BEGIN:VCARD\nVERSION:4.0\nTEL:+15550100\nEND:VCARD\n";
        assert_eq!(
            parse(text),
            vec![
                card("Dr. Jane Doe", &["+1 555 0199"]),
                card("+15550100", &["+15550100"])
            ]
        );
    }
}
