/// PQC Public Key Registry.
///
/// Deduplicates the 1,952-byte ML-DSA-65 public keys by storing them
/// once per address. When a block containing PQC transactions is accepted,
/// each sender's public key is registered. Subsequent blocks from the same
/// sender can omit the key (the registry is checked on write).
///
/// Uses a separate RocksDB database (column 0 = PQC key registry).
use std::{path::Path, sync::Arc};

use crypto_primitives::AddressType;
use kvdb_rocksdb::{Database, DatabaseConfig};

pub struct PqcKeyRegistry {
    db: Arc<Database>,
}

impl PqcKeyRegistry {
    /// Open (or create) the PQC key registry database at the given path.
    pub fn open(base_path: &Path) -> Result<Self, String> {
        let registry_path = base_path.join("pqc_registry");
        let config = DatabaseConfig::with_columns(1);
        let db = Database::open(
            &config,
            registry_path.to_str().unwrap(),
        )
        .map_err(|e| format!("Failed to open PQC registry: {}", e))?;
        Ok(Self { db: Arc::new(db) })
    }

    /// Register a PQC public key for an address.
    /// Returns true if the key was newly inserted, false if already known.
    pub fn register(&self, address: &[u8; 32], public_key: &[u8]) -> bool {
        if self.lookup(address).is_some() {
            return false;
        }
        let mut tx = self.db.transaction();
        tx.put(0, address, public_key);
        if let Err(e) = self.db.write(tx) {
            log::error!("Failed to register PQC key: {}", e);
            false
        } else {
            true
        }
    }

    /// Look up a registered PQC public key for an address.
    pub fn lookup(&self, address: &[u8; 32]) -> Option<Vec<u8>> {
        match self.db.get(0, address) {
            Ok(Some(bytes)) => Some(bytes.to_vec()),
            _ => None,
        }
    }

    /// Register all PQC senders from a list of transactions.
    /// Only processes transactions with `address_type == Mldsa65`.
    pub fn register_tx_batch(&self, txs: &[crypto_primitives::L2Transaction]) -> usize {
        let mut count = 0;
        for tx in txs {
            if tx.address_type == AddressType::Mldsa65 && !tx.pqc_public_key.is_empty() {
                if self.register(&tx.sender.0, &tx.pqc_public_key) {
                    count += 1;
                }
            }
        }
        count
    }

}
