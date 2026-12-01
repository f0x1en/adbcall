//! End-to-end tests of `AdbServer` against an in-process fake adb server.
//! Replies copy the byte format of a real adb server (protocol version 41); all data is synthetic.

use std::net::SocketAddr;
use std::time::Duration;

use adbcall_adb::{AdbServer, DeviceState, Error};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const SERIAL: &str = "FAKE0001";
const OLD_SERIAL: &str = "FAKEOLD1"; // a device without shell_v2
const DEVICES: &str = "FAKE0001               device usb:3-2 product:fakeprod model:Pixel_Test device:fake transport_id:7\n";

fn reply(s: &str) -> Vec<u8> {
    format!("OKAY{:04x}{s}", s.len()).into_bytes()
}

fn fail(s: &str) -> Vec<u8> {
    format!("FAIL{:04x}{s}", s.len()).into_bytes()
}

fn packet(id: u8, data: &[u8]) -> Vec<u8> {
    let mut p = vec![id];
    p.extend_from_slice(&u32::try_from(data.len()).unwrap().to_le_bytes());
    p.extend_from_slice(data);
    p
}

async fn read_request(sock: &mut TcpStream) -> Option<String> {
    let mut len = [0u8; 4];
    sock.read_exact(&mut len).await.ok()?;
    let len = usize::from_str_radix(std::str::from_utf8(&len).ok()?, 16).ok()?;
    let mut buf = vec![0u8; len];
    sock.read_exact(&mut buf).await.ok()?;
    String::from_utf8(buf).ok()
}

async fn serve(mut sock: TcpStream) {
    let Some(req) = read_request(&mut sock).await else {
        return;
    };
    let out = match req.as_str() {
        "host:version" => reply("0029"),
        "host:devices-l" => reply(DEVICES),
        "host-serial:FAKE0001:features" => reply("shell_v2,cmd,stat_v2"),
        "host-serial:FAKEOLD1:features" => reply("cmd"),
        "host:track-devices-l" => {
            // current list, then the phone is unplugged, then it comes back unauthorized
            sock.write_all(&reply(DEVICES)).await.unwrap();
            tokio::time::sleep(Duration::from_millis(20)).await;
            sock.write_all(format!("{:04x}", 0).as_bytes())
                .await
                .unwrap();
            tokio::time::sleep(Duration::from_millis(20)).await;
            let back = "FAKE0001 unauthorized usb:3-2 transport_id:8\n";
            sock.write_all(format!("{:04x}{back}", back.len()).as_bytes())
                .await
                .unwrap();
            return;
        }
        "host:connect:192.0.2.7:5555" => reply("connected to 192.0.2.7:5555"),
        "host:connect:192.0.2.8:5555" => reply("failed to connect to 192.0.2.8:5555"),
        "host:disconnect:192.0.2.7:5555" => reply("disconnected 192.0.2.7:5555"),
        "host:pair:123456:192.0.2.7:37000" => {
            reply("Successfully paired to 192.0.2.7:37000 [guid=adb-FAKE]")
        }
        "host:pair:000000:192.0.2.7:37000" => {
            reply("Failed: Wrong password or connection was dropped.")
        }
        "host:transport:FAKE0001" => {
            sock.write_all(b"OKAY").await.unwrap();
            let cmd = read_request(&mut sock).await.unwrap();
            sock.write_all(b"OKAY").await.unwrap();
            if cmd == "tcpip:5555" {
                sock.write_all(b"restarting in TCP mode port: 5555\n")
                    .await
                    .unwrap();
                return;
            }
            assert_eq!(cmd, "shell,v2,raw:echo hi; echo err >&2; exit 3");
            // stdout split over two writes, like a real slow command
            for chunk in [
                packet(1, b"h"),
                packet(1, b"i\n"),
                packet(2, b"err\n"),
                packet(3, &[3]),
            ] {
                sock.write_all(&chunk).await.unwrap();
                sock.flush().await.unwrap();
            }
            return;
        }
        other if other.starts_with("host-serial:") || other.starts_with("host:transport:") => {
            let serial = other.split(':').nth(1).unwrap_or_default();
            fail(&format!("device '{serial}' not found"))
        }
        _ => fail("unknown host service"),
    };
    sock.write_all(&out).await.unwrap();
}

async fn fake_adb() -> AdbServer {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let (sock, _) = listener.accept().await.unwrap();
            tokio::spawn(serve(sock));
        }
    });
    AdbServer::new(addr)
}

#[tokio::test]
async fn reads_the_server_version() {
    assert_eq!(fake_adb().await.version().await.unwrap(), 41);
}

#[tokio::test]
async fn lists_devices() {
    let devs = fake_adb().await.devices().await.unwrap();
    assert_eq!(devs.len(), 1);
    assert_eq!(devs[0].serial, SERIAL);
    assert_eq!(devs[0].state, DeviceState::Device);
    assert_eq!(devs[0].model.as_deref(), Some("Pixel_Test"));
}

#[tokio::test]
async fn reads_device_features() {
    let feats = fake_adb().await.features(SERIAL).await.unwrap();
    assert_eq!(feats, ["shell_v2", "cmd", "stat_v2"]);
}

#[tokio::test]
async fn runs_a_shell_command_with_separate_streams_and_exit_code() {
    let out = fake_adb()
        .await
        .shell(SERIAL, "echo hi; echo err >&2; exit 3")
        .await
        .unwrap();
    assert_eq!(out.stdout_lossy(), "hi\n");
    assert_eq!(out.stderr_lossy(), "err\n");
    assert_eq!(out.exit_code, 3);
}

#[tokio::test]
async fn refuses_shell_on_devices_without_shell_v2() {
    match fake_adb().await.shell(OLD_SERIAL, "true").await {
        Err(Error::ShellV2Unsupported { serial }) => assert_eq!(serial, OLD_SERIAL),
        other => panic!("expected ShellV2Unsupported, got {other:?}"),
    }
}

#[tokio::test]
async fn unknown_serial_is_a_server_error_with_adbs_message() {
    match fake_adb().await.shell("NOPE", "true").await {
        Err(Error::Server(msg)) => assert_eq!(msg, "device 'NOPE' not found"),
        other => panic!("expected Server error, got {other:?}"),
    }
}

#[tokio::test]
async fn tracks_unplug_and_replug() {
    let mut tracker = fake_adb().await.track_devices().await.unwrap();
    assert_eq!(tracker.next().await.unwrap()[0].state, DeviceState::Device);
    assert_eq!(tracker.next().await.unwrap(), Vec::new());
    let back = tracker.next().await.unwrap();
    assert_eq!(back[0].state, DeviceState::Unauthorized);
    assert_eq!(back[0].transport_id, Some(8));
    // the fake server closes the stream after its script: the tracker reports it
    assert!(matches!(tracker.next().await, Err(Error::Io(_))));
}

#[tokio::test]
async fn connects_disconnects_and_pairs_over_the_network() {
    let adb = fake_adb().await;
    assert_eq!(
        adb.connect_device("192.0.2.7:5555").await.unwrap(),
        "connected to 192.0.2.7:5555"
    );
    assert!(matches!(
        adb.connect_device("192.0.2.8:5555").await,
        Err(Error::Server(m)) if m.starts_with("failed to connect")
    ));
    adb.disconnect_device("192.0.2.7:5555").await.unwrap();
    adb.pair("192.0.2.7:37000", "123456").await.unwrap();
    assert!(matches!(
        adb.pair("192.0.2.7:37000", "000000").await,
        Err(Error::Server(m)) if m.starts_with("Failed")
    ));
}

#[tokio::test]
async fn switches_a_phone_to_tcpip() {
    let msg = fake_adb().await.tcpip(SERIAL, 5555).await.unwrap();
    assert_eq!(msg, "restarting in TCP mode port: 5555");
}

#[tokio::test]
async fn no_server_is_an_io_error() {
    let free = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = free.local_addr().unwrap();
    drop(free);
    assert!(matches!(
        AdbServer::new(addr).version().await,
        Err(Error::Io(_))
    ));
}
