//! Full-screen view, `adbcall tui`: conversations, call log and contacts in tabs. New SMS and
//! call state changes from adbcalld show up as they happen.
//!
//! Every daemon request runs in its own task on its own connection, so a slow phone never
//! freezes the screen; results come back to the main loop as [`Msg`]s.

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;

use adbcall_core::calls::{Call, CallState};
use adbcall_core::contacts::Contact;
use adbcall_core::sms::{SendReport, SendStatus, Sms, SmsKind};
use adbcall_core::{Number, SimSlot};
use adbcall_proto::events::Event;
use adbcall_proto::methods as m;
use ratatui::crossterm::event::{self as term, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, List, ListItem, ListState, Paragraph, Tabs};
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
    Sent(String, Result<SendReport, String>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Messages,
    Calls,
    Contacts,
}

const TABS: [Tab; 3] = [Tab::Messages, Tab::Calls, Tab::Contacts];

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
    typing: Option<Typing>,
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
            typing: None,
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
    }

    fn reload_messages(&self) {
        self.ask(m::SMS_LIST, json!({"limit": 1000}), Msg::Recent);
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
                    let i = self
                        .convo_for
                        .and_then(|id| self.threads.iter().position(|s| s.thread_id == id));
                    self.thread_sel
                        .select(i.or_else(|| (!self.threads.is_empty()).then_some(0)));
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
            }
            Event::BatteryChanged { .. } => {}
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
        self.status.clear();
        let tab = TABS.iter().position(|t| *t == self.tab).unwrap_or(0);
        match k.code {
            KeyCode::Char('q') => self.quit = true,
            KeyCode::Tab => self.tab = TABS[(tab + 1) % TABS.len()],
            KeyCode::BackTab => self.tab = TABS[(tab + TABS.len() - 1) % TABS.len()],
            KeyCode::Char(c @ '1'..='3') => self.tab = TABS[usize::from(c as u8 - b'1')],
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
            KeyCode::Char('/') if self.tab == Tab::Contacts => self.typing = Some(Typing::Filter),
            _ => {}
        }
    }

    fn type_key(&mut self, k: KeyEvent) {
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
            .and_then(|i| self.threads.get(i))
            .map(|s| s.thread_id)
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
                .and_then(|i| self.threads.get(i))
                .map(|s| s.address.clone()),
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
        }?;
        (!number.is_empty()).then(|| (self.names.of(&number), number))
    }

    fn step(&mut self, by: isize) {
        let len = match self.tab {
            Tab::Messages => self.threads.len(),
            Tab::Calls => self.calls.len(),
            Tab::Contacts => self.filtered().len(),
        };
        let sel = match self.tab {
            Tab::Messages => &mut self.thread_sel,
            Tab::Calls => &mut self.calls_sel,
            Tab::Contacts => &mut self.contacts_sel,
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
        let tab = TABS.iter().position(|t| *t == self.tab);
        f.render_widget(
            Tabs::new(["1 Messages", "2 Calls", "3 Contacts"])
                .select(tab)
                .highlight_style(Style::new().bold().reversed()),
            top,
        );
        if let Some(b) = banner {
            f.render_widget(Line::from(b).bold().reversed(), call);
        }
        match self.tab {
            Tab::Messages => self.draw_messages(f, body),
            Tab::Calls => self.draw_calls(f, body),
            Tab::Contacts => self.draw_contacts(f, body),
        }
        f.render_widget(self.footer(), bottom);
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
                    Tab::Messages => {
                        "j/k move  m write  c call  a answer  e end call  r reload  q quit"
                    }
                    Tab::Calls => {
                        "j/k move  c call back  m write  a answer  e end call  r reload  q quit"
                    }
                    Tab::Contacts => {
                        "j/k move  / filter  c call  m write  a answer  e end call  q quit"
                    }
                }
                .dim(),
            ),
        }
    }

    fn draw_messages(&mut self, f: &mut Frame, area: Rect) {
        let [left, right] =
            Layout::horizontal([Constraint::Length(34), Constraint::Min(0)]).areas(area);
        let items: Vec<ListItem> = self
            .threads
            .iter()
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
        f.render_stateful_widget(
            List::new(items)
                .block(Block::bordered().title(" Conversations "))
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
                .and_then(|i| self.threads.get(i))
                .map(|s| format!(" {} ", self.names.of(&s.address)))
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
fn convo_lines(list: &[Sms], names: &Names, width: usize) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    for msg in list {
        let who = match msg.kind {
            SmsKind::Inbox => names.of(&msg.address).bold(),
            SmsKind::Failed => "me (failed)".bold(),
            _ => "me".dim(),
        };
        if !lines.is_empty() {
            lines.push(Line::default());
        }
        lines.push(Line::from(vec![when(msg.date).dim(), "  ".into(), who]));
        lines.extend(wrap(&msg.body, width).into_iter().map(Line::from));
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
}
