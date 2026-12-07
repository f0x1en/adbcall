//! Contacts on the SIM, in phone storage, and synced by apps.
//!
//! One contact is one name and one number. A phone-storage contact with several numbers is
//! listed once per number and cannot be edited or deleted here, so no number is ever lost.
//! Every write is verified by reading back, because Samsung's SIM provider reports success
//! even when it wrote nothing.

use std::collections::HashMap;

use crate::content::{Query, fetch, parse_fields, split_rows};
use crate::phone::{Phone, run_ok};
use crate::{Error, Result, Shell, sh_quote};

const CONTACTS: &str = "content://com.android.contacts";
const SIM: &str = "content://icc/adn";
/// Samsung's SIM write path, used by its Contacts app; addresses records by `adn_index`.
const SIM_SAMSUNG: &str = "content://icc/adn/from_contacts";
/// Samsung keeps a mirror of SIM contacts in the contacts provider; the SIM itself is the source.
const SAMSUNG_SIM_MIRROR: &str = "vnd.sec.contact.sim";
/// Account types that mean "phone storage, no sync account".
const LOCAL_ACCOUNTS: [&str; 2] = ["NULL", "vnd.sec.contact.phone"];
/// Columns of `icc/adn` rows, which ignore `--projection`.
const SIM_COLUMNS_SAMSUNG: [&str; 10] = [
    "name",
    "number",
    "emails",
    "anrs",
    "_id",
    "anr_number",
    "anrA_number",
    "anrB_number",
    "anrC_number",
    "adn_index",
];
const SIM_COLUMNS_AOSP: [&str; 4] = ["name", "number", "emails", "_id"];
const SIM_REFUSED: &str = "the SIM refused the write (restart the phone if this keeps failing)";

/// Where a contact lives.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(rename_all = "snake_case")
)]
pub enum ContactSource {
    /// On the SIM card. `index` is the record number on Samsung phones.
    Sim {
        /// Record number (`adn_index`), when the phone reports it.
        index: Option<u32>,
    },
    /// In phone storage, not synced by any account.
    Phone {
        /// Raw contact id.
        raw_id: i64,
        /// Id of the phone-number data row.
        data_id: i64,
    },
    /// Synced by an app or account (Google, `WhatsApp`, ...); read-only here.
    App {
        /// Account type, e.g. `com.google`.
        account_type: String,
        /// Raw contact id.
        raw_id: i64,
    },
}

/// Where to create a contact.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(rename_all = "snake_case")
)]
pub enum Store {
    /// The SIM card of the default slot.
    Sim,
    /// Phone storage.
    Phone,
}

/// One name and one number.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(rename_all = "snake_case")
)]
pub struct Contact {
    /// Where it lives.
    pub source: ContactSource,
    /// Display name.
    pub name: String,
    /// The number as stored.
    pub number: String,
    /// How many numbers the underlying contact has (always 1 on the SIM).
    pub numbers_in_contact: usize,
}

/// SIM records from `content query --uri content://icc/adn`, Samsung or stock column layout.
pub(crate) fn parse_sim(text: &str) -> Vec<Contact> {
    split_rows(text)
        .into_iter()
        .filter_map(|row| {
            let (name, number, index) = if let Some(v) = parse_fields(row, &SIM_COLUMNS_SAMSUNG) {
                let index = v[9].as_deref().and_then(|i| i.parse().ok());
                (v[0].clone(), v[1].clone(), index)
            } else {
                let v = parse_fields(row, &SIM_COLUMNS_AOSP)?;
                (v[0].clone(), v[1].clone(), None)
            };
            let number = number.filter(|n| !n.is_empty())?;
            Some(Contact {
                source: ContactSource::Sim { index },
                name: name.unwrap_or_default(),
                number,
                numbers_in_contact: 1,
            })
        })
        .collect()
}

fn check_name(name: &str) -> Result<()> {
    if name.trim().is_empty() {
        return Err(Error::Invalid("a contact needs a name".into()));
    }
    // the SIM provider splits its where clause on " AND "
    if name.contains(" AND ") {
        return Err(Error::Invalid(format!(
            "a name may not contain \" AND \": {name:?}"
        )));
    }
    Ok(())
}

fn check_number(number: &str) -> Result<()> {
    if number.is_empty()
        || !number
            .chars()
            .all(|c| c.is_ascii_digit() || "+*#,;".contains(c))
    {
        return Err(Error::Invalid(format!("not a phone number: {number:?}")));
    }
    Ok(())
}

fn bind(col: &str, kind: char, value: &str) -> String {
    format!("--bind {}", sh_quote(&format!("{col}:{kind}:{value}")))
}

impl<S: Shell> Phone<S> {
    fn samsung(&self) -> bool {
        self.info().manufacturer == "samsung"
    }

    /// All contacts: SIM, phone storage and app-synced, one entry per number.
    ///
    /// # Errors
    /// [`Error::Provider`] if the phone refuses access, [`Error::Adb`] if unreachable.
    pub async fn contacts(&self) -> Result<Vec<Contact>> {
        let mut all = self.sim_contacts().await?;
        let q = Query::new(
            &format!("{CONTACTS}/data/phones"),
            &["raw_contact_id", "account_type", "display_name", "data1"],
        );
        let rows = fetch(self.shell(), &q).await?;
        let mut per_raw: HashMap<i64, usize> = HashMap::new();
        let mut parsed = Vec::new();
        for row in &rows {
            let account = row.get("account_type").unwrap_or("NULL");
            if account == SAMSUNG_SIM_MIRROR {
                continue;
            }
            let raw_id: i64 = row
                .get("raw_contact_id")
                .and_then(|v| v.parse().ok())
                .ok_or_else(|| {
                    Error::Parse(format!("phone number row {} has no raw contact", row.id))
                })?;
            *per_raw.entry(raw_id).or_default() += 1;
            let source = if LOCAL_ACCOUNTS.contains(&account) {
                ContactSource::Phone {
                    raw_id,
                    data_id: row.id,
                }
            } else {
                ContactSource::App {
                    account_type: account.to_owned(),
                    raw_id,
                }
            };
            parsed.push((raw_id, source, row.get("display_name"), row.get("data1")));
        }
        for (raw_id, source, name, number) in parsed {
            all.push(Contact {
                source,
                name: name.unwrap_or_default().to_owned(),
                number: number.unwrap_or_default().to_owned(),
                numbers_in_contact: per_raw[&raw_id],
            });
        }
        Ok(all)
    }

    async fn sim_contacts(&self) -> Result<Vec<Contact>> {
        Ok(parse_sim(
            &run_ok(
                self.shell(),
                &format!("content query --uri {}", sh_quote(SIM)),
            )
            .await?,
        ))
    }

    /// Create a contact on the SIM or in phone storage and return it as stored.
    ///
    /// # Errors
    /// [`Error::Invalid`] for an empty or unusable name or number, [`Error::Rejected`] if the
    /// phone did not store it.
    pub async fn add_contact(&self, store: Store, name: &str, number: &str) -> Result<Contact> {
        check_name(name)?;
        check_number(number)?;
        match store {
            Store::Sim => {
                let before = self.sim_contacts().await?;
                let count = |list: &[Contact]| {
                    list.iter()
                        .filter(|c| c.name == name && c.number == number)
                        .count()
                };
                run_ok(
                    self.shell(),
                    &format!(
                        "content insert --uri {} {} {}",
                        sh_quote(SIM),
                        bind("tag", 's', name),
                        bind("number", 's', number)
                    ),
                )
                .await?;
                let after = self.sim_contacts().await?;
                if count(&after) <= count(&before) {
                    return Err(Error::Rejected(SIM_REFUSED.into()));
                }
                Ok(after
                    .into_iter()
                    .rfind(|c| c.name == name && c.number == number)
                    .unwrap_or_else(|| unreachable!("counted above")))
            }
            Store::Phone => self.add_phone_contact(name, &[number]).await,
        }
    }

    /// Add a contact with one or more numbers to phone storage; returns its first number.
    ///
    /// # Errors
    /// [`Error::Invalid`] for an empty name, no number or an unusable number,
    /// [`Error::Rejected`] if the phone did not store it.
    pub async fn add_phone_contact(&self, name: &str, numbers: &[&str]) -> Result<Contact> {
        check_name(name)?;
        if numbers.is_empty() {
            return Err(Error::Invalid("no number".into()));
        }
        for n in numbers {
            check_number(n)?;
        }
        // a unique marker finds the new raw contact exactly, without guessing "the newest"
        let marker = format!(
            "adbcall-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        );
        let raw = format!("{CONTACTS}/raw_contacts");
        // no account = phone storage; Android 9's `content` has no null type, and the
        // columns are NULL by default there
        let account = if self.info().sdk < 29 {
            String::new()
        } else {
            format!(
                " {} {}",
                bind("account_type", 'n', ""),
                bind("account_name", 'n', "")
            )
        };
        run_ok(
            self.shell(),
            &format!(
                "content insert --uri {}{account} {}",
                sh_quote(&raw),
                bind("sourceid", 's', &marker)
            ),
        )
        .await?;
        let rows = fetch(
            self.shell(),
            &Query::new(&raw, &["sourceid"]).filter(&format!("sourceid='{marker}'")),
        )
        .await?;
        let raw_id = rows
            .first()
            .ok_or_else(|| Error::Rejected("the phone did not create the contact".into()))?
            .id;
        let data = format!("{CONTACTS}/data");
        let rows = std::iter::once(("name", name, String::new())).chain(
            numbers
                .iter()
                .map(|n| ("phone_v2", *n, format!(" {}", bind("data2", 'i', "2")))), // data2=2: mobile
        );
        for (mime, value, extra) in rows {
            run_ok(
                self.shell(),
                &format!(
                    "content insert --uri {} {} {} {}{extra}",
                    sh_quote(&data),
                    bind("raw_contact_id", 'i', &raw_id.to_string()),
                    bind("mimetype", 's', &format!("vnd.android.cursor.item/{mime}")),
                    bind("data1", 's', value)
                ),
            )
            .await?;
        }
        self.contacts()
            .await?
            .into_iter()
            .find(|c| matches!(c.source, ContactSource::Phone { raw_id: r, .. } if r == raw_id))
            .ok_or_else(|| Error::Rejected("the new contact did not appear".into()))
    }

    /// Change the name and number of `contact`; returns it as stored now.
    ///
    /// # Errors
    /// [`Error::Unsupported`] for app-synced contacts and contacts with several numbers,
    /// [`Error::Invalid`] for unusable input, [`Error::Rejected`] if the phone did not apply it.
    pub async fn edit_contact(
        &self,
        contact: &Contact,
        name: &str,
        number: &str,
    ) -> Result<Contact> {
        check_name(name)?;
        check_number(number)?;
        match &contact.source {
            ContactSource::Sim { index } => {
                let mut binds = [
                    bind("tag", 's', &contact.name),
                    bind("number", 's', &contact.number),
                    bind("newTag", 's', name),
                    bind("newNumber", 's', number),
                ]
                .join(" ");
                let uri = match (self.samsung(), index) {
                    (true, Some(i)) => {
                        binds.push(' ');
                        binds.push_str(&bind("adn_index", 'i', &i.to_string()));
                        SIM_SAMSUNG
                    }
                    _ => SIM, // AOSP IccProvider path (not verified on a real phone)
                };
                run_ok(
                    self.shell(),
                    &format!("content update --uri {} {binds}", sh_quote(uri)),
                )
                .await?;
                self.sim_contacts()
                    .await?
                    .into_iter()
                    .find(|c| {
                        c.name == name
                            && c.number == number
                            && (index.is_none() || c.source == contact.source)
                    })
                    .ok_or_else(|| Error::Rejected(SIM_REFUSED.into()))
            }
            ContactSource::Phone { raw_id, data_id } => {
                if contact.numbers_in_contact > 1 {
                    return Err(Error::Unsupported(format!(
                        "{} has {} numbers; edit it on the phone",
                        contact.name, contact.numbers_in_contact
                    )));
                }
                let data = sh_quote(&format!("{CONTACTS}/data"));
                // clear the split name parts, or the provider keeps showing the old name;
                // Android 9 has no null type, and the provider treats "" as empty too
                let null = if self.info().sdk < 29 { 's' } else { 'n' };
                let clear: Vec<String> = (2..=6)
                    .map(|i| bind(&format!("data{i}"), null, ""))
                    .collect();
                run_ok(
                    self.shell(),
                    &format!(
                        "content update --uri {data} {} {} --where {}",
                        bind("data1", 's', name),
                        clear.join(" "),
                        sh_quote(&format!(
                            "raw_contact_id={raw_id} AND mimetype='vnd.android.cursor.item/name'"
                        ))
                    ),
                )
                .await?;
                run_ok(
                    self.shell(),
                    &format!(
                        "content update --uri {data} {} --where {}",
                        bind("data1", 's', number),
                        sh_quote(&format!("_id={data_id}"))
                    ),
                )
                .await?;
                self.contacts()
                    .await?
                    .into_iter()
                    .find(|c| c.source == contact.source && c.name == name && c.number == number)
                    .ok_or_else(|| Error::Rejected("the phone did not apply the change".into()))
            }
            ContactSource::App { account_type, .. } => Err(Error::Unsupported(format!(
                "{} is synced by {account_type}; edit it there",
                contact.name
            ))),
        }
    }

    /// Delete `contact`.
    ///
    /// # Errors
    /// As [`Phone::edit_contact`].
    pub async fn delete_contact(&self, contact: &Contact) -> Result<()> {
        match &contact.source {
            ContactSource::Sim { index } => {
                let before = self.sim_contacts().await?;
                let (uri, filter) = match (self.samsung(), index) {
                    (true, Some(i)) => (
                        SIM_SAMSUNG,
                        format!(
                            "tag={} AND number={} AND adn_index={i}",
                            contact.name, contact.number
                        ),
                    ),
                    // AOSP IccProvider path (not verified on a real phone)
                    _ => (
                        SIM,
                        format!("tag='{}' AND number='{}'", contact.name, contact.number),
                    ),
                };
                check_name(&contact.name)?;
                run_ok(
                    self.shell(),
                    &format!(
                        "content delete --uri {} --where {}",
                        sh_quote(uri),
                        sh_quote(&filter)
                    ),
                )
                .await?;
                let after = self.sim_contacts().await?;
                let gone = if index.is_some() {
                    !after.iter().any(|c| c.source == contact.source)
                } else {
                    let n = |l: &[Contact]| {
                        l.iter()
                            .filter(|c| c.name == contact.name && c.number == contact.number)
                            .count()
                    };
                    n(&after) < n(&before)
                };
                if gone {
                    Ok(())
                } else {
                    Err(Error::Rejected(SIM_REFUSED.into()))
                }
            }
            // the whole contact goes, with all its numbers
            ContactSource::Phone { raw_id, .. } => {
                run_ok(
                    self.shell(),
                    &format!(
                        "content delete --uri {} --where {}",
                        sh_quote(&format!(
                            "{CONTACTS}/raw_contacts?caller_is_syncadapter=true"
                        )),
                        sh_quote(&format!("_id={raw_id}"))
                    ),
                )
                .await?;
                if self.contacts().await?.iter().any(
                    |c| matches!(c.source, ContactSource::Phone { raw_id: r, .. } if r == *raw_id),
                ) {
                    return Err(Error::Rejected(
                        "the phone did not delete the contact".into(),
                    ));
                }
                Ok(())
            }
            ContactSource::App { account_type, .. } => Err(Error::Unsupported(format!(
                "{} is synced by {account_type}; delete it there",
                contact.name
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_samsung_and_stock_sim_rows() {
        let samsung = "Row: 0 name=Ali Test, number=09131234567, emails=,, anrs=::::, _id=0, anr_number=NULL, anrA_number=NULL, anrB_number=NULL, anrC_number=NULL, adn_index=11\n\
                       Row: 1 name=Empty, number=, emails=,, anrs=::::, _id=1, anr_number=NULL, anrA_number=NULL, anrB_number=NULL, anrC_number=NULL, adn_index=12\n";
        let c = parse_sim(samsung);
        assert_eq!(c.len(), 1, "records without a number are empty slots");
        assert_eq!(c[0].name, "Ali Test");
        assert_eq!(c[0].source, ContactSource::Sim { index: Some(11) });
        let stock = "Row: 0 name=Bo, number=+15550100, emails=NULL, _id=0\n";
        assert_eq!(
            parse_sim(stock)[0].source,
            ContactSource::Sim { index: None }
        );
        assert_eq!(parse_sim("No result found.\n"), Vec::new());
    }

    #[test]
    fn validates_names_and_numbers() {
        assert!(check_name("Ali").is_ok());
        assert!(matches!(check_name("  "), Err(Error::Invalid(_))));
        assert!(matches!(
            check_name("Tom AND Jerry"),
            Err(Error::Invalid(_))
        ));
        assert!(check_number("+98913*1#").is_ok());
        assert!(matches!(check_number("12 34"), Err(Error::Invalid(_))));
        assert!(matches!(check_number(""), Err(Error::Invalid(_))));
    }
}
