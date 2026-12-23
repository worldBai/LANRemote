use anyhow::{anyhow, Context, Result};
use lanremote_protocol::{
    read_frame, write_frame, FileEntryMeta, FileStreamAck, FileStreamFooter, FileStreamHeader,
    StreamKind,
};
use quinn::{Connection, RecvStream, SendStream};
use sha2::{Digest, Sha256};
use std::path::{Component, Path, PathBuf};
use tokio::fs::{self, File};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;
use walkdir::WalkDir;

const CHUNK_SIZE: usize = 256 * 1024;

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
        if !root.exists() {
            continue;
        }
        let base_name = root
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "item".to_string());

        if root.is_file() {
            let size = root.metadata()?.len();
            total_bytes = total_bytes.saturating_add(size);
            entries.push(ResolvedFileEntry {
                meta: FileEntryMeta {
                    rel_path: base_name,
                    size,
                    is_dir: false,
                },
                abs_path: root.clone(),
            });
        } else if root.is_dir() {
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

/// Sanitize a wire relative path so it cannot escape `base_dir`.
pub fn sanitize_rel_path(base_dir: &Path, rel_path: &str) -> Result<PathBuf> {
    let mut clean = base_dir.to_path_buf();
    let mut pushed = false;
    for part in rel_path.replace('\\', "/").split('/') {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." || part.contains('\0') {
            return Err(anyhow!("unsafe path traversal rejected: {rel_path}"));
        }
        clean.push(part);
        pushed = true;
    }
    if !pushed {
        return Err(anyhow!("empty relative path rejected"));
    }
    Ok(clean)
}

/// Stream a batch of files and directories over a new `StreamKind::FileTransfer` QUIC bidi stream.
pub async fn send_files_over_quic(
    conn: Connection,
    transfer_id: String,
    root_paths: Vec<PathBuf>,
    progress_tx: mpsc::UnboundedSender<TransferProgress>,
) -> Result<()> {
    let (entries, total_bytes) = collect_entries(&root_paths)?;
    if entries.is_empty() {
        return Ok(());
    }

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
                let to_read = (remaining as usize).min(CHUNK_SIZE);
                let n = file.read(&mut buf[..to_read]).await?;
                if n == 0 {
                    break;
                }
                hasher.update(&buf[..n]);
                send.write_all(&buf[..n]).await?;
                remaining -= n as u64;
                bytes_done += n as u64;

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

/// Receive a batch of files and directories from an accepted `FileTransfer` stream.
pub async fn receive_files_from_stream(
    mut send: SendStream,
    mut recv: RecvStream,
    dest_base_dir: PathBuf,
    progress_tx: mpsc::UnboundedSender<TransferProgress>,
) -> Result<(String, Vec<PathBuf>)> {
    let mut transfer_id = String::new();
    let mut bytes_done = 0u64;
    let mut buf = vec![0u8; CHUNK_SIZE];
    let mut top_roots: Vec<PathBuf> = Vec::new();
    let mut total_entries = 1u32;
    let mut idx = 0u32;

    while idx < total_entries {
        let header: FileStreamHeader = read_frame(&mut recv).await?;
        if idx == 0 {
            transfer_id = header.transfer_id.clone();
            total_entries = header.total_entries.max(1);
        }

        let stage_dir = sanitize_rel_path(&dest_base_dir, &transfer_id)?;
        let target_path = match sanitize_rel_path(&stage_dir, &header.rel_path) {
            Ok(p) => p,
            Err(e) => {
                let _ = write_frame(
                    &mut send,
                    &FileStreamAck {
                        ok: false,
                        error: Some(e.to_string()),
                    },
                )
                .await;
                return Err(e);
            }
        };

        // Track top-level item paths so clipboard URLs paste cleanly.
        if let Some(first_seg) = header.rel_path.replace('\\', "/").split('/').next() {
            if !first_seg.is_empty() {
                let root = stage_dir.join(first_seg);
                if !top_roots.contains(&root) {
                    top_roots.push(root);
                }
            }
        }

        if header.is_dir {
            fs::create_dir_all(&target_path).await?;
        } else {
            if let Some(parent) = target_path.parent() {
                fs::create_dir_all(parent).await?;
            }
            let mut file = File::create(&target_path).await?;
            let mut hasher = Sha256::new();
            let mut remaining = header.size;
            while remaining > 0 {
                let to_read = (remaining as usize).min(CHUNK_SIZE);
                let n = recv.read(&mut buf[..to_read]).await?.unwrap_or(0);
                if n == 0 {
                    break;
                }
                hasher.update(&buf[..n]);
                file.write_all(&buf[..n]).await?;
                remaining -= n as u64;
                bytes_done += n as u64;

                let _ = progress_tx.send(TransferProgress {
                    transfer_id: transfer_id.clone(),
                    direction: TransferDirection::Receive,
                    current_file: header.rel_path.clone(),
                    bytes_done,
                    total_bytes: bytes_done + remaining,
                    finished: false,
                    error: None,
                    saved_roots: Vec::new(),
                });
            }
            file.flush().await?;
            let footer: FileStreamFooter = read_frame(&mut recv).await?;
            let got_hash: [u8; 32] = hasher.finalize().into();
            if got_hash != footer.sha256 {
                let err = format!("SHA-256 mismatch for {}", header.rel_path);
                let _ = write_frame(
                    &mut send,
                    &FileStreamAck {
                        ok: false,
                        error: Some(err.clone()),
                    },
                )
                .await;
                return Err(anyhow!(err));
            }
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
