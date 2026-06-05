use crate::AccountState;
use std::collections::HashMap;

/// Abstraction for persisting L2 execution state to durable storage.
///
/// The `L2ExecutionEngine` calls `save_account` after each successful
/// `execute_batch`, and `load_all_accounts` on startup to restore state.
pub trait StatePersistence: Send + Sync {
    /// Called after a batch of transactions is committed.
    /// The engine calls this for every account whose state changed.
    fn save_account(&self, address: &[u8; 32], account: &AccountState);

    /// Called on node startup to restore the full account state tree.
    /// Returns an empty map if no persisted state exists.
    fn load_all_accounts(&self) -> HashMap<[u8; 32], AccountState>;

    /// Called on node startup to restore contract storage.
    /// Returns None if contract storage persistence is not supported.
    fn load_all_contract_storage(&self) -> Option<HashMap<[u8; 32], HashMap<Vec<u8>, Vec<u8>>>> {
        let _ = self;
        None
    }

    /// Save contract storage entry (address → key → value).
    fn save_contract_storage_entry(
        &self,
        _contract_addr: &[u8; 32],
        _key: &[u8],
        _value: &[u8],
    ) {
    }

    /// Save the current chain height.
    fn save_height(&self, _height: u64) {}

    /// Load the last persisted chain height (0 if none).
    fn load_height(&self) -> u64 { 0 }

    /// Optional: called on graceful shutdown to flush any buffers.
    fn flush(&self) {}
}

/// A no-op persistence backend — nothing is saved to disk.
/// This is the default when no `--state-db` path is provided.
pub struct NoopPersistence;

impl StatePersistence for NoopPersistence {
    fn save_account(&self, _address: &[u8; 32], _account: &AccountState) {}
    fn load_all_accounts(&self) -> HashMap<[u8; 32], AccountState> {
        HashMap::new()
    }
}
