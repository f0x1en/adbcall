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

    /// The phone's IPv4 address on Wi-Fi (`wlan0`), or `None` when Wi-Fi is off.
    ///
    /// # Errors
    /// [`Error::Adb`] if the phone is unreachable.
    pub async fn wifi_ip(&self) -> Result<Option<String>> {
        let out = self.shell.run("ip -f inet addr show wlan0").await?;
        Ok(parse_inet(&out.stdout_lossy()))
    }

    /// Open `url` on the phone in its default app (browser for web links).
    ///
    /// # Errors
    /// [`Error::Rejected`] if no app on the phone can open it.
    pub async fn open_url(&self, url: &str) -> Result<()> {
        let out = run_ok(
            &self.shell,
            &format!(
                "am start -a android.intent.action.VIEW -d {}",
                crate::sh_quote(url)
            ),
        )
        .await?;
        if out.contains("Error") {
            return Err(Error::Rejected(out.trim().to_owned()));
        }
        Ok(())
    }

    /// Tell the phone's media library about a file copied to `path`, so galleries and
    /// file apps show it at once.
    ///
    /// # Errors
    /// [`Error::Adb`] if the phone is unreachable.
    pub async fn scan_file(&self, path: &str) -> Result<()> {
        run_ok(
            &self.shell,
            &format!(
                "am broadcast -a android.intent.action.MEDIA_SCANNER_SCAN_FILE -d {}",
                crate::sh_quote(&format!("file://{path}"))
            ),
        )
        .await
        .map(|_| ())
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
/// First `inet A.B.C.D/NN` address in `ip addr` output.
fn parse_inet(ip_addr: &str) -> Option<String> {
    ip_addr.lines().find_map(|l| {
        let addr = l.trim_start().strip_prefix("inet ")?;
        Some(addr.split(['/', ' ']).next()?.to_owned())
    })
}

/// The hex words of a `service call` reply, `Result: Parcel(00000000 00000001 '...')`.
/// The spacing differs between versions (Android 15 puts a tab after the parenthesis).
pub(crate) fn parcel_words(reply: &str) -> Vec<&str> {
    reply
        .split_once("Parcel(")
        .map(|(_, rest)| rest.split('\'').next().unwrap_or_default())
        .unwrap_or_default()
        .split_whitespace()
        .collect()
}

/// A `service call` reply without an exception (its first word is 0).
pub(crate) fn parcel_ok(reply: &str) -> bool {
    parcel_words(reply).first() == Some(&"00000000")
}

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

#[cfg(test)]
mod tests {
    use super::{parcel_ok, parcel_words, parse_inet};

    #[test]
    fn reads_parcels_with_any_spacing() {
        assert!(parcel_ok("Result: Parcel(00000000    '....')"));
        assert_eq!(
            parcel_words("Result: Parcel(\t00000000 00000001   '........')"),
            ["00000000", "00000001"]
        );
        assert!(!parcel_ok("Result: Parcel(ffffffec 0000004b 'L...')"));
    }

    #[test]
    fn reads_the_wifi_address_or_none() {
        let out = "47: wlan0: <BROADCAST,MULTICAST,UP,LOWER_UP> mtu 1500 qdisc mq state UP group default qlen 3000\n    inet 192.0.2.7/24 brd 192.0.2.255 scope global wlan0\n       valid_lft forever preferred_lft forever\n";
        assert_eq!(parse_inet(out).as_deref(), Some("192.0.2.7"));
        assert_eq!(parse_inet(""), None);
    }
}
