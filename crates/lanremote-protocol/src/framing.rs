use serde::{de::DeserializeOwned, Serialize};
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// Maximum allowed serialized control/clipboard frame size (16 MiB).
pub const MAX_CONTROL_FRAME_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug, Error)]
pub enum ProtocolError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("serialization error: {0}")]
    Codec(#[from] postcard::Error),
    #[error("frame size {len} exceeds maximum {max}")]
    FrameTooLarge { len: usize, max: usize },
    #[error("invalid stream kind byte: {0}")]
    InvalidStreamKind(u8),
    #[error("invalid video codec byte: {0}")]
    InvalidVideoCodec(u8),
    #[error("unexpected EOF while reading frame")]
    UnexpectedEof,
}

/// Write a length-prefixed postcard frame (`u32` big-endian length + payload).
pub async fn write_frame<W, T>(writer: &mut W, value: &T) -> Result<(), ProtocolError>
where
    W: AsyncWrite + Unpin,
    T: Serialize,
{
    let payload = postcard::to_stdvec(value)?;
    if payload.len() > MAX_CONTROL_FRAME_BYTES {
        return Err(ProtocolError::FrameTooLarge {
            len: payload.len(),
            max: MAX_CONTROL_FRAME_BYTES,
        });
    }
    let mut framed = Vec::with_capacity(4 + payload.len());
    framed.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    framed.extend_from_slice(&payload);
    writer.write_all(&framed).await?;
    writer.flush().await?;
    Ok(())
}

/// Read a length-prefixed postcard frame with explicit maximum byte limit.
pub async fn read_frame_with_limit<R, T>(
    reader: &mut R,
    max_bytes: usize,
) -> Result<T, ProtocolError>
where
    R: AsyncRead + Unpin,
    T: DeserializeOwned,
{
    let len = match reader.read_u32().await {
        Ok(v) => v as usize,
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
            return Err(ProtocolError::UnexpectedEof);
        }
        Err(e) => return Err(ProtocolError::Io(e)),
    };
    if len > max_bytes {
        return Err(ProtocolError::FrameTooLarge {
            len,
            max: max_bytes,
        });
    }
    // Cap initial allocation so a malicious 4-byte length prefix cannot trigger an OOM.
    let mut buf = Vec::with_capacity(len.min(64 * 1024));
    match reader.take(len as u64).read_to_end(&mut buf).await {
        Ok(n) if n == len => {}
        Ok(_) => return Err(ProtocolError::UnexpectedEof),
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
            return Err(ProtocolError::UnexpectedEof);
        }
        Err(e) => return Err(ProtocolError::Io(e)),
    }
    Ok(postcard::from_bytes(&buf)?)
}

/// Read a length-prefixed postcard frame with default `MAX_CONTROL_FRAME_BYTES` enforcement.
pub async fn read_frame<R, T>(reader: &mut R) -> Result<T, ProtocolError>
where
    R: AsyncRead + Unpin,
    T: DeserializeOwned,
{
    read_frame_with_limit(reader, MAX_CONTROL_FRAME_BYTES).await
}
