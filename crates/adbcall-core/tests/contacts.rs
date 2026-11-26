//! Contacts against a fake phone that copies the SIM provider quirks of Samsung and stock
//! Android, and the contacts provider. All data is synthetic.

// the fake is one big command dispatcher with tuple rows, kept flat to stay readable as a spec
#![allow(clippy::too_many_lines, clippy::type_complexity)]

mod common;

use std::fmt::Write as _;
use std::future::Future;
use std::sync::Mutex;

use adbcall_adb::ShellOutput;
use adbcall_core::contacts::{Contact, ContactSource, Store};
use adbcall_core::{Error, Phone, Result, Shell};
use common::{out, sh_words};

#[derive(Debug, Clone)]
struct Data {
    id: i64,
    raw: i64,
    mime: String,
    data1: String,
}

#[derive(Debug)]
struct FakeContacts {
    samsung: bool,
    /// Every SIM write silently does nothing (Samsung "pending update" state).
    stuck: bool,
    /// (`adn_index`, name, number); empty name and number = free record
    sim: Mutex<Vec<(u32, String, String)>>,
    /// (raw id, account type, sourceid)
    raw: Mutex<Vec<(i64, Option<String>, Option<String>)>>,
    data: Mutex<Vec<Data>>,
}

impl FakeContacts {
    fn new(samsung: bool) -> Self {
        let fake = Self {
            samsung,
            stuck: false,
            sim: Mutex::new(vec![
                (1, "Ali Test".into(), "09131234567".into()),
                (2, "Ali Test".into(), "09131234567".into()), // same contact stored twice
                (3, String::new(), String::new()),
                (4, String::new(), String::new()),
            ]),
            raw: Mutex::new(vec![
                (10, None, None),
                (11, Some("com.whatsapp".into()), None),
                (12, None, None),
                (13, Some("vnd.sec.contact.sim".into()), None),
            ]),
            data: Mutex::new(Vec::new()),
        };
        {
            let mut d = fake.data.lock().unwrap();
            let mut add = |raw, mime: &str, v: &str| {
                let id = i64::try_from(d.len()).unwrap() + 100;
                d.push(Data {
                    id,
                    raw,
                    mime: format!("vnd.android.cursor.item/{mime}"),
                    data1: v.into(),
                });
            };
            add(10, "name", "Bo Local");
            add(10, "phone_v2", "+15550100");
            add(11, "name", "Wa Friend");
            add(11, "phone_v2", "+15550101");
            add(12, "name", "Multi, data1=Num");
            add(12, "phone_v2", "+15550102");
            add(12, "phone_v2", "+15550103");
            add(13, "name", "Ali Test");
            add(13, "phone_v2", "09131234567");
        }
        fake
    }

    fn answer(&self, command: &str) -> ShellOutput {
        if command == "getprop" {
            let maker = if self.samsung { "samsung" } else { "google" };
            return out(&format!(
                "[ro.build.version.release]: [13]\n[ro.build.version.sdk]: [33]\n[ro.product.manufacturer]: [{maker}]\n[ro.product.model]: [TEST]\n"
            ));
        }
        let w = sh_words(command);
        assert_eq!(
            (w[0].as_str(), w[2].as_str()),
            ("content", "--uri"),
            "{command}"
        );
        let (verb, uri) = (w[1].as_str(), w[3].as_str());
        let arg = |flag: &str| w.iter().position(|x| x == flag).map(|i| w[i + 1].clone());
        let binds: Vec<(String, Option<String>)> = w
            .windows(2)
            .filter(|p| p[0] == "--bind")
            .map(|p| {
                let mut it = p[1].splitn(3, ':');
                let (col, kind, val) = (
                    it.next().unwrap(),
                    it.next().unwrap(),
                    it.next().unwrap_or(""),
                );
                (col.to_owned(), (kind != "n").then(|| val.to_owned()))
            })
            .collect();
        let b = |col: &str| {
            binds
                .iter()
                .find(|(c, _)| c == col)
                .and_then(|(_, v)| v.clone())
        };
        match (verb, uri) {
            ("query", "content://icc/adn") => out(&self.render_sim()),
            ("insert", "content://icc/adn") => {
                if !self.stuck {
                    let mut sim = self.sim.lock().unwrap();
                    if let Some(free) = sim.iter_mut().find(|r| r.1.is_empty() && r.2.is_empty()) {
                        free.1 = b("tag").unwrap();
                        free.2 = b("number").unwrap();
                    }
                }
                out("")
            }
            ("update", "content://icc/adn") => {
                // stock Android finds the record by tag + number; Samsung ignores this path
                if !self.samsung && !self.stuck {
                    let mut sim = self.sim.lock().unwrap();
                    if let Some(r) = sim.iter_mut().find(|r| {
                        Some(&r.1) == b("tag").as_ref() && Some(&r.2) == b("number").as_ref()
                    }) {
                        r.1 = b("newTag").unwrap();
                        r.2 = b("newNumber").unwrap();
                    }
                }
                out("")
            }
            ("update", "content://icc/adn/from_contacts") => {
                assert!(self.samsung, "only Samsung has from_contacts");
                if !self.stuck {
                    let index: u32 = b("adn_index").unwrap().parse().unwrap();
                    let mut sim = self.sim.lock().unwrap();
                    let r = sim.iter_mut().find(|r| r.0 == index).unwrap();
                    r.1 = b("newTag").unwrap();
                    r.2 = b("newNumber").unwrap();
                }
                out("")
            }
            ("delete", "content://icc/adn") => {
                if !self.samsung && !self.stuck {
                    let f = arg("--where").unwrap();
                    let (tag, number) = f.split_once(" AND ").unwrap();
                    let unq =
                        |s: &str, k: &str| s.strip_prefix(k).unwrap().trim_matches('\'').to_owned();
                    let (tag, number) = (unq(tag, "tag="), unq(number, "number="));
                    let mut sim = self.sim.lock().unwrap();
                    if let Some(r) = sim.iter_mut().find(|r| r.1 == tag && r.2 == number) {
                        r.1.clear();
                        r.2.clear();
                    }
                }
                out("")
            }
            ("delete", "content://icc/adn/from_contacts") => {
                if !self.stuck {
                    let f = arg("--where").unwrap();
                    let index: u32 = f.rsplit("adn_index=").next().unwrap().parse().unwrap();
                    let mut sim = self.sim.lock().unwrap();
                    let r = sim.iter_mut().find(|r| r.0 == index).unwrap();
                    r.1.clear();
                    r.2.clear();
                }
                out("")
            }
            ("query", "content://com.android.contacts/data/phones") => {
                out(&self.render_phones(&arg("--projection").unwrap(), arg("--where").as_deref()))
            }
            ("query", "content://com.android.contacts/raw_contacts") => {
                let f = arg("--where").unwrap();
                let raw = self.raw.lock().unwrap();
                let hit: Vec<_> = raw
                    .iter()
                    .filter(|r| match f.strip_prefix("sourceid='") {
                        Some(m) => r.2.as_deref() == m.strip_suffix('\''),
                        None => r.0 == f.strip_prefix("_id=").unwrap().parse::<i64>().unwrap(),
                    })
                    .collect();
                let mut text = String::new();
                for (i, r) in hit.iter().enumerate() {
                    let cols: Vec<String> = arg("--projection")
                        .unwrap()
                        .split(':')
                        .map(|c| match c {
                            "_id" => format!("_id={}", r.0),
                            "sourceid" => {
                                format!("sourceid={}", r.2.clone().unwrap_or("NULL".into()))
                            }
                            other => panic!("raw_contacts has no {other}"),
                        })
                        .collect();
                    writeln!(text, "Row: {i} {}", cols.join(", ")).unwrap();
                }
                out(if text.is_empty() {
                    "No result found.\n"
                } else {
                    &text
                })
            }
            ("insert", "content://com.android.contacts/raw_contacts") => {
                let mut raw = self.raw.lock().unwrap();
                let id = raw.iter().map(|r| r.0).max().unwrap() + 1;
                raw.push((id, b("account_type"), b("sourceid")));
                out("")
            }
            ("insert", "content://com.android.contacts/data") => {
                let mut d = self.data.lock().unwrap();
                let id = d.iter().map(|x| x.id).max().unwrap() + 1;
                d.push(Data {
                    id,
                    raw: b("raw_contact_id").unwrap().parse().unwrap(),
                    mime: b("mimetype").unwrap(),
                    data1: b("data1").unwrap(),
                });
                out("")
            }
            ("update", "content://com.android.contacts/data") => {
                let f = arg("--where").unwrap();
                let mut d = self.data.lock().unwrap();
                for row in d.iter_mut() {
                    let hit = if let Some(id) = f.strip_prefix("_id=") {
                        row.id == id.parse::<i64>().unwrap()
                    } else {
                        let (raw, mime) = f.split_once(" AND mimetype=").unwrap();
                        row.raw
                            == raw
                                .strip_prefix("raw_contact_id=")
                                .unwrap()
                                .parse::<i64>()
                                .unwrap()
                            && row.mime == mime.trim_matches('\'')
                    };
                    if hit {
                        row.data1 = b("data1").unwrap();
                    }
                }
                out("")
            }
            (
                "delete",
                "content://com.android.contacts/raw_contacts?caller_is_syncadapter=true",
            ) => {
                let id: i64 = arg("--where")
                    .unwrap()
                    .strip_prefix("_id=")
                    .unwrap()
                    .parse()
                    .unwrap();
                self.raw.lock().unwrap().retain(|r| r.0 != id);
                self.data.lock().unwrap().retain(|d| d.raw != id);
                out("")
            }
            other => panic!("fake contacts got {other:?}: {command}"),
        }
    }

    fn render_sim(&self) -> String {
        let mut text = String::new();
        for (i, (index, name, number)) in self.sim.lock().unwrap().iter().enumerate() {
            if self.samsung {
                writeln!(text, "Row: {i} name={name}, number={number}, emails=,, anrs=::::, _id={i}, anr_number=NULL, anrA_number=NULL, anrB_number=NULL, anrC_number=NULL, adn_index={index}").unwrap();
            } else if !name.is_empty() || !number.is_empty() {
                writeln!(
                    text,
                    "Row: {i} name={name}, number={number}, emails=NULL, _id={i}"
                )
                .unwrap();
            }
        }
        if text.is_empty() {
            "No result found.\n".into()
        } else {
            text
        }
    }

    fn render_phones(&self, projection: &str, filter: Option<&str>) -> String {
        let raw = self.raw.lock().unwrap();
        let data = self.data.lock().unwrap();
        let mut text = String::new();
        let rows = data
            .iter()
            .filter(|d| d.mime.ends_with("/phone_v2"))
            .filter(|d| {
                filter
                    .is_none_or(|f| d.id == f.strip_prefix("_id=").unwrap().parse::<i64>().unwrap())
            });
        for (i, d) in rows.enumerate() {
            let acct = raw.iter().find(|r| r.0 == d.raw).and_then(|r| r.1.clone());
            let name = data
                .iter()
                .find(|n| n.raw == d.raw && n.mime.ends_with("/name"))
                .map(|n| n.data1.clone());
            let cols: Vec<String> = projection
                .split(':')
                .map(|c| {
                    let v = match c {
                        "_id" => Some(d.id.to_string()),
                        "raw_contact_id" => Some(d.raw.to_string()),
                        "account_type" => acct.clone(),
                        "display_name" => name.clone(),
                        "data1" => Some(d.data1.clone()),
                        other => panic!("data/phones has no {other}"),
                    };
                    format!("{c}={}", v.unwrap_or("NULL".into()))
                })
                .collect();
            writeln!(text, "Row: {i} {}", cols.join(", ")).unwrap();
        }
        if text.is_empty() {
            "No result found.\n".into()
        } else {
            text
        }
    }
}

impl Shell for FakeContacts {
    fn run(&self, command: &str) -> impl Future<Output = Result<ShellOutput>> + Send {
        std::future::ready(Ok(self.answer(command)))
    }
}

async fn phone(samsung: bool) -> Phone<FakeContacts> {
    Phone::connect(FakeContacts::new(samsung)).await.unwrap()
}

fn find<'a>(all: &'a [Contact], name: &str) -> Vec<&'a Contact> {
    all.iter().filter(|c| c.name == name).collect()
}

#[tokio::test]
async fn lists_all_sources_without_the_samsung_sim_mirror() {
    let all = phone(true).await.contacts().await.unwrap();
    let ali = find(&all, "Ali Test");
    assert_eq!(ali.len(), 2, "both SIM records, mirror skipped");
    assert!(
        ali.iter()
            .all(|c| matches!(c.source, ContactSource::Sim { index: Some(_) }))
    );
    assert!(matches!(
        find(&all, "Bo Local")[0].source,
        ContactSource::Phone { raw_id: 10, .. }
    ));
    assert!(
        matches!(&find(&all, "Wa Friend")[0].source, ContactSource::App { account_type, .. } if account_type == "com.whatsapp")
    );
    let multi = find(&all, "Multi, data1=Num");
    assert_eq!(multi.len(), 2, "one entry per number, hostile name intact");
    assert!(multi.iter().all(|c| c.numbers_in_contact == 2));
}

#[tokio::test]
async fn samsung_sim_crud_by_record_index() {
    let p = phone(true).await;
    let added = p
        .add_contact(Store::Sim, "New One", "+15550110")
        .await
        .unwrap();
    assert_eq!(added.source, ContactSource::Sim { index: Some(3) });
    let edited = p
        .edit_contact(&added, "New Two", "+15550111")
        .await
        .unwrap();
    assert_eq!(
        (edited.name.as_str(), &edited.source),
        ("New Two", &added.source)
    );
    p.delete_contact(&edited).await.unwrap();
    assert_eq!(
        find(&p.contacts().await.unwrap(), "New Two"),
        Vec::<&Contact>::new()
    );
}

#[tokio::test]
async fn deleting_one_of_two_identical_sim_records_keeps_the_other() {
    let p = phone(true).await;
    let all = p.contacts().await.unwrap();
    p.delete_contact(find(&all, "Ali Test")[1]).await.unwrap();
    let left = p.contacts().await.unwrap();
    assert_eq!(find(&left, "Ali Test").len(), 1);
    assert_eq!(
        find(&left, "Ali Test")[0].source,
        ContactSource::Sim { index: Some(1) }
    );
}

#[tokio::test]
async fn stock_android_sim_crud_by_name_and_number() {
    let p = phone(false).await;
    let added = p
        .add_contact(Store::Sim, "Stock", "+15550120")
        .await
        .unwrap();
    assert_eq!(added.source, ContactSource::Sim { index: None });
    let edited = p
        .edit_contact(&added, "Stock 2", "+15550121")
        .await
        .unwrap();
    p.delete_contact(&edited).await.unwrap();
    assert_eq!(
        find(&p.contacts().await.unwrap(), "Stock 2"),
        Vec::<&Contact>::new()
    );
}

#[tokio::test]
async fn a_stuck_sim_is_reported_not_hidden() {
    let mut fake = FakeContacts::new(true);
    fake.stuck = true;
    let p = Phone::connect(fake).await.unwrap();
    assert!(matches!(
        p.add_contact(Store::Sim, "X", "+15550130").await,
        Err(Error::Rejected(_))
    ));
    let ali = p
        .contacts()
        .await
        .unwrap()
        .into_iter()
        .find(|c| c.name == "Ali Test")
        .unwrap();
    assert!(matches!(
        p.edit_contact(&ali, "Y", "+1").await,
        Err(Error::Rejected(_))
    ));
    match p.delete_contact(&ali).await {
        Err(Error::Rejected(msg)) => assert!(msg.contains("restart the phone"), "{msg}"),
        other => panic!("expected Rejected, got {other:?}"),
    }
}

#[tokio::test]
async fn phone_storage_crud() {
    let p = phone(true).await;
    let added = p
        .add_contact(Store::Phone, "Fresh", "+15550140")
        .await
        .unwrap();
    let ContactSource::Phone { raw_id, .. } = added.source else {
        panic!("{added:?}")
    };
    assert_eq!(raw_id, 14);
    let edited = p
        .edit_contact(&added, "Fresher", "+15550141")
        .await
        .unwrap();
    assert_eq!(
        (edited.name.as_str(), edited.number.as_str()),
        ("Fresher", "+15550141")
    );
    p.delete_contact(&edited).await.unwrap();
    assert_eq!(
        find(&p.contacts().await.unwrap(), "Fresher"),
        Vec::<&Contact>::new()
    );
}

#[tokio::test]
async fn refuses_edits_that_could_lose_data_or_belong_to_apps() {
    let p = phone(true).await;
    let all = p.contacts().await.unwrap();
    let multi = find(&all, "Multi, data1=Num")[0];
    assert!(matches!(
        p.edit_contact(multi, "M", "+1").await,
        Err(Error::Unsupported(_))
    ));
    assert!(matches!(
        p.delete_contact(multi).await,
        Err(Error::Unsupported(_))
    ));
    let wa = find(&all, "Wa Friend")[0];
    assert!(matches!(
        p.delete_contact(wa).await,
        Err(Error::Unsupported(_))
    ));
    assert!(matches!(
        p.add_contact(Store::Sim, "Tom AND Jerry", "+1").await,
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        p.add_contact(Store::Phone, "Ok", "not a number").await,
        Err(Error::Invalid(_))
    ));
    assert_eq!(p.contacts().await.unwrap(), all, "nothing changed");
}
