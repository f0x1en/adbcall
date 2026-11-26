//! Calls against the fake phone.

mod common;

use adbcall_core::calls::{CallKind, CallState};
use adbcall_core::{Error, Phone};
use common::{CallRow, FakePhone};

fn call(id: i64, kind: i64, number: &str, account: &str) -> CallRow {
    CallRow {
        id,
        number: number.into(),
        date: 1_700_000_000_000 + id,
        duration: id * 10,
        kind,
        account: account.into(),
    }
}

async fn phone() -> Phone<FakePhone> {
    let fake = FakePhone::new(Vec::new());
    *fake.calls.lock().unwrap() = vec![
        call(1, 1, "+15550100", "2"),
        call(2, 3, "+15550101", "7"),
        call(3, 2, "", "2"),
    ];
    Phone::connect(fake).await.unwrap()
}

#[tokio::test]
async fn reads_the_call_log_newest_first() {
    let calls = phone().await.calls(10).await.unwrap();
    assert_eq!(calls.iter().map(|c| c.id).collect::<Vec<_>>(), [3, 2, 1]);
    assert_eq!(calls[0].kind, CallKind::Outgoing);
    assert_eq!(calls[0].number, "");
    assert_eq!(calls[1].kind, CallKind::Missed);
    assert_eq!(calls[1].account.as_deref(), Some("7"));
    assert_eq!(calls[2].duration, 10);
}

#[tokio::test]
async fn reports_call_state_per_slot() {
    let p = phone().await;
    assert_eq!(
        p.call_states().await.unwrap(),
        [CallState::Idle, CallState::Idle]
    );
    p.shell().call_state.lock().unwrap()[0] = 1;
    *p.shell().ringing_number.lock().unwrap() = "+15550100".into();
    assert_eq!(
        p.call_states().await.unwrap()[0],
        CallState::Ringing {
            number: Some("+15550100".into())
        }
    );
}

#[tokio::test]
async fn dials_through_telecom_on_the_default_sim() {
    let p = phone().await;
    p.dial("+1 555-0100", None).await.unwrap();
    let dialed = p.shell().dialed.lock().unwrap().clone();
    assert_eq!(dialed, [("tel:+15550100".to_owned(), Some("2".to_owned()))]);
}

#[tokio::test]
async fn a_slot_override_switches_dials_and_restores() {
    let p = phone().await;
    p.dial("+15550100", Some(1)).await.unwrap(); // slot 1 = subscription 7 in the fake
    let dialed = p.shell().dialed.lock().unwrap().clone();
    assert_eq!(
        dialed[0].1.as_deref(),
        Some("7"),
        "dialed on the requested SIM"
    );
    assert_eq!(
        p.shell().default_outgoing.lock().unwrap().as_deref(),
        Some("2"),
        "default restored"
    );
}

#[tokio::test]
async fn restores_even_when_the_call_never_connects() {
    let mut fake = FakePhone::new(Vec::new());
    fake.connects = false;
    let p = Phone::connect(fake).await.unwrap();
    p.dial("+15550100", Some(1)).await.unwrap();
    assert_eq!(
        p.shell().default_outgoing.lock().unwrap().as_deref(),
        Some("2")
    );
}

#[tokio::test]
async fn overriding_is_refused_when_the_phone_asks_every_time() {
    let p = phone().await;
    *p.shell().default_outgoing.lock().unwrap() = None;
    assert!(matches!(
        p.dial("+15550100", Some(1)).await,
        Err(Error::Unsupported(_))
    ));
    assert_eq!(p.shell().dialed.lock().unwrap().len(), 0);
    // without an override the phone's own SIM picker handles it
    p.dial("+15550100", None).await.unwrap();
}

#[tokio::test]
async fn rejects_non_dialable_numbers_before_touching_the_phone() {
    let p = phone().await;
    assert!(matches!(
        p.dial("123; reboot", None).await,
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        p.dial("+15550100", Some(9)).await,
        Err(Error::Unsupported(_))
    ));
    assert_eq!(p.shell().dialed.lock().unwrap().len(), 0);
}

#[tokio::test]
async fn answers_and_hangs_up_through_telecom() {
    let p = phone().await;
    p.shell().call_state.lock().unwrap()[0] = 1;
    p.answer().await.unwrap();
    assert_eq!(p.call_states().await.unwrap()[0], CallState::OffHook);
    assert!(p.hang_up().await.unwrap(), "a call was ended");
    assert!(!p.hang_up().await.unwrap(), "nothing left to end");
    let telecom: Vec<String> = p
        .shell()
        .commands
        .lock()
        .unwrap()
        .iter()
        .filter(|c| c.starts_with("service call telecom"))
        .cloned()
        .collect();
    assert_eq!(
        telecom,
        [
            "service call telecom 35 s16 'com.android.shell'",
            "service call telecom 34 s16 'com.android.shell'",
            "service call telecom 34 s16 'com.android.shell'",
        ]
    );
}

#[tokio::test]
async fn unknown_android_versions_cannot_answer() {
    let mut fake = FakePhone::new(Vec::new());
    fake.sdk = 36;
    let p = Phone::connect(fake).await.unwrap();
    assert!(matches!(p.answer().await, Err(Error::Unsupported(_))));
    assert!(matches!(p.hang_up().await, Err(Error::Unsupported(_))));
}
