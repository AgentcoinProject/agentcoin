/// Write-Ahead Log (WAL) for the Mempool.
///
/// Logs every submitted transaction to a file so that pending transactions
/// survive node restarts. On startup, the WAL is replayed to restore the
/// mempool state, then truncated to prevent double-processing.
///
/// Format: length-prefixed bincode-encoded L2Transaction records:
///   [8-byte LE record length][bincode-encoded L2Transaction bytes]
use crypto_primitives::L2Transaction;
use std::{
    fs::{File, OpenOptions},
    io::Write,
    sync::Mutex,
};

pub struct MempoolWal {
    file: Mutex<File>,
    path: String,
}

impl MempoolWal {
    /// Open (or create) a WAL file at the given path.
    pub fn open(path: &str) -> Result<Self, String> {
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .read(true)
            .open(path)
            .map_err(|e| format!("Failed to open mempool WAL: {}", e))?;
        Ok(Self {
            file: Mutex::new(file),
            path: path.to_string(),
        })
    }

    /// Append a transaction to the WAL.
    pub fn append(&self, tx: &L2Transaction) {
        let encoded = match bincode::serialize(tx) {
            Ok(e) => e,
            Err(e) => {
                log::error!("Failed to serialize tx for WAL: {}", e);
                return;
            }
        };
        let mut file = self.file.lock().unwrap();
        let len = encoded.len() as u64;
        if let Err(e) = file.write_all(&len.to_le_bytes()) {
            log::error!("Failed to write to mempool WAL: {}", e);
            return;
        }
        if let Err(e) = file.write_all(&encoded) {
            log::error!("Failed to write to mempool WAL: {}", e);
            return;
        }
        if let Err(e) = file.flush() {
            log::error!("Failed to flush mempool WAL: {}", e);
        }
    }

    /// Replay all transactions from the WAL, clearing it afterward.
    /// Returns the list of recovered transactions.
    pub fn replay_and_clear(&self) -> Vec<L2Transaction> {
        // Read the entire file once, then truncate.
        let data = match std::fs::read(&self.path) {
            Ok(d) => d,
            Err(_) => return Vec::new(),
        };

        // Truncate the file immediately to prevent double-processing on crash.
        if let Err(e) = std::fs::write(&self.path, b"") {
            log::error!("Failed to clear mempool WAL: {}", e);
        }

        if data.is_empty() {
            return Vec::new();
        }

        let mut txs = Vec::new();
        let mut offset = 0;
        while offset + 8 <= data.len() {
            let len_bytes: [u8; 8] = match data[offset..offset + 8].try_into() {
                Ok(b) => b,
                Err(_) => break,
            };
            let len = u64::from_le_bytes(len_bytes) as usize;
            offset += 8;
            if offset + len > data.len() {
                break;
            }
            if let Ok(tx) =
                bincode::deserialize::<L2Transaction>(&data[offset..offset + len])
            {
                txs.push(tx);
            }
            offset += len;
        }

        txs
    }
}
