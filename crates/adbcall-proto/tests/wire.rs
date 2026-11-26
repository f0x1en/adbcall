//! Pins the JSON shape of core types on the wire, so a change to a core type cannot silently
//! break clients.

use adbcall_core::calls::CallState;
use adbcall_core::contacts::{Contact, ContactSource};
use adbcall_core::sms::{SendReport, SendStatus, Sms, SmsKind};
use serde_json::json;

#[test]
fn sms_shape() {
    let sms = Sms {
        id: 5,
        thread_id: 2,
        address: "+15550100".into(),
        date: 1_700_000_000_000,
        kind: SmsKind::Inbox,
        read: false,
        sub_id: Some(2),
        error_code: None,
        body: "hi".into(),
    };
    assert_eq!(
        serde_json::to_value(&sms).unwrap(),
        json!({"id":5,"thread_id":2,"address":"+15550100","date":1_700_000_000_000_i64,
               "kind":"inbox","read":false,"sub_id":2,"error_code":null,"body":"hi"})
    );
    assert_eq!(
        serde_json::to_value(SmsKind::Other(9)).unwrap(),
        json!({"other": 9})
    );
}

#[test]
fn contact_and_call_state_shapes() {
    let c = Contact {
        source: ContactSource::Sim { index: Some(11) },
        name: "Ali".into(),
        number: "09131234567".into(),
        numbers_in_contact: 1,
    };
    let v = serde_json::to_value(&c).unwrap();
    assert_eq!(v["source"], json!({"sim": {"index": 11}}));
    assert_eq!(serde_json::from_value::<Contact>(v).unwrap(), c);
    assert_eq!(
        serde_json::to_value(CallState::OffHook).unwrap(),
        json!("off_hook")
    );
}

#[test]
fn send_report_shape() {
    let r = SendReport {
        status: SendStatus::Failed {
            error_code: Some(38),
        },
        parts: 2,
        sub_id: 2,
        id: Some(9),
    };
    assert_eq!(
        serde_json::to_value(&r).unwrap(),
        json!({"status":{"failed":{"error_code":38}},"parts":2,"sub_id":2,"id":9})
    );
}
