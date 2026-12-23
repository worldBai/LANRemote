use serde::{Deserialize, Serialize};

/// Clipboard sync and file offer control messages carried over the Control stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ClipboardMessage {
    Text {
        origin_id: String,
        text: String,
    },
    ImagePng {
        origin_id: String,
        width: u32,
        height: u32,
        png_bytes: Vec<u8>,
    },
    FileOffer {
        origin_id: String,
        transfer_id: String,
        entries: Vec<FileEntryMeta>,
        total_bytes: u64,
    },
    FilePullRequest {
        transfer_id: String,
    },
    TransferCancelled {
        transfer_id: String,
    },
}

/// Metadata for a single file or directory within a clipboard file offer or transfer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEntryMeta {
    /// Forward-slash relative path rooted at the offered selection.
    pub rel_path: String,
    pub size: u64,
    pub is_dir: bool,
}

/// Header sent at the beginning of each file entry on a `FileTransfer` stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileStreamHeader {
    pub transfer_id: String,
    pub entry_index: u32,
    pub total_entries: u32,
    pub rel_path: String,
    pub size: u64,
    pub is_dir: bool,
}

/// Integrity trailer sent after the raw bytes of a file entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileStreamFooter {
    pub sha256: [u8; 32],
}

/// Receiver acknowledgement sent after verifying a file entry or full batch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileStreamAck {
    pub ok: bool,
    pub error: Option<String>,
}
