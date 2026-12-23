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
    let buf = postcard::to_stdvec(value)?;
    if buf.len() > MAX_CONTROL_FRAME_BYTES {
        return Err(ProtocolError::FrameTooLarge {
            len: buf.len(),
            max: MAX_CONTROL_FRAME_BYTES,
        });
    }
    writer.write_u32(buf.len() as u32).await?;
    writer.write_all(&buf).await?;
    writer.flush().await?;
    Ok(())
}

/// Read a length-prefixed postcard frame with upper size enforcement.
pub async fn read_frame<R, T>(reader: &mut R) -> Result<T, ProtocolError>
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
    if len > MAX_CONTROL_FRAME_BYTES {
        return Err(ProtocolError::FrameTooLarge {
            len,
            max: MAX_CONTROL_FRAME_BYTES,
        });
    }
    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf).await?;
    Ok(postcard::from_bytes(&buf)?)
}
