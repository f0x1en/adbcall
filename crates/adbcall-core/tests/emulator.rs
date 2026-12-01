//! End-to-end checks on an Android emulator: SMS and calls are injected with `adb emu` (the
//! emulator console), so each Android version's system-call codes run for real.
//! CI runs them per API level (`.github/workflows/emulator.yml`); locally, start an emulator
//! and run `cargo test -p adbcall-core --test emulator -- --ignored --test-threads=1`.

use std::process::Command;
use std::time::Duration;

use adbcall_adb::{AdbServer, DeviceState};
use adbcall_core::calls::CallState;
use adbcall_core::contacts::Store;
use adbcall_core::sms::SendStatus;
use adbcall_core::{AdbDevice, Phone};

async fn emulator() -> (Phone<AdbDevice>, String) {
    let adb = AdbServer::default();
    let serial = adb
        .devices()
        .await
        .unwrap()
        .into_iter()
        .find(|d| d.state == DeviceState::Device && d.serial.starts_with("emulator-"))
        .expect("a running emulator")
        .serial;
    let phone = Phone::connect(AdbDevice {
        adb,
        serial: serial.clone(),
    })
    .await
    .unwrap();
    (phone, serial)
}

/// `adb -s SERIAL emu ARGS...`: the emulator console (fake radio).
fn emu(serial: &str, args: &[&str]) {
    let ok = Command::new("adb")
        .args(["-s", serial, "emu"])
        .args(args)
        .status()
        .is_ok_and(|s| s.success());
    assert!(ok, "adb emu {args:?} failed");
}

/// Try `check` every 500 ms for up to 20 s.
async fn eventually<F: AsyncFnMut() -> bool>(what: &str, mut check: F) {
    for _ in 0..40 {
        if check().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    panic!("timed out waiting for: {what}");
}

#[tokio::test]
#[ignore = "needs an Android emulator"]
async fn facts_sims_status() {
    let (phone, _) = emulator().await;
    let sims = phone.sims().await.unwrap();
    assert!(!sims.is_empty(), "the emulator has a SIM");
    let status = phone.status().await.unwrap();
    assert!(status.battery.is_some());
    println!(
        "android {} (sdk {}), {} sim(s), sms app {:?}",
        phone.info().release,
        phone.info().sdk,
        sims.len(),
        status.sms_app
    );
}

#[tokio::test]
#[ignore = "needs an Android emulator"]
async fn receives_and_sends_sms() {
    let (phone, serial) = emulator().await;
    let before = phone.newest_sms_id().await.unwrap();
    emu(&serial, &["sms", "send", "5550100", "adbcall ci inbound"]);
    eventually("the injected SMS", async || {
        phone
            .sms_received_after(before)
            .await
            .unwrap()
            .iter()
            .any(|m| m.body == "adbcall ci inbound")
    })
    .await;

    // the emulator's own number loops the message back over the fake radio
    let report = phone
        .send_sms(
            "5550100",
            "adbcall ci outbound",
            None,
            Duration::from_secs(30),
        )
        .await
        .unwrap();
    assert_eq!(report.status, SendStatus::Sent, "{report:?}");
}

#[tokio::test]
#[ignore = "needs an Android emulator"]
async fn answers_and_ends_an_incoming_call() {
    let (phone, serial) = emulator().await;
    emu(&serial, &["gsm", "call", "5550111"]);
    eventually("ringing", async || {
        matches!(
            phone.call_states().await.unwrap()[0],
            CallState::Ringing { .. }
        )
    })
    .await;
    phone.answer().await.unwrap();
    eventually("off-hook after answer", async || {
        phone.call_states().await.unwrap()[0] == CallState::OffHook
    })
    .await;
    assert!(phone.hang_up().await.unwrap(), "a call was ended");
    eventually("idle after hang up", async || {
        phone.call_states().await.unwrap()[0] == CallState::Idle
    })
    .await;
    let calls = phone.calls(5).await.unwrap();
    assert!(
        calls.iter().any(|c| c.number.ends_with("5550111")),
        "{calls:?}"
    );
}

#[tokio::test]
#[ignore = "needs an Android emulator"]
async fn dials_and_hangs_up() {
    let (phone, _) = emulator().await;
    phone.dial("5550122", None).await.unwrap();
    eventually("off-hook after dial", async || {
        phone.call_states().await.unwrap()[0] == CallState::OffHook
    })
    .await;
    assert!(phone.hang_up().await.unwrap());
    eventually("idle after hang up", async || {
        phone.call_states().await.unwrap()[0] == CallState::Idle
    })
    .await;
}

#[tokio::test]
#[ignore = "needs an Android emulator"]
async fn phone_contact_round_trip() {
    let (phone, _) = emulator().await;
    let before = phone.contacts().await.unwrap();
    let added = phone
        .add_contact(Store::Phone, "adbcall-ci", "+15550199")
        .await
        .unwrap();
    let edited = phone
        .edit_contact(&added, "adbcall-ci2", "+15550198")
        .await
        .unwrap();
    assert_eq!(edited.name, "adbcall-ci2");
    phone.delete_contact(&edited).await.unwrap();
    assert_eq!(phone.contacts().await.unwrap(), before);
}

#[tokio::test]
#[ignore = "needs an Android emulator"]
async fn sees_a_posted_notification() {
    let (phone, serial) = emulator().await;
    let ok = Command::new("adb")
        .args([
            "-s",
            &serial,
            "shell",
            "cmd",
            "notification",
            "post",
            "-t",
            "adbcall-ci",
            "ci",
            "hello from ci",
        ])
        .status()
        .is_ok_and(|s| s.success());
    assert!(ok, "cmd notification post failed");
    eventually("the posted notification", async || {
        phone
            .notifications()
            .await
            .unwrap()
            .iter()
            .any(|n| n.title.as_deref() == Some("adbcall-ci"))
    })
    .await;
}
