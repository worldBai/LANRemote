use anyhow::{anyhow, Context, Result};
use lanremote_protocol::{
    read_frame, write_frame, FileEntryMeta, FileStreamAck, FileStreamFooter, FileStreamHeader,
    StreamKind,
};
use parking_lot::Mutex;
use quinn::{Connection, RecvStream, SendStream};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use tokio::fs::{self, File};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;
use uuid::Uuid;
use walkdir::WalkDir;

const CHUNK_SIZE: usize = 256 * 1024;
pub const DEFAULT_MAX_TRANSFER_ENTRIES: u32 = 10_000;
pub const DEFAULT_MAX_TRANSFER_BYTES: u64 = 4 * 1024 * 1024 * 1024;

/// Enforcement policy for incoming file transfer streams.
#[derive(Clone)]
pub struct ReceiveLimits {
    pub max_entries: u32,
    pub max_total_bytes: u64,
    /// When `Some`, only transfer IDs present in this map are accepted (consumed on entry 0),
    /// with the map value capping the maximum total bytes allowed for that specific transfer.
    pub allowed_transfer_ids: Option<Arc<Mutex<HashMap<String, u64>>>>,
}

struct PartFileGuard(Option<PathBuf>);

impl PartFileGuard {
    fn new(path: PathBuf) -> Self {
        Self(Some(path))
    }

    fn disarm(&mut self) {
        self.0 = None;
    }
}

impl Drop for PartFileGuard {
    fn drop(&mut self) {
        if let Some(p) = self.0.take() {
            let _ = std::fs::remove_file(p);
        }
    }
}

impl Default for ReceiveLimits {
    fn default() -> Self {
        Self {
            max_entries: DEFAULT_MAX_TRANSFER_ENTRIES,
            max_total_bytes: DEFAULT_MAX_TRANSFER_BYTES,
            allowed_transfer_ids: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferDirection {
    Send,
    Receive,
}

#[derive(Debug, Clone)]
pub struct TransferProgress {
    pub transfer_id: String,
    pub direction: TransferDirection,
    pub current_file: String,
    pub bytes_done: u64,
    pub total_bytes: u64,
    pub finished: bool,
    pub error: Option<String>,
    pub saved_roots: Vec<PathBuf>,
}

#[derive(Debug, Clone)]
pub struct ResolvedFileEntry {
    pub meta: FileEntryMeta,
    pub abs_path: PathBuf,
}

/// Expand a list of files/directories into normalized relative entries and total byte size.
pub fn collect_entries(root_paths: &[PathBuf]) -> Result<(Vec<ResolvedFileEntry>, u64)> {
    let mut entries = Vec::new();
    let mut total_bytes = 0u64;

    for root in root_paths {
        let Ok(meta) = std::fs::symlink_metadata(root) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        let base_name = root
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "item".to_string());

        if meta.is_file() {
            let size = meta.len();
            total_bytes = total_bytes.saturating_add(size);
            entries.push(ResolvedFileEntry {
                meta: FileEntryMeta {
                    rel_path: base_name,
                    size,
                    is_dir: false,
                },
                abs_path: root.clone(),
            });
        } else if meta.is_dir() {
            for entry in WalkDir::new(root).follow_links(false) {
                let entry = entry?;
                let rel_suffix = entry.path().strip_prefix(root)?;
                let rel_str = if rel_suffix.as_os_str().is_empty() {
                    base_name.clone()
                } else {
                    format!(
                        "{}/{}",
                        base_name,
                        rel_suffix
                            .components()
                            .filter_map(|c| match c {
                                Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
                                _ => None,
                            })
                            .collect::<Vec<_>>()
                            .join("/")
                    )
                };

                if entry.file_type().is_dir() {
                    entries.push(ResolvedFileEntry {
                        meta: FileEntryMeta {
                            rel_path: rel_str,
                            size: 0,
                            is_dir: true,
                        },
                        abs_path: entry.path().to_path_buf(),
                    });
                } else if entry.file_type().is_file() {
                    let size = entry.metadata()?.len();
                    total_bytes = total_bytes.saturating_add(size);
                    entries.push(ResolvedFileEntry {
                        meta: FileEntryMeta {
                            rel_path: rel_str,
                            size,
                            is_dir: false,
                        },
                        abs_path: entry.path().to_path_buf(),
                    });
                }
            }
        }
    }

    Ok((entries, total_bytes))
}

/// Validate a transfer ID as a single safe ASCII token.
pub fn validate_transfer_id(id: &str) -> Result<()> {
    if id.is_empty()
        || id.len() > 64
        || is_windows_reserved_name(id)
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(anyhow!("invalid transfer_id rejected: {id}"));
    }
    Ok(())
}

fn is_windows_reserved_name(seg: &str) -> bool {
    let stem = seg
        .split('.')
        .next()
        .unwrap_or(seg)
        .trim_end()
        .to_ascii_uppercase();
    matches!(
        stem.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

fn sanitize_segments(rel_path: &str) -> Result<Vec<String>> {
    let mut parts = Vec::new();
    for part in rel_path.replace('\\', "/").split('/') {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".."
            || part.contains('\0')
            || part.contains(':')
            || part.chars().any(|c| c.is_control())
            || part.starts_with(' ')
            || part.ends_with(' ')
            || part.ends_with('.')
            || is_windows_reserved_name(part)
        {
            return Err(anyhow!("unsafe path segment rejected: {rel_path}"));
        }
        let mut comps = Path::new(part).components();
        match (comps.next(), comps.next()) {
            (Some(Component::Normal(_)), None) => parts.push(part.to_string()),
            _ => return Err(anyhow!("unsafe path traversal rejected: {rel_path}")),
        }
    }
    if parts.is_empty() {
        return Err(anyhow!("empty relative path rejected"));
    }
    Ok(parts)
}

/// Sanitize a wire relative path so it cannot escape `base_dir` on any OS.
pub fn sanitize_rel_path(base_dir: &Path, rel_path: &str) -> Result<PathBuf> {
    let mut clean = base_dir.to_path_buf();
    for part in sanitize_segments(rel_path)? {
        clean.push(part);
    }
    Ok(clean)
}

fn reject_symlink_ancestors(base_dir: &Path, path: &Path) -> Result<()> {
    let Ok(rel) = path.strip_prefix(base_dir) else {
        return Err(anyhow!("path escaped base directory"));
    };
    let mut cur = base_dir.to_path_buf();
    for comp in rel.components() {
        cur.push(comp);
        if let Ok(meta) = std::fs::symlink_metadata(&cur) {
            if meta.file_type().is_symlink() {
                return Err(anyhow!("symlink path component rejected: {}", cur.display()));
            }
        }
    }
    Ok(())
}

/// Stream a batch of files and directories over a new `StreamKind::FileTransfer` QUIC bidi stream.
pub async fn send_files_over_quic(
    conn: Connection,
    transfer_id: String,
    root_paths: Vec<PathBuf>,
    progress_tx: mpsc::UnboundedSender<TransferProgress>,
) -> Result<()> {
    validate_transfer_id(&transfer_id)?;
    let paths_for_walk = root_paths.clone();
    let (entries, total_bytes) = tokio::task::spawn_blocking(move || collect_entries(&paths_for_walk))
        .await
        .context("collect_entries task failed")??;
    if entries.is_empty() {
        return Ok(());
    }

    let send_res = send_entries_over_quic(
        conn,
        transfer_id.clone(),
        root_paths,
        entries,
        total_bytes,
        progress_tx.clone(),
    )
    .await;
    if let Err(ref e) = send_res {
        let _ = progress_tx.send(TransferProgress {
            transfer_id,
            direction: TransferDirection::Send,
            current_file: String::new(),
            bytes_done: 0,
            total_bytes,
            finished: true,
            error: Some(e.to_string()),
            saved_roots: Vec::new(),
        });
    }
    send_res
}

async fn send_entries_over_quic(
    conn: Connection,
    transfer_id: String,
    root_paths: Vec<PathBuf>,
    entries: Vec<ResolvedFileEntry>,
    total_bytes: u64,
    progress_tx: mpsc::UnboundedSender<TransferProgress>,
) -> Result<()> {

    let (mut send, mut recv) = conn
        .open_bi()
        .await
        .context("failed to open QUIC file transfer stream")?;
    let _ = send.set_priority(-10);
    send.write_u8(StreamKind::FileTransfer as u8).await?;

    let total_entries = entries.len() as u32;
    let mut bytes_done = 0u64;
    let mut buf = vec![0u8; CHUNK_SIZE];

    for (idx, item) in entries.iter().enumerate() {
        let header = FileStreamHeader {
            transfer_id: transfer_id.clone(),
            entry_index: idx as u32,
            total_entries,
            rel_path: item.meta.rel_path.clone(),
            size: item.meta.size,
            is_dir: item.meta.is_dir,
        };
        write_frame(&mut send, &header).await?;

        if !item.meta.is_dir {
            let mut file = File::open(&item.abs_path).await?;
            let mut hasher = Sha256::new();
            let mut remaining = item.meta.size;
            while remaining > 0 {
                let to_read = remaining.min(CHUNK_SIZE as u64) as usize;
                let n = file.read(&mut buf[..to_read]).await?;
                if n == 0 {
                    return Err(anyhow!(
                        "file truncated during transfer: {}",
                        item.meta.rel_path
                    ));
                }
                hasher.update(&buf[..n]);
                send.write_all(&buf[..n]).await?;
                remaining -= n as u64;
                bytes_done = bytes_done.saturating_add(n as u64);

                let _ = progress_tx.send(TransferProgress {
                    transfer_id: transfer_id.clone(),
                    direction: TransferDirection::Send,
                    current_file: item.meta.rel_path.clone(),
                    bytes_done,
                    total_bytes,
                    finished: false,
                    error: None,
                    saved_roots: Vec::new(),
                });
            }
            let footer = FileStreamFooter {
                sha256: hasher.finalize().into(),
            };
            write_frame(&mut send, &footer).await?;
        }

        let ack: FileStreamAck = read_frame(&mut recv).await?;
        if !ack.ok {
            let err = ack.error.unwrap_or_else(|| "receiver rejected file".into());
            let _ = progress_tx.send(TransferProgress {
                transfer_id,
                direction: TransferDirection::Send,
                current_file: item.meta.rel_path.clone(),
                bytes_done,
                total_bytes,
                finished: true,
                error: Some(err.clone()),
                saved_roots: Vec::new(),
            });
            return Err(anyhow!(err));
        }
    }

    let _ = send.finish();
    let _ = progress_tx.send(TransferProgress {
        transfer_id,
        direction: TransferDirection::Send,
        current_file: format!("{} 项已完成", total_entries),
        bytes_done,
        total_bytes,
        finished: true,
        error: None,
        saved_roots: root_paths,
    });
    Ok(())
}

async fn reject_stream(send: &mut SendStream, err: String) -> Result<(String, Vec<PathBuf>)> {
    let _ = write_frame(
        send,
        &FileStreamAck {
            ok: false,
            error: Some(err.clone()),
        },
    )
    .await;
    Err(anyhow!(err))
}

/// Receive a batch of files and directories from an accepted `FileTransfer` stream.
pub async fn receive_files_from_stream(
    mut send: SendStream,
    mut recv: RecvStream,
    dest_base_dir: PathBuf,
    limits: ReceiveLimits,
    progress_tx: mpsc::UnboundedSender<TransferProgress>,
) -> Result<(String, Vec<PathBuf>)> {
    let mut transfer_id = String::new();
    let mut stage_dir = PathBuf::new();
    let mut canonical_stage_dir = PathBuf::new();
    let mut effective_max_bytes = limits.max_total_bytes;
    let mut bytes_done = 0u64;
    let mut buf = vec![0u8; CHUNK_SIZE];
    let mut top_roots: Vec<PathBuf> = Vec::new();
    let mut total_entries = 1u32;
    let mut idx = 0u32;

    macro_rules! fail_recv {
        ($msg:expr) => {{
            let err_msg: String = $msg;
            if !transfer_id.is_empty() {
                let _ = progress_tx.send(TransferProgress {
                    transfer_id: transfer_id.clone(),
                    direction: TransferDirection::Receive,
                    current_file: String::new(),
                    bytes_done,
                    total_bytes: bytes_done,
                    finished: true,
                    error: Some(err_msg.clone()),
                    saved_roots: Vec::new(),
                });
            }
            return reject_stream(&mut send, err_msg).await;
        }};
    }

    while idx < total_entries {
        let header: FileStreamHeader = match read_frame(&mut recv).await {
            Ok(h) => h,
            Err(e) => {
                if !transfer_id.is_empty() {
                    let _ = progress_tx.send(TransferProgress {
                        transfer_id: transfer_id.clone(),
                        direction: TransferDirection::Receive,
                        current_file: String::new(),
                        bytes_done,
                        total_bytes: bytes_done,
                        finished: true,
                        error: Some(e.to_string()),
                        saved_roots: Vec::new(),
                    });
                }
                return Err(e.into());
            }
        };
        if idx == 0 {
            if let Err(e) = validate_transfer_id(&header.transfer_id) {
                return reject_stream(&mut send, e.to_string()).await;
            }
            if header.total_entries == 0 || header.total_entries > limits.max_entries {
                return reject_stream(
                    &mut send,
                    format!(
                        "invalid transfer entry count {} (limit {})",
                        header.total_entries, limits.max_entries
                    ),
                )
                .await;
            }
            if let Some(allowed) = &limits.allowed_transfer_ids {
                let Some(approved_cap) = allowed.lock().remove(&header.transfer_id) else {
                    return reject_stream(
                        &mut send,
                        format!("unsolicited transfer rejected: {}", header.transfer_id),
                    )
                    .await;
                };
                effective_max_bytes = effective_max_bytes.min(approved_cap);
            }
            transfer_id = header.transfer_id.clone();
            total_entries = header.total_entries;

            fs::create_dir_all(&dest_base_dir).await?;
            stage_dir = dest_base_dir.join(&transfer_id);
            if let Ok(meta) = std::fs::symlink_metadata(&stage_dir) {
                if meta.file_type().is_symlink() {
                    fail_recv!("staging directory is a symlink".into());
                }
            }
            fs::create_dir_all(&stage_dir).await?;
            let sd_canon = stage_dir.clone();
            canonical_stage_dir = tokio::task::spawn_blocking(move || std::fs::canonicalize(sd_canon))
                .await
                .context("canonicalize task failed")??;
        } else if header.transfer_id != transfer_id {
            fail_recv!("mismatched transfer_id in stream".into());
        }

        let Some(projected_bytes) = bytes_done.checked_add(header.size) else {
            fail_recv!("transfer byte size overflow".into());
        };
        if projected_bytes > effective_max_bytes {
            fail_recv!(format!(
                "transfer exceeds byte limit ({} > {})",
                projected_bytes, effective_max_bytes
            ));
        }

        let segments = match sanitize_segments(&header.rel_path) {
            Ok(s) => s,
            Err(e) => fail_recv!(e.to_string()),
        };
        let mut target_path = stage_dir.clone();
        for seg in &segments {
            target_path.push(seg);
        }
        let sd_check = stage_dir.clone();
        let tp_check = target_path.clone();
        if let Err(e) = tokio::task::spawn_blocking(move || reject_symlink_ancestors(&sd_check, &tp_check))
            .await
            .context("symlink check task failed")?
        {
            fail_recv!(e.to_string());
        }

        // Track top-level sanitized item paths so clipboard URLs paste cleanly.
        let root = stage_dir.join(&segments[0]);
        if !top_roots.contains(&root) {
            top_roots.push(root);
        }

        if header.is_dir {
            fs::create_dir_all(&target_path).await?;
            let tp_c = target_path.clone();
            let canon = tokio::task::spawn_blocking(move || std::fs::canonicalize(tp_c))
                .await
                .context("canonicalize dir task failed")??;
            if !canon.starts_with(&canonical_stage_dir) {
                fail_recv!("directory escaped staging directory".into());
            }
        } else {
            let parent = target_path
                .parent()
                .ok_or_else(|| anyhow!("target path missing parent"))?;
            fs::create_dir_all(parent).await?;
            let parent_c = parent.to_path_buf();
            let canon_parent = tokio::task::spawn_blocking(move || std::fs::canonicalize(parent_c))
                .await
                .context("canonicalize parent task failed")??;
            if !canon_parent.starts_with(&canonical_stage_dir) {
                fail_recv!("file parent escaped staging directory".into());
            }
            let part_path = parent.join(format!(".lanremote.part.{}", Uuid::new_v4()));
            let mut part_guard = PartFileGuard::new(part_path.clone());
            let mut file = File::create(&part_path).await?;
            let mut hasher = Sha256::new();
            let mut remaining = header.size;
            while remaining > 0 {
                let to_read = remaining.min(CHUNK_SIZE as u64) as usize;
                let n = match recv.read(&mut buf[..to_read]).await {
                    Ok(Some(v)) => v,
                    Ok(None) => 0,
                    Err(e) => {
                        let _ = progress_tx.send(TransferProgress {
                            transfer_id: transfer_id.clone(),
                            direction: TransferDirection::Receive,
                            current_file: header.rel_path.clone(),
                            bytes_done,
                            total_bytes: bytes_done.saturating_add(remaining),
                            finished: true,
                            error: Some(e.to_string()),
                            saved_roots: Vec::new(),
                        });
                        return Err(e.into());
                    }
                };
                if n == 0 {
                    fail_recv!(format!("unexpected EOF receiving {}", header.rel_path));
                }
                hasher.update(&buf[..n]);
                if let Err(e) = file.write_all(&buf[..n]).await {
                    let _ = progress_tx.send(TransferProgress {
                        transfer_id: transfer_id.clone(),
                        direction: TransferDirection::Receive,
                        current_file: header.rel_path.clone(),
                        bytes_done,
                        total_bytes: bytes_done.saturating_add(remaining),
                        finished: true,
                        error: Some(e.to_string()),
                        saved_roots: Vec::new(),
                    });
                    return Err(e.into());
                }
                remaining -= n as u64;
                bytes_done = bytes_done.saturating_add(n as u64);

                let _ = progress_tx.send(TransferProgress {
                    transfer_id: transfer_id.clone(),
                    direction: TransferDirection::Receive,
                    current_file: header.rel_path.clone(),
                    bytes_done,
                    total_bytes: bytes_done.saturating_add(remaining),
                    finished: false,
                    error: None,
                    saved_roots: Vec::new(),
                });
            }
            if let Err(e) = file.flush().await {
                let _ = progress_tx.send(TransferProgress {
                    transfer_id: transfer_id.clone(),
                    direction: TransferDirection::Receive,
                    current_file: header.rel_path.clone(),
                    bytes_done,
                    total_bytes: bytes_done,
                    finished: true,
                    error: Some(e.to_string()),
                    saved_roots: Vec::new(),
                });
                return Err(e.into());
            }
            drop(file);
            let footer: FileStreamFooter = match read_frame(&mut recv).await {
                Ok(f) => f,
                Err(e) => {
                    let _ = progress_tx.send(TransferProgress {
                        transfer_id: transfer_id.clone(),
                        direction: TransferDirection::Receive,
                        current_file: header.rel_path.clone(),
                        bytes_done,
                        total_bytes: bytes_done,
                        finished: true,
                        error: Some(e.to_string()),
                        saved_roots: Vec::new(),
                    });
                    return Err(e.into());
                }
            };
            let got_hash: [u8; 32] = hasher.finalize().into();
            if got_hash != footer.sha256 {
                fail_recv!(format!("SHA-256 mismatch for {}", header.rel_path));
            }
            fs::rename(&part_path, &target_path).await?;
            part_guard.disarm();
        }

        write_frame(
            &mut send,
            &FileStreamAck {
                ok: true,
                error: None,
            },
        )
        .await?;
        idx += 1;
    }

    let _ = send.finish();
    let _ = progress_tx.send(TransferProgress {
        transfer_id: transfer_id.clone(),
        direction: TransferDirection::Receive,
        current_file: format!("已接收 {} 项", top_roots.len()),
        bytes_done,
        total_bytes: bytes_done,
        finished: true,
        error: None,
        saved_roots: top_roots.clone(),
    });
    Ok((transfer_id, top_roots))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_rel_path_blocks_traversal_and_windows_hazards() {
        let base = Path::new("/tmp/stage");
        assert!(sanitize_rel_path(base, "a/b.txt").is_ok());
        assert!(sanitize_rel_path(base, "./sub/file.bin").is_ok());
        assert!(sanitize_rel_path(base, "../escape.txt").is_err());
        assert!(sanitize_rel_path(base, "a/../../escape").is_err());
        assert!(sanitize_rel_path(base, "C:/Windows/System32").is_err());
        assert!(sanitize_rel_path(base, "D:secret.txt").is_err());
        assert!(sanitize_rel_path(base, "CON").is_err());
        assert!(sanitize_rel_path(base, "CON .txt").is_err());
        assert!(sanitize_rel_path(base, "NUL .bin").is_err());
        assert!(sanitize_rel_path(base, "sub/nul.txt").is_err());
        assert!(sanitize_rel_path(base, "trailing.").is_err());
        assert!(sanitize_rel_path(base, "trailing ").is_err());
        assert!(sanitize_rel_path(base, "bad\0name").is_err());
        assert!(sanitize_rel_path(base, "/./").is_err());
    }

    #[test]
    fn validate_transfer_id_accepts_uuid_and_rejects_paths() {
        assert!(validate_transfer_id(&Uuid::new_v4().to_string()).is_ok());
        assert!(validate_transfer_id("xfer_123-abc").is_ok());
        assert!(validate_transfer_id("").is_err());
        assert!(validate_transfer_id("CON").is_err());
        assert!(validate_transfer_id("NUL").is_err());
        assert!(validate_transfer_id("../evil").is_err());
        assert!(validate_transfer_id("a/b").is_err());
        assert!(validate_transfer_id("a:b").is_err());
    }
}
