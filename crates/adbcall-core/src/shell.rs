use std::future::Future;

use adbcall_adb::{AdbServer, ShellOutput};

use crate::Result;

/// Something that runs `sh` commands on a phone. Real phones use [`AdbDevice`]; tests use fakes.
pub trait Shell {
    /// Run `command` in the phone's `sh` and collect its output.
    fn run(&self, command: &str) -> impl Future<Output = Result<ShellOutput>> + Send;
}

/// A phone reached through an adb server.
#[derive(Debug, Clone)]
pub struct AdbDevice {
    /// The adb server the phone is connected to.
    pub adb: AdbServer,
    /// adb serial of the phone.
    pub serial: String,
}

impl Shell for AdbDevice {
    async fn run(&self, command: &str) -> Result<ShellOutput> {
        Ok(self.adb.shell(&self.serial, command).await?)
    }
}

/// Quote `s` as one word for `sh`: `it's` becomes `'it'\''s'`.
#[must_use]
pub fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

#[cfg(test)]
mod tests {
    use super::sh_quote;

    #[test]
    fn quotes_single_quotes_the_posix_way() {
        assert_eq!(sh_quote("plain"), "'plain'");
        assert_eq!(sh_quote("it's"), r"'it'\''s'");
        assert_eq!(sh_quote(""), "''");
        assert_eq!(sh_quote("$(rm -rf /)"), "'$(rm -rf /)'");
    }
}
