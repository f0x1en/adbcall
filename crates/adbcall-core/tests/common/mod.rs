//! A fake phone for integration tests. It answers the shell commands adbcall sends with
//! output in the exact format of a Samsung phone on Android 13. All data is synthetic.

#![allow(dead_code)] // each test file uses a different part

use std::fmt::Write as _;
use std::future::Future;
use std::sync::Mutex;

use adbcall_adb::ShellOutput;
use adbcall_core::{Result, Shell};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SmsRow {
    pub id: i64,
    pub thread_id: i64,
    pub address: String,
    pub date: i64,
    pub kind: i64,
    pub read: bool,
    pub sub_id: i32,
    pub error_code: i32,
    pub body: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallRow {
    pub id: i64,
    pub number: String,
    pub date: i64,
    pub duration: i64,
    pub kind: i64,
    pub account: String,
}

/// What the fake radio does with a sent message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Radio {
    /// Marks it sent after this many SMS queries.
    SendsAfter(usize),
    /// Marks it failed with this error code after one query.
    Fails(i32),
    /// Leaves it in the outbox.
    Stuck,
}

#[derive(Debug)]
pub struct FakePhone {
    pub sdk: u32,
    pub sms: Mutex<Vec<SmsRow>>,
    pub commands: Mutex<Vec<String>>,
    pub radio: Radio,
    /// Store sent addresses in E.164 (as some phones do) instead of as given.
    pub store_e164: Option<String>,
    pub isms_reply: String,
    queries: Mutex<usize>,
    pub calls: Mutex<Vec<CallRow>>,
    /// Telecom's default outgoing account; `None` = ask every time.
    pub default_outgoing: Mutex<Option<String>>,
    /// `mCallState` per slot: 0 idle, 1 ringing, 2 off-hook.
    pub call_state: Mutex<[u8; 2]>,
    pub ringing_number: Mutex<String>,
    /// The "Notification List" section `dumpsys notification` prints.
    pub notifications: Mutex<String>,
    /// (tel: URI, default outgoing account at the moment of dialing)
    pub dialed: Mutex<Vec<(String, Option<String>)>>,
    /// A dialed call goes off-hook at once.
    pub connects: bool,
    /// SIM contacts: (`adn_index`, name, number).
    pub sim_contacts: Mutex<Vec<(u32, String, String)>>,
    /// `ro.serialno`; empty = not reported.
    pub serialno: String,
}

pub const OK_PARCEL: &str = "Result: Parcel(00000000    '....')\n";

impl FakePhone {
    pub fn new(sms: Vec<SmsRow>) -> Self {
        Self {
            sdk: 33,
            sms: Mutex::new(sms),
            commands: Mutex::new(Vec::new()),
            radio: Radio::SendsAfter(1),
            store_e164: None,
            isms_reply: OK_PARCEL.into(),
            queries: Mutex::new(0),
            calls: Mutex::new(Vec::new()),
            default_outgoing: Mutex::new(Some("2".into())),
            call_state: Mutex::new([0, 0]),
            ringing_number: Mutex::new(String::new()),
            notifications: Mutex::new("  Notification List:\n".into()),
            dialed: Mutex::new(Vec::new()),
            connects: true,
            sim_contacts: Mutex::new(Vec::new()),
            serialno: String::new(),
        }
    }

    pub fn isms_calls(&self) -> Vec<String> {
        self.commands
            .lock()
            .unwrap()
            .iter()
            .filter(|c| c.starts_with("service call isms"))
            .cloned()
            .collect()
    }

    fn answer(&self, command: &str) -> ShellOutput {
        self.commands.lock().unwrap().push(command.to_owned());
        if command == "getprop" {
            return out(&self.getprop());
        }
        if command.starts_with("dumpsys isub;") {
            return out(&format!(
                "{ISUB}@@adbcall-split@@\n{}@@adbcall-split@@\n{}",
                self.getprop(),
                self.registry()
            ));
        }
        if command == "dumpsys battery" || command.starts_with("dumpsys battery;") {
            let battery = "Current Battery Service state:\n  AC powered: false\n  USB powered: true\n  level: 57\n";
            if command == "dumpsys battery" {
                return out(battery);
            }
            let unread = self
                .sms
                .lock()
                .unwrap()
                .iter()
                .filter(|m| m.kind == 1 && !m.read)
                .count();
            let rows = "Row: 0 _id=1\n".repeat(unread);
            return out(&format!(
                "{battery}@@adbcall-split@@\n{rows}@@adbcall-split@@\norg.fake.messages\n"
            ));
        }
        if command == "dumpsys telephony.registry" {
            return out(&self.registry());
        }
        if command == "dumpsys telecom" {
            let acct = self.default_outgoing.lock().unwrap().clone();
            return out(&match acct {
                Some(a) => format!(
                    "  defaultOutgoing: ComponentInfo{{{SIM_SERVICE}}}, {a}, UserHandle{{0}}[0]\n"
                ),
                None => "  defaultOutgoing: null\n".into(),
            });
        }
        if command.starts_with("telecom set-user-selected-outgoing-phone-account") {
            let w = sh_words(command);
            assert_eq!(w[2], SIM_SERVICE);
            *self.default_outgoing.lock().unwrap() = Some(w[3].clone());
            return out(&format!(
                "Success - ComponentInfo{{{SIM_SERVICE}}}, {}, UserHandle{{0}} set as default outgoing account.\n",
                w[3]
            ));
        }
        if command
            .starts_with("am start -n com.android.server.telecom/.components.UserCallActivity")
        {
            let w = sh_words(command);
            let uri = w[w.iter().position(|x| x == "-d").unwrap() + 1].clone();
            let acct = self.default_outgoing.lock().unwrap().clone();
            self.dialed.lock().unwrap().push((uri, acct));
            if self.connects {
                self.call_state.lock().unwrap()[0] = 2;
            }
            return out("Starting: Intent { act=android.intent.action.CALL }\n");
        }
        if let Some(code) = command.strip_prefix("service call telecom ") {
            let code: u32 = code.split(' ').next().unwrap().parse().unwrap();
            let mut st = self.call_state.lock().unwrap();
            return out(match code {
                35 => {
                    if st[0] == 1 {
                        st[0] = 2;
                    }
                    OK_PARCEL
                }
                34 if st[0] != 0 => {
                    st[0] = 0;
                    "Result: Parcel(00000000 00000001   '........')\n"
                }
                34 => "Result: Parcel(00000000 00000000   '........')\n",
                other => panic!("fake telecom has no code {other}"),
            });
        }
        if command.starts_with("service call isms") {
            return self.isms(command);
        }
        if command.starts_with("content query") {
            return self.content_query(command);
        }
        if command.starts_with("dumpsys notification --noredact") {
            return out(&self.notifications.lock().unwrap());
        }
        panic!("fake phone got an unexpected command: {command}");
    }

    fn getprop(&self) -> String {
        format!(
            "[gsm.network.type]: [LTE,LTE]\n[gsm.sim.state]: [LOADED,LOADED]\n\
             [ro.build.version.release]: [13]\n[ro.build.version.sdk]: [{}]\n\
             [ro.product.manufacturer]: [samsung]\n[ro.product.model]: [SM-TEST1]\n\
             [ro.serialno]: [{}]\n",
            self.sdk, self.serialno
        )
    }

    fn isms(&self, command: &str) -> ShellOutput {
        if self.isms_reply != OK_PARCEL {
            return out(&self.isms_reply);
        }
        let words = sh_words(command);
        // destination is the s16 after the package (and after the attribution tag on SDK 30+)
        let s16: Vec<&String> = words
            .windows(2)
            .filter(|w| w[0] == "s16")
            .map(|w| &w[1])
            .collect();
        let to = s16[1].clone();
        let body: String = s16[2..].iter().map(|s| s.as_str()).collect();
        let sub_id = words[5].parse().unwrap(); // service call isms <code> i32 <sub_id>
        let mut sms = self.sms.lock().unwrap();
        let id = sms.iter().map(|r| r.id).max().unwrap_or(0) + 1;
        // the phone files a message under the conversation with that number
        let thread_id = sms
            .iter()
            .find(|r| r.address == to)
            .map_or(900, |r| r.thread_id);
        sms.push(SmsRow {
            id,
            thread_id,
            address: self.store_e164.clone().unwrap_or(to),
            // now, like the phone; tests only compare ids
            date: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX)),
            kind: 4,
            read: true,
            sub_id,
            error_code: -1,
            body,
        });
        out(OK_PARCEL)
    }

    fn tick_radio(&self) {
        let mut n = self.queries.lock().unwrap();
        *n += 1;
        let mut sms = self.sms.lock().unwrap();
        for row in sms.iter_mut().filter(|r| r.kind == 4) {
            match self.radio {
                Radio::SendsAfter(k) if *n >= k => row.kind = 2,
                Radio::Fails(code) => {
                    row.kind = 5;
                    row.error_code = code;
                }
                _ => {}
            }
        }
    }

    fn content_query(&self, command: &str) -> ShellOutput {
        let words = sh_words(command);
        let arg = |flag: &str| {
            words
                .iter()
                .position(|w| w == flag)
                .map(|i| words[i + 1].clone())
        };
        if arg("--uri").as_deref() == Some("content://icc/adn") {
            let mut text = String::new();
            for (i, (index, name, number)) in self.sim_contacts.lock().unwrap().iter().enumerate() {
                writeln!(text, "Row: {i} name={name}, number={number}, emails=,, anrs=::::, _id={i}, anr_number=NULL, anrA_number=NULL, anrB_number=NULL, anrC_number=NULL, adn_index={index}").unwrap();
            }
            return out(if text.is_empty() {
                "No result found.\n"
            } else {
                &text
            });
        }
        if arg("--uri").as_deref() == Some("content://com.android.contacts/data/phones") {
            return out("No result found.\n");
        }
        if arg("--uri").as_deref() == Some("content://call_log/calls") {
            return self.call_log(
                &arg("--projection").unwrap(),
                arg("--where").as_deref(),
                &arg("--sort").unwrap_or_default(),
            );
        }
        assert_eq!(arg("--uri").as_deref(), Some("content://sms"));
        let projection = arg("--projection").unwrap();
        let filter = arg("--where");
        let sort = arg("--sort").unwrap_or_default();
        if filter.as_deref().is_some_and(|f| f.contains("type IN")) {
            self.tick_radio();
        }
        let mut rows: Vec<SmsRow> = self
            .sms
            .lock()
            .unwrap()
            .iter()
            .filter(|r| matches(r, filter.as_deref()))
            .cloned()
            .collect();
        if sort.starts_with("_id ASC") {
            rows.sort_by_key(|r| r.id);
        } else if sort.starts_with("_id DESC") {
            rows.sort_by_key(|r| -r.id);
        } else {
            rows.sort_by_key(|r| -r.date);
        }
        if let Some(n) = sort.split("LIMIT ").nth(1) {
            rows.truncate(n.trim().parse().unwrap());
        }
        let mut text = String::new();
        for (i, r) in rows.iter().enumerate() {
            let fields: Vec<String> = projection
                .split(':')
                .map(|col| {
                    let v = match col {
                        "_id" => r.id.to_string(),
                        "thread_id" => r.thread_id.to_string(),
                        "address" => r.address.clone(),
                        "date" => r.date.to_string(),
                        "type" => r.kind.to_string(),
                        "read" => u8::from(r.read).to_string(),
                        "sub_id" => r.sub_id.to_string(),
                        "error_code" => r.error_code.to_string(),
                        "body" => r.body.clone(),
                        "length(body)" => r.body.chars().count().to_string(),
                        other => panic!("fake sms table has no column {other}"),
                    };
                    format!("{col}={v}")
                })
                .collect();
            writeln!(text, "Row: {i} {}", fields.join(", ")).unwrap();
        }
        if text.is_empty() {
            text = "No result found.\n".into();
        }
        out(&text)
    }
}

impl FakePhone {
    fn registry(&self) -> String {
        let st = *self.call_state.lock().unwrap();
        let num = self.ringing_number.lock().unwrap().clone();
        format!(
            "  Phone Id=0\n    mCallState={}\n    mCallIncomingNumber={num}\n{}  Phone Id=1\n    mCallState={}\n    mCallIncomingNumber=\n{}",
            st[0], SIGNAL_0, st[1], SIGNAL_1
        )
    }

    fn call_log(&self, projection: &str, filter: Option<&str>, sort: &str) -> ShellOutput {
        let mut rows: Vec<CallRow> = self.calls.lock().unwrap().clone();
        if let Some(id) = filter.and_then(|f| f.strip_prefix("_id=")) {
            rows.retain(|r| r.id == id.parse::<i64>().unwrap());
        }
        rows.sort_by_key(|r| -r.date);
        if let Some(n) = sort.split("LIMIT ").nth(1) {
            rows.truncate(n.trim().parse().unwrap());
        }
        let mut text = String::new();
        for (i, r) in rows.iter().enumerate() {
            let fields: Vec<String> = projection
                .split(':')
                .map(|col| {
                    let v = match col {
                        "_id" => r.id.to_string(),
                        "date" => r.date.to_string(),
                        "duration" => r.duration.to_string(),
                        "type" => r.kind.to_string(),
                        "subscription_id" => r.account.clone(),
                        "number" => r.number.clone(),
                        other => panic!("fake call log has no column {other}"),
                    };
                    format!("{col}={v}")
                })
                .collect();
            writeln!(text, "Row: {i} {}", fields.join(", ")).unwrap();
        }
        out(if text.is_empty() {
            "No result found.\n"
        } else {
            &text
        })
    }
}

/// The `--where` forms adbcall uses for SMS.
fn matches(r: &SmsRow, filter: Option<&str>) -> bool {
    let Some(f) = filter else { return true };
    if let Some(id) = f.strip_prefix("_id=") {
        return r.id == id.parse::<i64>().unwrap();
    }
    if let Some(t) = f.strip_prefix("thread_id=") {
        return r.thread_id == t.parse::<i64>().unwrap();
    }
    if let Some(rest) = f.strip_prefix("_id>") {
        let (id, types) = rest.split_once(" AND type IN (").unwrap();
        let types: Vec<i64> = types
            .trim_end_matches(')')
            .split(',')
            .map(|t| t.parse().unwrap())
            .collect();
        return r.id > id.parse::<i64>().unwrap() && types.contains(&r.kind);
    }
    panic!("fake does not understand --where {f}");
}

impl Shell for FakePhone {
    fn run(&self, command: &str) -> impl Future<Output = Result<ShellOutput>> + Send {
        std::future::ready(Ok(self.answer(command)))
    }
}

pub fn out(stdout: &str) -> ShellOutput {
    ShellOutput {
        stdout: stdout.as_bytes().to_vec(),
        stderr: Vec::new(),
        exit_code: 0,
    }
}

/// Split a command line the way `sh` does for the quoting `sh_quote` produces.
pub fn sh_words(line: &str) -> Vec<String> {
    let (mut words, mut cur, mut in_quote, mut has) = (Vec::new(), String::new(), false, false);
    let mut chars = line.chars();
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

const ISUB: &str = "\
SubscriptionController:
 defaultSubId=2
 defaultDataSubId=2
 defaultVoiceSubId=2
 defaultSmsSubId=2
++++++++++++++++++++++++++++++++
 ActiveSubInfoList:
  {id=2 iccId=X simSlotIndex=0 carrierId=1 displayName=Test Net carrierName=Test Net nameSource=1 number= mcc=432 mnc=99 countryIso=ir isEmbedded=false}
  {id=7 iccId=X simSlotIndex=1 carrierId=1 displayName=Test Net carrierName=Test Net nameSource=1 number= mcc=432 mnc=99 countryIso=ir isEmbedded=false}
++++++++++++++++++++++++++++++++
";

const SIM_SERVICE: &str =
    "com.android.phone/com.android.services.telephony.TelephonyConnectionService";

const SIGNAL_0: &str = "    mSignalStrength=SignalStrength:{mCdma=Invalid,mGsm=Invalid,mWcdma=Invalid,mTdscdma=Invalid,mLte=CellSignalStrengthLte: rssi=-51 rsrp=-81 rsrq=-14 rssnr=3 cqi=2147483647 ta=2147483647 level=4 parametersUseForLevel=0,mNr=Invalid,SignalBarInfo{ lteLevel=4 },rat=14,primary=CellSignalStrengthLte}\n";
const SIGNAL_1: &str = "    mSignalStrength=SignalStrength:{mCdma=Invalid,mGsm=Invalid,mWcdma=Invalid,mTdscdma=Invalid,mLte=CellSignalStrengthLte: rssi=-60 rsrp=-95 rsrq=-14 rssnr=3 cqi=2147483647 ta=2147483647 level=3 parametersUseForLevel=0,mNr=Invalid,SignalBarInfo{ lteLevel=3 },rat=14,primary=CellSignalStrengthLte}
";
