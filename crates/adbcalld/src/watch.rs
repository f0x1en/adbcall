//! Event pollers: adb has no push channel for SMS or calls without an app on the phone, so
//! each ready phone gets one task that polls three cheap things: the newest SMS row id, the
//! call state per SIM slot and the notification list. Full messages are fetched only when the
//! id moved.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use adbcall_core::calls::CallState;
use adbcall_core::{Phone, Shell};
use adbcall_proto::events::Event;
use tokio::sync::broadcast;

use crate::devices::Watch;

/// A [`Watch`] that polls every `every` and sends what changed on `events`.
#[must_use]
pub fn pollers<S>(events: broadcast::Sender<Event>, every: Duration) -> Watch<S>
where
    S: Shell + Send + Sync + 'static,
{
    Arc::new(move |serial: String, phone: Arc<Phone<S>>| {
        let task = tokio::spawn(poll(serial, phone, events.clone(), every));
        vec![task.abort_handle()]
    })
}

/// A notification's title and text.
type Said = (Option<String>, Option<String>);

async fn poll<S: Shell + Send + Sync + 'static>(
    serial: String,
    phone: Arc<Phone<S>>,
    events: broadcast::Sender<Event>,
    every: Duration,
) {
    // the first look only sets the starting point: old messages and calls are not news
    let mut last_id: Option<i64> = None;
    let mut last_states: Option<Vec<CallState>> = None;
    // what each notification said: apps re-post old ones unchanged (e.g. after a sync), and
    // only a new one or new text is news
    let mut last_notes: Option<HashMap<String, Said>> = None;
    let mut last_battery = None;
    let mut tick: u32 = 0;
    let mut ticker = tokio::time::interval(every);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        ticker.tick().await;
        // battery moves slowly: look about once a minute, not every tick
        if tick.is_multiple_of(battery_every(every)) {
            match phone.battery().await {
                Ok(Some(b)) => {
                    if last_battery.is_some_and(|old| old != b) {
                        let _ = events.send(Event::BatteryChanged {
                            serial: serial.clone(),
                            battery: b,
                        });
                    }
                    last_battery = Some(b);
                }
                Ok(None) => {}
                Err(e) => tracing::debug!(serial, error = %e, "battery poll failed"),
            }
        }
        tick = tick.wrapping_add(1);
        match phone.newest_sms_id().await {
            Ok(newest) => {
                if let Some(seen) = last_id.filter(|seen| newest > *seen) {
                    match phone.sms_received_after(seen).await {
                        Ok(new) => {
                            for sms in new {
                                let _ = events.send(Event::SmsReceived {
                                    serial: serial.clone(),
                                    sms,
                                });
                            }
                        }
                        // keep the old mark so the next tick tries again
                        Err(e) => {
                            tracing::debug!(serial, error = %e, "fetching new SMS failed");
                            continue;
                        }
                    }
                }
                last_id = Some(newest);
            }
            Err(e) => tracing::debug!(serial, error = %e, "SMS poll failed"),
        }
        match phone.call_states().await {
            Ok(states) => {
                if let Some(old) = &last_states {
                    for (slot, state) in states.iter().enumerate() {
                        if old.get(slot) != Some(state) {
                            let _ = events.send(Event::CallStateChanged {
                                serial: serial.clone(),
                                slot: u32::try_from(slot).unwrap_or(u32::MAX),
                                state: state.clone(),
                            });
                        }
                    }
                }
                last_states = Some(states);
            }
            Err(e) => tracing::debug!(serial, error = %e, "call state poll failed"),
        }
        match phone.notifications().await {
            Ok(list) => {
                let notes: HashMap<_, _> = list
                    .iter()
                    .map(|n| (n.key.clone(), (n.title.clone(), n.text.clone())))
                    .collect();
                if let Some(old) = &last_notes {
                    for n in list {
                        let said = old.get(&n.key).map(|(title, text)| (title, text));
                        if !n.ongoing && !n.summary && said != Some((&n.title, &n.text)) {
                            let _ = events.send(Event::NotificationPosted {
                                serial: serial.clone(),
                                notification: n,
                            });
                        }
                    }
                }
                last_notes = Some(notes);
            }
            Err(e) => tracing::debug!(serial, error = %e, "notification poll failed"),
        }
    }
}

/// Ticks between battery checks: about 60 s.
fn battery_every(every: Duration) -> u32 {
    u32::try_from(60_000 / every.as_millis().max(1))
        .unwrap_or(u32::MAX)
        .max(1)
}
