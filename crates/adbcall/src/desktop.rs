//! Desktop pieces: popups with buttons (`watch --desktop`) and the fuzzel menu.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use adbcall_core::calls::CallState;
use adbcall_core::contacts::Contact;
use adbcall_proto::events::Event;
use adbcall_proto::methods as m;
use serde_json::{Value, json};

use crate::cli::rpc;
use crate::client::Client;
use crate::output::Names;

/// A desktop popup and what its main button does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Popup {
    /// `--app-name`.
    pub app: String,
    /// First line.
    pub summary: String,
    /// Text.
    pub body: String,
    /// Phone the event came from.
    pub serial: String,
    /// What the buttons do.
    pub kind: PopupKind,
}

/// The buttons of a [`Popup`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PopupKind {
    /// No buttons.
    Plain,
    /// Answer (main button) and Decline.
    Ringing,
    /// Reply (main button) to this number.
    Sms {
        /// Number to reply to.
        number: String,
    },
}

/// The popup for `event`, if it gets one. The default SMS app's own notifications are
/// skipped: `sms.received` shows the message with a Reply button instead.
#[must_use]
pub fn popup(event: &Event, names: &Names, sms_app: Option<&str>) -> Option<Popup> {
    match event {
        Event::CallStateChanged {
            serial,
            slot,
            state: CallState::Ringing { number },
        } => Some(Popup {
            app: "Phone".into(),
            summary: format!("SIM {} ringing", slot + 1),
            body: number
                .as_deref()
                .map_or_else(|| "hidden number".into(), |n| names.of(n)),
            serial: serial.clone(),
            kind: PopupKind::Ringing,
        }),
        Event::SmsReceived { serial, sms } => Some(Popup {
            app: "SMS".into(),
            summary: names.of(&sms.address),
            body: sms.body.clone(),
            serial: serial.clone(),
            kind: PopupKind::Sms {
                number: sms.address.clone(),
            },
        }),
        Event::NotificationPosted {
            serial,
            notification: n,
        } if Some(n.package.as_str()) != sms_app => Some(Popup {
            app: n.package.clone(),
            summary: n.title.clone().unwrap_or_else(|| n.package.clone()),
            body: n.text.clone().unwrap_or_default(),
            serial: serial.clone(),
            kind: PopupKind::Plain,
        }),
        _ => None,
    }
}

/// Show `p` with `notify-send`. With buttons, wait for a click in a background task and do
/// it over a new connection to the daemon at `socket`.
pub fn show(p: Popup, socket: PathBuf) {
    let mut cmd = Command::new("notify-send");
    cmd.args(["--app-name", &p.app]);
    // mako runs the action named "default" on a left click
    match &p.kind {
        PopupKind::Plain => {}
        PopupKind::Ringing => {
            cmd.args(["--expire-time", "30000"]);
            cmd.args(["--action", "default=Answer", "--action", "hangup=Decline"]);
        }
        PopupKind::Sms { .. } => {
            cmd.args(["--action", "default=Reply"]);
        }
    }
    // `--` so a text starting with `-` is not read as an option
    cmd.args(["--", &p.summary, &p.body]);
    if p.kind == PopupKind::Plain {
        if let Err(e) = cmd.status() {
            eprintln!("notify-send failed: {e}");
        }
        return;
    }
    tokio::spawn(async move {
        let chosen = tokio::task::spawn_blocking(move || cmd.stderr(Stdio::null()).output())
            .await
            .ok()
            .and_then(Result::ok)
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
            .unwrap_or_default();
        if chosen.is_empty() {
            return; // closed or expired
        }
        if let Err(msg) = act(&p, &chosen, &socket).await {
            notify("adbcall", &msg);
        }
    });
}

/// Do what the clicked button says.
async fn act(p: &Popup, chosen: &str, socket: &Path) -> Result<(), String> {
    let mut client = Client::connect(socket).await.map_err(|e| e.to_string())?;
    match (&p.kind, chosen) {
        (PopupKind::Ringing, "default") => {
            let _: Value = client
                .call(m::CALLS_ANSWER, json!({ "device": p.serial }))
                .await
                .map_err(rpc)?;
        }
        (PopupKind::Ringing, "hangup") => {
            let _: bool = client
                .call(m::CALLS_HANG_UP, json!({ "device": p.serial }))
                .await
                .map_err(rpc)?;
        }
        (PopupKind::Sms { number }, "default") => {
            let prompt = format!("Reply to {}: ", p.summary);
            let mesg = p.body.clone();
            let text = tokio::task::spawn_blocking(move || ask_text(&prompt, &mesg))
                .await
                .map_err(|e| e.to_string())??;
            if text.is_empty() {
                return Ok(());
            }
            let _: Value = client
                .call(
                    m::SMS_SEND,
                    json!({ "device": p.serial, "to": number, "text": text }),
                )
                .await
                .map_err(rpc)?;
            notify("SMS", &format!("sent to {}", p.summary));
        }
        _ => {}
    }
    Ok(())
}

/// Menu entries of `adbcall menu`.
const MENU: [&str; 6] = [
    "Send SMS",
    "Call",
    "Answer",
    "Hang up",
    "Wi-Fi: enable",
    "Open TUI",
];

/// A fuzzel menu of phone actions, for a Sway key binding. Errors are
/// shown as a popup, since there is no terminal.
pub async fn menu(socket: &Path, device: Option<&str>) {
    if let Err(msg) = menu_inner(socket, device).await {
        notify("adbcall", &msg);
    }
}

async fn menu_inner(socket: &Path, device: Option<&str>) -> Result<(), String> {
    let lines: Vec<String> = MENU.iter().map(|s| (*s).to_owned()).collect();
    let Some(choice) = pick("Phone: ", &lines)? else {
        return Ok(());
    };
    if choice == "Open TUI" {
        Command::new("kitty")
            .args(["-e", "adbcall", "tui"])
            .spawn()
            .map_err(|e| format!("cannot start kitty: {e}"))?;
        return Ok(());
    }
    let mut client = Client::connect(socket).await.map_err(|e| e.to_string())?;
    let target = json!({ "device": device });
    match choice.as_str() {
        "Send SMS" | "Call" => {
            let contacts: Vec<Contact> = client
                .call(m::CONTACTS_LIST, target.clone())
                .await
                .map_err(rpc)?;
            let prompt = if choice == "Call" {
                "Call: "
            } else {
                "SMS to: "
            };
            let Some((name, number)) = pick_contact(prompt, &contacts)? else {
                return Ok(());
            };
            if choice == "Call" {
                let _: Value = client
                    .call(m::CALLS_DIAL, json!({ "device": device, "number": number }))
                    .await
                    .map_err(rpc)?;
                return Ok(());
            }
            let text = ask_text(&format!("SMS to {name}: "), "")?;
            if text.is_empty() {
                return Ok(());
            }
            let _: Value = client
                .call(
                    m::SMS_SEND,
                    json!({ "device": device, "to": number, "text": text }),
                )
                .await
                .map_err(rpc)?;
            notify("SMS", &format!("sent to {name}"));
        }
        "Answer" => {
            let _: Value = client.call(m::CALLS_ANSWER, target).await.map_err(rpc)?;
        }
        "Hang up" => {
            let _: bool = client.call(m::CALLS_HANG_UP, target).await.map_err(rpc)?;
        }
        "Wi-Fi: enable" => {
            let addr: String = client.call(m::WIFI_ENABLE, target).await.map_err(rpc)?;
            notify(
                "Phone",
                &format!("on Wi-Fi at {addr}; the cable can be unplugged"),
            );
        }
        _ => {}
    }
    Ok(())
}

/// Pick a contact, or take a typed number. Returns (name to show, number).
fn pick_contact(prompt: &str, contacts: &[Contact]) -> Result<Option<(String, String)>, String> {
    let mut lines: Vec<String> = contacts
        .iter()
        .map(|c| format!("{}  {}", c.name, c.number))
        .collect();
    lines.sort();
    lines.dedup();
    let Some(chosen) = pick(prompt, &lines)? else {
        return Ok(None);
    };
    Ok(Some(
        match contacts
            .iter()
            .find(|c| format!("{}  {}", c.name, c.number) == chosen)
        {
            Some(c) => (c.name.clone(), c.number.clone()),
            None => (chosen.clone(), chosen), // typed a number
        },
    ))
}

/// One of `lines` (or typed text) from fuzzel; `None` when cancelled.
fn pick(prompt: &str, lines: &[String]) -> Result<Option<String>, String> {
    let mut child = Command::new("fuzzel")
        .args(["--dmenu", "--prompt", prompt])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot start fuzzel: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(lines.join("\n").as_bytes());
    }
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    let chosen = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    Ok((!chosen.is_empty()).then_some(chosen))
}

/// One line of text from the user, typed into fuzzel. Empty when cancelled.
fn ask_text(prompt: &str, mesg: &str) -> Result<String, String> {
    let out = Command::new("fuzzel")
        .args(["--dmenu", "--prompt-only", prompt, "--mesg", mesg])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("cannot ask for the reply with fuzzel: {e}"))?;
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// A plain popup.
fn notify(summary: &str, body: &str) {
    let _ = Command::new("notify-send")
        .args(["--app-name", "adbcall", "--", summary, body])
        .status();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sms_gets_a_reply_popup_and_the_sms_apps_own_is_skipped() {
        use adbcall_core::notifications::Notification;
        let names = Names::default();
        let n = |package: &str| Event::NotificationPosted {
            serial: "S".into(),
            notification: Notification {
                key: "k".into(),
                package: package.into(),
                updated: 0,
                title: Some("t".into()),
                text: None,
                ongoing: false,
                summary: false,
            },
        };
        assert_eq!(
            popup(&n("org.fake.messages"), &names, Some("org.fake.messages")),
            None
        );
        assert_eq!(
            popup(&n("org.chat"), &names, Some("org.fake.messages"))
                .unwrap()
                .kind,
            PopupKind::Plain
        );
        let ringing = Event::CallStateChanged {
            serial: "S".into(),
            slot: 0,
            state: CallState::Ringing { number: None },
        };
        let p = popup(&ringing, &names, None).unwrap();
        assert_eq!(
            (p.kind, p.body.as_str()),
            (PopupKind::Ringing, "hidden number")
        );
    }
}
