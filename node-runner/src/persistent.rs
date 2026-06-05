use std::{
    collections::HashMap,
    path::Path,
    sync::{Arc, Mutex},
};

use kvdb_rocksdb::{Database, DatabaseConfig};
use l2_execution::{persistent::StatePersistence, AccountState};

/// A RocksDB-backed state persistence backend.
///
/// Stores accounts in column 0, contract storage in column 1,
/// and metadata (chain height) in column 2.
///
/// Since kvdb-rocksdb doesn't support iteration, we maintain
/// sidecar key-list files for both account keys and contract
/// addresses to enable full state restoration on restart.
pub struct RocksDbPersistence {
    db: Arc<Database>,
    /// Sidecar file listing all known account keys (hex-encoded, one per line).
    key_list_path: String,
    /// In-memory cache of all known account keys (loaded on startup).
    known_keys: Mutex<Vec<[u8; 32]>>,
    /// Sidecar file listing all known contract addresses.
    contract_key_list_path: String,
    /// In-memory cache of known contract addresses.
    contract_keys: Mutex<Vec<[u8; 32]>>,
}

impl RocksDbPersistence {
    /// Open (or create) a RocksDB database at the given path.
    pub fn open(path: &Path) -> Result<Self, String> {
        let config = DatabaseConfig::with_columns(3);
        let db = Database::open(&config, path.to_str().unwrap())
            .map_err(|e| format!("Failed to open state DB: {}", e))?;

        let key_list_path = path.join("key_list");
        let key_list_path = key_list_path.to_string_lossy().to_string();
        let contract_key_list_path = path.join("contract_key_list");
        let contract_key_list_path = contract_key_list_path.to_string_lossy().to_string();

        // Load known account keys from the key-list file.
        let known_keys = Self::load_hex_key_list(&key_list_path);
        // Load known contract addresses.
        let contract_keys = Self::load_hex_key_list(&contract_key_list_path);

        Ok(Self {
            db: Arc::new(db),
            key_list_path,
            known_keys: Mutex::new(known_keys),
            contract_key_list_path,
            contract_keys: Mutex::new(contract_keys),
        })
    }

    /// Parse a hex key list file (one hex-encoded 32-byte key per line).
    fn load_hex_key_list(path: &str) -> Vec<[u8; 32]> {
        match std::fs::read_to_string(path) {
            Ok(content) => content
                .lines()
                .filter_map(|line| {
                    let hex = line.trim();
                    if hex.is_empty() {
                        return None;
                    }
                    let bytes = hex::decode(hex).ok()?;
                    let mut arr = [0u8; 32];
                    if bytes.len() != 32 {
                        return None;
                    }
                    arr.copy_from_slice(&bytes);
                    Some(arr)
                })
                .collect(),
            Err(_) => Vec::new(),
        }
    }

    /// Append a hex-encoded 32-byte key to the given key list file (append-only).
    fn append_to_key_list(key_list_path: &str, key: &[u8; 32], cache: &Mutex<Vec<[u8; 32]>>) {
        let mut keys = cache.lock().unwrap();
        if keys.contains(key) {
            return;
        }
        keys.push(*key);
        let line = format!("{}\n", hex::encode(key));
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(key_list_path)
        {
            let _ = f.write_all(line.as_bytes());
            let _ = f.flush();
        }
    }

    /// Append a key to the account key-list file.
    fn append_key(&self, address: &[u8; 32]) {
        Self::append_to_key_list(&self.key_list_path, address, &self.known_keys)
    }

    /// Append a contract address to the contract key-list file.
    fn append_contract_key(&self, address: &[u8; 32]) {
        Self::append_to_key_list(&self.contract_key_list_path, address, &self.contract_keys)
    }

    /// Synchronise only the dirty (modified) accounts to the DB.
    /// Called after each successful block execution.
    pub fn sync_dirty_accounts(
        &self,
        state_db: &HashMap<[u8; 32], AccountState>,
        dirty: &std::collections::HashSet<[u8; 32]>,
    ) {
        let mut tx = self.db.transaction();
        for addr in dirty {
            if let Some(acct) = state_db.get(addr) {
                let value = bincode::serialize(acct)
                    .expect("FATAL: bincode serialization of AccountState failed");
                tx.put(0, addr, &value);
                self.append_key(addr);
            }
        }
        if !dirty.is_empty() {
            if let Err(e) = self.db.write(tx) {
                log::error!("Failed to persist state batch: {}", e);
            }
        }
    }

    /// Synchronise only the dirty (modified) contracts' storage to the DB.
    ///
    /// Uses a **blob-per-contract** model: the entire `HashMap<Vec<u8>, Vec<u8>>`
    /// for each dirty contract is bincode-serialized into a single blob stored
    /// at key = contract_address in column 1. This enables full restoration on
    /// restart via the contract key-list file.
    ///
    /// Tradeoff: the entire contract storage is rewritten every block. For the
    /// small native contracts (SimpleStorage, BasicToken, TimeLock, L1Bridge)
    /// this is negligible. In production with large contracts, switch to
    /// per-entry writes + a separate storage-key index for incremental sync.
    pub fn sync_dirty_contracts(
        &self,
        contract_storage: &HashMap<[u8; 32], HashMap<Vec<u8>, Vec<u8>>>,
        dirty: &std::collections::HashSet<[u8; 32]>,
    ) {
        let mut tx = self.db.transaction();
        for addr in dirty {
            if let Some(store) = contract_storage.get(addr) {
                self.append_contract_key(addr);
                // Serialize the entire contract storage HashMap as a single blob
                let blob = bincode::serialize(store)
                    .unwrap_or_else(|e| {
                        log::error!("Failed to serialize contract storage for {:?}: {}", addr, e);
                        Vec::new()
                    });
                if !blob.is_empty() {
                    tx.put(1, addr.as_slice(), &blob);
                }
            }
        }
        if !dirty.is_empty() {
            if let Err(e) = self.db.write(tx) {
                log::error!("Failed to persist contract storage batch: {}", e);
            }
        }
    }

    /// Persist the current chain height.
    pub fn sync_height(&self, height: u64) {
        let mut tx = self.db.transaction();
        tx.put(2, b"height", &height.to_le_bytes());
        if let Err(e) = self.db.write(tx) {
            log::error!("Failed to persist chain height: {}", e);
        }
    }
}

impl StatePersistence for RocksDbPersistence {
    fn save_account(&self, address: &[u8; 32], account: &AccountState) {
        let value = bincode::serialize(account)
            .expect("FATAL: bincode serialization of AccountState failed — this should never happen");
        let mut tx = self.db.transaction();
        tx.put(0, address, &value);
        if let Err(e) = self.db.write(tx) {
            log::error!("Failed to persist account state: {}", e);
        }
        self.append_key(address);
    }

    fn load_all_accounts(&self) -> HashMap<[u8; 32], AccountState> {
        let mut accounts = HashMap::new();
        let keys = self.known_keys.lock().unwrap();
        for addr in keys.iter() {
            match self.db.get(0, addr) {
                Ok(Some(bytes)) => {
                    if let Ok(acct) = bincode::deserialize::<AccountState>(&bytes) {
                        accounts.insert(*addr, acct);
                    }
                }
                _ => {}
            }
        }
        accounts
    }

    fn load_all_contract_storage(
        &self,
    ) -> Option<HashMap<[u8; 32], HashMap<Vec<u8>, Vec<u8>>>> {
        let contract_addrs = self.contract_keys.lock().unwrap();
        if contract_addrs.is_empty() {
            return None;
        }
        let mut result = HashMap::new();
        for addr in contract_addrs.iter() {
            match self.db.get(1, addr.as_slice()) {
                Ok(Some(bytes)) => {
                    match bincode::deserialize::<HashMap<Vec<u8>, Vec<u8>>>(&bytes) {
                        Ok(store) => {
                            result.insert(*addr, store);
                        }
                        Err(e) => {
                            log::error!(
                                "Failed to deserialize contract storage for {:?}: {}",
                                addr, e
                            );
                        }
                    }
                }
                Ok(None) => {
                    log::warn!(
                        "Contract key list references {:?} but no data found in DB",
                        addr
                    );
                }
                Err(e) => {
                    log::error!("Failed to read contract storage for {:?}: {}", addr, e);
                }
            }
        }
        if result.is_empty() {
            None
        } else {
            Some(result)
        }
    }

    fn load_height(&self) -> u64 {
        match self.db.get(2, b"height") {
            Ok(Some(bytes)) => {
                let arr: [u8; 8] = match bytes.as_slice().try_into() {
                    Ok(a) => a,
                    Err(_) => return 0,
                };
                u64::from_le_bytes(arr)
            }
            _ => 0,
        }
    }

    fn flush(&self) {
        if let Err(e) = self.db.flush() {
            log::error!("Failed to flush state DB: {}", e);
        }
    }
}
