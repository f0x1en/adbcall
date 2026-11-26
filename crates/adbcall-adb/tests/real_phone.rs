//! Tests against a real phone. Skipped by default; run with a phone plugged in and authorized:
//! `cargo test -p adbcall-adb --test real_phone -- --ignored`

use adbcall_adb::{AdbServer, DeviceState};

async fn first_ready_serial(adb: &AdbServer) -> String {
    adb.devices()
        .await
        .expect("adb server running")
        .into_iter()
        .find(|d| d.state == DeviceState::Device)
        .expect("a connected, authorized phone")
        .serial
}

#[tokio::test]
#[ignore = "needs a real phone"]
async fn server_speaks_a_known_protocol_version() {
    assert!(AdbServer::default().version().await.unwrap() >= 31);
}

#[tokio::test]
#[ignore = "needs a real phone"]
async fn shell_reports_streams_and_exit_code() {
    let adb = AdbServer::default();
    let serial = first_ready_serial(&adb).await;
    let out = adb
        .shell(&serial, "echo hi; echo err >&2; exit 3")
        .await
        .unwrap();
    assert_eq!(out.stdout_lossy(), "hi\n");
    assert_eq!(out.stderr_lossy(), "err\n");
    assert_eq!(out.exit_code, 3);
}

#[tokio::test]
#[ignore = "needs a real phone"]
async fn tracker_starts_with_the_current_list() {
    let adb = AdbServer::default();
    let serial = first_ready_serial(&adb).await;
    let first = adb.track_devices().await.unwrap().next().await.unwrap();
    assert!(first.iter().any(|d| d.serial == serial));
}
