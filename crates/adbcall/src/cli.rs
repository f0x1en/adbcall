//! Command line: `adbcall <noun> <verb>`. Every command prints plain aligned text, or the
//! daemon's JSON with `--json`.

use std::ffi::OsString;
use std::io::{BufRead, Write};
use std::path::PathBuf;

use adbcall_core::calls::{Call, CallState};
use adbcall_core::contacts::{Contact, ContactSource, Store};
use adbcall_core::notifications::Notification;
use adbcall_core::sms::{SendReport, SendStatus, Sms, SmsKind};
use adbcall_core::{DeviceInfo, Number, SimSlot};
use adbcall_proto::events::Event;
use adbcall_proto::methods::{self as m, DeviceSummary};
use clap::{CommandFactory, Parser, Subcommand};
use serde_json::{Value, json};

use crate::client::{Client, ClientError};
use crate::output::{Names, Style, call_kind, duration, fit, notification_line, sms_country, when};
use crate::vcard;

/// Use your Android phone's SMS, calls, contacts and SIM from this PC (needs adbcalld).
#[derive(Debug, Parser)]
#[command(name = "adbcall", version)]
pub struct Cli {
    /// Phone to use (adb serial), when several are connected.
    #[arg(short, long, global = true)]
    device: Option<String>,
    /// Print the daemon's JSON instead of text.
    #[arg(long, global = true)]
    json: bool,
    /// Do not ask for confirmation.
    #[arg(short, long, global = true)]
    yes: bool,
    /// Daemon socket path [default: adbcall.sock in the XDG runtime directory].
    #[arg(long, global = true, env = "ADBCALL_SOCKET")]
    socket: Option<PathBuf>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Debug, Subcommand)]
enum Cmd {
    /// Phones known to adb.
    Devices,
    /// SIM cards: carrier, state, network, signal, defaults.
    Sims,
    /// Phone model, Android version, battery, unread SMS and link (USB or Wi-Fi).
    Status {
        /// Keep printing JSON lines for a waybar `custom` module (`return-type: json`).
        #[arg(long)]
        waybar: bool,
    },
    /// Read and send SMS.
    #[command(subcommand)]
    Sms(SmsCmd),
    /// Call log, dial, answer, hang up.
    #[command(subcommand)]
    Calls(CallsCmd),
    /// Contacts on the SIM and the phone.
    #[command(subcommand)]
    Contacts(ContactsCmd),
    /// Notifications on the phone now.
    Notifications,
    /// Send files to the phone's Download folder, or open links on the phone.
    Send {
        /// Files, or links (http://, https://).
        #[arg(required = true)]
        items: Vec<String>,
    },
    /// Copy new camera photos and videos from the phone (already copied ones are skipped).
    Photos {
        /// Folder to copy into [default: ~/Pictures/Phone].
        dir: Option<PathBuf>,
    },
    /// Take a photo, or record a video, with the phone's camera (needs scrcpy; Android 12+).
    ///
    /// The phone's screen stays off; the camera app never opens. Save to a file, or to
    /// ~/Pictures/Phone by default. A photo also needs ffmpeg.
    Camera {
        /// Use the front camera instead of the rear one.
        #[arg(long)]
        front: bool,
        /// Record a video of this many seconds (0 = until Ctrl+C) instead of a photo.
        #[arg(long, value_name = "SECONDS")]
        video: Option<u32>,
        /// Record the microphone too (video only).
        #[arg(long)]
        audio: bool,
        /// File or folder to save to [default: ~/Pictures/Phone/cam-<time>.jpg|.mp4].
        out: Option<PathBuf>,
    },
    /// Use the phone over Wi-Fi instead of the cable.
    #[command(subcommand)]
    Wifi(WifiCmd),
    /// Print new SMS, calls, notifications and phones as they happen.
    Watch {
        /// Also show each event as a desktop notification (needs `notify-send`).
        #[arg(long)]
        desktop: bool,
    },
    /// Full-screen view: conversations, calls, contacts, notifications (also plain `adbcall`).
    Tui,
    /// A fuzzel menu: send SMS, call, answer, hang up, Wi-Fi, open the TUI.
    Menu,
    /// Print a shell completion script, e.g. `adbcall completions zsh`.
    Completions {
        /// Shell.
        shell: clap_complete::Shell,
    },
}

#[derive(Debug, Subcommand)]
enum WifiCmd {
    /// Switch a USB phone to Wi-Fi (until it reboots). The cable can go afterwards.
    Enable,
    /// Connect to a phone at HOST:PORT; the daemon reconnects it from then on.
    Connect {
        /// e.g. 192.168.1.20:5555, or the address under "Wireless debugging" (Android 11+).
        address: String,
    },
    /// Pair with "Wireless debugging" > "Pair device with pairing code" (Android 11+).
    Pair {
        /// HOST:PORT shown next to the code.
        address: String,
        /// The six-digit code.
        code: String,
    },
    /// Drop a Wi-Fi phone and stop reconnecting it.
    Disconnect {
        /// HOST:PORT, as `adbcall devices` shows it.
        address: String,
    },
}

#[derive(Debug, Subcommand)]
enum SmsCmd {
    /// Newest messages, newest last.
    List {
        /// How many.
        #[arg(short = 'n', long, default_value_t = 20)]
        limit: usize,
    },
    /// The conversation with a contact or number.
    Thread {
        /// Name (part of it) or number.
        who: String,
        /// How many messages.
        #[arg(short = 'n', long, default_value_t = 20)]
        limit: usize,
    },
    /// Send an SMS; long texts go as one multipart message.
    Send {
        /// Name (part of it) or number.
        who: String,
        /// The text (several words are joined with spaces).
        #[arg(required = true, num_args = 1..)]
        text: Vec<String>,
        /// SIM slot (1 or 2) [default: the phone's SMS SIM].
        #[arg(long)]
        sim: Option<u32>,
        /// Seconds to wait for sent/failed.
        #[arg(long, default_value_t = 30)]
        wait: u64,
    },
}

#[derive(Debug, Subcommand)]
enum CallsCmd {
    /// Call log, newest last.
    List {
        /// How many.
        #[arg(short = 'n', long, default_value_t = 20)]
        limit: usize,
    },
    /// Call state of each SIM.
    State,
    /// Call a contact or number.
    Dial {
        /// Name (part of it) or number.
        who: String,
        /// SIM slot (1 or 2) [default: the phone's calling SIM].
        #[arg(long)]
        sim: Option<u32>,
    },
    /// Answer the ringing call.
    Answer,
    /// End the call.
    Hangup,
}

#[derive(Debug, Subcommand)]
enum ContactsCmd {
    /// All contacts, optionally only names containing TEXT.
    List {
        /// Part of a name.
        filter: Option<String>,
    },
    /// Add a contact to phone storage (shown in the phone's Contacts app), or to the SIM.
    Add {
        /// Store on the SIM card instead of phone storage.
        #[arg(long)]
        sim: bool,
        /// Name.
        name: String,
        /// Number.
        number: String,
    },
    /// Change a contact's name and number.
    Edit {
        /// Name (part of it) or number of the contact to change.
        who: String,
        /// New name.
        name: String,
        /// New number.
        number: String,
    },
    /// Delete a contact.
    Delete {
        /// Name (part of it) or number.
        who: String,
    },
    /// Save all contacts (SIM, phone and synced apps) to one vCard file.
    Export {
        /// File to write, e.g. contacts.vcf; `-` for standard output.
        file: PathBuf,
    },
    /// Add the contacts of a vCard file to phone storage; numbers already there are skipped.
    Import {
        /// A .vcf file, e.g. from `contacts export` or another phone.
        file: PathBuf,
    },
}

/// Where output goes and whether a person is there to answer questions.
pub struct Term<'a> {
    /// Normal output.
    pub out: &'a mut dyn Write,
    /// Errors.
    pub err: &'a mut dyn Write,
    /// Answers to questions.
    pub input: &'a mut dyn BufRead,
    /// stdin and stdout are terminals.
    pub interactive: bool,
    /// Use bold/dim.
    pub color: bool,
}

impl std::fmt::Debug for Term<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Term")
            .field("interactive", &self.interactive)
            .field("color", &self.color)
            .finish_non_exhaustive()
    }
}

/// Run `adbcall` with `args`; returns the exit code (0 ok, 1 failed, 2 bad usage).
pub async fn run(args: impl IntoIterator<Item = OsString>, term: &mut Term<'_>) -> i32 {
    let mut args: Vec<OsString> = args.into_iter().collect();
    // plain `adbcall` on a terminal opens the full-screen view
    if args.len() == 1 && term.interactive {
        args.push("tui".into());
    }
    let cli = match Cli::try_parse_from(args) {
        Ok(c) => c,
        Err(e) => {
            let code = if e.use_stderr() { 2 } else { 0 }; // --help and --version are not errors
            let _ = if e.use_stderr() {
                write!(term.err, "{}", e.render())
            } else {
                write!(term.out, "{}", e.render())
            };
            return code;
        }
    };
    if let Cmd::Completions { shell } = cli.cmd {
        clap_complete::generate(shell, &mut Cli::command(), "adbcall", &mut term.out);
        return 0;
    }
    let Some(socket) = cli.socket.clone().or_else(|| {
        std::env::var_os("XDG_RUNTIME_DIR").map(|d| PathBuf::from(d).join("adbcall.sock"))
    }) else {
        let _ = writeln!(
            term.err,
            "adbcall: XDG_RUNTIME_DIR is not set; pass --socket"
        );
        return 1;
    };
    if let Cmd::Status { waybar: true } = cli.cmd {
        crate::desktop::waybar(&socket, cli.device.as_deref(), &mut term.out).await;
        return 0;
    }
    if let Cmd::Menu = cli.cmd {
        crate::desktop::menu(&socket, cli.device.as_deref()).await;
        return 0;
    }
    if let Cmd::Camera {
        front,
        video,
        audio,
        out,
    } = &cli.cmd
    {
        return match camera(
            cli.device.as_deref(),
            *front,
            *video,
            *audio,
            out.as_deref(),
            cli.json,
            term,
        ) {
            Ok(()) => 0,
            Err(msg) => {
                let _ = writeln!(term.err, "adbcall: {msg}");
                1
            }
        };
    }
    if let Cmd::Tui = cli.cmd {
        let result = if term.interactive {
            crate::tui::run(socket, cli.device.clone()).await
        } else {
            Err("tui needs a terminal".into())
        };
        return match result {
            Ok(()) => 0,
            Err(msg) => {
                let _ = writeln!(term.err, "adbcall: {msg}");
                1
            }
        };
    }
    let result = match Client::connect(&socket).await {
        Ok(client) => {
            Ctx {
                cli: &cli,
                socket: socket.clone(),
                client,
                style: Style {
                    color: term.color && !cli.json,
                },
            }
            .run(term)
            .await
        }
        Err(e) => Err(e.to_string()),
    };
    match result {
        Ok(()) => 0,
        Err(msg) => {
            let _ = writeln!(term.err, "adbcall: {msg}");
            1
        }
    }
}

type Res = Result<(), String>;

struct Ctx<'c> {
    cli: &'c Cli,
    socket: PathBuf,
    client: Client,
    style: Style,
}

pub(crate) fn rpc(e: ClientError) -> String {
    match e {
        ClientError::Rpc(r) => match r.data {
            Some(d) => format!("{} ({d})", r.message),
            None => r.message,
        },
        other => other.to_string(),
    }
}

impl Ctx<'_> {
    fn target(&self) -> Value {
        json!({ "device": self.cli.device })
    }

    fn with_device(&self, mut params: Value) -> Value {
        params["device"] = json!(self.cli.device);
        params
    }

    async fn get<T: serde::de::DeserializeOwned>(
        &mut self,
        method: &str,
        params: Value,
    ) -> Result<T, String> {
        self.client.call(method, params).await.map_err(rpc)
    }

    /// Print `value` as JSON when asked to; returns whether it did.
    fn json(&self, term: &mut Term<'_>, value: &impl serde::Serialize) -> bool {
        if self.cli.json {
            let _ = writeln!(
                term.out,
                "{}",
                serde_json::to_string_pretty(value).unwrap_or_default()
            );
        }
        self.cli.json
    }

    /// The phone's default SMS app, if the phone can be reached.
    async fn sms_app(&mut self) -> Option<String> {
        let s: m::PhoneStatus = self.get(m::PHONE_STATUS, self.target()).await.ok()?;
        s.status.sms_app
    }

    async fn names(&mut self) -> Result<Names, String> {
        let contacts: Vec<Contact> = self.get(m::CONTACTS_LIST, self.target()).await?;
        let sims: Vec<SimSlot> = self.get(m::SIMS_LIST, self.target()).await?;
        Ok(Names::new(&contacts, sms_country(&sims)))
    }

    async fn run(mut self, term: &mut Term<'_>) -> Res {
        let target = self.target();
        match &self.cli.cmd {
            Cmd::Devices => {
                let list: Vec<DeviceSummary> = self.get(m::DEVICES_LIST, Value::Null).await?;
                if !self.json(term, &list) {
                    if list.is_empty() {
                        let _ = writeln!(
                            term.out,
                            "no phones (is USB debugging on and the cable plugged in?)"
                        );
                    }
                    for d in &list {
                        let _ = writeln!(
                            term.out,
                            "{}  {}  {}",
                            fit(&d.serial, 20),
                            fit(&d.state, 13),
                            d.model.as_deref().unwrap_or("")
                        );
                    }
                }
            }
            Cmd::Status { .. } => self.status(target, term).await?,
            Cmd::Sims => {
                let sims: Vec<SimSlot> = self.get(m::SIMS_LIST, target).await?;
                if !self.json(term, &sims) {
                    for s in &sims {
                        let mut roles = Vec::new();
                        if s.default_sms {
                            roles.push("sms");
                        }
                        if s.default_voice {
                            roles.push("calls");
                        }
                        if s.default_data {
                            roles.push("data");
                        }
                        let signal = s.dbm.map_or_else(|| "?".into(), |d| format!("{d} dBm"));
                        let _ = writeln!(
                            term.out,
                            "SIM {}  {}  {}  {}  {}  {}",
                            s.slot + 1,
                            self.style.bold(&fit(&s.carrier, 12)),
                            fit(&s.state, 7),
                            fit(&s.network, 5),
                            fit(&signal, 8),
                            self.style.dim(&format!(
                                "default: {}",
                                if roles.is_empty() {
                                    "-".into()
                                } else {
                                    roles.join(", ")
                                }
                            ))
                        );
                    }
                }
            }
            Cmd::Sms(c) => self.sms(c, term).await?,
            Cmd::Calls(c) => self.calls(c, term).await?,
            Cmd::Contacts(c) => self.contacts(c, term).await?,
            Cmd::Notifications => {
                let list: Vec<Notification> = self.get(m::NOTIFICATIONS_LIST, target).await?;
                if !self.json(term, &list) {
                    for n in &list {
                        let _ = writeln!(
                            term.out,
                            "{}  {}  {}",
                            self.style.dim(&when(n.updated)),
                            fit(&n.package, 28),
                            notification_line(n)
                        );
                    }
                }
            }
            Cmd::Wifi(w) => self.wifi(w, target, term).await?,
            Cmd::Send { items } => self.send(items, term).await?,
            Cmd::Photos { dir } => self.photos(dir.as_deref(), term).await?,
            Cmd::Watch { desktop } => self.watch(*desktop, term).await?,
            Cmd::Completions { .. } | Cmd::Tui | Cmd::Menu | Cmd::Camera { .. } => {
                unreachable!("handled before connecting")
            }
        }
        Ok(())
    }

    /// Each item: a link is opened on the phone, a file is copied to its Download folder.
    /// Without a terminal (a file manager's "Send to phone"), the result is a popup.
    async fn send(&mut self, items: &[String], term: &mut Term<'_>) -> Res {
        let mut done = Vec::new();
        for item in items {
            let line = if item.starts_with("http://") || item.starts_with("https://") {
                let _: Value = self
                    .get(m::URL_OPEN, self.with_device(json!({ "url": item })))
                    .await?;
                format!("opened {item} on the phone")
            } else {
                let path =
                    std::fs::canonicalize(item).map_err(|e| format!("cannot read {item}: {e}"))?;
                let params = json!({ "path": path.to_string_lossy() });
                let remote: String = self.get(m::FILES_SEND, self.with_device(params)).await?;
                format!("sent {item} to {remote}")
            };
            if !self.json(term, &line) {
                let _ = writeln!(term.out, "{line}");
            }
            done.push(line);
        }
        if !term.interactive {
            let _ = std::process::Command::new("notify-send")
                .args(["--app-name", "adbcall", "--", "Phone", &done.join("\n")])
                .status();
        }
        Ok(())
    }

    async fn photos(&mut self, dir: Option<&std::path::Path>, term: &mut Term<'_>) -> Res {
        let dir = match dir {
            Some(d) => std::path::absolute(d).map_err(|e| e.to_string())?,
            None => std::env::var_os("HOME")
                .map(|h| PathBuf::from(h).join("Pictures/Phone"))
                .ok_or("HOME is not set; pass a folder")?,
        };
        if !self.cli.json {
            let _ = writeln!(term.out, "copying new photos to {} ...", dir.display());
        }
        let r: m::PhotosReport = self
            .get(
                m::PHOTOS_PULL,
                self.with_device(json!({ "dir": dir.to_string_lossy() })),
            )
            .await?;
        if !self.json(term, &r) {
            for name in &r.copied {
                let _ = writeln!(term.out, "  {name}");
            }
            let _ = writeln!(
                term.out,
                "{} copied, {} already there",
                r.copied.len(),
                r.skipped
            );
        }
        Ok(())
    }

    async fn status(&mut self, target: Value, term: &mut Term<'_>) -> Res {
        let i: DeviceInfo = self.get(m::PHONE_INFO, target.clone()).await?;
        let s: m::PhoneStatus = self.get(m::PHONE_STATUS, target).await?;
        let mut both = serde_json::to_value(&s).map_err(|e| e.to_string())?;
        both["device"] = serde_json::to_value(&i).map_err(|e| e.to_string())?;
        if !self.json(term, &both) {
            let _ = writeln!(
                term.out,
                "{} {}, Android {} (SDK {})",
                i.manufacturer, i.model, i.release, i.sdk
            );
            let link = if s.link == "wifi" { "Wi-Fi" } else { "USB" };
            let battery = s.status.battery.map_or_else(String::new, |b| {
                let charging = if b.charging { " (charging)" } else { "" };
                format!(", battery {}%{charging}", b.level)
            });
            let _ = writeln!(
                term.out,
                "{} over {link}{battery}, {} unread SMS",
                s.serial, s.status.unread_sms
            );
        }
        Ok(())
    }

    async fn wifi(&mut self, w: &WifiCmd, target: Value, term: &mut Term<'_>) -> Res {
        let (method, params) = match w {
            WifiCmd::Enable => (m::WIFI_ENABLE, target),
            WifiCmd::Connect { address } => (m::WIFI_CONNECT, json!({ "address": address })),
            WifiCmd::Pair { address, code } => {
                (m::WIFI_PAIR, json!({ "address": address, "code": code }))
            }
            WifiCmd::Disconnect { address } => (m::WIFI_DISCONNECT, json!({ "address": address })),
        };
        let msg: String = self.get(method, params).await?;
        if !self.json(term, &msg) {
            let _ = writeln!(term.out, "{msg}");
            if matches!(w, WifiCmd::Enable) {
                let _ = writeln!(term.out, "on Wi-Fi now; the cable can be unplugged");
            }
        }
        Ok(())
    }

    fn print_sms(&self, term: &mut Term<'_>, names: &Names, list: &[Sms]) {
        let width = list
            .iter()
            .map(|m| names.of(&m.address).chars().count())
            .max()
            .unwrap_or(0)
            .min(20);
        for msg in list.iter().rev() {
            let arrow = match msg.kind {
                SmsKind::Inbox => "<",
                SmsKind::Failed => "!",
                _ => ">",
            };
            let mut lines = msg.body.lines();
            let first = lines.next().unwrap_or("");
            let _ = writeln!(
                term.out,
                "{} {} {}  {first}",
                self.style.dim(&when(msg.date)),
                arrow,
                self.style.bold(&fit(&names.of(&msg.address), width))
            );
            for more in lines {
                let _ = writeln!(term.out, "{}{more}", " ".repeat(15 + width + 2));
            }
        }
    }

    async fn sms(&mut self, c: &SmsCmd, term: &mut Term<'_>) -> Res {
        match c {
            SmsCmd::List { limit } => {
                let list: Vec<Sms> = self
                    .get(m::SMS_LIST, self.with_device(json!({"limit": limit})))
                    .await?;
                if !self.json(term, &list) {
                    let names = self.names().await?;
                    self.print_sms(term, &names, &list);
                }
            }
            SmsCmd::Thread { who, limit } => {
                let (name, number) = self.resolve_number(who, term).await?;
                let names = self.names().await?;
                let recent: Vec<Sms> = self
                    .get(m::SMS_LIST, self.with_device(json!({"limit": 1000})))
                    .await?;
                let target = Number::parse(&number, names.country());
                let Some(thread_id) = recent
                    .iter()
                    .find(|m| Number::parse(&m.address, names.country()) == target)
                    .map(|m| m.thread_id)
                else {
                    return Err(format!("no messages with {name} in the last 1000"));
                };
                let list: Vec<Sms> = self
                    .get(
                        m::SMS_THREAD,
                        self.with_device(json!({"thread_id": thread_id, "limit": limit})),
                    )
                    .await?;
                if !self.json(term, &list) {
                    self.print_sms(term, &names, &list);
                }
            }
            SmsCmd::Send {
                who,
                text,
                sim,
                wait,
            } => {
                let (name, number) = self.resolve_number(who, term).await?;
                let text = text.join(" ");
                let slot = slot_index(*sim)?;
                let report: SendReport = self
                    .get(
                        m::SMS_SEND,
                        self.with_device(
                            json!({"to": number, "text": text, "slot": slot, "wait_secs": wait}),
                        ),
                    )
                    .await?;
                if !self.json(term, &report) {
                    let parts = if report.parts == 1 {
                        String::new()
                    } else {
                        format!(" in {} parts", report.parts)
                    };
                    let line = match report.status {
                        SendStatus::Sent => format!("sent to {name} ({number}){parts}"),
                        SendStatus::Pending => format!(
                            "queued for {name} ({number}){parts}; not confirmed after {wait} s"
                        ),
                        SendStatus::Failed { error_code } => {
                            return Err(format!(
                                "sending to {name} ({number}) failed{}",
                                error_code.map_or(String::new(), |c| format!(" (radio error {c})"))
                            ));
                        }
                    };
                    let _ = writeln!(term.out, "{line}");
                }
            }
        }
        Ok(())
    }

    async fn calls(&mut self, c: &CallsCmd, term: &mut Term<'_>) -> Res {
        let target = self.target();
        match c {
            CallsCmd::List { limit } => {
                let list: Vec<Call> = self
                    .get(m::CALLS_LIST, self.with_device(json!({"limit": limit})))
                    .await?;
                if !self.json(term, &list) {
                    let names = self.names().await?;
                    for call in list.iter().rev() {
                        let kind = call_kind(&call.kind);
                        let _ = writeln!(
                            term.out,
                            "{}  {}  {:>6}  {}",
                            self.style.dim(&when(call.date)),
                            fit(kind, 9),
                            duration(call.duration),
                            self.style.bold(&names.of(&call.number))
                        );
                    }
                }
            }
            CallsCmd::State => {
                let states: Vec<CallState> = self.get(m::CALLS_STATE, target).await?;
                if !self.json(term, &states) {
                    for (i, s) in states.iter().enumerate() {
                        let text = match s {
                            CallState::Idle => "idle".into(),
                            CallState::OffHook => "in a call".into(),
                            CallState::Ringing { number } => {
                                format!("ringing: {}", number.as_deref().unwrap_or("hidden number"))
                            }
                        };
                        let _ = writeln!(term.out, "SIM {}  {text}", i + 1);
                    }
                }
            }
            CallsCmd::Dial { who, sim } => {
                let (name, number) = self.resolve_number(who, term).await?;
                let slot = slot_index(*sim)?;
                let r: Value = self
                    .get(
                        m::CALLS_DIAL,
                        self.with_device(json!({"number": number, "slot": slot})),
                    )
                    .await?;
                if !self.json(term, &r) {
                    let _ = writeln!(term.out, "calling {name} ({number})");
                }
            }
            CallsCmd::Answer => {
                let r: Value = self.get(m::CALLS_ANSWER, target).await?;
                if !self.json(term, &r) {
                    let _ = writeln!(term.out, "answered");
                }
            }
            CallsCmd::Hangup => {
                let ended: bool = self.get(m::CALLS_HANG_UP, target).await?;
                if !self.json(term, &ended) {
                    let _ = writeln!(
                        term.out,
                        "{}",
                        if ended {
                            "call ended"
                        } else {
                            "no call to end"
                        }
                    );
                }
            }
        }
        Ok(())
    }

    async fn contacts(&mut self, c: &ContactsCmd, term: &mut Term<'_>) -> Res {
        match c {
            ContactsCmd::List { filter } => {
                let mut list: Vec<Contact> = self.get(m::CONTACTS_LIST, self.target()).await?;
                if let Some(f) = filter {
                    let f = f.to_lowercase();
                    list.retain(|c| c.name.to_lowercase().contains(&f));
                }
                list.sort_by_key(|c| c.name.to_lowercase());
                if !self.json(term, &list) {
                    let width = list
                        .iter()
                        .map(|c| c.name.chars().count())
                        .max()
                        .unwrap_or(0)
                        .min(30);
                    for c in &list {
                        let _ = writeln!(
                            term.out,
                            "{}  {}  {}",
                            self.style.bold(&fit(&c.name, width)),
                            fit(&c.number, 16),
                            self.style.dim(&source_name(&c.source))
                        );
                    }
                }
            }
            ContactsCmd::Add { sim, name, number } => {
                let store = if *sim { Store::Sim } else { Store::Phone };
                let added: Contact = self
                    .get(
                        m::CONTACTS_ADD,
                        self.with_device(json!({"store": store, "name": name, "number": number})),
                    )
                    .await?;
                if !self.json(term, &added) {
                    let _ = writeln!(
                        term.out,
                        "added {} ({}) to {}",
                        added.name,
                        added.number,
                        source_name(&added.source)
                    );
                }
            }
            ContactsCmd::Edit { who, name, number } => {
                let contact = self.resolve_contact(who, term).await?;
                let edited: Contact = self
                    .get(
                        m::CONTACTS_EDIT,
                        self.with_device(
                            json!({"contact": contact, "name": name, "number": number}),
                        ),
                    )
                    .await?;
                if !self.json(term, &edited) {
                    let _ = writeln!(
                        term.out,
                        "{} ({}) is now {} ({})",
                        contact.name, contact.number, edited.name, edited.number
                    );
                }
            }
            ContactsCmd::Delete { who } => {
                let contact = self.resolve_contact(who, term).await?;
                if !self.cli.yes {
                    if !term.interactive {
                        return Err("deleting needs --yes when not run in a terminal".into());
                    }
                    let more = match contact.numbers_in_contact {
                        0 | 1 => String::new(),
                        2 => " and its other number".to_owned(),
                        n => format!(" and its {} other numbers", n - 1),
                    };
                    let q = format!(
                        "delete {} ({}{more}) from {}?",
                        contact.name,
                        contact.number,
                        source_name(&contact.source)
                    );
                    if !ask_yes(term, &q) {
                        return Err("not deleted".into());
                    }
                }
                let r: Value = self
                    .get(
                        m::CONTACTS_DELETE,
                        self.with_device(json!({"contact": contact})),
                    )
                    .await?;
                if !self.json(term, &r) {
                    let _ = writeln!(term.out, "deleted {} ({})", contact.name, contact.number);
                }
            }
            ContactsCmd::Export { file } => self.export_contacts(file, term).await?,
            ContactsCmd::Import { file } => self.import_contacts(file, term).await?,
        }
        Ok(())
    }

    async fn export_contacts(&mut self, file: &std::path::Path, term: &mut Term<'_>) -> Res {
        let all: Vec<Contact> = self.get(m::CONTACTS_LIST, self.target()).await?;
        let sims: Vec<SimSlot> = self.get(m::SIMS_LIST, self.target()).await?;
        let country = sms_country(&sims);
        let country = country.as_deref();
        // one card per name: the same person on the SIM and in an app becomes one card
        let mut cards: Vec<vcard::Card> = Vec::new();
        for c in all {
            let key = Number::parse(&c.number, country);
            match cards.iter_mut().find(|k| k.name == c.name) {
                Some(k) => {
                    if !k.numbers.iter().any(|n| Number::parse(n, country) == key) {
                        k.numbers.push(c.number);
                    }
                }
                None => cards.push(vcard::Card {
                    name: c.name,
                    numbers: vec![c.number],
                }),
            }
        }
        cards.sort_by_key(|c| c.name.to_lowercase());
        let text = vcard::write(&cards);
        if file.as_os_str() == "-" {
            let _ = term.out.write_all(text.as_bytes());
        } else {
            std::fs::write(file, text)
                .map_err(|e| format!("cannot write {}: {e}", file.display()))?;
            let summary = json!({"file": file, "contacts": cards.len()});
            if !self.json(term, &summary) {
                let _ = writeln!(
                    term.out,
                    "saved {} contacts to {}",
                    cards.len(),
                    file.display()
                );
            }
        }
        Ok(())
    }

    async fn import_contacts(&mut self, file: &std::path::Path, term: &mut Term<'_>) -> Res {
        let text = std::fs::read_to_string(file)
            .map_err(|e| format!("cannot read {}: {e}", file.display()))?;
        let cards = vcard::parse(&text);
        if cards.is_empty() {
            return Err(format!("no contacts with a number in {}", file.display()));
        }
        let all: Vec<Contact> = self.get(m::CONTACTS_LIST, self.target()).await?;
        let sims: Vec<SimSlot> = self.get(m::SIMS_LIST, self.target()).await?;
        let country = sms_country(&sims);
        let country = country.as_deref();
        // only phone storage counts: SIM contacts are copied in, so they show in one place
        let mut known: Vec<Number> = all
            .iter()
            .filter(|c| matches!(c.source, ContactSource::Phone { .. }))
            .map(|c| Number::parse(&c.number, country))
            .collect();
        let (mut added, mut skipped, mut failed) = (0, 0, 0);
        for card in cards {
            let numbers: Vec<Number> = card
                .numbers
                .iter()
                .map(|n| Number::parse(n, country))
                .collect();
            if numbers.iter().any(|n| known.contains(n)) {
                skipped += 1;
                continue;
            }
            let params = json!({
                "store": Store::Phone,
                "name": card.name,
                "number": card.numbers[0],
                "more_numbers": &card.numbers[1..],
            });
            match self
                .get::<Contact>(m::CONTACTS_ADD, self.with_device(params))
                .await
            {
                Ok(_) => {
                    added += 1;
                    known.extend(numbers);
                    if !self.cli.json {
                        let _ = writeln!(
                            term.out,
                            "added {} ({})",
                            card.name,
                            card.numbers.join(", ")
                        );
                    }
                }
                Err(e) => {
                    failed += 1;
                    let _ = writeln!(term.err, "{}: {e}", card.name);
                }
            }
        }
        let summary = json!({"added": added, "skipped": skipped, "failed": failed});
        if !self.json(term, &summary) {
            let _ = writeln!(
                term.out,
                "{added} added, {skipped} skipped (already in phone storage), {failed} failed"
            );
        }
        if failed > 0 {
            return Err(format!("{failed} contacts were not added"));
        }
        Ok(())
    }

    async fn watch(&mut self, desktop: bool, term: &mut Term<'_>) -> Res {
        let _: bool = self.get(m::EVENTS_SUBSCRIBE, Value::Null).await?;
        let mut names = self.names().await.unwrap_or_default();
        let mut sms_app = self.sms_app().await;
        if !self.cli.json {
            let _ = writeln!(
                term.out,
                "{}",
                self.style
                    .dim("watching for SMS, calls, notifications and phones (Ctrl+C to stop)")
            );
        }
        while let Some(event) = self.client.next_event().await.map_err(rpc)? {
            if desktop && let Some(p) = crate::desktop::popup(&event, &names, sms_app.as_deref()) {
                crate::desktop::show(p, self.socket.clone());
            }
            if self.json(term, &event.to_notification()) {
                continue;
            }
            let now = self
                .style
                .dim(&when(jiff::Timestamp::now().as_millisecond()));
            let line = match &event {
                Event::DeviceAdded { serial, model } => format!(
                    "phone connected: {} ({serial})",
                    model.as_deref().unwrap_or("?")
                ),
                Event::DeviceRemoved { serial } => format!("phone disconnected: {serial}"),
                Event::SmsReceived { sms, .. } => format!(
                    "SMS from {}: {}",
                    self.style.bold(&names.of(&sms.address)),
                    sms.body
                ),
                Event::CallStateChanged { slot, state, .. } => match state {
                    CallState::Ringing { number } => format!(
                        "SIM {} ringing: {}",
                        slot + 1,
                        self.style.bold(
                            &number
                                .as_deref()
                                .map_or_else(|| "hidden number".into(), |n| names.of(n))
                        )
                    ),
                    CallState::OffHook => format!("SIM {} in a call", slot + 1),
                    CallState::Idle => format!("SIM {} call ended", slot + 1),
                },
                Event::BatteryChanged { battery: b, .. } => format!(
                    "battery {}%{}",
                    b.level,
                    if b.charging { ", charging" } else { "" }
                ),
                Event::NotificationPosted { notification, .. } => format!(
                    "{}: {}",
                    self.style.bold(&notification.package),
                    notification_line(notification)
                ),
            };
            let _ = writeln!(term.out, "{now} {line}");
            if matches!(event, Event::DeviceAdded { .. }) {
                names = self.names().await.unwrap_or_default();
                sms_app = self.sms_app().await;
            }
        }
        Ok(())
    }

    /// A number as given, or the number of the contact the user means.
    async fn resolve_number(
        &mut self,
        who: &str,
        term: &mut Term<'_>,
    ) -> Result<(String, String), String> {
        if looks_like_number(who) {
            let names = self.names().await.unwrap_or_default();
            let number: String = who
                .chars()
                .filter(|c| !c.is_whitespace() && *c != '-')
                .collect();
            return Ok((names.of(&number), number));
        }
        let mut hits = self.find_contacts(who).await?;
        // the same name and number stored twice is one choice
        hits.dedup_by(|a, b| a.name == b.name && a.number == b.number);
        let c = self.choose(who, hits, term)?;
        Ok((c.name, c.number))
    }

    /// The one contact record the user means (duplicates stay separate: each is a record).
    async fn resolve_contact(&mut self, who: &str, term: &mut Term<'_>) -> Result<Contact, String> {
        let hits = if looks_like_number(who) {
            let names = self.names().await?;
            let target = Number::parse(who, names.country());
            let all: Vec<Contact> = self.get(m::CONTACTS_LIST, self.target()).await?;
            all.into_iter()
                .filter(|c| Number::parse(&c.number, names.country()) == target)
                .collect()
        } else {
            self.find_contacts(who).await?
        };
        self.choose(who, hits, term)
    }

    async fn find_contacts(&mut self, who: &str) -> Result<Vec<Contact>, String> {
        let all: Vec<Contact> = self.get(m::CONTACTS_LIST, self.target()).await?;
        let w = who.to_lowercase();
        let mut hits: Vec<Contact> = all
            .into_iter()
            .filter(|c| c.name.to_lowercase().contains(&w))
            .collect();
        hits.sort_by_key(|c| (c.name.to_lowercase(), c.number.clone()));
        Ok(hits)
    }

    fn choose(
        &self,
        who: &str,
        mut hits: Vec<Contact>,
        term: &mut Term<'_>,
    ) -> Result<Contact, String> {
        let label = |c: &Contact| format!("{} ({}, {})", c.name, c.number, source_name(&c.source));
        match hits.len() {
            0 => Err(format!("no contact matches {who:?}")),
            1 => Ok(hits.remove(0)),
            n if !term.interactive || self.cli.json => Err(format!(
                "{who:?} matches {n} contacts: {}",
                hits.iter().map(label).collect::<Vec<_>>().join("; ")
            )),
            n => {
                for (i, c) in hits.iter().enumerate() {
                    let _ = writeln!(term.out, "{:>2}) {}", i + 1, label(c));
                }
                let _ = write!(term.out, "which one (1-{n})? ");
                let _ = term.out.flush();
                let mut line = String::new();
                let _ = term.input.read_line(&mut line);
                match line.trim().parse::<usize>() {
                    Ok(i) if (1..=n).contains(&i) => Ok(hits.remove(i - 1)),
                    _ => Err("no contact chosen".into()),
                }
            }
        }
    }
}

/// Take a photo or record a video with the phone's camera, by driving scrcpy. The capture runs
/// through scrcpy's own pushed server (no app installed, no root) and never turns the screen on.
/// A photo is one frame pulled from a short recording with ffmpeg. Needs no daemon.
fn camera(
    device: Option<&str>,
    front: bool,
    video: Option<u32>,
    audio: bool,
    out: Option<&std::path::Path>,
    as_json: bool,
    term: &mut Term<'_>,
) -> Res {
    let ext = if video.is_some() { "mp4" } else { "jpg" };
    let path = match out {
        // a folder gets the default name; anything else is the file itself
        Some(p) if p.is_dir() => p.join(default_cam_name(ext)),
        Some(p) => std::path::absolute(p).map_err(|e| e.to_string())?,
        None => std::env::var_os("HOME")
            .map(|h| {
                PathBuf::from(h)
                    .join("Pictures/Phone")
                    .join(default_cam_name(ext))
            })
            .ok_or("HOME is not set; pass a file to save to")?,
    };
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("cannot make {}: {e}", parent.display()))?;
    }
    let facing = if front { "front" } else { "back" };

    // scrcpy records h264 into an mp4; cap the size so the encoder accepts it
    let record = match video {
        Some(_) => path.clone(),
        None => std::env::temp_dir().join(format!("adbcall-cam-{}.mp4", std::process::id())),
    };
    let mut scrcpy = std::process::Command::new("scrcpy");
    if let Some(serial) = device {
        scrcpy.args(["-s", serial]);
    }
    scrcpy.args([
        "--video-source=camera",
        &format!("--camera-facing={facing}"),
        "--max-size=1920",
        "--no-window",
        "--no-playback",
    ]);
    match video {
        Some(0) if !as_json => {
            let _ = writeln!(term.out, "recording {facing} camera; press Ctrl+C to stop");
        }
        Some(0) => {}
        Some(secs) => {
            scrcpy.arg(format!("--time-limit={secs}"));
        }
        // a photo: a brief recording, then one settled frame
        None => {
            scrcpy.arg("--time-limit=2");
        }
    }
    if audio && video.is_some() {
        scrcpy.arg("--audio-source=mic");
    } else {
        scrcpy.arg("--no-audio");
    }
    scrcpy.arg(format!("--record={}", record.display()));

    // scrcpy logs harmless warnings (e.g. "Camera capture failed" at the end); show them only on failure
    let run = scrcpy
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("could not run scrcpy (is it installed?): {e}"))?;
    if !run.status.success() {
        let _ = std::io::stderr().write_all(&run.stdout);
        let _ = std::io::stderr().write_all(&run.stderr);
        return Err("scrcpy failed (camera needs Android 12+)".into());
    }

    if video.is_none() {
        // the last frame has the settled exposure
        let ok = std::process::Command::new("ffmpeg")
            .args(["-nostdin", "-y", "-sseof", "-1", "-i"])
            .arg(&record)
            .args(["-frames:v", "1", "-q:v", "2"])
            .arg(&path)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map_err(|e| format!("could not run ffmpeg (is it installed?): {e}"))?;
        let _ = std::fs::remove_file(&record);
        if !ok.success() {
            return Err("ffmpeg could not read the recording".into());
        }
    }

    let line = format!("saved {}", path.display());
    if as_json {
        let _ = writeln!(
            term.out,
            "{}",
            serde_json::to_string_pretty(&line).unwrap_or_default()
        );
    } else {
        let _ = writeln!(term.out, "{line}");
    }
    Ok(())
}

/// Default camera file name, e.g. `cam-20261202-143012.jpg`.
fn default_cam_name(ext: &str) -> String {
    let stamp = jiff::Timestamp::now()
        .to_zoned_datetime(jiff::tz::TimeZone::system())
        .strftime("%Y%m%d-%H%M%S");
    format!("cam-{stamp}.{ext}")
}

/// `--sim 1` is slot 0.
fn slot_index(sim: Option<u32>) -> Result<Option<u32>, String> {
    match sim {
        Some(0) => Err("SIMs are numbered from 1".into()),
        Some(n) => Ok(Some(n - 1)),
        None => Ok(None),
    }
}

pub(crate) fn looks_like_number(s: &str) -> bool {
    let s = s.trim();
    !s.is_empty()
        && s.chars().any(|c| c.is_ascii_digit())
        && s.chars().all(|c| c.is_ascii_digit() || " +-*#".contains(c))
}

pub(crate) fn source_name(s: &ContactSource) -> String {
    match s {
        ContactSource::Sim { .. } => "SIM".into(),
        ContactSource::Phone { .. } => "phone".into(),
        ContactSource::App { account_type, .. } => account_type
            .rsplit('.')
            .next()
            .unwrap_or(account_type)
            .to_owned(),
    }
}

fn ask_yes(term: &mut Term<'_>, question: &str) -> bool {
    let _ = write!(term.out, "{question} [y/N] ");
    let _ = term.out.flush();
    let mut line = String::new();
    let _ = term.input.read_line(&mut line);
    matches!(line.trim(), "y" | "Y" | "yes")
}

/// Show an event as a desktop notification through `notify-send`.
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tells_numbers_from_names() {
        assert!(looks_like_number("+98 913-123 4567"));
        assert!(looks_like_number("*140#"));
        assert!(!looks_like_number("ali"));
        assert!(!looks_like_number("ali2"));
        assert!(!looks_like_number("+"));
    }

    #[test]
    fn sims_are_numbered_from_one() {
        assert_eq!(slot_index(Some(1)), Ok(Some(0)));
        assert_eq!(slot_index(None), Ok(None));
        assert!(slot_index(Some(0)).is_err());
    }

    #[test]
    fn the_command_line_definition_is_consistent() {
        Cli::command().debug_assert();
    }
}
