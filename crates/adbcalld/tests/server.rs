//! End to end: the real server on a temporary socket, with fake phones behind a fake backend.

#[path = "../../adbcall-core/tests/common/mod.rs"]
mod common;

use std::collections::HashMap;
use std::future::Future;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use adbcall_adb::{Device, DeviceState, ShellOutput};
use adbcall_core::Shell;
use adbcall_proto::codec;
use adbcall_proto::events::Event;
use adbcall_proto::rpc::{Id, Incoming, Request, Response, code};
use adbcalld::backend::Backend;
use common::{FakePhone, SmsRow};
use serde_json::{Value, json};
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::sync::{mpsc, oneshot};

/// A shell on a shared fake phone.
#[derive(Debug, Clone)]
struct Shared(Arc<FakePhone>);

impl Shell for Shared {
    fn run(&self, command: &str) -> impl Future<Output = adbcall_core::Result<ShellOutput>> + Send {
        self.0.run(command)
    }
}

struct FakeBackend {
    phones: HashMap<String, Arc<FakePhone>>,
    lists: Mutex<Option<mpsc::Receiver<Vec<Device>>>>,
}

impl Backend for FakeBackend {
    type Shell = Shared;

    async fn track(&self, tx: mpsc::Sender<Vec<Device>>) {
        let mut rx = self.lists.lock().unwrap().take().expect("track runs once");
        while let Some(list) = rx.recv().await {
            if tx.send(list).await.is_err() {
                return;
            }
        }
    }

    fn shell(&self, serial: &str) -> Shared {
        Shared(self.phones[serial].clone())
    }
}

fn device(serial: &str, state: DeviceState) -> Device {
    Device {
        serial: serial.into(),
        state,
        product: None,
        model: Some("Pixel_Test".into()),
        device: None,
        transport_id: Some(1),
    }
}

fn inbox() -> Vec<SmsRow> {
    vec![SmsRow {
        id: 1,
        thread_id: 1,
        address: "+15550100".into(),
        date: 1_700_000_000_000,
        kind: 1,
        read: false,
        sub_id: 2,
        error_code: -1,
        body: "hello".into(),
    }]
}

struct Daemon {
    socket: PathBuf,
    devices: mpsc::Sender<Vec<Device>>,
    stop: Option<oneshot::Sender<()>>,
    done: tokio::task::JoinHandle<std::io::Result<()>>,
    phones: HashMap<String, Arc<FakePhone>>,
    _dir: tempfile::TempDir,
}

async fn daemon(serials: &[&str]) -> Daemon {
    daemon_polling(serials, None).await
}

async fn daemon_polling(serials: &[&str], poll: Option<Duration>) -> Daemon {
    let phones = serials
        .iter()
        .map(|s| ((*s).to_owned(), Arc::new(FakePhone::new(inbox()))))
        .collect();
    daemon_with(phones, poll).await
}

async fn daemon_with(phones: HashMap<String, Arc<FakePhone>>, poll: Option<Duration>) -> Daemon {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("adbcall.sock");
    let (devices, rx) = mpsc::channel(8);
    let backend = Arc::new(FakeBackend {
        phones: phones.clone(),
        lists: Mutex::new(Some(rx)),
    });
    let (stop, stopped) = oneshot::channel();
    let path = socket.clone();
    let done = tokio::spawn(async move {
        adbcalld::server::serve(backend, &path, poll, async {
            let _ = stopped.await;
        })
        .await
    });
    for _ in 0..100 {
        if UnixStream::connect(&socket).await.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    Daemon {
        socket,
        devices,
        stop: Some(stop),
        done,
        phones,
        _dir: dir,
    }
}

impl Daemon {
    async fn stop(mut self) -> std::io::Result<()> {
        let _ = self.stop.take().unwrap().send(());
        self.done.await.unwrap()
    }
}

struct Client {
    read: BufReader<OwnedReadHalf>,
    write: OwnedWriteHalf,
    events: Vec<Event>,
    next: i64,
}

impl Client {
    async fn connect(socket: &Path) -> Self {
        let (read, write) = UnixStream::connect(socket).await.unwrap().into_split();
        Self {
            read: BufReader::new(read),
            write,
            events: Vec::new(),
            next: 1,
        }
    }

    async fn send_raw(&mut self, line: &str) {
        self.write
            .write_all(format!("{line}\n").as_bytes())
            .await
            .unwrap();
    }

    async fn incoming(&mut self) -> Incoming {
        let line = tokio::time::timeout(Duration::from_secs(5), codec::read(&mut self.read))
            .await
            .expect("daemon answers within 5 s")
            .unwrap()
            .expect("daemon keeps the connection open");
        Incoming::parse(&line).unwrap()
    }

    /// The next response, keeping any events that arrive first.
    async fn response(&mut self) -> Response {
        loop {
            match self.incoming().await {
                Incoming::Response(r) => return r,
                Incoming::Notification(n) => {
                    self.events.push(Event::from_notification(&n).unwrap());
                }
            }
        }
    }

    async fn call(&mut self, method: &str, params: Value) -> Response {
        let id = self.next;
        self.next += 1;
        codec::write(&mut self.write, &Request::new(Id::Num(id), method, params))
            .await
            .unwrap();
        let r = self.response().await;
        assert_eq!(r.id, Some(Id::Num(id)));
        r
    }

    async fn event(&mut self) -> Event {
        if !self.events.is_empty() {
            return self.events.remove(0);
        }
        match self.incoming().await {
            Incoming::Notification(n) => Event::from_notification(&n).unwrap(),
            Incoming::Response(r) => panic!("expected an event, got {r:?}"),
        }
    }
}

fn error_code(r: Response) -> i32 {
    r.into_result().unwrap_err().code
}

#[tokio::test]
async fn without_phones_requests_say_so() {
    let d = daemon(&[]).await;
    let mut c = Client::connect(&d.socket).await;
    assert_eq!(
        c.call("devices.list", Value::Null)
            .await
            .into_result()
            .unwrap(),
        json!([])
    );
    assert_eq!(
        error_code(c.call("sms.list", json!({})).await),
        code::NO_DEVICE
    );
    d.stop().await.unwrap();
}

#[tokio::test]
async fn a_phone_that_appears_is_announced_and_served() {
    let d = daemon(&["FAKE0001"]).await;
    let mut c = Client::connect(&d.socket).await;
    assert_eq!(
        c.call("events.subscribe", Value::Null)
            .await
            .into_result()
            .unwrap(),
        json!(true)
    );
    d.devices
        .send(vec![device("FAKE0001", DeviceState::Device)])
        .await
        .unwrap();
    assert_eq!(
        c.event().await,
        Event::DeviceAdded {
            serial: "FAKE0001".into(),
            model: Some("Pixel_Test".into())
        }
    );
    let sms = c
        .call("sms.list", json!({"limit": 10}))
        .await
        .into_result()
        .unwrap();
    assert_eq!(sms[0]["body"], "hello");
    let info = c
        .call("phone.info", json!({"device": "FAKE0001"}))
        .await
        .into_result()
        .unwrap();
    assert_eq!(info["sdk"], 33);
    let slots = c.call("sims.list", json!({})).await.into_result().unwrap();
    assert_eq!(slots.as_array().unwrap().len(), 2);

    d.devices.send(Vec::new()).await.unwrap();
    assert_eq!(
        c.event().await,
        Event::DeviceRemoved {
            serial: "FAKE0001".into()
        }
    );
    assert_eq!(
        error_code(c.call("sms.list", json!({})).await),
        code::NO_DEVICE
    );
    d.stop().await.unwrap();
}

#[tokio::test]
async fn two_phones_need_a_serial() {
    let d = daemon(&["FAKE0001", "FAKE0002"]).await;
    let mut c = Client::connect(&d.socket).await;
    c.call("events.subscribe", Value::Null).await;
    d.devices
        .send(vec![
            device("FAKE0001", DeviceState::Device),
            device("FAKE0002", DeviceState::Device),
        ])
        .await
        .unwrap();
    c.event().await;
    c.event().await;
    let err = c
        .call("sms.list", json!({}))
        .await
        .into_result()
        .unwrap_err();
    assert_eq!(err.code, code::AMBIGUOUS_DEVICE);
    assert_eq!(err.data, Some(json!(["FAKE0001", "FAKE0002"])));
    assert!(
        c.call("sms.list", json!({"device": "FAKE0002"}))
            .await
            .into_result()
            .is_ok()
    );
    assert_eq!(
        error_code(c.call("sms.list", json!({"device": "NOPE"})).await),
        code::NO_DEVICE
    );
    d.stop().await.unwrap();
}

#[tokio::test]
async fn usb_and_wifi_links_to_one_phone_count_once() {
    let mut phone = FakePhone::new(inbox());
    phone.serialno = "HWFAKE01".into();
    let phone = Arc::new(phone);
    let phones = HashMap::from([
        ("FAKE0001".to_owned(), phone.clone()),
        ("192.0.2.7:5555".to_owned(), phone),
    ]);
    let d = daemon_with(phones, None).await;
    let mut c = Client::connect(&d.socket).await;
    c.call("events.subscribe", Value::Null).await;
    let usb = device("FAKE0001", DeviceState::Device);
    let wifi = device("192.0.2.7:5555", DeviceState::Device);
    d.devices.send(vec![usb, wifi]).await.unwrap();
    // sorted first, wins
    assert!(
        matches!(c.event().await, Event::DeviceAdded { serial, .. } if serial == "192.0.2.7:5555")
    );
    // one phone: no serial needed
    assert!(c.call("sms.list", json!({})).await.into_result().is_ok());
    let list = c
        .call("devices.list", Value::Null)
        .await
        .into_result()
        .unwrap();
    assert_eq!(list[0]["state"], "second link");

    // Wi-Fi drops: the USB link takes over
    d.devices
        .send(vec![device("FAKE0001", DeviceState::Device)])
        .await
        .unwrap();
    assert!(
        matches!(c.event().await, Event::DeviceRemoved { serial } if serial == "192.0.2.7:5555")
    );
    assert!(matches!(c.event().await, Event::DeviceAdded { serial, .. } if serial == "FAKE0001"));
    d.stop().await.unwrap();
}

#[tokio::test]
async fn phone_status_has_battery_unread_and_link() {
    let d = daemon(&["192.0.2.7:5555"]).await;
    let mut c = Client::connect(&d.socket).await;
    c.call("events.subscribe", Value::Null).await;
    d.devices
        .send(vec![device("192.0.2.7:5555", DeviceState::Device)])
        .await
        .unwrap();
    c.event().await;
    let s = c
        .call("phone.status", json!({}))
        .await
        .into_result()
        .unwrap();
    assert_eq!(s["link"], "wifi");
    assert_eq!(s["battery"], json!({"level": 57, "charging": true}));
    assert_eq!(s["unread_sms"], 1);
    assert_eq!(s["sms_app"], "org.fake.messages");
    d.stop().await.unwrap();
}

#[tokio::test]
async fn wifi_methods_need_a_real_adb_server() {
    let d = daemon(&[]).await;
    let mut c = Client::connect(&d.socket).await;
    assert_eq!(
        error_code(
            c.call("wifi.connect", json!({"address": "192.0.2.7:5555"}))
                .await
        ),
        code::UNSUPPORTED
    );
    d.stop().await.unwrap();
}

#[tokio::test]
async fn unauthorized_phones_are_listed_but_not_used() {
    let d = daemon(&["FAKE0001"]).await;
    let mut c = Client::connect(&d.socket).await;
    d.devices
        .send(vec![device("FAKE0001", DeviceState::Unauthorized)])
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    let list = c
        .call("devices.list", Value::Null)
        .await
        .into_result()
        .unwrap();
    assert_eq!(list[0]["state"], "unauthorized");
    assert_eq!(
        error_code(c.call("sms.list", json!({})).await),
        code::NO_DEVICE
    );
    d.stop().await.unwrap();
}

#[tokio::test]
async fn protocol_errors_follow_json_rpc() {
    let d = daemon(&[]).await;
    let mut c = Client::connect(&d.socket).await;
    c.send_raw("{not json").await;
    let r = c.response().await;
    assert_eq!((r.id.clone(), error_code(r)), (None, code::PARSE_ERROR));
    c.send_raw(r#"{"jsonrpc":"1.0","id":1,"method":"devices.list"}"#)
        .await;
    assert_eq!(error_code(c.response().await), code::INVALID_REQUEST);
    assert_eq!(
        error_code(c.call("nope", Value::Null).await),
        code::METHOD_NOT_FOUND
    );
    assert_eq!(
        error_code(c.call("sms.list", json!({"limt": 5})).await),
        code::INVALID_PARAMS
    );
    // a notification gets no response: the next response belongs to the next call
    c.send_raw(r#"{"jsonrpc":"2.0","method":"devices.list"}"#)
        .await;
    assert!(
        c.call("devices.list", Value::Null)
            .await
            .into_result()
            .is_ok()
    );
    d.stop().await.unwrap();
}

#[tokio::test]
async fn requests_on_one_connection_run_concurrently() {
    let d = daemon(&["FAKE0001"]).await;
    let mut c = Client::connect(&d.socket).await;
    c.call("events.subscribe", Value::Null).await;
    d.devices
        .send(vec![device("FAKE0001", DeviceState::Device)])
        .await
        .unwrap();
    c.event().await;
    for id in [10, 11] {
        codec::write(
            &mut c.write,
            &Request::new(Id::Num(id), "sms.list", json!({})),
        )
        .await
        .unwrap();
    }
    let mut ids = vec![c.response().await.id, c.response().await.id];
    ids.sort_by_key(|i| format!("{i:?}"));
    assert_eq!(ids, [Some(Id::Num(10)), Some(Id::Num(11))]);
    d.stop().await.unwrap();
}

#[tokio::test]
async fn the_socket_is_private_unique_and_cleaned_up() {
    let d = daemon(&[]).await;
    let mode = std::fs::metadata(&d.socket).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    let backend = Arc::new(FakeBackend {
        phones: HashMap::new(),
        lists: Mutex::new(Some(mpsc::channel(1).1)),
    });
    let second = adbcalld::server::serve(backend, &d.socket, None, async {}).await;
    assert_eq!(second.unwrap_err().kind(), std::io::ErrorKind::AddrInUse);
    let socket = d.socket.clone();
    d.stop().await.unwrap();
    assert!(!socket.exists(), "socket removed on shutdown");
}

#[tokio::test]
async fn a_stale_socket_file_is_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("adbcall.sock");
    drop(std::os::unix::net::UnixListener::bind(&socket).unwrap()); // leaves the file behind
    assert!(socket.exists());
    let backend = Arc::new(FakeBackend {
        phones: HashMap::new(),
        lists: Mutex::new(Some(mpsc::channel(1).1)),
    });
    let (stop, stopped) = oneshot::channel::<()>();
    let path = socket.clone();
    let task = tokio::spawn(async move {
        adbcalld::server::serve(backend, &path, None, async {
            let _ = stopped.await;
        })
        .await
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(UnixStream::connect(&socket).await.is_ok());
    stop.send(()).unwrap();
    task.await.unwrap().unwrap();
}

#[tokio::test]
async fn new_sms_and_call_changes_become_events() {
    let d = daemon_polling(&["FAKE0001"], Some(Duration::from_millis(20))).await;
    let phone = d.phones["FAKE0001"].clone();
    let mut c = Client::connect(&d.socket).await;
    c.call("events.subscribe", Value::Null).await;
    d.devices
        .send(vec![device("FAKE0001", DeviceState::Device)])
        .await
        .unwrap();
    assert!(matches!(c.event().await, Event::DeviceAdded { .. }));
    tokio::time::sleep(Duration::from_millis(100)).await; // first poll sets the starting point

    let mut sms = inbox().remove(0);
    (sms.id, sms.body, sms.date) = (2, "new one".into(), sms.date + 5);
    phone.sms.lock().unwrap().push(sms);
    match c.event().await {
        Event::SmsReceived { serial, sms } => {
            assert_eq!(
                (serial.as_str(), sms.id, sms.body.as_str()),
                ("FAKE0001", 2, "new one")
            );
        }
        other => panic!("expected sms.received, got {other:?}"),
    }

    phone.call_state.lock().unwrap()[0] = 1;
    *phone.ringing_number.lock().unwrap() = "+15550100".into();
    assert_eq!(
        c.event().await,
        Event::CallStateChanged {
            serial: "FAKE0001".into(),
            slot: 0,
            state: adbcall_core::calls::CallState::Ringing {
                number: Some("+15550100".into())
            },
        }
    );
    phone.call_state.lock().unwrap()[0] = 0;
    assert!(matches!(
        c.event().await,
        Event::CallStateChanged {
            slot: 0,
            state: adbcall_core::calls::CallState::Idle,
            ..
        }
    ));

    // an ongoing one is skipped, a normal one comes through
    *phone.notifications.lock().unwrap() = "  Notification List:
    NotificationRecord(0x1: pkg=org.example.sync)
      flags=0x62
      key=0|org.example.sync|1|null|10062
      mUpdateTimeMs=10(x)
    NotificationRecord(0x2: pkg=org.example.chat)
      flags=0x10
      key=0|org.example.chat|7|null|10100
            extras={
                android.title=String (Ann)
                android.text=String (hello)
            }
      mUpdateTimeMs=20(x)
"
    .into();
    match c.event().await {
        Event::NotificationPosted {
            notification: n, ..
        } => {
            assert_eq!(
                (n.package.as_str(), n.title.as_deref(), n.text.as_deref()),
                ("org.example.chat", Some("Ann"), Some("hello"))
            );
        }
        other => panic!("expected notification.posted, got {other:?}"),
    }

    // re-posted unchanged (a newer update time only) is not news; new text is
    let chat = |time: u32, text: &str| {
        format!(
            "  Notification List:
    NotificationRecord(0x2: pkg=org.example.chat)
      flags=0x10
      key=0|org.example.chat|7|null|10100
            extras={{
                android.title=String (Ann)
                android.text=String ({text})
            }}
      mUpdateTimeMs={time}(x)
"
        )
    };
    *phone.notifications.lock().unwrap() = chat(30, "hello");
    tokio::time::sleep(Duration::from_millis(100)).await; // a few polls
    *phone.notifications.lock().unwrap() = chat(40, "hello again");
    match c.event().await {
        Event::NotificationPosted {
            notification: n, ..
        } => assert_eq!(n.text.as_deref(), Some("hello again")),
        other => panic!("expected notification.posted, got {other:?}"),
    }
    d.stop().await.unwrap();
}

#[tokio::test]
async fn old_messages_are_not_announced() {
    let d = daemon_polling(&["FAKE0001"], Some(Duration::from_millis(20))).await;
    let mut c = Client::connect(&d.socket).await;
    c.call("events.subscribe", Value::Null).await;
    d.devices
        .send(vec![device("FAKE0001", DeviceState::Device)])
        .await
        .unwrap();
    assert!(matches!(c.event().await, Event::DeviceAdded { .. }));
    tokio::time::sleep(Duration::from_millis(200)).await; // about ten polls
    assert!(
        c.call("devices.list", Value::Null)
            .await
            .into_result()
            .is_ok()
    );
    assert_eq!(
        c.events,
        Vec::new(),
        "no sms.received or call.state for old state"
    );
    d.stop().await.unwrap();
}
