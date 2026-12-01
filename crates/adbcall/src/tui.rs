//! Full-screen view, `adbcall tui`: conversations, call log, contacts and the phone's
//! notifications in tabs, with battery, signal and unread count in the top line. New SMS,
//! calls and notifications from adbcalld show up as they happen.
//!
//! Every daemon request runs in its own task on its own connection, so a slow phone never
//! freezes the screen; results come back to the main loop as [`Msg`]s.

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;

use adbcall_core::calls::{Call, CallState};
use adbcall_core::contacts::Contact;
use adbcall_core::notifications::Notification;
use adbcall_core::sms::{SendReport, SendStatus, Sms, SmsKind};
use adbcall_core::{DeviceInfo, Number, SimSlot};
use adbcall_proto::events::Event;
use adbcall_proto::methods as m;
use ratatui::crossterm::event::{self as term, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, List, ListItem, ListState, Paragraph, Tabs};
use ratatui::{DefaultTerminal, Frame};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use crate::cli::{rpc, source_name};
use crate::client::{Client, ClientError};
use crate::output::{Names, call_kind, duration, fit, notification_line, sms_country, when};

/// Run the full-screen view until the user quits.
///
/// # Errors
/// If adbcalld is not running or the terminal fails.
pub async fn run(socket: PathBuf, device: Option<String>) -> Result<(), String> {
    // fail with a plain message before taking over the screen
    drop(Client::connect(&socket).await.map_err(|e| e.to_string())?);
    let (tx, mut rx) = unbounded_channel();
    let keys = tx.clone();
    std::thread::spawn(move || {
        while let Ok(e) = term::read() {
            if keys.send(Msg::Term(e)).is_err() {
                break;
            }
        }
    });
    let mut app = App::new(socket, device, tx);
    app.listen();
    app.reload();
    let mut terminal = ratatui::init();
    let result = app.run(&mut terminal, &mut rx).await;
    ratatui::restore();
    result
}

enum Msg {
    Term(term::Event),
    Event(Event),
    Status(String),
    Sims(Result<Vec<SimSlot>, String>),
    Contacts(Result<Vec<Contact>, String>),
    CallStates(Result<Vec<CallState>, String>),
    Recent(Result<Vec<Sms>, String>),
    Thread(i64, Result<Vec<Sms>, String>),
    Calls(Result<Vec<Call>, String>),
    Info(Result<DeviceInfo, String>),
    PhoneStatus(Result<m::PhoneStatus, String>),
    Notifications(Result<Vec<Notification>, String>),
    Sent(String, Result<SendReport, String>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Messages,
    Calls,
    Contacts,
    Notifications,
}

const TABS: [Tab; 4] = [Tab::Messages, Tab::Calls, Tab::Contacts, Tab::Notifications];

/// Keys, shown by `?`.
const HELP: &[(&str, &str)] = &[
    ("1 2 3 4, Tab", "Messages, Calls, Contacts, Notifications"),
    ("j k, arrows", "move"),
    ("m, Enter", "write an SMS to the selected person"),
    ("c", "call the selected person"),
    ("a / e", "answer / end a call"),
    ("/", "filter conversations or contacts"),
    ("r", "reload"),
    ("?", "this help (any key closes it)"),
    ("q, Ctrl+C", "quit"),
];

enum Typing {
    Sms {
        name: String,
        number: String,
        text: String,
    },
    Filter,
}

struct App {
    socket: PathBuf,
    device: Option<String>,
    tx: UnboundedSender<Msg>,
    tab: Tab,
    sims: Vec<SimSlot>,
    contacts: Vec<Contact>,
    names: Names,
    call_state: BTreeMap<u32, CallState>,
    /// Newest message of each conversation, newest first.
    threads: Vec<Sms>,
    thread_sel: ListState,
    /// The open conversation, oldest first.
    convo: Vec<Sms>,
    convo_for: Option<i64>,
    calls: Vec<Call>,
    calls_sel: ListState,
    filter: String,
    contacts_sel: ListState,
    notifications: Vec<Notification>,
    notifications_sel: ListState,
    model: Option<String>,
    phone: Option<m::PhoneStatus>,
    typing: Option<Typing>,
    help: bool,
    status: String,
    quit: bool,
}

impl App {
    fn new(socket: PathBuf, device: Option<String>, tx: UnboundedSender<Msg>) -> Self {
        Self {
            socket,
            device,
            tx,
            tab: Tab::Messages,
            sims: Vec::new(),
            contacts: Vec::new(),
            names: Names::default(),
            call_state: BTreeMap::new(),
            threads: Vec::new(),
            thread_sel: ListState::default(),
            convo: Vec::new(),
            convo_for: None,
            calls: Vec::new(),
            calls_sel: ListState::default(),
            filter: String::new(),
            contacts_sel: ListState::default(),
            notifications: Vec::new(),
            notifications_sel: ListState::default(),
            model: None,
            phone: None,
            typing: None,
            help: false,
            status: "loading".into(),
            quit: false,
        }
    }

    async fn run(
        &mut self,
        terminal: &mut DefaultTerminal,
        rx: &mut UnboundedReceiver<Msg>,
    ) -> Result<(), String> {
        while !self.quit {
            terminal.draw(|f| self.draw(f)).map_err(|e| e.to_string())?;
            let Some(msg) = rx.recv().await else { break };
            self.update(msg);
            // apply everything already waiting, then draw once
            while let Ok(msg) = rx.try_recv() {
                self.update(msg);
            }
        }
        Ok(())
    }

    /// Send one request on a new connection; `wrap` turns the answer into a [`Msg`].
    fn ask<T: DeserializeOwned + Send + 'static>(
        &self,
        method: &'static str,
        mut params: Value,
        wrap: impl FnOnce(Result<T, String>) -> Msg + Send + 'static,
    ) {
        params["device"] = json!(self.device);
        let (socket, tx) = (self.socket.clone(), self.tx.clone());
        tokio::spawn(async move {
            let r = match Client::connect(&socket).await {
                Ok(mut c) => c.call(method, params).await.map_err(rpc),
                Err(e) => Err(e.to_string()),
            };
            let _ = tx.send(wrap(r));
        });
    }

    /// Forward the daemon's events to the main loop.
    fn listen(&self) {
        let (socket, tx) = (self.socket.clone(), self.tx.clone());
        tokio::spawn(async move {
            let end: Result<(), ClientError> = async {
                let mut c = Client::connect(&socket).await?;
                let _: bool = c.call(m::EVENTS_SUBSCRIBE, Value::Null).await?;
                while let Some(e) = c.next_event().await? {
                    if tx.send(Msg::Event(e)).is_err() {
                        return Ok(());
                    }
                }
                Err(ClientError::Broken("adbcalld closed the connection".into()))
            }
            .await;
            if let Err(e) = end {
                let _ = tx.send(Msg::Status(format!("live updates stopped: {e}")));
            }
        });
    }

    fn reload(&self) {
        self.ask(m::SIMS_LIST, Value::Null, Msg::Sims);
        self.ask(m::CONTACTS_LIST, Value::Null, Msg::Contacts);
        self.ask(m::CALLS_STATE, Value::Null, Msg::CallStates);
        self.reload_messages();
        self.ask(m::CALLS_LIST, json!({"limit": 200}), Msg::Calls);
        self.ask(m::PHONE_INFO, Value::Null, Msg::Info);
        self.ask(m::NOTIFICATIONS_LIST, Value::Null, Msg::Notifications);
    }

    /// Conversations and the unread count.
    fn reload_messages(&self) {
        self.ask(m::SMS_LIST, json!({"limit": 1000}), Msg::Recent);
        self.ask(m::PHONE_STATUS, Value::Null, Msg::PhoneStatus);
    }

    fn update(&mut self, msg: Msg) {
        match msg {
            Msg::Term(term::Event::Key(k)) if k.kind == KeyEventKind::Press => self.key(k),
            Msg::Term(_) => {}
            Msg::Event(e) => self.event(e),
            Msg::Status(s) => self.status = s,
            Msg::Sims(r) => {
                if let Some(s) = self.ok(r) {
                    self.sims = s;
                    self.names = Names::new(&self.contacts, sms_country(&self.sims));
                }
            }
            Msg::Contacts(r) => {
                if let Some(mut c) = self.ok(r) {
                    c.sort_by_key(|c| c.name.to_lowercase());
                    self.contacts = c;
                    self.names = Names::new(&self.contacts, sms_country(&self.sims));
                    let len = self.filtered().len();
                    clamp(&mut self.contacts_sel, len);
                }
            }
            Msg::CallStates(r) => {
                if let Some(states) = self.ok(r) {
                    self.call_state = (0..).zip(states).collect();
                }
            }
            Msg::Recent(r) => {
                if let Some(list) = self.ok(r) {
                    if self.status == "loading" {
                        self.status.clear();
                    }
                    self.threads = latest_per_thread(list);
                    // stay on the same conversation even when its place in the list moves
                    let shown = self.shown_threads();
                    let i = self
                        .convo_for
                        .and_then(|id| shown.iter().position(|s| s.thread_id == id));
                    let first = (!shown.is_empty()).then_some(0);
                    self.thread_sel.select(i.or(first));
                    self.open_thread(true);
                }
            }
            Msg::Thread(id, r) => {
                if self.convo_for == Some(id)
                    && let Some(mut list) = self.ok(r)
                {
                    list.reverse();
                    self.convo = list;
                }
            }
            Msg::Calls(r) => {
                if let Some(c) = self.ok(r) {
                    self.calls = c;
                    clamp(&mut self.calls_sel, self.calls.len());
                }
            }
            Msg::Info(r) => {
                if let Some(i) = self.ok(r) {
                    self.model = Some(i.model);
                }
            }
            Msg::PhoneStatus(r) => {
                if let Some(p) = self.ok(r) {
                    self.phone = Some(p);
                }
            }
            Msg::Notifications(r) => {
                if let Some(mut list) = self.ok(r) {
                    list.retain(|n| !n.ongoing && !n.summary);
                    list.sort_by_key(|n| std::cmp::Reverse(n.updated));
                    self.notifications = list;
                    clamp(&mut self.notifications_sel, self.notifications.len());
                }
            }
            Msg::Sent(name, r) => {
                self.status = match r.map(|r| r.status) {
                    Ok(SendStatus::Sent) => format!("sent to {name}"),
                    Ok(SendStatus::Pending) => format!("queued for {name}, not confirmed yet"),
                    Ok(SendStatus::Failed { error_code }) => format!(
                        "sending to {name} failed{}",
                        error_code.map_or(String::new(), |c| format!(" (radio error {c})"))
                    ),
                    Err(e) => format!("sending to {name} failed: {e}"),
                };
                self.reload_messages();
            }
        }
    }

    fn ok<T>(&mut self, r: Result<T, String>) -> Option<T> {
        r.map_err(|e| self.status = e).ok()
    }

    fn event(&mut self, e: Event) {
        let serial = match &e {
            Event::DeviceAdded { serial, .. }
            | Event::DeviceRemoved { serial }
            | Event::SmsReceived { serial, .. }
            | Event::CallStateChanged { serial, .. }
            | Event::NotificationPosted { serial, .. }
            | Event::BatteryChanged { serial, .. } => serial,
        };
        if self.device.as_ref().is_some_and(|d| d != serial) {
            return;
        }
        match e {
            Event::DeviceAdded { serial, model } => {
                self.status = format!(
                    "phone connected: {} ({serial})",
                    model.as_deref().unwrap_or("?")
                );
                self.reload();
            }
            Event::DeviceRemoved { serial } => {
                self.status = format!("phone disconnected: {serial}");
                self.phone = None;
            }
            Event::SmsReceived { sms, .. } => {
                self.status = format!("SMS from {}: {}", self.names.of(&sms.address), sms.body);
                self.reload_messages();
            }
            Event::CallStateChanged { slot, state, .. } => {
                if matches!(state, CallState::Idle) {
                    self.ask(m::CALLS_LIST, json!({"limit": 200}), Msg::Calls);
                }
                self.call_state.insert(slot, state);
            }
            Event::NotificationPosted {
                notification: n, ..
            } => {
                self.status = format!("{}: {}", n.package, notification_line(&n));
                self.notifications.retain(|old| old.key != n.key);
                self.notifications.insert(0, n);
                clamp(&mut self.notifications_sel, self.notifications.len());
            }
            Event::BatteryChanged { battery, .. } => {
                if let Some(p) = &mut self.phone {
                    p.status.battery = Some(battery);
                }
            }
        }
    }

    fn key(&mut self, k: KeyEvent) {
        if k.modifiers.contains(KeyModifiers::CONTROL) && k.code == KeyCode::Char('c') {
            self.quit = true;
            return;
        }
        if self.typing.is_some() {
            self.type_key(k);
            return;
        }
        if self.help {
            self.help = false;
            return;
        }
        self.status.clear();
        let tab = TABS.iter().position(|t| *t == self.tab).unwrap_or(0);
        match k.code {
            KeyCode::Char('q') => self.quit = true,
            KeyCode::Tab => self.tab = TABS[(tab + 1) % TABS.len()],
            KeyCode::BackTab => self.tab = TABS[(tab + TABS.len() - 1) % TABS.len()],
            KeyCode::Char(c @ '1'..='4') => self.tab = TABS[usize::from(c as u8 - b'1')],
            KeyCode::Down | KeyCode::Char('j') => self.step(1),
            KeyCode::Up | KeyCode::Char('k') => self.step(-1),
            KeyCode::Char('r') => {
                self.status = "reloading".into();
                self.reload();
            }
            KeyCode::Char('a') => self.ask(m::CALLS_ANSWER, Value::Null, |r: Result<Value, _>| {
                Msg::Status(r.map_or_else(|e| e, |_| "answered".into()))
            }),
            KeyCode::Char('e') => self.ask(m::CALLS_HANG_UP, Value::Null, |r| {
                Msg::Status(match r {
                    Ok(true) => "call ended".into(),
                    Ok(false) => "no call to end".into(),
                    Err(e) => e,
                })
            }),
            KeyCode::Char('c') => {
                if let Some((name, number)) = self.target() {
                    self.status = format!("calling {name} ({number})");
                    self.ask(
                        m::CALLS_DIAL,
                        json!({"number": number}),
                        |r: Result<Value, _>| Msg::Status(r.err().unwrap_or_default()),
                    );
                }
            }
            KeyCode::Enter | KeyCode::Char('m') => {
                if let Some((name, number)) = self.target() {
                    self.compose(name, number);
                }
            }
            KeyCode::Char('/') if matches!(self.tab, Tab::Messages | Tab::Contacts) => {
                self.typing = Some(Typing::Filter);
            }
            KeyCode::Char('?') => self.help = true,
            _ => {}
        }
    }

    fn type_key(&mut self, k: KeyEvent) {
        let filtering = matches!(self.typing, Some(Typing::Filter));
        match k.code {
            KeyCode::Esc => {
                if matches!(self.typing, Some(Typing::Filter)) {
                    self.filter.clear();
                }
                self.typing = None;
            }
            KeyCode::Enter => {
                if let Some(Typing::Sms { name, number, text }) = self.typing.take()
                    && !text.trim().is_empty()
                {
                    self.status = format!("sending to {name}");
                    self.ask(
                        m::SMS_SEND,
                        json!({"to": number, "text": text, "wait_secs": 30}),
                        move |r| Msg::Sent(name, r),
                    );
                }
            }
            KeyCode::Backspace => {
                self.typed().map(String::pop);
            }
            KeyCode::Char(c) => {
                if let Some(t) = self.typed() {
                    t.push(c);
                }
            }
            _ => {}
        }
        let len = self.filtered().len();
        clamp(&mut self.contacts_sel, len);
        if filtering {
            let len = self.shown_threads().len();
            clamp(&mut self.thread_sel, len);
            self.open_thread(false);
        }
    }

    fn typed(&mut self) -> Option<&mut String> {
        match &mut self.typing {
            Some(Typing::Sms { text, .. }) => Some(text),
            Some(Typing::Filter) => Some(&mut self.filter),
            None => None,
        }
    }

    /// Start writing to `number`, showing its conversation if there is one.
    fn compose(&mut self, name: String, number: String) {
        self.tab = Tab::Messages;
        self.filter.clear();
        let country = self.names.country();
        let target = Number::parse(&number, country);
        let i = self
            .threads
            .iter()
            .position(|s| Number::parse(&s.address, country) == target);
        self.thread_sel.select(i);
        self.open_thread(false);
        self.typing = Some(Typing::Sms {
            name,
            number,
            text: String::new(),
        });
    }

    fn selected_thread(&self) -> Option<i64> {
        self.thread_sel
            .selected()
            .and_then(|i| self.shown_threads().get(i).map(|s| s.thread_id))
    }

    /// Conversations whose name or number contains the filter.
    fn shown_threads(&self) -> Vec<&Sms> {
        let f = self.filter.to_lowercase();
        self.threads
            .iter()
            .filter(|s| {
                f.is_empty()
                    || s.address.contains(&f)
                    || self.names.of(&s.address).to_lowercase().contains(&f)
            })
            .collect()
    }

    fn open_thread(&mut self, force: bool) {
        let id = self.selected_thread();
        if id == self.convo_for && !force {
            return;
        }
        if id != self.convo_for {
            self.convo.clear();
        }
        self.convo_for = id;
        if let Some(id) = id {
            self.ask(
                m::SMS_THREAD,
                json!({"thread_id": id, "limit": 200}),
                move |r| Msg::Thread(id, r),
            );
        }
    }

    fn filtered(&self) -> Vec<&Contact> {
        let f = self.filter.to_lowercase();
        self.contacts
            .iter()
            .filter(|c| c.name.to_lowercase().contains(&f))
            .collect()
    }

    /// Name and number under the cursor.
    fn target(&self) -> Option<(String, String)> {
        let number = match self.tab {
            Tab::Messages => self
                .thread_sel
                .selected()
                .and_then(|i| self.shown_threads().get(i).map(|s| s.address.clone())),
            Tab::Calls => self
                .calls_sel
                .selected()
                .and_then(|i| self.calls.get(i))
                .map(|c| c.number.clone()),
            Tab::Contacts => {
                let list = self.filtered();
                return self
                    .contacts_sel
                    .selected()
                    .and_then(|i| list.get(i))
                    .map(|c| (c.name.clone(), c.number.clone()));
            }
            Tab::Notifications => return None,
        }?;
        (!number.is_empty()).then(|| (self.names.of(&number), number))
    }

    fn step(&mut self, by: isize) {
        let len = match self.tab {
            Tab::Messages => self.shown_threads().len(),
            Tab::Calls => self.calls.len(),
            Tab::Contacts => self.filtered().len(),
            Tab::Notifications => self.notifications.len(),
        };
        let sel = match self.tab {
            Tab::Messages => &mut self.thread_sel,
            Tab::Calls => &mut self.calls_sel,
            Tab::Contacts => &mut self.contacts_sel,
            Tab::Notifications => &mut self.notifications_sel,
        };
        let i = sel.selected().map_or(0, |i| {
            i.saturating_add_signed(by).min(len.saturating_sub(1))
        });
        sel.select((len > 0).then_some(i));
        if self.tab == Tab::Messages {
            self.open_thread(false);
        }
    }

    fn draw(&mut self, f: &mut Frame) {
        let banner = self.banner();
        let [top, call, body, bottom] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(u16::from(banner.is_some())),
            Constraint::Min(0),
            Constraint::Length(1),
        ])
        .areas(f.area());
        let header = self.header();
        let [tabs, info] = Layout::horizontal([
            Constraint::Min(0),
            Constraint::Length(u16::try_from(header.chars().count()).unwrap_or(0)),
        ])
        .areas(top);
        let tab = TABS.iter().position(|t| *t == self.tab);
        f.render_widget(
            Tabs::new(["1 Messages", "2 Calls", "3 Contacts", "4 Notifications"])
                .select(tab)
                .highlight_style(Style::new().bold().reversed()),
            tabs,
        );
        f.render_widget(Line::from(header).dim(), info);
        if let Some(b) = banner {
            f.render_widget(Line::from(b).bold().reversed(), call);
        }
        match self.tab {
            Tab::Messages => self.draw_messages(f, body),
            Tab::Calls => self.draw_calls(f, body),
            Tab::Contacts => self.draw_contacts(f, body),
            Tab::Notifications => self.draw_notifications(f, body),
        }
        f.render_widget(self.footer(), bottom);
        if self.help {
            draw_help(f, body);
        }
    }

    /// `SM-A235F · Wi-Fi · 57% charging · SIM 1 4/4 · 2 unread`, or what is known of it.
    fn header(&self) -> String {
        let mut parts = Vec::new();
        if let Some(m) = &self.model {
            parts.push(m.clone());
        }
        let Some(p) = &self.phone else {
            return parts.join(" · ");
        };
        parts.push(if p.link == "wifi" { "Wi-Fi" } else { "USB" }.into());
        if let Some(b) = p.status.battery {
            let charging = if b.charging { " charging" } else { "" };
            parts.push(format!("{}%{charging}", b.level));
        }
        for sim in &self.sims {
            if let Some(l) = sim.level {
                parts.push(format!("SIM {} {l}/4", sim.slot + 1));
            }
        }
        if p.status.unread_sms > 0 {
            parts.push(format!("{} unread", p.status.unread_sms));
        }
        format!("{} ", parts.join(" · "))
    }

    /// One line about ringing or active calls, if any.
    fn banner(&self) -> Option<String> {
        let parts: Vec<String> = self
            .call_state
            .iter()
            .filter_map(|(slot, s)| match s {
                CallState::Idle => None,
                CallState::OffHook => Some(format!("SIM {} in a call  (e end)", slot + 1)),
                CallState::Ringing { number } => Some(format!(
                    "SIM {} ringing: {}  (a answer, e end)",
                    slot + 1,
                    number
                        .as_deref()
                        .map_or_else(|| "hidden number".into(), |n| self.names.of(n))
                )),
            })
            .collect();
        (!parts.is_empty()).then(|| format!(" {}", parts.join("   ")))
    }

    fn footer(&self) -> Line<'_> {
        match &self.typing {
            Some(Typing::Sms { name, text, .. }) => Line::from(vec![
                format!("to {name}: ").bold(),
                Span::raw(format!("{text}_")),
                "   (Enter send, Esc cancel)".dim(),
            ]),
            Some(Typing::Filter) => Line::from(vec![
                "filter: ".bold(),
                Span::raw(format!("{}_", self.filter)),
                "   (Enter keep, Esc clear)".dim(),
            ]),
            None if !self.status.is_empty() => Line::raw(self.status.as_str()),
            None => Line::from(
                match self.tab {
                    Tab::Messages | Tab::Contacts => "m write  c call  / filter  ? help  q quit",
                    Tab::Calls => "c call back  m write  ? help  q quit",
                    Tab::Notifications => "j/k move  r reload  ? help  q quit",
                }
                .dim(),
            ),
        }
    }

    fn draw_messages(&mut self, f: &mut Frame, area: Rect) {
        let [left, right] =
            Layout::horizontal([Constraint::Length(34), Constraint::Min(0)]).areas(area);
        let items: Vec<ListItem> = self
            .shown_threads()
            .into_iter()
            .map(|s| {
                let name = fit(&self.names.of(&s.address), 20);
                let unread = !s.read && s.kind == SmsKind::Inbox;
                ListItem::new(Line::from(vec![
                    if unread { name.bold() } else { name.into() },
                    " ".into(),
                    when(s.date).dim(),
                ]))
            })
            .collect();
        let list_title = if self.filter.is_empty() {
            " Conversations ".into()
        } else {
            format!(" Conversations matching {:?} ", self.filter)
        };
        f.render_stateful_widget(
            List::new(items)
                .block(Block::bordered().title(list_title))
                .highlight_style(Style::new().reversed()),
            left,
            &mut self.thread_sel,
        );
        let title = match &self.typing {
            Some(Typing::Sms { name, .. }) if self.convo_for.is_none() => {
                format!(" New message to {name} ")
            }
            _ => self
                .thread_sel
                .selected()
                .and_then(|i| {
                    self.shown_threads()
                        .get(i)
                        .map(|s| format!(" {} ", self.names.of(&s.address)))
                })
                .unwrap_or_default(),
        };
        let lines = convo_lines(
            &self.convo,
            &self.names,
            usize::from(right.width.saturating_sub(2)),
        );
        let skip = lines
            .len()
            .saturating_sub(usize::from(right.height.saturating_sub(2)));
        f.render_widget(
            Paragraph::new(lines[skip..].to_vec()).block(Block::bordered().title(title)),
            right,
        );
    }

    fn draw_calls(&mut self, f: &mut Frame, area: Rect) {
        let items: Vec<ListItem> = self
            .calls
            .iter()
            .map(|c| {
                ListItem::new(Line::from(vec![
                    when(c.date).dim(),
                    format!(
                        "  {}  {:>7}  ",
                        fit(call_kind(&c.kind), 9),
                        duration(c.duration)
                    )
                    .into(),
                    self.names.of(&c.number).bold(),
                ]))
            })
            .collect();
        f.render_stateful_widget(
            List::new(items)
                .block(Block::bordered().title(" Call log "))
                .highlight_style(Style::new().reversed()),
            area,
            &mut self.calls_sel,
        );
    }

    fn draw_notifications(&mut self, f: &mut Frame, area: Rect) {
        let items: Vec<ListItem> = self
            .notifications
            .iter()
            .map(|n| {
                ListItem::new(Line::from(vec![
                    when(n.updated).dim(),
                    "  ".into(),
                    fit(&n.package, 28).bold(),
                    "  ".into(),
                    notification_line(n).into(),
                ]))
            })
            .collect();
        f.render_stateful_widget(
            List::new(items)
                .block(Block::bordered().title(" Notifications on the phone "))
                .highlight_style(Style::new().reversed()),
            area,
            &mut self.notifications_sel,
        );
    }

    fn draw_contacts(&mut self, f: &mut Frame, area: Rect) {
        let items: Vec<ListItem> = self
            .filtered()
            .into_iter()
            .map(|c| {
                ListItem::new(Line::from(vec![
                    fit(&c.name, 30).bold(),
                    format!("  {}  ", fit(&c.number, 16)).into(),
                    source_name(&c.source).dim(),
                ]))
            })
            .collect();
        let title = if self.filter.is_empty() {
            " Contacts ".into()
        } else {
            format!(" Contacts matching {:?} ", self.filter)
        };
        f.render_stateful_widget(
            List::new(items)
                .block(Block::bordered().title(title))
                .highlight_style(Style::new().reversed()),
            area,
            &mut self.contacts_sel,
        );
    }
}

/// The key list in a box over `area`.
fn draw_help(f: &mut Frame, area: Rect) {
    let lines: Vec<Line> = HELP
        .iter()
        .map(|(keys, what)| Line::from(vec![format!(" {keys:<14}").bold(), (*what).into()]))
        .collect();
    let width = (area.width.saturating_sub(4)).min(64);
    let height = (u16::try_from(lines.len()).unwrap_or(0) + 2).min(area.height);
    let r = Rect {
        x: area.x + (area.width.saturating_sub(width)) / 2,
        y: area.y + (area.height.saturating_sub(height)) / 2,
        width,
        height,
    };
    f.render_widget(Clear, r);
    f.render_widget(
        Paragraph::new(lines).block(Block::bordered().title(" Keys ")),
        r,
    );
}

/// Keep a selection inside a list of `len` items, on the first item if none was selected.
fn clamp(sel: &mut ListState, len: usize) {
    sel.select((len > 0).then(|| sel.selected().unwrap_or(0).min(len - 1)));
}

/// The newest message of each conversation from a newest-first list.
fn latest_per_thread(list: Vec<Sms>) -> Vec<Sms> {
    let mut seen = HashSet::new();
    list.into_iter()
        .filter(|s| seen.insert(s.thread_id))
        .collect()
}

/// A conversation (oldest first) as lines `width` characters wide.
/// Incoming messages on the left, mine on the right, each at most 3/4 of the width.
fn convo_lines(list: &[Sms], names: &Names, width: usize) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    let bubble = (width * 3 / 4).max(10).min(width);
    for msg in list {
        let mine = msg.kind != SmsKind::Inbox;
        let who = match msg.kind {
            SmsKind::Inbox => names.of(&msg.address).bold(),
            SmsKind::Failed => "me (failed)".bold(),
            _ => "me".dim(),
        };
        if !lines.is_empty() {
            lines.push(Line::default());
        }
        let head = Line::from(vec![who, "  ".into(), when(msg.date).dim()]);
        let body = wrap(&msg.body, bubble).into_iter().map(Line::from);
        if mine {
            lines.push(head.right_aligned());
            lines.extend(body.map(Line::right_aligned));
        } else {
            lines.push(head);
            lines.extend(body);
        }
    }
    lines
}

/// `text` broken at spaces into lines of at most `width` characters; longer words are cut.
// shortcut: counts characters, not terminal cells; wide (CJK, emoji) text can overflow by a few
// cells. Switch to unicode-width if that shows up.
fn wrap(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut out = Vec::new();
    for line in text.lines() {
        let (mut cur, mut n) = (String::new(), 0);
        for word in line.split(' ') {
            let w = word.chars().count();
            if n > 0 && n + 1 + w > width {
                out.push(std::mem::take(&mut cur));
                n = 0;
            }
            if n > 0 {
                cur.push(' ');
                n += 1;
            }
            cur.push_str(word);
            n += w;
            while n > width {
                let rest = cur.chars().skip(width).collect();
                out.push(cur.chars().take(width).collect());
                cur = rest;
                n -= width;
            }
        }
        out.push(cur);
    }
    out
}

#[cfg(test)]
mod tests {
    use adbcall_core::contacts::ContactSource;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    use super::*;

    fn sms(id: i64, thread_id: i64, address: &str, kind: SmsKind, body: &str) -> Sms {
        Sms {
            id,
            thread_id,
            address: address.into(),
            date: 1_700_000_000_000 + id * 60_000,
            kind,
            read: false,
            sub_id: None,
            error_code: None,
            body: body.into(),
        }
    }

    #[test]
    fn wraps_at_spaces_and_cuts_long_words() {
        assert_eq!(wrap("aaa bbb ccc", 7), ["aaa bbb", "ccc"]);
        assert_eq!(wrap("abcdefghij", 4), ["abcd", "efgh", "ij"]);
        assert_eq!(wrap("a\nb", 10), ["a", "b"]);
    }

    #[test]
    fn keeps_the_newest_message_per_thread() {
        let list = vec![
            sms(3, 1, "+1", SmsKind::Inbox, "new"),
            sms(2, 2, "+2", SmsKind::Inbox, "x"),
            sms(1, 1, "+1", SmsKind::Sent, "old"),
        ];
        let ids: Vec<i64> = latest_per_thread(list).iter().map(|s| s.id).collect();
        assert_eq!(ids, [3, 2]);
    }

    #[test]
    fn draws_conversations_with_contact_names_and_a_ringing_banner() {
        let (tx, _rx) = unbounded_channel();
        let mut app = App::new(PathBuf::new(), None, tx);
        app.contacts = vec![Contact {
            source: ContactSource::Sim { index: Some(1) },
            name: "Ali Test".into(),
            number: "+15550100".into(),
            numbers_in_contact: 1,
        }];
        app.names = Names::new(&app.contacts, None);
        app.threads = vec![sms(2, 7, "+15550100", SmsKind::Inbox, "hello there")];
        app.thread_sel.select(Some(0));
        app.convo_for = Some(7);
        app.convo = vec![
            sms(1, 7, "+15550100", SmsKind::Sent, "hi"),
            sms(2, 7, "+15550100", SmsKind::Inbox, "hello there"),
        ];
        app.call_state.insert(
            0,
            CallState::Ringing {
                number: Some("+15550100".into()),
            },
        );
        let mut t = Terminal::new(TestBackend::new(90, 12)).unwrap();
        t.draw(|f| app.draw(f)).unwrap();
        let screen = t.backend().to_string();
        assert!(screen.contains("SIM 1 ringing: Ali Test"), "{screen}");
        assert!(screen.contains("hello there"), "{screen}");
        assert!(screen.contains(" Ali Test "), "{screen}");
        assert_eq!(app.target(), Some(("Ali Test".into(), "+15550100".into())));
    }

    #[test]
    fn header_filter_notifications_and_help() {
        use adbcall_core::status::{Battery, Status};
        let (tx, _rx) = unbounded_channel();
        let mut app = App::new(PathBuf::new(), None, tx);
        app.model = Some("SM-TEST1".into());
        app.phone = Some(m::PhoneStatus {
            serial: "192.0.2.7:5555".into(),
            link: "wifi".into(),
            status: Status {
                battery: Some(Battery {
                    level: 57,
                    charging: true,
                }),
                unread_sms: 2,
                sms_app: None,
            },
        });
        assert_eq!(app.header(), "SM-TEST1 · Wi-Fi · 57% charging · 2 unread ");

        app.threads = vec![
            sms(2, 7, "+15550100", SmsKind::Inbox, "a"),
            sms(1, 8, "+15550199", SmsKind::Inbox, "b"),
        ];
        app.filter = "0199".into();
        assert_eq!(app.shown_threads().len(), 1);

        app.notifications = vec![Notification {
            key: "k".into(),
            package: "org.chat".into(),
            updated: 1_700_000_000_000,
            title: Some("Sara".into()),
            text: Some("lunch?".into()),
            ongoing: false,
            summary: false,
        }];
        app.tab = Tab::Notifications;
        let mut t = Terminal::new(TestBackend::new(100, 16)).unwrap();
        t.draw(|f| app.draw(f)).unwrap();
        let screen = t.backend().to_string();
        assert!(screen.contains("org.chat"), "{screen}");
        app.help = true;
        t.draw(|f| app.draw(f)).unwrap();
        assert!(t.backend().to_string().contains(" Keys "));
    }
}
