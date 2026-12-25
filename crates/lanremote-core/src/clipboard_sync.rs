use crate::file_transfer::collect_entries;
use lanremote_platform::{ClipboardContent, ClipboardMonitor};
use lanremote_protocol::ClipboardMessage;
use parking_lot::Mutex;
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use uuid::Uuid;

const MAX_PENDING_OFFERS: usize = 16;
const MAX_CLIPBOARD_CONTROL_BYTES: usize = lanremote_protocol::MAX_CONTROL_FRAME_BYTES - 4096;

/// Tracks local clipboard changes, prevents echo loops, and resolves offered file transfers.
pub struct ClipboardSyncState {
    pub node_id: String,
    last_change_count: u64,
    last_applied_hash: Option<[u8; 32]>,
    outgoing_offers: HashMap<String, Vec<PathBuf>>,
    offer_order: VecDeque<String>,
}

impl ClipboardSyncState {
    pub fn new(node_id: String, initial_change_count: u64) -> Self {
        Self {
            node_id,
            last_change_count: initial_change_count,
            last_applied_hash: None,
            outgoing_offers: HashMap::new(),
            offer_order: VecDeque::new(),
        }
    }

    /// Poll the OS clipboard; returns a `ClipboardMessage` if new local content should be sent.
    pub fn poll_local(&mut self, monitor: &dyn ClipboardMonitor) -> Option<ClipboardMessage> {
        let count = monitor.change_count();
        if count == self.last_change_count {
            return None;
        }
        self.last_change_count = count;

        let content = monitor.read().ok().flatten()?;
        let hash = content.content_hash();
        if self.last_applied_hash == Some(hash) {
            return None;
        }
        self.last_applied_hash = Some(hash);

        match content {
            ClipboardContent::Text(text) => {
                if text.len() > MAX_CLIPBOARD_CONTROL_BYTES {
                    tracing::warn!(
                        "skipping oversized clipboard text ({} bytes > {} limit)",
                        text.len(),
                        MAX_CLIPBOARD_CONTROL_BYTES
                    );
                    return None;
                }
                Some(ClipboardMessage::Text {
                    origin_id: self.node_id.clone(),
                    text,
                })
            }
            ClipboardContent::ImagePng {
                width,
                height,
                png_bytes,
            } => {
                if png_bytes.len() > MAX_CLIPBOARD_CONTROL_BYTES {
                    tracing::warn!(
                        "skipping oversized clipboard PNG ({} bytes > {} limit)",
                        png_bytes.len(),
                        MAX_CLIPBOARD_CONTROL_BYTES
                    );
                    return None;
                }
                Some(ClipboardMessage::ImagePng {
                    origin_id: self.node_id.clone(),
                    width,
                    height,
                    png_bytes,
                })
            }
            ClipboardContent::Files(paths) => {
                let (entries, total_bytes) = collect_entries(&paths).ok()?;
                if entries.is_empty() {
                    return None;
                }
                let transfer_id = Uuid::new_v4().to_string();
                self.outgoing_offers.insert(transfer_id.clone(), paths);
                self.offer_order.push_back(transfer_id.clone());
                while self.offer_order.len() > MAX_PENDING_OFFERS {
                    if let Some(old_id) = self.offer_order.pop_front() {
                        self.outgoing_offers.remove(&old_id);
                    }
                }
                Some(ClipboardMessage::FileOffer {
                    origin_id: self.node_id.clone(),
                    transfer_id,
                    entries: entries.into_iter().map(|e| e.meta).collect(),
                    total_bytes,
                })
            }
        }
    }

    /// Apply incoming text or image content from the remote peer to the local OS clipboard.
    pub fn apply_remote_content(
        &mut self,
        monitor: &dyn ClipboardMonitor,
        content: &ClipboardContent,
    ) {
        self.last_applied_hash = Some(content.content_hash());
        if let Err(e) = monitor.write(content) {
            tracing::warn!("clipboard write failed: {e}");
        }
        self.last_change_count = monitor.change_count();
    }

    /// Take and consume the local paths registered for an outgoing `FileOffer` transfer ID.
    pub fn take_offer(&mut self, transfer_id: &str) -> Option<Vec<PathBuf>> {
        self.offer_order.retain(|id| id != transfer_id);
        self.outgoing_offers.remove(transfer_id)
    }
}

pub type SharedClipboardSync = Arc<Mutex<ClipboardSyncState>>;
