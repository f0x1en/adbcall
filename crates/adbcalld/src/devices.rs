//! The phones the daemon knows, and which of them are ready to use.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use adbcall_adb::{Device, DeviceState};
use adbcall_core::{Phone, Shell};
use adbcall_proto::events::Event;
use adbcall_proto::methods::DeviceSummary;
use adbcall_proto::rpc::{RpcError, code};
use tokio::sync::{RwLock, broadcast};
use tokio::task::AbortHandle;

use crate::backend::Backend;

/// A ready phone and the background tasks that watch it.
#[derive(Debug)]
pub struct Entry<S> {
    /// The phone.
    pub phone: Arc<Phone<S>>,
    /// Model reported by adb.
    pub model: Option<String>,
    tasks: Vec<AbortHandle>,
}

impl<S> Drop for Entry<S> {
    fn drop(&mut self) {
        for t in &self.tasks {
            t.abort();
        }
    }
}

/// Starts the background tasks for a phone that became ready (event pollers).
pub type Watch<S> = Arc<dyn Fn(String, Arc<Phone<S>>) -> Vec<AbortHandle> + Send + Sync>;

/// All phones: every one adb reports, and the ready ones with their facts loaded.
pub struct Devices<S> {
    known: RwLock<Vec<DeviceSummary>>,
    ready: RwLock<HashMap<String, Entry<S>>>,
    /// Usable serials that are a second link (USB and Wi-Fi) to a ready phone: serial →
    /// hardware serial. Used again when the other link goes away.
    twins: RwLock<HashMap<String, String>>,
    events: broadcast::Sender<Event>,
    watch: Watch<S>,
}

impl<S> std::fmt::Debug for Devices<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Devices").finish_non_exhaustive()
    }
}

impl<S: Shell + Send + Sync + 'static> Devices<S> {
    /// An empty set that announces changes on `events` and starts `watch` for new phones.
    #[must_use]
    pub fn new(events: broadcast::Sender<Event>, watch: Watch<S>) -> Self {
        Self {
            known: RwLock::new(Vec::new()),
            ready: RwLock::new(HashMap::new()),
            twins: RwLock::new(HashMap::new()),
            events,
            watch,
        }
    }

    /// Apply a new device list from adb.
    pub async fn update<B: Backend<Shell = S>>(&self, backend: &B, list: Vec<Device>) {
        *self.known.write().await = list
            .iter()
            .map(|d| DeviceSummary {
                serial: d.serial.clone(),
                state: state_name(&d.state),
                model: d.model.clone(),
            })
            .collect();
        let usable: HashMap<&str, &Device> = list
            .iter()
            .filter(|d| d.state == DeviceState::Device)
            .map(|d| (d.serial.as_str(), d))
            .collect();

        let gone: Vec<String> = {
            let mut ready = self.ready.write().await;
            let gone: Vec<String> = ready
                .keys()
                .filter(|s| !usable.contains_key(s.as_str()))
                .cloned()
                .collect();
            for serial in &gone {
                ready.remove(serial);
            }
            gone
        };
        for serial in gone {
            tracing::info!(serial, "phone removed");
            let _ = self.events.send(Event::DeviceRemoved { serial });
        }

        self.twins
            .write()
            .await
            .retain(|s, _| usable.contains_key(s.as_str()));
        let mut usable: Vec<(&str, &Device)> = usable.into_iter().collect();
        usable.sort_unstable_by_key(|(s, _)| *s); // stable choice when two links appear at once
        for (serial, dev) in usable {
            if self.ready.read().await.contains_key(serial) {
                continue;
            }
            if let Some(hw) = self.twins.read().await.get(serial)
                && self.ready_hw(hw).await.is_some()
            {
                continue;
            }
            match connect(backend, serial).await {
                Ok(phone) => {
                    let hw = phone.info().hw_serial.clone();
                    if !hw.is_empty()
                        && let Some(other) = self.ready_hw(&hw).await
                    {
                        tracing::info!(serial, other, "second link to a ready phone, kept aside");
                        self.twins.write().await.insert(serial.to_owned(), hw);
                        continue;
                    }
                    self.twins.write().await.remove(serial);
                    let phone = Arc::new(phone);
                    tracing::info!(serial, sdk = phone.info().sdk, "phone ready");
                    let tasks = (self.watch)(serial.to_owned(), phone.clone());
                    self.ready.write().await.insert(
                        serial.to_owned(),
                        Entry {
                            phone,
                            model: dev.model.clone(),
                            tasks,
                        },
                    );
                    let _ = self.events.send(Event::DeviceAdded {
                        serial: serial.to_owned(),
                        model: dev.model.clone(),
                    });
                }
                Err(e) => tracing::warn!(serial, error = %e, "phone not usable"),
            }
        }

        let twins = self.twins.read().await;
        for d in self.known.write().await.iter_mut() {
            if twins.contains_key(&d.serial) {
                d.state = "second link".into();
            }
        }
    }

    /// Serial of the ready phone with this hardware serial.
    async fn ready_hw(&self, hw: &str) -> Option<String> {
        self.ready
            .read()
            .await
            .iter()
            .find(|(_, e)| e.phone.info().hw_serial == hw)
            .map(|(s, _)| s.clone())
    }

    /// Every phone adb reports, in any state.
    pub async fn list(&self) -> Vec<DeviceSummary> {
        self.known.read().await.clone()
    }

    /// The ready phone with `serial`, or the only ready phone.
    ///
    /// # Errors
    /// [`code::NO_DEVICE`] if there is none, [`code::AMBIGUOUS_DEVICE`] (with the serials in
    /// `data`) if several are ready and no serial was given.
    pub async fn pick(&self, serial: Option<&str>) -> Result<Arc<Phone<S>>, RpcError> {
        Ok(self.pick_serial(serial).await?.1)
    }

    /// Like [`Self::pick`], with the phone's serial.
    ///
    /// # Errors
    /// As [`Self::pick`].
    pub async fn pick_serial(
        &self,
        serial: Option<&str>,
    ) -> Result<(String, Arc<Phone<S>>), RpcError> {
        let ready = self.ready.read().await;
        if let Some(s) = serial {
            return ready
                .get(s)
                .map(|e| (s.to_owned(), e.phone.clone()))
                .ok_or_else(|| {
                    RpcError::new(code::NO_DEVICE, format!("no ready phone with serial {s}"))
                });
        }
        let mut it = ready.iter();
        match (it.next(), it.next()) {
            (Some((s, e)), None) => Ok((s.clone(), e.phone.clone())),
            (None, _) => Err(RpcError::new(code::NO_DEVICE, "no phone connected")),
            (Some(_), Some(_)) => {
                let mut serials: Vec<&String> = ready.keys().collect();
                serials.sort();
                Err(RpcError {
                    code: code::AMBIGUOUS_DEVICE,
                    message: "several phones are connected; pass \"device\"".into(),
                    data: Some(serde_json::json!(serials)),
                })
            }
        }
    }
}

/// A phone that was just authorized may need a moment before shell commands work.
async fn connect<B: Backend>(backend: &B, serial: &str) -> adbcall_core::Result<Phone<B::Shell>> {
    let mut last = None;
    for attempt in 0..3 {
        if attempt > 0 {
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        match Phone::connect(backend.shell(serial)).await {
            Ok(p) => return Ok(p),
            Err(e) => last = Some(e),
        }
    }
    Err(last.unwrap_or_else(|| unreachable!("three attempts were made")))
}

fn state_name(state: &DeviceState) -> String {
    match state {
        DeviceState::Device => "device",
        DeviceState::Unauthorized => "unauthorized",
        DeviceState::Authorizing => "authorizing",
        DeviceState::Offline => "offline",
        DeviceState::Connecting => "connecting",
        DeviceState::NoPermissions => "no permissions",
        DeviceState::Recovery => "recovery",
        DeviceState::Bootloader => "bootloader",
        DeviceState::Sideload => "sideload",
        DeviceState::Other(s) => s,
    }
    .to_owned()
}
