//! Where phones come from: the real adb server, or a fake in tests.

use std::future::Future;
use std::time::Duration;

use adbcall_adb::{AdbServer, Device};
use adbcall_core::{AdbDevice, Shell};
use tokio::sync::mpsc;

/// A source of phones.
pub trait Backend: Send + Sync + 'static {
    /// How commands reach one phone.
    type Shell: Shell + Send + Sync + 'static;

    /// Send the full device list now and after every change, until `tx` is closed.
    fn track(&self, tx: mpsc::Sender<Vec<Device>>) -> impl Future<Output = ()> + Send;

    /// A shell on the phone with this serial.
    fn shell(&self, serial: &str) -> Self::Shell;

    /// The adb server, for Wi-Fi connections. `None`: Wi-Fi methods are not supported.
    fn adb(&self) -> Option<&AdbServer> {
        None
    }
}

/// Phones of a local adb server.
#[derive(Debug, Clone)]
pub struct AdbBackend {
    /// The adb server.
    pub adb: AdbServer,
}

impl Backend for AdbBackend {
    type Shell = AdbDevice;

    async fn track(&self, tx: mpsc::Sender<Vec<Device>>) {
        let mut delay = Duration::from_millis(500);
        loop {
            match self.adb.track_devices().await {
                Ok(mut tracker) => {
                    delay = Duration::from_millis(500);
                    loop {
                        match tracker.next().await {
                            Ok(list) => {
                                if tx.send(list).await.is_err() {
                                    return;
                                }
                            }
                            Err(e) => {
                                tracing::warn!(error = %e, "lost the adb server");
                                break;
                            }
                        }
                    }
                }
                Err(e) => tracing::warn!(error = %e, "adb server not reachable, retrying"),
            }
            // without a server there are no phones
            if tx.send(Vec::new()).await.is_err() {
                return;
            }
            tokio::time::sleep(delay).await;
            delay = (delay * 2).min(Duration::from_secs(5));
        }
    }

    fn shell(&self, serial: &str) -> AdbDevice {
        AdbDevice {
            adb: self.adb.clone(),
            serial: serial.to_owned(),
        }
    }

    fn adb(&self) -> Option<&AdbServer> {
        Some(&self.adb)
    }
}
