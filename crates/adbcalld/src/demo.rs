//! `adbcalld --demo`: a made-up phone, so adbcall can be tried and recorded without a real
//! one. It reuses the fake phone of the tests (exact Android 13 output) and makes something
//! happen every few seconds: an SMS, a ringing call, a notification. All data is invented.

use std::fmt::Write as _;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use adbcall_adb::{Device, DeviceState, ShellOutput};
use adbcall_core::Shell;
use tokio::sync::mpsc;

use crate::backend::Backend;

#[path = "../../adbcall-core/tests/common/mod.rs"]
mod fake;

use fake::{CallRow, FakePhone, SmsRow};

/// adb serial of the demo phone.
pub const SERIAL: &str = "DEMO0001";

const PEOPLE: [(&str, &str); 6] = [
    ("Sara Moradi", "+989121110001"),
    ("Ali Rezaei", "+989121110002"),
    ("Mom", "+989121110003"),
    ("Dentist", "+982188880004"),
    ("Kian", "+989121110005"),
    ("Neda (work)", "+989121110006"),
];

/// Short chats, oldest line first; `true` = sent by me.
const CHATS: [&[(bool, &str)]; 5] = [
    &[
        (false, "are we still on for tonight?"),
        (true, "yes! 8pm at the usual place"),
        (false, "perfect, I'll bring the board game"),
    ],
    &[
        (false, "did you push the fix?"),
        (true, "pushed, CI is green"),
        (false, "nice, merging"),
    ],
    &[
        (false, "call me when you're free"),
        (true, "in a meeting, 30 min"),
    ],
    &[(false, "Reminder: your appointment is tomorrow at 10:30.")],
    &[
        (true, "can you send the photos from saturday?"),
        (false, "uploading now"),
    ],
];

/// Things that "arrive" while the demo runs, in a loop.
const INCOMING: [(usize, &str); 3] = [
    (0, "running 5 min late, sorry"),
    (4, "sent them, check your email"),
    (1, "lunch tomorrow?"),
];

/// A phone made of [`FakePhone`], with panics turned into failed commands.
#[derive(Debug, Clone)]
pub struct DemoShell(Arc<FakePhone>);

impl Shell for DemoShell {
    fn run(&self, command: &str) -> impl Future<Output = adbcall_core::Result<ShellOutput>> + Send {
        // the fake panics on commands it does not know; a demo should say so, not crash
        let out = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            futures_ready(self.0.run(command))
        }))
        .unwrap_or_else(|_| {
            Ok(ShellOutput {
                stdout: Vec::new(),
                stderr: b"the demo phone cannot do this".to_vec(),
                exit_code: 1,
            })
        });
        std::future::ready(out)
    }
}

/// The fake answers at once; take its value without an executor.
fn futures_ready<T>(f: impl Future<Output = T>) -> T {
    let waker = std::task::Waker::noop();
    let mut cx = std::task::Context::from_waker(waker);
    let mut f = std::pin::pin!(f);
    match f.as_mut().poll(&mut cx) {
        std::task::Poll::Ready(v) => v,
        std::task::Poll::Pending => unreachable!("the fake phone answers at once"),
    }
}

/// One demo phone, always connected.
#[derive(Debug)]
pub struct DemoBackend {
    phone: Arc<FakePhone>,
    notes: Vec<Note>,
}

/// (package, title, text, time) of a demo notification.
type Note = (&'static str, &'static str, &'static str, i64);

impl DemoBackend {
    /// A phone with contacts, chats and a call log, and a script that keeps it busy.
    #[must_use]
    pub fn new() -> Self {
        let now = now_ms();
        let notes = vec![
            (
                "org.example.mail",
                "New mail",
                "Your order has shipped",
                now - 600_000,
            ),
            (
                "org.example.calendar",
                "Standup",
                "in 15 minutes",
                now - 900_000,
            ),
        ];
        Self {
            phone: Arc::new(phone(&notes)),
            notes,
        }
    }
}

impl Default for DemoBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl Backend for DemoBackend {
    type Shell = DemoShell;

    async fn track(&self, tx: mpsc::Sender<Vec<Device>>) {
        let device = Device {
            serial: SERIAL.into(),
            state: DeviceState::Device,
            product: Some("demo".into()),
            model: Some("Demo_Phone".into()),
            device: Some("demo".into()),
            transport_id: Some(1),
        };
        if tx.send(vec![device]).await.is_err() {
            return;
        }
        script(self.phone.clone(), self.notes.clone()).await;
    }

    fn shell(&self, _serial: &str) -> DemoShell {
        DemoShell(self.phone.clone())
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

fn phone(notes: &[Note]) -> FakePhone {
    let mut p = FakePhone::new(Vec::new());
    p.serialno = "DEMOHW01".into();
    let now = now_ms();
    *p.sim_contacts.lock().unwrap() = (1..)
        .zip(PEOPLE)
        .map(|(i, (name, number))| (i, name.to_owned(), number.to_owned()))
        .collect();
    let mut sms = Vec::new();
    let mut id = 0;
    for (thread, chat) in CHATS.iter().enumerate() {
        let (_, number) = PEOPLE[thread];
        // older chats further back in time
        let start = now - i64::try_from(thread).unwrap_or(0) * 3_600_000 * 7 - 1_800_000;
        for (i, (mine, body)) in chat.iter().enumerate() {
            id += 1;
            sms.push(SmsRow {
                id,
                thread_id: i64::try_from(thread).unwrap_or(0) + 1,
                address: number.into(),
                date: start + i64::try_from(i).unwrap_or(0) * 240_000,
                kind: if *mine { 2 } else { 1 },
                read: *mine || thread != 0,
                sub_id: 2,
                error_code: -1,
                body: (*body).into(),
            });
        }
    }
    *p.sms.lock().unwrap() = sms;
    *p.calls.lock().unwrap() = [(2, 1, 184), (0, 3, 0), (4, 2, 62), (5, 1, 845), (2, 2, 31)]
        .iter()
        .enumerate()
        .map(|(i, &(who, kind, duration))| CallRow {
            id: i64::try_from(i).unwrap_or(0) + 1,
            number: PEOPLE[who].1.into(),
            date: now - (i64::try_from(i).unwrap_or(0) + 1) * 5_400_000,
            duration,
            kind,
            account: "2".into(),
        })
        .collect();
    *p.notifications.lock().unwrap() = notifications(notes);
    p
}

/// A "Notification List" dump with these (package, title, text, time) records.
fn notifications(list: &[Note]) -> String {
    let mut out = String::from("  Notification List:\n");
    for (i, (pkg, title, text, when)) in list.iter().enumerate() {
        // the key must stay the same while the notification exists, as on a phone
        let key = format!("0|{pkg}|{when}|null|10100");
        let _ = write!(
            out,
            "    NotificationRecord(0x{i:08x}: pkg={pkg} user=UserHandle{{0}} id={} tag=null importance=3 key={key}: Notification(channel=x))\n\
             \x20     flags=0x0\n\
             \x20     key={key}\n\
             \x20     notification=\n\
             \x20           when={when}\n\
             \x20           extras={{\n\
             \x20               android.title=String ({title})\n\
             \x20               android.text=String ({text})\n\
             \x20           }}\n\
             \x20     mUpdateTimeMs={when}(x)\n",
            i + 1
        );
    }
    out
}

/// Every 8 s something happens: an SMS, a call that rings for 10 s, a notification,
/// round and round.
async fn script(phone: Arc<FakePhone>, mut posted: Vec<Note>) {
    let mut round = 0usize;
    loop {
        round += 1;
        tokio::time::sleep(Duration::from_secs(8)).await;
        match round % 3 {
            1 => {
                let (who, body) = INCOMING[(round / 3) % INCOMING.len()];
                let mut sms = phone.sms.lock().unwrap();
                let id = sms.iter().map(|r| r.id).max().unwrap_or(0) + 1;
                sms.push(SmsRow {
                    id,
                    thread_id: i64::try_from(who).unwrap_or(0) + 1,
                    address: PEOPLE[who].1.into(),
                    date: now_ms(),
                    kind: 1,
                    read: false,
                    sub_id: 2,
                    error_code: -1,
                    body: body.into(),
                });
            }
            2 => {
                tokio::spawn(ring(phone.clone()));
            }
            _ => {
                posted.insert(0, ("org.example.chat", "Kian", "sent a photo", now_ms()));
                posted.truncate(6);
                *phone.notifications.lock().unwrap() = notifications(&posted);
            }
        }
    }
}

/// Mom calls: rings for 10 s; if answered, the call lasts 8 s. Then it is in the call log.
async fn ring(phone: Arc<FakePhone>) {
    let (_, number) = PEOPLE[2];
    *phone.ringing_number.lock().unwrap() = number.into();
    phone.call_state.lock().unwrap()[0] = 1;
    tokio::time::sleep(Duration::from_secs(10)).await;
    let answered = phone.call_state.lock().unwrap()[0] == 2;
    if answered {
        tokio::time::sleep(Duration::from_secs(8)).await;
    }
    phone.call_state.lock().unwrap()[0] = 0;
    let mut calls = phone.calls.lock().unwrap();
    let id = calls.iter().map(|r| r.id).max().unwrap_or(0) + 1;
    calls.push(CallRow {
        id,
        number: number.into(),
        date: now_ms(),
        duration: if answered { 8 } else { 0 },
        kind: if answered { 1 } else { 3 },
        account: "2".into(),
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use adbcall_core::Phone;

    #[tokio::test]
    async fn the_demo_phone_has_chats_calls_contacts_and_notifications() {
        let b = DemoBackend::new();
        let phone = Phone::connect(b.shell(SERIAL)).await.unwrap();
        assert_eq!(phone.sms(100).await.unwrap().len(), 11);
        assert_eq!(phone.calls(100).await.unwrap().len(), 5);
        assert_eq!(phone.contacts().await.unwrap().len(), PEOPLE.len());
        assert_eq!(phone.notifications().await.unwrap().len(), 2);
        assert_eq!(phone.status().await.unwrap().unread_sms, 2);
        // an unknown command fails instead of panicking
        assert!(!b.shell(SERIAL).run("reboot").await.unwrap().success());
    }
}
