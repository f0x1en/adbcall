//! Shell v2 protocol: after `shell,v2,raw:<command>` the device sends packets of
//! `[id: u8][length: u32 little-endian][data]`. Id 1 is stdout, 2 stderr, 3 the exit code.

use tokio::io::{AsyncRead, AsyncReadExt};

use crate::{Error, Result};

const STDOUT: u8 = 1;
const STDERR: u8 = 2;
const EXIT: u8 = 3;
/// A single packet larger than this is treated as a corrupt stream, not as data.
const MAX_PACKET: usize = 16 * 1024 * 1024;

/// Result of a shell command run on the device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellOutput {
    /// Everything the command wrote to stdout.
    pub stdout: Vec<u8>,
    /// Everything the command wrote to stderr.
    pub stderr: Vec<u8>,
    /// Exit status of the command (0 to 255).
    pub exit_code: u8,
}

impl ShellOutput {
    /// True when the command exited with status 0.
    #[must_use]
    pub fn success(&self) -> bool {
        self.exit_code == 0
    }

    /// stdout as text, with invalid UTF-8 replaced.
    #[must_use]
    pub fn stdout_lossy(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }

    /// stderr as text, with invalid UTF-8 replaced.
    #[must_use]
    pub fn stderr_lossy(&self) -> String {
        String::from_utf8_lossy(&self.stderr).into_owned()
    }
}

/// Read shell v2 packets until the exit packet.
pub(crate) async fn read_output<R: AsyncRead + Unpin>(reader: &mut R) -> Result<ShellOutput> {
    let mut out = ShellOutput {
        stdout: Vec::new(),
        stderr: Vec::new(),
        exit_code: 0,
    };
    loop {
        let mut header = [0u8; 5];
        if let Err(e) = reader.read_exact(&mut header).await {
            return Err(if e.kind() == std::io::ErrorKind::UnexpectedEof {
                Error::Protocol("shell stream ended before the exit code".into())
            } else {
                e.into()
            });
        }
        let len = u32::from_le_bytes([header[1], header[2], header[3], header[4]]) as usize;
        if len > MAX_PACKET {
            return Err(Error::Protocol(format!(
                "shell packet of {len} bytes is over the {MAX_PACKET} byte limit"
            )));
        }
        let mut data = vec![0u8; len];
        reader.read_exact(&mut data).await?;
        match header[0] {
            STDOUT => out.stdout.extend_from_slice(&data),
            STDERR => out.stderr.extend_from_slice(&data),
            EXIT => {
                out.exit_code = *data
                    .first()
                    .ok_or_else(|| Error::Protocol("exit packet without an exit code".into()))?;
                return Ok(out);
            }
            other => tracing::debug!(id = other, len, "ignoring shell v2 packet"),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::pin::Pin;
    use std::task::{Context, Poll};

    use proptest::prelude::*;
    use tokio::io::ReadBuf;

    use super::*;

    fn packet(id: u8, data: &[u8]) -> Vec<u8> {
        let mut p = vec![id];
        p.extend_from_slice(&u32::try_from(data.len()).unwrap().to_le_bytes());
        p.extend_from_slice(data);
        p
    }

    /// Hands out at most `step` bytes per read, like a slow socket.
    struct Trickle {
        data: Vec<u8>,
        pos: usize,
        step: usize,
    }

    impl AsyncRead for Trickle {
        fn poll_read(
            mut self: Pin<&mut Self>,
            _: &mut Context<'_>,
            buf: &mut ReadBuf<'_>,
        ) -> Poll<std::io::Result<()>> {
            let n = self
                .step
                .min(buf.remaining())
                .min(self.data.len() - self.pos);
            let start = self.pos;
            buf.put_slice(&self.data[start..start + n]);
            self.pos += n;
            Poll::Ready(Ok(()))
        }
    }

    fn block_on<F: std::future::Future>(f: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(f)
    }

    #[tokio::test]
    async fn collects_the_stream_seen_on_a_real_phone() {
        // bytes recorded from `shell,v2,raw:echo hi; echo err >&2; exit 3`
        let bytes = [packet(1, b"hi\n"), packet(2, b"err\n"), packet(3, &[3])].concat();
        let out = read_output(&mut &bytes[..]).await.unwrap();
        assert_eq!(out.stdout_lossy(), "hi\n");
        assert_eq!(out.stderr_lossy(), "err\n");
        assert_eq!(out.exit_code, 3);
        assert!(!out.success());
    }

    #[tokio::test]
    async fn skips_unknown_packets_and_stops_at_exit() {
        let bytes = [
            packet(5, b"window size"),
            packet(1, b"a"),
            packet(3, &[0]),
            packet(1, b"after exit"),
        ]
        .concat();
        let out = read_output(&mut &bytes[..]).await.unwrap();
        assert_eq!(out.stdout, b"a");
        assert!(out.success());
    }

    #[tokio::test]
    async fn broken_streams_are_protocol_errors() {
        let no_exit = packet(1, b"x");
        assert!(matches!(
            read_output(&mut &no_exit[..]).await,
            Err(Error::Protocol(_))
        ));
        let empty_exit = packet(3, b"");
        assert!(matches!(
            read_output(&mut &empty_exit[..]).await,
            Err(Error::Protocol(_))
        ));
        let huge = [vec![1u8], u32::MAX.to_le_bytes().to_vec()].concat();
        assert!(matches!(
            read_output(&mut &huge[..]).await,
            Err(Error::Protocol(_))
        ));
    }

    proptest! {
        /// Any interleaving of stdout/stderr chunks, read in any read size, decodes to the
        /// concatenated streams and the exit code.
        #[test]
        fn decodes_any_stream_at_any_read_size(
            chunks in prop::collection::vec((any::<bool>(), prop::collection::vec(any::<u8>(), 0..64)), 0..20),
            exit in any::<u8>(),
            step in 1usize..17,
        ) {
            let mut bytes = Vec::new();
            let (mut want_out, mut want_err) = (Vec::new(), Vec::new());
            for (is_err, data) in &chunks {
                bytes.extend(packet(if *is_err { 2 } else { 1 }, data));
                if *is_err { want_err.extend(data) } else { want_out.extend(data) }
            }
            bytes.extend(packet(3, &[exit]));
            let out = block_on(read_output(&mut Trickle { data: bytes, pos: 0, step })).unwrap();
            prop_assert_eq!(out.stdout, want_out);
            prop_assert_eq!(out.stderr, want_err);
            prop_assert_eq!(out.exit_code, exit);
        }
    }
}
