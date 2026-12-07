//! The CLI against a real adbcalld (in-process) with a fake phone behind it.

#[path = "../../adbcall-core/tests/common/mod.rs"]
mod common;

use std::collections::HashMap;
use std::future::Future;
use std::io::Cursor;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use adbcall::cli::{Term, run};
use adbcall_adb::{Device, DeviceState, ShellOutput};
use adbcall_core::Shell;
use adbcalld::backend::Backend;
use common::{FakePhone, SmsRow};
use tokio::sync::{mpsc, oneshot};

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
        let mut rx = self.lists.lock().unwrap().take().unwrap();
        while let Some(l) = rx.recv().await {
            if tx.send(l).await.is_err() {
                return;
            }
        }
    }

    fn shell(&self, serial: &str) -> Shared {
        Shared(self.phones[serial].clone())
    }
}

struct Env {
    socket: PathBuf,
    phone: Arc<FakePhone>,
    _stop: oneshot::Sender<()>,
    _devices: mpsc::Sender<Vec<Device>>,
    _dir: tempfile::TempDir,
}

/// A daemon with one ready fake phone: one SMS from +989131234567, two SIM contacts named Ali.
async fn env() -> Env {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("adbcall.sock");
    let phone = Arc::new(FakePhone::new(vec![SmsRow {
        id: 1,
        thread_id: 7,
        address: "+989131234567".into(),
        date: 1_700_000_000_000,
        kind: 1,
        read: false,
        sub_id: 2,
        error_code: -1,
        body: "salam\nsecond line".into(),
    }]));
    *phone.sim_contacts.lock().unwrap() = vec![
        (1, "Ali Test".into(), "09131234567".into()),
        (2, "Ali Other".into(), "09121112222".into()),
    ];
    let (devices, rx) = mpsc::channel(4);
    let backend = Arc::new(FakeBackend {
        phones: HashMap::from([("FAKE0001".to_owned(), phone.clone())]),
        lists: Mutex::new(Some(rx)),
    });
    let (stop, stopped) = oneshot::channel::<()>();
    let path = socket.clone();
    tokio::spawn(async move {
        adbcalld::server::serve(backend, &path, None, async {
            let _ = stopped.await;
        })
        .await
    });
    let ready = Device {
        serial: "FAKE0001".into(),
        state: DeviceState::Device,
        product: None,
        model: Some("Pixel_Test".into()),
        device: None,
        transport_id: Some(1),
    };
    devices.send(vec![ready]).await.unwrap();
    let env = Env {
        socket,
        phone,
        _stop: stop,
        _devices: devices,
        _dir: dir,
    };
    for _ in 0..100 {
        if cli(&env, &["status"], "", false).await.0 == 0 {
            return env;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("daemon never got ready");
}

/// Run the CLI; returns (exit code, stdout, stderr).
async fn cli(env: &Env, args: &[&str], input: &str, interactive: bool) -> (i32, String, String) {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut input = Cursor::new(input.as_bytes().to_vec());
    let mut term = Term {
        out: &mut out,
        err: &mut err,
        input: &mut input,
        interactive,
        color: false,
    };
    let mut command_line = vec![
        "adbcall".to_owned(),
        "--socket".into(),
        env.socket.display().to_string(),
    ];
    command_line.extend(args.iter().map(|a| (*a).to_owned()));
    let code = run(command_line.into_iter().map(Into::into), &mut term).await;
    (
        code,
        String::from_utf8(out).unwrap(),
        String::from_utf8(err).unwrap(),
    )
}

#[tokio::test]
async fn says_how_to_start_the_daemon_when_it_is_not_running() {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut input = Cursor::new(Vec::new());
    let mut term = Term {
        out: &mut out,
        err: &mut err,
        input: &mut input,
        interactive: false,
        color: false,
    };
    let args = ["adbcall", "--socket", "/nonexistent/adbcall.sock", "sims"];
    assert_eq!(run(args.map(Into::into), &mut term).await, 1);
    let err = String::from_utf8(err).unwrap();
    assert!(err.contains("adbcalld is not running"), "{err}");
    assert!(err.contains("systemctl --user start adbcalld"), "{err}");
}

#[tokio::test]
async fn lists_sms_with_contact_names_and_indented_lines() {
    let env = env().await;
    let (code, out, _) = cli(&env, &["sms", "list"], "", false).await;
    assert_eq!(code, 0);
    let lines: Vec<&str> = out.lines().collect();
    assert!(lines[0].ends_with("< Ali Test  salam"), "{out}");
    assert!(
        lines[1].trim_start() == "second line" && lines[1].starts_with("   "),
        "{out}"
    );
}

#[tokio::test]
async fn json_output_is_the_daemon_result() {
    let env = env().await;
    let (code, out, _) = cli(&env, &["--json", "sms", "list", "-n", "5"], "", false).await;
    assert_eq!(code, 0);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v[0]["body"], "salam\nsecond line");
}

#[tokio::test]
async fn shows_sims_with_default_roles() {
    let env = env().await;
    let (_, out, _) = cli(&env, &["sims"], "", false).await;
    assert!(
        out.lines().next().unwrap().starts_with("SIM 1  Test Net"),
        "{out}"
    );
    assert!(out.contains("default: sms, calls, data"), "{out}");
}

#[tokio::test]
async fn sends_to_a_contact_found_by_name() {
    let env = env().await;
    let (code, out, err) = cli(&env, &["sms", "send", "ali test", "hi", "there"], "", false).await;
    assert_eq!((code, err.as_str()), (0, ""));
    assert_eq!(out.trim(), "sent to Ali Test (09131234567)");
    assert!(env.phone.isms_calls()[0].contains("'hi there'"));
}

#[tokio::test]
async fn ambiguous_names_fail_in_scripts_and_ask_on_a_terminal() {
    let env = env().await;
    let (code, _, err) = cli(&env, &["calls", "dial", "ali"], "", false).await;
    assert_eq!(code, 1);
    assert!(
        err.contains("matches 2 contacts") && err.contains("Ali Other (09121112222, SIM)"),
        "{err}"
    );

    let (code, out, err) = cli(&env, &["calls", "dial", "ali"], "2\n", true).await;
    assert_eq!(code, 0, "{out}{err}");
    assert!(out.contains(" 2) Ali Test (09131234567, SIM)"), "{out}");
    assert!(out.ends_with("calling Ali Test (09131234567)\n"), "{out}");
    let dialed = env.phone.dialed.lock().unwrap().clone();
    assert_eq!(dialed[0].0, "tel:09131234567");
}

#[tokio::test]
async fn deleting_needs_confirmation() {
    let env = env().await;
    let (code, _, err) = cli(&env, &["contacts", "delete", "ali test"], "", false).await;
    assert_eq!(code, 1);
    assert!(err.contains("needs --yes"), "{err}");
    let (code, out, err) = cli(&env, &["contacts", "delete", "ali test"], "n\n", true).await;
    assert_eq!(code, 1);
    assert!(
        out.contains("delete Ali Test (09131234567) from SIM? [y/N]"),
        "{out}"
    );
    assert!(err.contains("not deleted"), "{err}");
    assert_eq!(env.phone.sim_contacts.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn usage_help_and_completions() {
    let env = env().await;
    assert_eq!(cli(&env, &["sms", "fly"], "", false).await.0, 2);
    let (code, out, _) = cli(&env, &["--help"], "", false).await;
    assert_eq!(code, 0);
    assert!(out.contains("contacts") && out.contains("watch"), "{out}");
    let (code, out, _) = cli(&env, &["completions", "zsh"], "", false).await;
    assert_eq!(code, 0);
    assert!(
        out.starts_with("#compdef adbcall"),
        "{}",
        &out[..40.min(out.len())]
    );
}
