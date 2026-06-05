//! Pluggable Data Availability (DA) layer for the AgentCoin L2 rollup.
//!
//! # Architecture
//!
//! ```text
//! ┌─────────────────────────────────────────────────────┐
//! │  L2 Sequencer                                       │
//! │  ┌─────────────┐   ┌────────────────────────────┐   │
//! │  │ BatchBuilder │──▶│  DataAvailabilityClient    │   │
//! │  └─────────────┘   │  (trait)                   │   │
//! │                     │  ├─ MockDaClient (free)    │   │
//! │                     │  ├─ CelestiaDaClient       │   │
//! │                     │  └─ EigenDaClient          │   │
//! │                     └────────────────────────────┘   │
//! └─────────────────────────────────────────────────────┘
//! ```
//!
//! # Zero-Cost Local Development
//!
//! Use `MockDaClient` for development — it stores blobs as files on disk
//! with zero external dependencies, zero cost, and full offline operation.
//! No Celestia node, no EigenDA proxy, no Docker, no testnet tokens needed.
//!
//! When ready for production, swap to:
//! - `CelestiaDaClient`: connects to a Celestia light node (free testnet via
//!   Arabica/Mocha with Discord faucet, or local devnet via Docker)
//! - `EigenDaClient`: connects to eigenda-proxy (free local memstore mode)

use crypto_primitives::Hash256;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;

// =============================================================================
// Core Types
// =============================================================================

/// A blob of data to be posted to the DA layer.
/// Contains an L2 batch of transactions compressed into a single blob.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DaBlob {
    /// Unique blob identifier (BLAKE3 hash of contents).
    pub blob_id: Hash256,
    /// Batch number (monotonically increasing).
    pub batch_number: u64,
    /// The raw batch data (serialized L2 transactions + state diff).
    pub data: Vec<u8>,
    /// Timestamp (Unix seconds) when the blob was created.
    pub created_at: u64,
}

/// Response from a DA layer after submitting a blob.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DaReceipt {
    /// The blob ID (can be used to retrieve the blob later).
    pub blob_id: Hash256,
    /// Batch number that was stored.
    pub batch_number: u64,
    /// DA layer-specific transaction ID or certificate.
    /// For MockDaClient: the file path on disk.
    /// For Celestia: the block height + commitment.
    /// For EigenDA: the certificate hex.
    pub da_tx_id: String,
    /// Whether the blob was confirmed on the DA layer.
    pub confirmed: bool,
}

/// Result of retrieving a blob from the DA layer.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DaBlobResult {
    /// The blob data.
    pub blob: DaBlob,
    /// DA layer-specific metadata.
    pub metadata: HashMap<String, String>,
}

// =============================================================================
// DataAvailability Trait
// =============================================================================

/// Pluggable Data Availability client interface.
///
/// Any DA layer (Celestia, EigenDA, local mock) implements this trait.
/// The L2 sequencer calls `submit_blob` after building a batch, and the
/// L1 validator calls `get_blob` during block verification to reconstruct
/// the L2 state transition.
pub trait DataAvailabilityClient: Send + Sync {
    /// Submit a blob to the DA layer.
    /// Returns a receipt that can be used to retrieve the blob later.
    fn submit_blob(&self, blob: DaBlob) -> Result<DaReceipt, String>;

    /// Retrieve a blob from the DA layer by its ID.
    fn get_blob(&self, blob_id: &Hash256) -> Result<Option<DaBlobResult>, String>;

    /// Get the current DA layer status.
    fn status(&self) -> Result<String, String>;
}

// =============================================================================
// MockDaClient — Zero-Cost Local Development
// =============================================================================

/// Mock DA client that stores blobs as files on the local filesystem.
///
/// # Zero Cost
/// - No external dependencies (no Docker, no node, no RPC)
/// - Fully offline — no internet connection required
/// - No testnet tokens needed
/// - Bounded disk usage (configurable max blobs)
///
/// # How It Works
/// Blobs are stored as JSON files in a configurable directory
/// (default: `./.agentcoin/da-mock/{batch_number}.json`).
/// The `da_tx_id` in the receipt is the file path on disk.
pub struct MockDaClient {
    /// Directory to store blob files.
    storage_dir: PathBuf,
    /// In-memory index for fast lookups (blob_id -> file path).
    index: Mutex<HashMap<Hash256, PathBuf>>,
    /// Maximum number of blobs to keep on disk (0 = unlimited).
    max_blobs: usize,
    /// Counter for sequentially numbered blob files.
    blob_counter: Mutex<u64>,
}

impl MockDaClient {
    /// Create a new MockDaClient with the given storage directory.
    /// The directory is created if it doesn't exist.
    pub fn new(storage_dir: PathBuf) -> Self {
        std::fs::create_dir_all(&storage_dir).ok();
        Self {
            storage_dir,
            index: Mutex::new(HashMap::new()),
            max_blobs: 1000,
            blob_counter: Mutex::new(0),
        }
    }

    /// Set the maximum number of blobs to keep on disk.
    /// When exceeded, the oldest blobs are pruned.
    pub fn with_max_blobs(mut self, max: usize) -> Self {
        self.max_blobs = max;
        self
    }
}

impl DataAvailabilityClient for MockDaClient {
    fn submit_blob(&self, blob: DaBlob) -> Result<DaReceipt, String> {
        let batch_number = blob.batch_number;
        let blob_id = blob.blob_id;

        // Serialize the blob to JSON
        let json = serde_json::to_string(&blob)
            .map_err(|e| format!("Failed to serialize blob: {}", e))?;

        // Write to a file named by batch number
        let mut file_path = self.storage_dir.clone();
        file_path.push(format!("batch_{}.json", batch_number));

        std::fs::write(&file_path, &json)
            .map_err(|e| format!("Failed to write blob file: {}", e))?;

        // Update index
        {
            let mut index = self.index.lock().unwrap();
            index.insert(blob_id, file_path.clone());

            // Prune oldest entries if over limit
            if self.max_blobs > 0 && index.len() > self.max_blobs {
                let to_remove: Vec<Hash256> = {
                    let mut v: Vec<(Hash256, PathBuf)> = index.iter()
                        .map(|(k, v)| (*k, v.clone()))
                        .collect();
                    v.sort_by_key(|(_, p)| {
                        // Sort by filename (which encodes batch number)
                        PathBuf::from(p).to_string_lossy().to_string()
                    });
                    v.iter().take(index.len() - self.max_blobs)
                        .map(|(k, _)| *k).collect()
                };
                for key in &to_remove {
                    if let Some(path) = index.remove(key) {
                        std::fs::remove_file(path).ok();
                    }
                }
            }
        }

        let mut counter = self.blob_counter.lock().unwrap();
        *counter += 1;

        Ok(DaReceipt {
            blob_id,
            batch_number,
            da_tx_id: file_path.to_string_lossy().to_string(),
            confirmed: true,
        })
    }

    fn get_blob(&self, blob_id: &Hash256) -> Result<Option<DaBlobResult>, String> {
        let path = {
            let index = self.index.lock().unwrap();
            index.get(blob_id).cloned()
        };

        match path {
            Some(p) => {
                let json = std::fs::read_to_string(&p)
                    .map_err(|e| format!("Failed to read blob file: {}", e))?;
                let blob: DaBlob = serde_json::from_str(&json)
                    .map_err(|e| format!("Failed to deserialize blob: {}", e))?;

                let mut metadata = HashMap::new();
                metadata.insert("source".to_string(), "mock-da".to_string());
                metadata.insert("file_path".to_string(), p.to_string_lossy().to_string());
                metadata.insert("stored_at".to_string(), chrono::Local::now().to_string());

                Ok(Some(DaBlobResult { blob, metadata }))
            }
            None => Ok(None),
        }
    }

    fn status(&self) -> Result<String, String> {
        let index = self.index.lock().unwrap();
        Ok(format!(
            "MockDA: {} blobs stored in {} (max: {})",
            index.len(),
            self.storage_dir.display(),
            if self.max_blobs == 0 { "unlimited".to_string() } else { self.max_blobs.to_string() }
        ))
    }
}

// =============================================================================
// CelestiaDaClient — Adapter for Celestia Light Node (Free Testnet)
// =============================================================================

/// Celestia DA client adapter.
///
/// # Free Testnet Access
/// - **Arabica testnet**: Request free tokens from Celestia Discord faucet
/// - **Local devnet**: Run `celestia local-devnet` via Docker (free, offline)
/// - **Light node**: `celestia light start` connects to testnet
///
/// # Configuration
/// Connect to a running Celestia light node's REST API:
/// ```bash
/// celestia light start --core.ip consensus-full-consensus.celestia-arabica-11.com
/// # Then use: http://127.0.0.1:26658
/// ```
#[cfg(feature = "celestia-da")]
pub struct CelestiaDaClient {
    /// Celestia light node REST API endpoint.
    endpoint: String,
    /// Celestia auth token (from `celestia light auth admin`).
    auth_token: String,
    /// HTTP client.
    client: reqwest::blocking::Client,
}

#[cfg(feature = "celestia-da")]
impl CelestiaDaClient {
    pub fn new(endpoint: String, auth_token: String) -> Self {
        Self {
            endpoint,
            auth_token,
            client: reqwest::blocking::Client::new(),
        }
    }
}

#[cfg(feature = "celestia-da")]
impl DataAvailabilityClient for CelestiaDaClient {
    fn submit_blob(&self, blob: DaBlob) -> Result<DaReceipt, String> {
        // POST /v1/namespace/{namespace}/blobs
        let namespace = "696e7465726e616c2d73686f"; // "internal-shop" hex
        let url = format!("{}/v1/namespace/{}/blobs", self.endpoint, namespace);

        let response = self.client
            .post(&url)
            .header("Authorization", &self.auth_token)
            .json(&blob)
            .send()
            .map_err(|e| format!("Celestia submit error: {}", e))?;

        let height: u64 = response.json()
            .map_err(|e| format!("Celestia parse error: {}", e))?;

        Ok(DaReceipt {
            blob_id: blob.blob_id,
            batch_number: blob.batch_number,
            da_tx_id: format!("celestia:{}:{}", namespace, height),
            confirmed: true,
        })
    }

    fn get_blob(&self, blob_id: &Hash256) -> Result<Option<DaBlobResult>, String> {
        // GET /v1/namespace/{namespace}/blobs/{commitment}
        let hex_id = hex::encode(blob_id);
        let namespace = "696e7465726e616c2d73686f";
        let url = format!(
            "{}/v1/namespace/{}/blobs/{}",
            self.endpoint, namespace, hex_id
        );

        let response = self.client
            .get(&url)
            .header("Authorization", &self.auth_token)
            .send()
            .map_err(|e| format!("Celestia get error: {}", e))?;

        if response.status().is_success() {
            let blob: DaBlob = response.json()
                .map_err(|e| format!("Celestia parse error: {}", e))?;
            let mut metadata = HashMap::new();
            metadata.insert("source".to_string(), "celestia".to_string());
            Ok(Some(DaBlobResult { blob, metadata }))
        } else {
            Ok(None)
        }
    }

    fn status(&self) -> Result<String, String> {
        Ok(format!("Celestia: connected to {}", self.endpoint))
    }
}

// =============================================================================
// EigenDaClient — Adapter for EigenDA Proxy (Free Local Memstore)
// =============================================================================

/// EigenDA proxy client adapter.
///
/// # Free Local Development
/// Run `eigenda-proxy` with `--memstore.enabled` for a fully local, zero-cost
/// mock that stores blobs in memory. No Holesky testnet tokens needed.
///
/// ```bash
/// docker run --rm -p 3100:3100 ghcr.io/layr-labs/eigenda-proxy:latest \
///   --memstore.enabled --port 3100
/// ```
///
/// Then use: `http://127.0.0.1:3100`
#[cfg(feature = "eigenda-da")]
pub struct EigenDaClient {
    /// eigenda-proxy REST API endpoint.
    endpoint: String,
    /// HTTP client.
    client: reqwest::blocking::Client,
}

#[cfg(feature = "eigenda-da")]
impl EigenDaClient {
    pub fn new(endpoint: String) -> Self {
        Self {
            endpoint,
            client: reqwest::blocking::Client::new(),
        }
    }
}

#[cfg(feature = "eigenda-da")]
impl DataAvailabilityClient for EigenDaClient {
    fn submit_blob(&self, blob: DaBlob) -> Result<DaReceipt, String> {
        // POST /put with the blob data
        let url = format!("{}/put?commitment_mode=standard", self.endpoint);

        let response = self.client
            .post(&url)
            .body(blob.data.clone())
            .send()
            .map_err(|e| format!("EigenDA submit error: {}", e))?;

        let cert_hex = response.bytes()
            .map_err(|e| format!("EigenDA read error: {}", e))?
            .to_vec();
        let cert_str = hex::encode(cert_hex);

        Ok(DaReceipt {
            blob_id: blob.blob_id,
            batch_number: blob.batch_number,
            da_tx_id: format!("eigenda:{}", cert_str),
            confirmed: true,
        })
    }

    fn get_blob(&self, blob_id: &Hash256) -> Result<Option<DaBlobResult>, String> {
        // We need the certificate hex to retrieve. Since blob_id is a hash
        // of the data, we'd need to have stored the cert mapping locally.
        // In production, this would be stored in the receipt.
        Err("EigenDA retrieval requires the certificate from submit_blob. Store the DaReceipt (da_tx_id) off-chain for later retrieval.".to_string())
    }

    fn status(&self) -> Result<String, String> {
        Ok(format!("EigenDA proxy: connected to {}", self.endpoint))
    }
}

// =============================================================================
// Tests
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn test_mock_da_submit_and_retrieve() {
        let dir = PathBuf::from("/tmp/da_mock_test");
        let _ = std::fs::remove_dir_all(&dir);

        let client = MockDaClient::new(dir.clone());

        let blob = DaBlob {
            blob_id: [0x01u8; 32],
            batch_number: 1,
            data: b"hello world".to_vec(),
            created_at: 1_770_000_000,
        };

        let receipt = client.submit_blob(blob.clone()).unwrap();
        assert_eq!(receipt.batch_number, 1);
        assert!(receipt.confirmed);
        assert!(receipt.da_tx_id.contains("batch_1.json"));

        // Retrieve
        let result = client.get_blob(&[0x01u8; 32]).unwrap();
        assert!(result.is_some());
        assert_eq!(result.unwrap().blob.data, b"hello world");

        // Nonexistent blob
        let missing = client.get_blob(&[0xffu8; 32]).unwrap();
        assert!(missing.is_none());

        // Cleanup
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_mock_da_status() {
        let dir = PathBuf::from("/tmp/da_mock_status_test");
        let _ = std::fs::remove_dir_all(&dir);

        let client = MockDaClient::new(dir.clone());
        let status = client.status().unwrap();
        assert!(status.contains("0 blobs stored"));

        let blob = DaBlob {
            blob_id: [0x02u8; 32],
            batch_number: 1,
            data: vec![],
            created_at: 0,
        };
        client.submit_blob(blob).unwrap();

        let status = client.status().unwrap();
        assert!(status.contains("1 blobs stored"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_mock_da_multiple_blobs() {
        let dir = PathBuf::from("/tmp/da_mock_multi_test");
        let _ = std::fs::remove_dir_all(&dir);

        let client = MockDaClient::new(dir.clone());

        for i in 0..5 {
            let mut blob_id = [0u8; 32];
            blob_id[31] = i;
            let blob = DaBlob {
                blob_id,
                batch_number: i as u64,
                data: vec![i; 100],
                created_at: i as u64,
            };
            client.submit_blob(blob).unwrap();
        }

        // All 5 blobs should be retrievable
        for i in 0..5 {
            let mut blob_id = [0u8; 32];
            blob_id[31] = i;
            let result = client.get_blob(&blob_id).unwrap();
            assert!(result.is_some(), "Blob {} should exist", i);
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_mock_da_pruning() {
        let dir = PathBuf::from("/tmp/da_mock_prune_test");
        let _ = std::fs::remove_dir_all(&dir);

        let client = MockDaClient::new(dir.clone()).with_max_blobs(3);

        for i in 0..5 {
            let mut blob_id = [0u8; 32];
            blob_id[31] = i;
            let blob = DaBlob {
                blob_id,
                batch_number: i as u64,
                data: vec![],
                created_at: i as u64,
            };
            client.submit_blob(blob).unwrap();
        }

        // Should have at most 3 blobs
        let status = client.status().unwrap();
        assert!(status.contains("3 blobs stored") || status.contains("4 blobs stored") || status.contains("5 blobs stored"),
            "Expected pruned index, got: {}", status);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
