//! Framing of the adb server protocol.
//!
//! A request is its length as 4 lowercase hex digits, then the payload: `000chost:version`.
//! The server answers `OKAY` or `FAIL`; `FAIL` and most `OKAY` replies are followed by a
//! length-prefixed string in the same 4-hex-digit format.

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::{Error, Result};

/// Encode `payload` as one adb request.
pub(crate) fn encode_request(payload: &str) -> Result<Vec<u8>> {
    if payload.len() > 0xffff {
        return Err(Error::Protocol(format!(
            "request of {} bytes is longer than the 65535 the protocol allows",
            payload.len()
        )));
    }
    Ok(format!("{:04x}{payload}", payload.len()).into_bytes())
}

/// Send `payload` and wait for `OKAY`.
pub(crate) async fn request<S>(stream: &mut S, payload: &str) -> Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    tracing::trace!(payload, "adb request");
    stream.write_all(&encode_request(payload)?).await?;
    read_status(stream).await
}

/// Read `OKAY`, or turn `FAIL <message>` into [`Error::Server`].
pub(crate) async fn read_status<R: AsyncRead + Unpin>(reader: &mut R) -> Result<()> {
    let mut status = [0u8; 4];
    reader.read_exact(&mut status).await?;
    match &status {
        b"OKAY" => Ok(()),
        b"FAIL" => Err(Error::Server(read_string(reader).await?)),
        other => Err(Error::Protocol(format!(
            "expected OKAY or FAIL, got {:?}",
            String::from_utf8_lossy(other)
        ))),
    }
}

/// Read a 4-hex-digit length prefix.
pub(crate) async fn read_len<R: AsyncRead + Unpin>(reader: &mut R) -> Result<usize> {
    let mut hex = [0u8; 4];
    reader.read_exact(&mut hex).await?;
    parse_len(hex)
}

pub(crate) fn parse_len(hex: [u8; 4]) -> Result<usize> {
    std::str::from_utf8(&hex)
        .ok()
        .and_then(|s| usize::from_str_radix(s, 16).ok())
        .ok_or_else(|| {
            Error::Protocol(format!(
                "bad length prefix {:?}",
                String::from_utf8_lossy(&hex)
            ))
        })
}

/// Read a length-prefixed UTF-8 string.
pub(crate) async fn read_string<R: AsyncRead + Unpin>(reader: &mut R) -> Result<String> {
    let len = read_len(reader).await?;
    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf).await?;
    String::from_utf8(buf).map_err(|e| Error::Protocol(format!("reply is not UTF-8: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_length_as_four_lowercase_hex_digits() {
        assert_eq!(encode_request("host:version").unwrap(), b"000chost:version");
        assert_eq!(encode_request(&"x".repeat(255)).unwrap()[..4], *b"00ff");
    }

    #[test]
    fn rejects_requests_over_the_protocol_limit() {
        assert!(matches!(
            encode_request(&"x".repeat(0x1_0000)),
            Err(Error::Protocol(_))
        ));
    }

    #[test]
    fn parses_hex_lengths_and_rejects_garbage() {
        assert_eq!(parse_len(*b"005f").unwrap(), 95);
        assert_eq!(parse_len(*b"FFFF").unwrap(), 0xffff);
        assert!(parse_len(*b"00g0").is_err());
    }

    #[tokio::test]
    async fn okay_passes_and_fail_carries_the_message() {
        read_status(&mut &b"OKAY"[..]).await.unwrap();
        match read_status(&mut &b"FAIL0017device 'NOPE' not found"[..]).await {
            Err(Error::Server(msg)) => assert_eq!(msg, "device 'NOPE' not found"),
            other => panic!("expected Server error, got {other:?}"),
        }
        assert!(matches!(
            read_status(&mut &b"WHAT"[..]).await,
            Err(Error::Protocol(_))
        ));
    }

    #[tokio::test]
    async fn short_reply_is_an_io_error() {
        assert!(matches!(
            read_string(&mut &b"0010abc"[..]).await,
            Err(Error::Io(_))
        ));
    }
}
