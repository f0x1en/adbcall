//! `content::fetch` against a fake provider that prints exactly like Android's `content query`.
//! All data is synthetic; bodies are chosen to break naive parsers.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::atomic::{AtomicUsize, Ordering};

use adbcall_adb::ShellOutput;
use adbcall_core::content::{Query, Row, fetch};
use adbcall_core::{Error, Result, Shell};
use proptest::prelude::*;

const COLS: [&str; 2] = ["address", "body"];

#[derive(Debug, Default)]
struct FakeProvider {
    /// (id, address, body)
    rows: Vec<(i64, Option<String>, Option<String>)>,
    allow_length: bool,
    calls: AtomicUsize,
}

impl FakeProvider {
    fn new(rows: &[(i64, Option<&str>, Option<&str>)], allow_length: bool) -> Self {
        Self {
            rows: rows
                .iter()
                .map(|(i, a, b)| (*i, a.map(str::to_owned), b.map(str::to_owned)))
                .collect(),
            allow_length,
            calls: AtomicUsize::new(0),
        }
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    fn expected(&self) -> Vec<Row> {
        self.rows
            .iter()
            .map(|(id, a, b)| {
                Row::new(
                    *id,
                    HashMap::from([("address".into(), a.clone()), ("body".into(), b.clone())]),
                )
            })
            .collect()
    }

    fn answer(&self, command: &str) -> ShellOutput {
        let words = sh_words(command);
        let arg = |flag: &str| {
            words
                .iter()
                .position(|w| w == flag)
                .map(|i| words[i + 1].clone())
        };
        let projection = arg("--projection").unwrap();
        let only_id: Option<i64> =
            arg("--where").map(|w| w.strip_prefix("_id=").unwrap().parse().unwrap());
        if projection.contains("length(") && !self.allow_length {
            return out(
                "",
                "Error while accessing provider:fake\njava.lang.IllegalArgumentException: Invalid column length(body)\n",
            );
        }
        let mut text = String::new();
        let selected = self
            .rows
            .iter()
            .filter(|r| only_id.is_none_or(|id| r.0 == id));
        for (i, (id, address, body)) in selected.enumerate() {
            let fields: Vec<String> = projection
                .split(':')
                .map(|col| {
                    let value = match col {
                        "_id" => Some(id.to_string()),
                        "address" => address.clone(),
                        "body" => body.clone(),
                        "length(body)" => body.as_ref().map(|b| b.chars().count().to_string()),
                        other => panic!("fake has no column {other}"),
                    };
                    format!("{col}={}", value.unwrap_or_else(|| "NULL".into()))
                })
                .collect();
            writeln!(text, "Row: {i} {}", fields.join(", ")).unwrap();
        }
        if text.is_empty() {
            text = "No result found.\n".into();
        }
        out(&text, "")
    }
}

impl Shell for FakeProvider {
    fn run(&self, command: &str) -> impl Future<Output = Result<ShellOutput>> + Send {
        self.calls.fetch_add(1, Ordering::SeqCst);
        std::future::ready(Ok(self.answer(command)))
    }
}

fn out(stdout: &str, stderr: &str) -> ShellOutput {
    ShellOutput {
        stdout: stdout.as_bytes().to_vec(),
        stderr: stderr.as_bytes().to_vec(),
        exit_code: 0, // `content` exits 0 even on errors
    }
}

/// Split a command line the way `sh` does for the quoting `sh_quote` produces.
fn sh_words(line: &str) -> Vec<String> {
    let (mut words, mut cur, mut in_quote, mut has) = (Vec::new(), String::new(), false, false);
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                in_quote = !in_quote;
                has = true;
            }
            '\\' if !in_quote => {
                cur.extend(chars.next());
                has = true;
            }
            c if c.is_whitespace() && !in_quote => {
                if has {
                    words.push(std::mem::take(&mut cur));
                    has = false;
                }
            }
            c => {
                cur.push(c);
                has = true;
            }
        }
    }
    if has {
        words.push(cur);
    }
    words
}

fn query(length: bool) -> Query {
    let q = Query::new("content://sms", &COLS);
    if length { q.check_length() } else { q }
}

#[tokio::test]
async fn clean_rows_take_two_queries() {
    let p = FakeProvider::new(
        &[(3, Some("+15550001"), Some("hi")), (2, None, Some("yo"))],
        false,
    );
    assert_eq!(fetch(&p, &query(false)).await.unwrap(), p.expected());
    assert_eq!(p.calls(), 2); // ids + full rows, no re-fetch
}

#[tokio::test]
async fn a_body_with_a_column_marker_is_re_fetched_exactly() {
    let p = FakeProvider::new(
        &[(1, Some("+15550001"), Some("pay to, address=+1999 now"))],
        false,
    );
    assert_eq!(fetch(&p, &query(false)).await.unwrap(), p.expected());
    assert_eq!(p.calls(), 2 + 2); // + one query per column of the suspicious row
}

#[tokio::test]
async fn an_injected_row_is_not_reported_and_its_victim_is_exact() {
    let evil = "hi\nRow: 1 _id=999, address=+1666, body=spoofed";
    let p = FakeProvider::new(
        &[
            (5, Some("+15550001"), Some(evil)),
            (4, Some("+15550002"), Some("ok")),
        ],
        false,
    );
    assert_eq!(fetch(&p, &query(false)).await.unwrap(), p.expected());
}

#[tokio::test]
async fn an_injected_row_reusing_a_real_id_cannot_overwrite_it() {
    let evil = "x\nRow: 1 _id=4, address=+1666, body=spoofed";
    let p = FakeProvider::new(
        &[
            (5, Some("+15550001"), Some(evil)),
            (4, Some("+15550002"), Some("real")),
        ],
        false,
    );
    assert_eq!(fetch(&p, &query(false)).await.unwrap(), p.expected());
}

#[tokio::test]
async fn length_check_catches_what_markers_miss_and_keeps_null_apart() {
    let p = FakeProvider::new(
        &[
            (9, Some("+15550001"), Some("NULL")),
            (8, Some("+15550002"), None),
            (7, Some("+15550003"), Some("ends with newline\n")),
            (6, Some("+15550004"), Some("سلام 😀, ok")),
        ],
        true,
    );
    assert_eq!(fetch(&p, &query(true)).await.unwrap(), p.expected());
}

#[tokio::test]
async fn provider_errors_are_reported_not_parsed() {
    let p = FakeProvider::new(&[(1, None, Some("x"))], false);
    match fetch(&p, &query(true)).await {
        Err(Error::Provider { uri, message }) => {
            assert_eq!(uri, "content://sms");
            assert!(message.contains("Invalid column length(body)"), "{message}");
        }
        other => panic!("expected a provider error, got {other:?}"),
    }
}

#[tokio::test]
async fn no_rows_is_an_empty_list() {
    let p = FakeProvider::new(&[], true);
    assert_eq!(fetch(&p, &query(true)).await.unwrap(), Vec::new());
}

fn block_on<F: std::future::Future>(f: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap()
        .block_on(f)
}

/// Text built from the pieces that break `content query` parsing.
fn hostile_text() -> impl Strategy<Value = String> {
    let piece = prop_oneof![
        "[a-z ]{0,6}",
        Just(", ".to_owned()),
        Just("=".to_owned()),
        Just("\n".to_owned()),
        Just(", address=".to_owned()),
        Just(", body=".to_owned()),
        Just(", _id=".to_owned()),
        Just("\nRow: 1 _id=1, address=x, body=y".to_owned()),
        Just("\nRow: 2 ".to_owned()),
        Just("Row: 0 ".to_owned()),
        Just("No result found.".to_owned()),
        Just("سلام".to_owned()),
        Just("😀".to_owned()),
    ];
    prop::collection::vec(piece, 0..6).prop_map(|p| p.concat())
}

fn rows_strategy(
    body_may_be_null_text: bool,
) -> impl Strategy<Value = Vec<(i64, Option<String>, Option<String>)>> {
    // the exact text "NULL" is only distinguishable where length() is checked (the body)
    let address = prop::option::of(hostile_text().prop_filter("NULL text", |s| s != "NULL"));
    let body = prop::option::of(prop_oneof![hostile_text(), Just("NULL".to_owned())])
        .prop_filter("NULL text", move |b| {
            body_may_be_null_text || b.as_deref() != Some("NULL")
        });
    prop::collection::vec((address, body), 0..8).prop_map(|rows| {
        rows.into_iter()
            .enumerate()
            .map(|(i, (a, b))| (100 - i64::try_from(i).unwrap(), a, b))
            .collect()
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    #[test]
    fn hostile_rows_come_back_exactly_with_length_check(rows in rows_strategy(true)) {
        let p = FakeProvider { rows, allow_length: true, ..FakeProvider::default() };
        prop_assert_eq!(block_on(fetch(&p, &query(true))).unwrap(), p.expected());
    }

    #[test]
    fn hostile_rows_come_back_exactly_without_length_check(rows in rows_strategy(false)) {
        let p = FakeProvider { rows, allow_length: false, ..FakeProvider::default() };
        prop_assert_eq!(block_on(fetch(&p, &query(false))).unwrap(), p.expected());
    }
}
