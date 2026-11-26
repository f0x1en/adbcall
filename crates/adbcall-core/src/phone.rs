use crate::info::{DeviceInfo, SimSlot, parse_device, parse_sims};
use crate::{Error, Result, Shell};

/// Separates the outputs of several commands run in one shell call.
const SPLIT: &str = "@@adbcall-split@@";

/// A connected phone. Holds the facts that pick system-call layouts and vendor paths.
#[derive(Debug, Clone)]
pub struct Phone<S> {
    shell: S,
    info: DeviceInfo,
}

impl<S: Shell> Phone<S> {
    /// Read the phone's facts (one `getprop` call) and wrap `shell`.
    ///
    /// # Errors
    /// [`Error::Adb`] if the phone is unreachable, [`Error::Parse`] if `getprop` lacks the SDK level.
    pub async fn connect(shell: S) -> Result<Self> {
        let info = parse_device(&run_ok(&shell, "getprop").await?)?;
        Ok(Self { shell, info })
    }

    /// Android version and maker.
    #[must_use]
    pub fn info(&self) -> &DeviceInfo {
        &self.info
    }

    /// The shell this phone is reached through.
    #[must_use]
    pub fn shell(&self) -> &S {
        &self.shell
    }

    /// Active SIMs with carrier, state, signal and default roles, read live in one shell call.
    ///
    /// # Errors
    /// [`Error::Adb`] if the phone is unreachable, [`Error::Parse`] on a malformed entry.
    pub async fn sims(&self) -> Result<Vec<SimSlot>> {
        let out = run_ok(
            &self.shell,
            &format!(
                "dumpsys isub; echo {SPLIT}; getprop; echo {SPLIT}; dumpsys telephony.registry"
            ),
        )
        .await?;
        let split = format!("{SPLIT}\n");
        let mut parts = out.split(&split);
        let (isub, getprop, registry) = (
            parts.next().unwrap_or_default(),
            parts.next().unwrap_or_default(),
            parts.next().unwrap_or_default(),
        );
        parse_sims(isub, getprop, registry)
    }

    /// Country of the default SMS SIM (or the first SIM), for number normalization.
    ///
    /// # Errors
    /// As [`Phone::sims`].
    pub async fn country(&self) -> Result<Option<String>> {
        let sims = self.sims().await?;
        Ok(sims
            .iter()
            .find(|s| s.default_sms)
            .or(sims.first())
            .map(|s| s.country.clone())
            .filter(|c| !c.is_empty()))
    }
}

/// Run `command` and return stdout; a non-zero exit is an error.
pub(crate) async fn run_ok<S: Shell>(shell: &S, command: &str) -> Result<String> {
    let out = shell.run(command).await?;
    if out.success() {
        Ok(out.stdout_lossy())
    } else {
        Err(Error::Command {
            command: command.to_owned(),
            exit_code: out.exit_code,
            stderr: out.stderr_lossy().trim().to_owned(),
        })
    }
}
