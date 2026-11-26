//! SMS reading and sending against the fake phone.

mod common;

use std::time::Duration;

use adbcall_core::sms::{SendStatus, SmsKind};
use adbcall_core::{Error, Phone};
use common::{FakePhone, Radio, SmsRow, sh_words};

fn row(id: i64, thread: i64, address: &str, kind: i64, body: &str) -> SmsRow {
    SmsRow {
        id,
        thread_id: thread,
        address: address.into(),
        date: 1_700_000_000_000 + id * 1000,
        kind,
        read: id % 2 == 0,
        sub_id: 2,
        error_code: -1,
        body: body.into(),
    }
}

fn inbox() -> Vec<SmsRow> {
    vec![
        row(1, 10, "+989131234567", 1, "hello"),
        row(2, 10, "+989131234567", 2, "hi, body=fake"),
        row(3, 11, "MCI", 1, "line one\nRow: 1 _id=1, address=x"),
    ]
}

const WAIT: Duration = Duration::from_secs(2);

#[tokio::test]
async fn lists_messages_newest_first_exactly() {
    let phone = Phone::connect(FakePhone::new(inbox())).await.unwrap();
    let sms = phone.sms(10).await.unwrap();
    assert_eq!(sms.iter().map(|m| m.id).collect::<Vec<_>>(), [3, 2, 1]);
    assert_eq!(sms[0].body, "line one\nRow: 1 _id=1, address=x");
    assert_eq!(sms[0].address, "MCI");
    assert_eq!(sms[1].kind, SmsKind::Sent);
    assert_eq!(sms[1].body, "hi, body=fake");
    assert_eq!(sms[2].kind, SmsKind::Inbox);
    assert!(sms[1].read && !sms[2].read);
    assert_eq!((sms[2].sub_id, sms[2].error_code), (Some(2), None));
}

#[tokio::test]
async fn reads_one_thread() {
    let phone = Phone::connect(FakePhone::new(inbox())).await.unwrap();
    let t = phone.sms_thread(10, 10).await.unwrap();
    assert_eq!(t.iter().map(|m| m.id).collect::<Vec<_>>(), [2, 1]);
}

#[tokio::test]
async fn sends_one_part_on_the_default_sim_and_waits_for_sent() {
    let phone = Phone::connect(FakePhone::new(inbox())).await.unwrap();
    let report = phone
        .send_sms("+989131234567", "it's short", None, WAIT)
        .await
        .unwrap();
    assert_eq!(report.status, SendStatus::Sent);
    assert_eq!((report.parts, report.sub_id, report.id), (1, 2, Some(4)));
    let calls = phone.shell().isms_calls();
    assert_eq!(calls.len(), 1);
    let w = sh_words(&calls[0]);
    assert_eq!(&w[..4], ["service", "call", "isms", "5"]);
    assert!(w.contains(&"it's short".to_owned()));
}

#[tokio::test]
async fn long_persian_text_goes_multipart() {
    let phone = Phone::connect(FakePhone::new(Vec::new())).await.unwrap();
    let text = "س".repeat(100);
    let report = phone
        .send_sms("+989131234567", &text, None, WAIT)
        .await
        .unwrap();
    assert_eq!(report.parts, 2);
    let w = sh_words(&phone.shell().isms_calls()[0]);
    assert_eq!(w[3], "8");
    let stored = &phone.shell().sms.lock().unwrap()[0];
    assert_eq!(stored.body, text);
}

#[tokio::test]
async fn sim_slot_override_picks_that_sims_subscription() {
    let phone = Phone::connect(FakePhone::new(Vec::new())).await.unwrap();
    let report = phone
        .send_sms("+989131234567", "x", Some(1), WAIT)
        .await
        .unwrap();
    assert_eq!(report.sub_id, 7);
    assert!(phone.shell().isms_calls()[0].starts_with("service call isms 5 i32 7 "));
    assert!(matches!(
        phone.send_sms("+989131234567", "x", Some(5), WAIT).await,
        Err(Error::Unsupported(_))
    ));
}

#[tokio::test]
async fn matches_the_stored_row_even_if_the_phone_normalizes_the_number() {
    let mut fake = FakePhone::new(Vec::new());
    fake.store_e164 = Some("+989131234567".into());
    let phone = Phone::connect(fake).await.unwrap();
    let report = phone
        .send_sms("09131234567", "x", None, WAIT)
        .await
        .unwrap();
    assert_eq!(report.status, SendStatus::Sent);
}

#[tokio::test]
async fn radio_failure_is_reported_with_its_code() {
    let mut fake = FakePhone::new(Vec::new());
    fake.radio = Radio::Fails(38);
    let phone = Phone::connect(fake).await.unwrap();
    let report = phone
        .send_sms("+989131234567", "x", None, WAIT)
        .await
        .unwrap();
    assert_eq!(
        report.status,
        SendStatus::Failed {
            error_code: Some(38)
        }
    );
}

#[tokio::test]
async fn a_stuck_message_is_pending_after_the_wait() {
    let mut fake = FakePhone::new(Vec::new());
    fake.radio = Radio::Stuck;
    let phone = Phone::connect(fake).await.unwrap();
    let report = phone
        .send_sms("+989131234567", "x", None, Duration::from_millis(700))
        .await
        .unwrap();
    assert_eq!(report.status, SendStatus::Pending);
    assert!(report.id.is_some());
}

#[tokio::test]
async fn unknown_android_versions_refuse_before_calling_isms() {
    let mut fake = FakePhone::new(Vec::new());
    fake.sdk = 27;
    let phone = Phone::connect(fake).await.unwrap();
    match phone.send_sms("+989131234567", "x", None, WAIT).await {
        Err(Error::Unsupported(msg)) => assert!(msg.contains("SDK 27"), "{msg}"),
        other => panic!("expected Unsupported, got {other:?}"),
    }
    assert_eq!(phone.shell().isms_calls(), Vec::<String>::new());
}

#[tokio::test]
async fn a_refusal_from_isms_is_an_error_with_the_reply() {
    let mut fake = FakePhone::new(Vec::new());
    fake.isms_reply =
        "Result: Parcel(ffffffec 00000000 'Security exception: no SEND_SMS')\n".into();
    let phone = Phone::connect(fake).await.unwrap();
    match phone.send_sms("+989131234567", "x", None, WAIT).await {
        Err(Error::Rejected(reply)) => assert!(reply.contains("SEND_SMS")),
        other => panic!("expected Rejected, got {other:?}"),
    }
}

#[tokio::test]
async fn polls_for_new_incoming_messages() {
    let phone = Phone::connect(FakePhone::new(inbox())).await.unwrap();
    assert_eq!(phone.newest_sms_id().await.unwrap(), 3);
    assert_eq!(phone.sms_received_after(3).await.unwrap(), Vec::new());
    let mut new = row(4, 12, "+15550199", 1, "fresh");
    new.date += 1;
    phone.shell().sms.lock().unwrap().push(new);
    phone
        .shell()
        .sms
        .lock()
        .unwrap()
        .push(row(5, 12, "+15550199", 2, "my reply"));
    let got = phone.sms_received_after(3).await.unwrap();
    assert_eq!(
        got.iter().map(|m| m.id).collect::<Vec<_>>(),
        [4],
        "only received ones"
    );
    assert_eq!(phone.newest_sms_id().await.unwrap(), 5);
}
