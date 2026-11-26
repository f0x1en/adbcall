//! Framing: one JSON message per line (`\n`), UTF-8. JSON never contains a raw newline
//! (newlines in strings are escaped), so a line is always one whole message.

use serde::Serialize;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt};

/// Longest accepted line; a peer sending more is cut off instead of filling memory.
pub const MAX_LINE: usize = 4 * 1024 * 1024;

/// Framing errors.
#[derive(Debug, thiserror::Error)]
pub enum CodecError {
    /// The connection failed.
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// A line was longer than [`MAX_LINE`].
    #[error("message longer than {MAX_LINE} bytes")]
    TooLong,
    /// A line was not UTF-8.
    #[error("message is not UTF-8")]
    NotUtf8,
}

/// Write `message` as one line and flush.
///
/// # Errors
/// [`CodecError::Io`] if the write fails.
pub async fn write<W, T>(writer: &mut W, message: &T) -> Result<(), CodecError>
where
    W: AsyncWrite + Unpin,
    T: Serialize,
{
    let mut line = serde_json::to_vec(message).map_err(std::io::Error::other)?;
    line.push(b'\n');
    writer.write_all(&line).await?;
    writer.flush().await?;
    Ok(())
}

/// Read the next line without its `\n`; `None` at a clean end of stream.
///
/// # Errors
/// [`CodecError::TooLong`], [`CodecError::NotUtf8`], or [`CodecError::Io`].
pub async fn read<R: AsyncBufRead + Unpin>(reader: &mut R) -> Result<Option<String>, CodecError> {
    let mut line = Vec::new();
    loop {
        let buf = reader.fill_buf().await?;
        if buf.is_empty() {
            return if line.is_empty() {
                Ok(None)
            } else {
                Err(std::io::Error::from(std::io::ErrorKind::UnexpectedEof).into())
            };
        }
        let (chunk, done) = match buf.iter().position(|b| *b == b'\n') {
            Some(i) => (&buf[..i], i + 1),
            None => (buf, buf.len()),
        };
        if line.len() + chunk.len() > MAX_LINE {
            return Err(CodecError::TooLong);
        }
        line.extend_from_slice(chunk);
        let ended = done > chunk.len();
        reader.consume(done);
        if ended {
            return String::from_utf8(line)
                .map(Some)
                .map_err(|_| CodecError::NotUtf8);
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use tokio::io::BufReader;

    use super::*;

    #[tokio::test]
    async fn writes_one_line_and_reads_it_back() {
        let mut buf = Vec::new();
        write(&mut buf, &json!({"text": "a\nb"})).await.unwrap();
        assert_eq!(buf, b"{\"text\":\"a\\nb\"}\n");
        let mut r = BufReader::new(&buf[..]);
        assert_eq!(
            read(&mut r).await.unwrap().as_deref(),
            Some(r#"{"text":"a\nb"}"#)
        );
        assert_eq!(read(&mut r).await.unwrap(), None);
    }

    #[tokio::test]
    async fn rejects_oversized_unterminated_and_non_utf8_lines() {
        let big = vec![b'x'; MAX_LINE + 1];
        assert!(matches!(
            read(&mut BufReader::new(&big[..])).await,
            Err(CodecError::TooLong)
        ));
        assert!(matches!(
            read(&mut BufReader::new(&b"{\"a\":1}"[..])).await,
            Err(CodecError::Io(_))
        ));
        assert!(matches!(
            read(&mut BufReader::new(&b"\xff\n"[..])).await,
            Err(CodecError::NotUtf8)
        ));
    }

    #[tokio::test]
    async fn reads_lines_split_across_small_buffers() {
        let data = b"{\"a\":1}\n{\"b\":2}\n";
        let mut r = BufReader::with_capacity(3, &data[..]);
        assert_eq!(read(&mut r).await.unwrap().as_deref(), Some(r#"{"a":1}"#));
        assert_eq!(read(&mut r).await.unwrap().as_deref(), Some(r#"{"b":2}"#));
    }
}
