//! The adb sync protocol (`sync:` service), used to copy files to the device.
//!
//! Each message is a 4-byte id and a little-endian u32: `SEND` + length + `path,mode`, then
//! `DATA` + length + bytes (at most 64 KiB each), then `DONE` + mtime. The device answers
//! `OKAY` + 0 or `FAIL` + length + message.

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::{Error, Result};

/// Largest `DATA` chunk adb accepts.
const CHUNK: usize = 64 * 1024;

async fn header<W: AsyncWrite + Unpin>(w: &mut W, id: &[u8; 4], n: u32) -> Result<()> {
    w.write_all(id).await?;
    w.write_all(&n.to_le_bytes()).await?;
    Ok(())
}

fn len(n: usize) -> Result<u32> {
    u32::try_from(n).map_err(|_| Error::Protocol(format!("{n} bytes is too long for sync")))
}

/// Copy everything from `data` to `remote` on a stream that already switched to `sync:`.
pub(crate) async fn send<S, R>(
    stream: &mut S,
    mut data: R,
    remote: &str,
    mode: u32,
    mtime: u32,
) -> Result<u64>
where
    S: AsyncRead + AsyncWrite + Unpin,
    R: AsyncRead + Unpin,
{
    let target = format!("{remote},{mode}");
    header(stream, b"SEND", len(target.len())?).await?;
    stream.write_all(target.as_bytes()).await?;
    let mut buf = vec![0u8; CHUNK];
    let mut total = 0u64;
    loop {
        let n = data.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        header(stream, b"DATA", len(n)?).await?;
        stream.write_all(&buf[..n]).await?;
        total += n as u64;
    }
    header(stream, b"DONE", mtime).await?;
    stream.flush().await?;
    let mut id = [0u8; 4];
    stream.read_exact(&mut id).await?;
    let n = stream.read_u32_le().await?;
    match &id {
        b"OKAY" => {}
        b"FAIL" => {
            let mut msg = vec![0u8; n as usize];
            stream.read_exact(&mut msg).await?;
            return Err(Error::Server(String::from_utf8_lossy(&msg).into_owned()));
        }
        other => {
            return Err(Error::Protocol(format!(
                "expected OKAY or FAIL after sync, got {:?}",
                String::from_utf8_lossy(other)
            )));
        }
    }
    // the file is written; a failed goodbye changes nothing
    let _ = header(stream, b"QUIT", 0).await;
    Ok(total)
}

/// Copy the device file `remote` into `out` on a stream that already switched to `sync:`.
pub(crate) async fn recv<S, W>(stream: &mut S, remote: &str, out: &mut W) -> Result<u64>
where
    S: AsyncRead + AsyncWrite + Unpin,
    W: AsyncWrite + Unpin,
{
    header(stream, b"RECV", len(remote.len())?).await?;
    stream.write_all(remote.as_bytes()).await?;
    stream.flush().await?;
    let mut total = 0u64;
    let mut buf = vec![0u8; CHUNK];
    loop {
        let mut id = [0u8; 4];
        stream.read_exact(&mut id).await?;
        let n = stream.read_u32_le().await? as usize;
        match &id {
            b"DATA" => {
                if n > CHUNK {
                    return Err(Error::Protocol(format!("sync chunk of {n} bytes")));
                }
                stream.read_exact(&mut buf[..n]).await?;
                out.write_all(&buf[..n]).await?;
                total += n as u64;
            }
            b"DONE" => break,
            b"FAIL" => {
                let mut msg = vec![0u8; n];
                stream.read_exact(&mut msg).await?;
                return Err(Error::Server(String::from_utf8_lossy(&msg).into_owned()));
            }
            other => {
                return Err(Error::Protocol(format!(
                    "unexpected sync reply {:?}",
                    String::from_utf8_lossy(other)
                )));
            }
        }
    }
    out.flush().await?;
    let _ = header(stream, b"QUIT", 0).await;
    Ok(total)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn writes_send_data_done_and_reads_okay() {
        let (mut client, mut device) = tokio::io::duplex(1 << 20);
        let data = vec![7u8; CHUNK + 10]; // two DATA chunks
        let dev = tokio::spawn(async move {
            let mut got = Vec::new();
            let mut id = [0u8; 4];
            loop {
                device.read_exact(&mut id).await.unwrap();
                let n = device.read_u32_le().await.unwrap();
                if &id == b"DONE" {
                    break;
                }
                let mut b = vec![0u8; n as usize];
                device.read_exact(&mut b).await.unwrap();
                got.push((id, b));
            }
            device.write_all(b"OKAY\0\0\0\0").await.unwrap();
            got
        });
        let sent = send(&mut client, &data[..], "/sdcard/Download/a.bin", 0o644, 1)
            .await
            .unwrap();
        assert_eq!(sent, data.len() as u64);
        let got = dev.await.unwrap();
        assert_eq!(&got[0].0, b"SEND");
        assert_eq!(got[0].1, b"/sdcard/Download/a.bin,420");
        assert_eq!(got[1].1.len(), CHUNK);
        assert_eq!(got[2].1.len(), 10);
    }

    #[tokio::test]
    async fn receives_data_chunks_until_done() {
        let (mut client, mut device) = tokio::io::duplex(1 << 16);
        tokio::spawn(async move {
            let mut req = [0u8; 8 + 7];
            device.read_exact(&mut req).await.unwrap();
            assert_eq!(&req[..4], b"RECV");
            assert_eq!(&req[8..], b"/a/file");
            for part in [&b"hello "[..], &b"world"[..]] {
                device.write_all(b"DATA").await.unwrap();
                let n = u32::try_from(part.len()).unwrap();
                device.write_all(&n.to_le_bytes()).await.unwrap();
                device.write_all(part).await.unwrap();
            }
            device.write_all(b"DONE\0\0\0\0").await.unwrap();
        });
        let mut out = Vec::new();
        let n = recv(&mut client, "/a/file", &mut out).await.unwrap();
        assert_eq!((n, out.as_slice()), (11, &b"hello world"[..]));
    }

    #[tokio::test]
    async fn fail_carries_the_device_message() {
        let (mut client, mut device) = tokio::io::duplex(1 << 16);
        tokio::spawn(async move {
            let mut sink = vec![0u8; 64];
            let _ = device.read(&mut sink).await;
            let msg = b"couldn't create file: Permission denied";
            device.write_all(b"FAIL").await.unwrap();
            let n = u32::try_from(msg.len()).unwrap();
            device.write_all(&n.to_le_bytes()).await.unwrap();
            device.write_all(msg).await.unwrap();
        });
        match send(&mut client, &b"x"[..], "/system/x", 0o644, 0).await {
            Err(Error::Server(m)) => assert!(m.contains("Permission denied")),
            other => panic!("expected Server error, got {other:?}"),
        }
    }
}
