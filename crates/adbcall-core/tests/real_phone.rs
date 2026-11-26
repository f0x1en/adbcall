//! Real-phone checks of `content::fetch`. They print counts only, never message text.
//! Run with a phone connected: `cargo test -p adbcall-core --test real_phone -- --ignored`

use adbcall_adb::{AdbServer, DeviceState};
use adbcall_core::AdbDevice;
use adbcall_core::content::{Query, fetch};

async fn phone() -> AdbDevice {
    let adb = AdbServer::default();
    let serial = adb
        .devices()
        .await
        .unwrap()
        .into_iter()
        .find(|d| d.state == DeviceState::Device)
        .expect("a connected, authorized phone")
        .serial;
    AdbDevice { adb, serial }
}

#[tokio::test]
#[ignore = "needs a real phone"]
async fn sms_with_length_check() {
    let q = Query::new(
        "content://sms",
        &["thread_id", "address", "date", "type", "body"],
    )
    .sort("date DESC LIMIT 300")
    .check_length();
    let rows = fetch(&phone().await, &q).await.unwrap();
    assert_ne!(rows, Vec::new());
    assert!(
        rows.iter()
            .all(|r| r.get("date").is_some_and(|d| d.parse::<i64>().is_ok()))
    );
    println!("sms rows: {}", rows.len());
}

#[tokio::test]
#[ignore = "needs a real phone"]
async fn call_log_without_length_check() {
    let q = Query::new(
        "content://call_log/calls",
        &["date", "duration", "type", "number"],
    )
    .sort("date DESC LIMIT 200");
    let rows = fetch(&phone().await, &q).await.unwrap();
    assert!(
        rows.iter()
            .all(|r| r.get("type").is_some_and(|t| t.parse::<u8>().is_ok()))
    );
    println!("call rows: {}", rows.len());
}

#[tokio::test]
#[ignore = "needs a real phone"]
async fn device_facts_and_sims() {
    let phone = adbcall_core::Phone::connect(phone().await).await.unwrap();
    assert!(phone.info().sdk >= 24);
    let sims = phone.sims().await.unwrap();
    assert!(sims.iter().any(|s| s.default_sms));
    assert!(phone.country().await.unwrap().is_some());
    println!(
        "android {} (sdk {}), {} sims",
        phone.info().release,
        phone.info().sdk,
        sims.len()
    );
}

#[tokio::test]
#[ignore = "needs a real phone"]
async fn reads_sms_and_one_thread() {
    let phone = adbcall_core::Phone::connect(phone().await).await.unwrap();
    let sms = phone.sms(100).await.unwrap();
    assert!(sms.windows(2).all(|w| w[0].date >= w[1].date));
    let thread = phone.sms_thread(sms[0].thread_id, 20).await.unwrap();
    assert!(thread.iter().all(|m| m.thread_id == sms[0].thread_id));
    println!("sms: {}, newest thread: {}", sms.len(), thread.len());
}

#[tokio::test]
#[ignore = "needs a real phone"]
async fn call_log_states_and_idle_hang_up() {
    let phone = adbcall_core::Phone::connect(phone().await).await.unwrap();
    let calls = phone.calls(50).await.unwrap();
    assert!(calls.windows(2).all(|w| w[0].date >= w[1].date));
    let states = phone.call_states().await.unwrap();
    assert_eq!(states.len(), phone.sims().await.unwrap().len());
    // with no call active this is a no-op that only proves the code and permission
    if states
        .iter()
        .all(|s| *s == adbcall_core::calls::CallState::Idle)
    {
        assert!(!phone.hang_up().await.unwrap());
    }
    println!("calls: {}, slots: {}", calls.len(), states.len());
}

#[tokio::test]
#[ignore = "needs a real phone"]
async fn lists_contacts_from_every_source() {
    use adbcall_core::contacts::ContactSource;
    let phone = adbcall_core::Phone::connect(phone().await).await.unwrap();
    let all = phone.contacts().await.unwrap();
    let sim = all
        .iter()
        .filter(|c| matches!(c.source, ContactSource::Sim { .. }))
        .count();
    assert!(all.iter().all(|c| !c.number.is_empty()));
    println!("contacts: {} ({} on the SIM)", all.len(), sim);
}

/// Add, edit and delete a temporary contact in `store`; the contact list must end unchanged.
async fn round_trip(store: adbcall_core::contacts::Store) {
    let phone = adbcall_core::Phone::connect(phone().await).await.unwrap();
    let before = phone.contacts().await.unwrap();
    let added = phone
        .add_contact(store, "adbcall-test", "+15550199")
        .await
        .unwrap();
    let edited = phone
        .edit_contact(&added, "adbcall-test2", "+15550198")
        .await
        .unwrap();
    assert_eq!(edited.name, "adbcall-test2");
    phone.delete_contact(&edited).await.unwrap();
    assert_eq!(phone.contacts().await.unwrap(), before);
}

#[tokio::test]
#[ignore = "needs a real phone; writes a temporary SIM contact"]
async fn sim_contact_round_trip() {
    round_trip(adbcall_core::contacts::Store::Sim).await;
}

#[tokio::test]
#[ignore = "needs a real phone; writes a temporary phone-storage contact"]
async fn phone_contact_round_trip() {
    round_trip(adbcall_core::contacts::Store::Phone).await;
}
