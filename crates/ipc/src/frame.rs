use arcore_protocol::ipc::MAX_MESSAGE_BYTES;
use serde::Serialize;
use serde::de::DeserializeOwned;
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

#[derive(Debug, Error)]
pub enum FrameError {
    #[error("frame length {0} exceeds the connection's limit")]
    TooLarge(usize),
    #[error("empty frame")]
    Empty,
    #[error("connection closed mid-frame")]
    Truncated,
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("json: {0}")]
    Json(#[from] serde_json::Error),
}

/// Write one frame: a little-endian `u32` length followed by the payload.
pub async fn write_frame<W: AsyncWrite + Unpin>(w: &mut W, bytes: &[u8]) -> Result<(), FrameError> {
    write_frame_limited(w, bytes, MAX_MESSAGE_BYTES).await
}

/// [`write_frame`] with an explicit bound (see `MAX_HTTP_MESSAGE_BYTES`).
pub async fn write_frame_limited<W: AsyncWrite + Unpin>(
    w: &mut W,
    bytes: &[u8],
    limit: usize,
) -> Result<(), FrameError> {
    if bytes.is_empty() {
        return Err(FrameError::Empty);
    }
    if bytes.len() > limit {
        return Err(FrameError::TooLarge(bytes.len()));
    }
    let len = u32::try_from(bytes.len()).map_err(|_| FrameError::TooLarge(bytes.len()))?;
    w.write_all(&len.to_le_bytes()).await?;
    w.write_all(bytes).await?;
    w.flush().await?;
    Ok(())
}

/// Read one frame. Returns `Ok(None)` on a clean close at a frame boundary.
/// The length is validated before any payload buffer is allocated.
pub async fn read_frame<R: AsyncRead + Unpin>(r: &mut R) -> Result<Option<Vec<u8>>, FrameError> {
    read_frame_limited(r, MAX_MESSAGE_BYTES).await
}

/// [`read_frame`] with an explicit bound.
pub async fn read_frame_limited<R: AsyncRead + Unpin>(
    r: &mut R,
    limit: usize,
) -> Result<Option<Vec<u8>>, FrameError> {
    let mut len_buf = [0u8; 4];
    let mut got = 0;
    while got < 4 {
        let n = r.read(&mut len_buf[got..]).await?;
        if n == 0 {
            return if got == 0 {
                Ok(None)
            } else {
                Err(FrameError::Truncated)
            };
        }
        got += n;
    }
    let len = u32::from_le_bytes(len_buf) as usize;
    if len == 0 {
        return Err(FrameError::Empty);
    }
    if len > limit {
        return Err(FrameError::TooLarge(len));
    }
    let mut buf = vec![0u8; len];
    r.read_exact(&mut buf).await.map_err(|e| match e.kind() {
        std::io::ErrorKind::UnexpectedEof => FrameError::Truncated,
        _ => FrameError::Io(e),
    })?;
    Ok(Some(buf))
}

pub async fn write_json<W: AsyncWrite + Unpin, T: Serialize>(
    w: &mut W,
    value: &T,
) -> Result<(), FrameError> {
    write_frame(w, &serde_json::to_vec(value)?).await
}

pub async fn read_json<R: AsyncRead + Unpin, T: DeserializeOwned>(
    r: &mut R,
) -> Result<Option<T>, FrameError> {
    read_json_limited(r, MAX_MESSAGE_BYTES).await
}

pub async fn write_json_limited<W: AsyncWrite + Unpin, T: Serialize>(
    w: &mut W,
    value: &T,
    limit: usize,
) -> Result<(), FrameError> {
    write_frame_limited(w, &serde_json::to_vec(value)?, limit).await
}

pub async fn read_json_limited<R: AsyncRead + Unpin, T: DeserializeOwned>(
    r: &mut R,
    limit: usize,
) -> Result<Option<T>, FrameError> {
    match read_frame_limited(r, limit).await? {
        None => Ok(None),
        Some(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::duplex;

    #[tokio::test]
    async fn round_trip_and_clean_close() {
        let (mut a, mut b) = duplex(64 * 1024);
        write_frame(&mut a, b"hello").await.expect("write");
        drop(a);
        assert_eq!(
            read_frame(&mut b).await.expect("read"),
            Some(b"hello".to_vec())
        );
        assert_eq!(read_frame(&mut b).await.expect("eof"), None);
    }

    #[tokio::test]
    async fn rejects_oversized_length_without_allocating() {
        let (mut a, mut b) = duplex(64);
        let huge = u32::try_from(MAX_MESSAGE_BYTES + 1).expect("fits");
        a.write_all(&huge.to_le_bytes()).await.expect("write");
        assert!(matches!(
            read_frame(&mut b).await,
            Err(FrameError::TooLarge(_))
        ));
    }

    #[tokio::test]
    async fn rejects_empty_and_truncated_frames() {
        let (mut a, mut b) = duplex(64);
        a.write_all(&0u32.to_le_bytes()).await.expect("write");
        assert!(matches!(read_frame(&mut b).await, Err(FrameError::Empty)));

        let (mut a, mut b) = duplex(64);
        a.write_all(&10u32.to_le_bytes()).await.expect("write");
        a.write_all(b"abc").await.expect("write");
        drop(a);
        assert!(matches!(
            read_frame(&mut b).await,
            Err(FrameError::Truncated)
        ));

        let (mut a, mut b) = duplex(64);
        a.write_all(&[1, 0]).await.expect("write");
        drop(a);
        assert!(matches!(
            read_frame(&mut b).await,
            Err(FrameError::Truncated)
        ));
    }

    #[tokio::test]
    async fn explicit_limits_apply_both_ways() {
        let (mut a, mut b) = duplex(4 * 1024 * 1024);
        let big = vec![7u8; MAX_MESSAGE_BYTES + 10];
        assert!(write_frame(&mut a, &big).await.is_err());
        write_frame_limited(&mut a, &big, 2 * MAX_MESSAGE_BYTES)
            .await
            .expect("larger limit");
        assert!(matches!(
            read_frame(&mut b).await,
            Err(FrameError::TooLarge(_))
        ));
        let (mut a, mut b) = duplex(4 * 1024 * 1024);
        write_frame_limited(&mut a, &big, 2 * MAX_MESSAGE_BYTES)
            .await
            .expect("write");
        assert_eq!(
            read_frame_limited(&mut b, 2 * MAX_MESSAGE_BYTES)
                .await
                .expect("read")
                .map(|v| v.len()),
            Some(big.len())
        );
    }

    #[tokio::test]
    async fn refuses_to_write_invalid_frames() {
        let (mut a, _b) = duplex(64);
        assert!(matches!(
            write_frame(&mut a, b"").await,
            Err(FrameError::Empty)
        ));
        let big = vec![0u8; MAX_MESSAGE_BYTES + 1];
        assert!(matches!(
            write_frame(&mut a, &big).await,
            Err(FrameError::TooLarge(_))
        ));
    }
}
