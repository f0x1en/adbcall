//! Reading Android content providers with `content query`, exactly.
//!
//! `content query` prints rows as `Row: 0 _id=5, address=+1555, body=hi` with no escaping, so a
//! value that contains `, body=` or a line starting with `Row: 1 ` cannot be told apart from
//! real separators. [`fetch`] makes the result exact with a verification pass:
//!
//! 1. An `_id`-only query gives the true list of rows (ids are integers, they cannot be faked).
//! 2. The full query is parsed with the known column list.
//! 3. A row is suspicious if its id is missing or duplicated, if the row after it was not a
//!    real row (an injected `Row:` line comes from the row before), if a value contains another
//!    requested column's `, col=` marker, or, when the provider allows it, if the text length
//!    differs from `length(col)` reported by the phone.
//! 4. Suspicious rows are fetched again one column at a time. A single-column, single-row reply
//!    has nothing to split, so it is exact.
//!
//! Remaining limit: `content` prints SQL NULL as `NULL`, so a text value that is exactly `NULL`
//! reads as `None`, except for the column checked with `length()`.

use std::collections::{HashMap, HashSet};

use crate::shell::{Shell, sh_quote};
use crate::{Error, Result};

const KEY: &str = "_id";

/// A `content query` request. Build with [`Query::new`].
#[derive(Debug, Clone)]
pub struct Query {
    uri: String,
    columns: Vec<String>,
    filter: Option<String>,
    sort: Option<String>,
    check_length: bool,
}

impl Query {
    /// Query `uri` for `columns`. `_id` is always fetched first; put the column most likely
    /// to hold free text (a message body, a name) last.
    #[must_use]
    pub fn new(uri: &str, columns: &[&str]) -> Self {
        let mut all = vec![KEY.to_owned()];
        all.extend(
            columns
                .iter()
                .filter(|c| **c != KEY)
                .map(|c| (*c).to_owned()),
        );
        Self {
            uri: uri.to_owned(),
            columns: all,
            filter: None,
            sort: None,
            check_length: false,
        }
    }

    /// SQL `WHERE` clause, e.g. `type=1`.
    #[must_use]
    pub fn filter(mut self, clause: &str) -> Self {
        self.filter = Some(clause.to_owned());
        self
    }

    /// SQL `ORDER BY` clause, may end in `LIMIT n`, e.g. `date DESC LIMIT 50`.
    #[must_use]
    pub fn sort(mut self, clause: &str) -> Self {
        self.sort = Some(clause.to_owned());
        self
    }

    /// Also compare the last column's length with SQL `length()`. Only some providers allow
    /// it (SMS does; call log and contacts reject it).
    #[must_use]
    pub fn check_length(mut self) -> Self {
        self.check_length = true;
        self
    }

    /// Columns in output order, `_id` first.
    #[must_use]
    pub fn columns(&self) -> &[String] {
        &self.columns
    }

    fn command(&self, projection: &[&str], id: Option<i64>) -> String {
        let mut cmd = format!(
            "content query --uri {} --projection {}",
            sh_quote(&self.uri),
            sh_quote(&projection.join(":"))
        );
        let mut arg = |flag: &str, value: &str| {
            cmd.push_str(flag);
            cmd.push_str(&sh_quote(value));
        };
        if let Some(id) = id {
            arg(" --where ", &format!("{KEY}={id}"));
        } else {
            if let Some(f) = &self.filter {
                arg(" --where ", f);
            }
            if let Some(s) = &self.sort {
                arg(" --sort ", s);
            }
        }
        cmd
    }
}

/// One row of a query result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    /// The row's `_id`.
    pub id: i64,
    values: HashMap<String, Option<String>>,
}

impl Row {
    /// Build a row by hand (tests, fakes).
    #[must_use]
    pub fn new(id: i64, values: HashMap<String, Option<String>>) -> Self {
        Self { id, values }
    }

    /// Value of `column`; `None` if it is SQL NULL or was not requested.
    #[must_use]
    pub fn get(&self, column: &str) -> Option<&str> {
        self.values.get(column).and_then(Option::as_deref)
    }
}

/// Run `query` and return its rows exactly, in the provider's order. See the module docs.
///
/// # Errors
/// [`Error::Provider`] if the phone refuses the query, [`Error::Parse`] if the `_id` list is
/// malformed, [`Error::Adb`] if the phone is unreachable.
pub async fn fetch<S: Shell>(shell: &S, query: &Query) -> Result<Vec<Row>> {
    let ids = fetch_ids(shell, query).await?;
    let cols: Vec<&str> = query.columns.iter().map(String::as_str).collect();
    let text = run(shell, query, &query.command(&cols, None)).await?;
    let segments = split_rows(&text);

    let wanted: HashSet<i64> = ids.iter().copied().collect();
    let mut seen: HashMap<i64, usize> = HashMap::new();
    let mut parsed: Vec<Option<Row>> = segments
        .iter()
        .map(|s| parse_fields(s, &cols).and_then(|v| to_row(&cols, v)))
        .collect();
    for row in parsed.iter().flatten() {
        *seen.entry(row.id).or_default() += 1;
    }
    let lengths = if query.check_length {
        Some(fetch_lengths(shell, query).await?)
    } else {
        None
    };

    let clean: Vec<bool> = parsed
        .iter()
        .map(|row| {
            row.as_ref().is_some_and(|row| {
                wanted.contains(&row.id)
                    && seen[&row.id] == 1
                    && !has_markers(row, &cols)
                    && lengths
                        .as_ref()
                        .is_none_or(|l| length_matches(row, &cols, l))
            })
        })
        .collect();
    let mut good: HashMap<i64, Row> = HashMap::new();
    for i in 0..parsed.len() {
        // text of an unclean row may have come out of the row before it (an injected
        // `Row: N` line ends that row early), so a row is trusted only if the next one is clean
        let next_clean = clean.get(i + 1).copied().unwrap_or(true);
        if clean[i] && next_clean {
            if let Some(row) = parsed[i].take() {
                good.insert(row.id, row);
            }
        }
    }

    let mut rows = Vec::with_capacity(ids.len());
    for id in ids {
        if let Some(row) = good.remove(&id) {
            rows.push(row);
        } else {
            tracing::debug!(id, uri = query.uri, "re-fetching row column by column");
            if let Some(row) = fetch_row(shell, query, id, lengths.as_ref()).await? {
                rows.push(row);
            }
        }
    }
    Ok(rows)
}

async fn run<S: Shell>(shell: &S, query: &Query, command: &str) -> Result<String> {
    let out = shell.run(command).await?;
    let stderr = out.stderr_lossy();
    if !stderr.trim().is_empty() {
        return Err(Error::Provider {
            uri: query.uri.clone(),
            message: stderr.lines().take(2).collect::<Vec<_>>().join(": "),
        });
    }
    Ok(out.stdout_lossy())
}

async fn fetch_ids<S: Shell>(shell: &S, query: &Query) -> Result<Vec<i64>> {
    let text = run(shell, query, &query.command(&[KEY], None)).await?;
    split_rows(&text)
        .iter()
        .map(|seg| {
            seg.strip_prefix("_id=")
                .and_then(|v| v.trim_end().parse().ok())
                .ok_or_else(|| Error::Parse(format!("bad _id row {seg:?}")))
        })
        .collect()
}

/// `_id` to `length(last column)`; `None` for SQL NULL.
async fn fetch_lengths<S: Shell>(shell: &S, query: &Query) -> Result<HashMap<i64, Option<usize>>> {
    let last = query.columns.last().map_or(KEY, String::as_str);
    let expr = format!("length({last})");
    let text = run(shell, query, &query.command(&[KEY, &expr], None)).await?;
    split_rows(&text)
        .iter()
        .map(|seg| {
            let bad = || Error::Parse(format!("bad length row {seg:?}"));
            let (id, len) = seg
                .trim_end()
                .strip_prefix("_id=")
                .and_then(|r| r.split_once(&format!(", {expr}=")))
                .ok_or_else(bad)?;
            let id = id.parse().map_err(|_| bad())?;
            let len = if len == "NULL" {
                None
            } else {
                Some(len.parse().map_err(|_| bad())?)
            };
            Ok((id, len))
        })
        .collect()
}

/// Fetch one row one column at a time. `None` if the row was deleted meanwhile.
async fn fetch_row<S: Shell>(
    shell: &S,
    query: &Query,
    id: i64,
    lengths: Option<&HashMap<i64, Option<usize>>>,
) -> Result<Option<Row>> {
    let mut values = HashMap::new();
    let last = query.columns.last().map(String::as_str);
    for col in query.columns.iter().skip(1) {
        let text = run(shell, query, &query.command(&[col], Some(id))).await?;
        if text.trim_end() == "No result found." {
            return Ok(None);
        }
        let prefix = format!("Row: 0 {col}=");
        let raw = text
            .strip_prefix(&prefix)
            .ok_or_else(|| Error::Parse(format!("bad single-column row {text:?}")))?;
        let raw = raw.strip_suffix('\n').unwrap_or(raw);
        let value = match (raw, lengths.and_then(|l| l.get(&id))) {
            // the length query tells a NULL apart from the text "NULL"
            ("NULL", Some(Some(4))) if Some(col.as_str()) == last => Some("NULL".to_owned()),
            ("NULL", _) => None,
            (v, _) => Some(v.to_owned()),
        };
        values.insert(col.clone(), value);
    }
    Ok(Some(Row { id, values }))
}

/// Split `content query` stdout into row texts (without the `Row: N ` prefix, with the row's
/// trailing newline removed). Rows are numbered from 0, so only `Row: <next index> ` at the start
/// of a line counts as a new row.
pub(crate) fn split_rows(text: &str) -> Vec<&str> {
    if text.trim_end() == "No result found." || text.is_empty() {
        return Vec::new();
    }
    let mut starts = Vec::new();
    let mut search = 0;
    let mut index = 0usize;
    loop {
        let marker = format!("Row: {index} ");
        let at = if index == 0 {
            text.starts_with(&marker).then_some(0)
        } else {
            text[search..]
                .find(&format!("\n{marker}"))
                .map(|p| search + p + 1)
        };
        let Some(at) = at else { break };
        starts.push((at, at + marker.len()));
        search = at + marker.len();
        index += 1;
    }
    starts
        .iter()
        .enumerate()
        .map(|(i, &(_, body))| {
            let end = starts.get(i + 1).map_or(text.len(), |&(next, _)| next);
            let seg = &text[body..end];
            seg.strip_suffix('\n').unwrap_or(seg)
        })
        .collect()
}

/// Split one row text on the known `, col=` separators. `None` if a separator is missing.
pub(crate) fn parse_fields(row: &str, cols: &[&str]) -> Option<Vec<Option<String>>> {
    let mut rest = row.strip_prefix(&format!("{}=", cols.first()?))?;
    let mut values = Vec::with_capacity(cols.len());
    for next in &cols[1..] {
        let sep = format!(", {next}=");
        let at = rest.find(&sep)?;
        values.push(null_or(&rest[..at]));
        rest = &rest[at + sep.len()..];
    }
    values.push(null_or(rest));
    Some(values)
}

fn null_or(v: &str) -> Option<String> {
    (v != "NULL").then(|| v.to_owned())
}

fn to_row(cols: &[&str], values: Vec<Option<String>>) -> Option<Row> {
    let id = values.first()?.as_deref()?.parse().ok()?;
    let values = cols
        .iter()
        .skip(1)
        .map(|c| (*c).to_owned())
        .zip(values.into_iter().skip(1))
        .collect();
    Some(Row { id, values })
}

/// A value holding another column's separator may have swallowed or lost text.
fn has_markers(row: &Row, cols: &[&str]) -> bool {
    row.values
        .values()
        .flatten()
        .any(|v| cols.iter().any(|c| v.contains(&format!(", {c}="))) || v.contains("\nRow: "))
}

fn length_matches(row: &Row, cols: &[&str], lengths: &HashMap<i64, Option<usize>>) -> bool {
    let Some(last) = cols.last() else { return true };
    let have = row.get(last).map(|v| v.chars().count());
    // text "NULL" and SQL NULL print the same; the length tells them apart
    lengths.get(&row.id).is_some_and(|want| *want == have)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_only_on_the_next_row_index() {
        let text = "Row: 0 _id=1, body=a\nRow: 5 fake\nRow: 1 _id=2, body=b\n";
        assert_eq!(
            split_rows(text),
            ["_id=1, body=a\nRow: 5 fake", "_id=2, body=b"]
        );
        assert_eq!(split_rows("No result found.\n"), Vec::<&str>::new());
        assert_eq!(split_rows(""), Vec::<&str>::new());
    }

    #[test]
    fn keeps_a_body_that_ends_with_a_newline() {
        assert_eq!(
            split_rows("Row: 0 _id=1, body=hi\n\n"),
            ["_id=1, body=hi\n"]
        );
    }

    #[test]
    fn parses_known_columns_and_nulls() {
        let cols = ["_id", "address", "body"];
        assert_eq!(
            parse_fields("_id=7, address=NULL, body=a, b", &cols).unwrap(),
            [Some("7".into()), None, Some("a, b".into())]
        );
        assert_eq!(parse_fields("_id=7, body=x", &cols), None);
    }

    #[test]
    fn builds_quoted_commands() {
        let q = Query::new("content://sms", &["address", "body"])
            .filter("type=1")
            .sort("date DESC LIMIT 5");
        assert_eq!(
            q.command(&["_id", "address", "body"], None),
            "content query --uri 'content://sms' --projection '_id:address:body' \
             --where 'type=1' --sort 'date DESC LIMIT 5'"
        );
        assert_eq!(
            q.command(&["body"], Some(9)),
            "content query --uri 'content://sms' --projection 'body' --where '_id=9'"
        );
        assert_eq!(q.columns(), ["_id", "address", "body"]);
    }
}
