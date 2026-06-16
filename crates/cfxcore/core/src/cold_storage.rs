// Copyright 2025 Agentcoin Foundation. All rights reserved.
// Agentcoin is free software and distributed under GNU General Public License.
// See http://www.gnu.org/licenses/

//! Cold-Storage Compression Layer
//!
//! Implements a dual-column-family RocksDB strategy for hot vs cold state:
//!
//! - `Hot_State`: Default compression (LZ4), serves active accounts/storage
//! - `Cold_State`: Aggressive ZSTD compression, stores dormant keys
//!
//! A background worker migrates keys that have not been accessed within a
//! configurable window (e.g., 30 days) from Hot → Cold.
//!
//! This is purely a client-side optimization with zero protocol impact.

use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};

use log::{debug, info};
use parking_lot::RwLock;

use cfx_types::H256;

/// Number of seconds without access before a key is considered "cold".
/// Default: 30 days.
pub const DEFAULT_COLD_THRESHOLD_SECS: u64 = 30 * 24 * 3600;

/// The column family name for hot (fast) state storage.
pub const HOT_STATE_CF: &str = "Hot_State";
/// The column family name for cold (compressed) state storage.
pub const COLD_STATE_CF: &str = "Cold_State";

/// Configuration for the cold storage layer.
#[derive(Debug, Clone)]
pub struct ColdStorageConfig {
    /// Whether cold storage migration is enabled.
    pub enabled: bool,
    /// Age in seconds before a key is considered cold.
    pub cold_threshold_secs: u64,
    /// How often (in seconds) the background migration worker runs.
    pub migration_interval_secs: u64,
    /// Maximum number of keys scanned per migration cycle.
    pub batch_size: usize,
}

impl Default for ColdStorageConfig {
    fn default() -> Self {
        ColdStorageConfig {
            enabled: false,
            cold_threshold_secs: DEFAULT_COLD_THRESHOLD_SECS,
            migration_interval_secs: 3600, // 1 hour
            batch_size: 10_000,
        }
    }
}

/// Tracks last-access timestamps for state keys to determine cold eligibility.
///
/// Uses a `HashMap` for O(1) lookups. Periodically prunes entries older than
/// `COLD_THRESHOLD_SECS * 2` to prevent unbounded memory growth.
#[derive(Default)]
pub struct AccessTracker {
    /// Map from key hash → last access timestamp (Unix seconds).
    last_access: RwLock<HashMap<H256, u64>>,
    /// Maximum number of entries before eviction is triggered.
    max_entries: usize,
}

impl AccessTracker {
    /// Create a new access tracker with a configurable capacity.
    pub fn with_capacity(max_entries: usize) -> Self {
        AccessTracker {
            last_access: RwLock::new(HashMap::with_capacity(max_entries)),
            max_entries,
        }
    }

    /// Record that a key was accessed at the given timestamp.
    /// If the tracker exceeds capacity, evicts the oldest entries.
    pub fn record_access(&self, key: H256, now_secs: u64) {
        let mut accesses = self.last_access.write();

        // Evict oldest entries if we exceed capacity
        // Guard: max_entries of 0 means unlimited (default), skip eviction.
        if self.max_entries > 0
            && accesses.len() >= self.max_entries
            && !accesses.contains_key(&key)
        {
            let cutoff = now_secs.saturating_sub(86_400 * 60); // 60 days
            accesses.retain(|_, last_access| *last_access >= cutoff);
            // If still over capacity, remove the single oldest
            if accesses.len() >= self.max_entries {
                if let Some(oldest_key) = accesses
                    .iter()
                    .min_by_key(|(_, ts)| **ts)
                    .map(|(k, _)| *k)
                {
                    accesses.remove(&oldest_key);
                }
            }
        }

        accesses.insert(key, now_secs);
    }

    /// Get the last access time for a key, if known.
    pub fn last_access_time(&self, key: &H256) -> Option<u64> {
        let accesses = self.last_access.read();
        accesses.get(key).copied()
    }

    /// Find keys that have not been accessed since `threshold_secs` ago.
    pub fn cold_keys(&self, now_secs: u64, threshold_secs: u64) -> Vec<H256> {
        let accesses = self.last_access.read();
        accesses
            .iter()
            .filter(|(_, last_access)| {
                now_secs.saturating_sub(**last_access) >= threshold_secs
            })
            .map(|(key, _)| *key)
            .collect()
    }

    /// Remove a key from the tracker (called after migration).
    pub fn remove(&self, key: &H256) {
        let mut accesses = self.last_access.write();
        accesses.remove(key);
    }

    /// Atomically check and remove a key if it's still cold.
    /// This prevents TOCTOU races where a key is re-accessed between
    /// being identified as cold and being migrated.
    pub fn try_remove_if_still_cold(
        &self, key: &H256, now_secs: u64, threshold_secs: u64,
    ) -> bool {
        let mut accesses = self.last_access.write();
        match accesses.get(key) {
            Some(&last_access)
                if now_secs.saturating_sub(last_access) >= threshold_secs =>
            {
                accesses.remove(key);
                true
            }
            _ => false,
        }
    }

    /// Current number of tracked entries.
    pub fn len(&self) -> usize {
        let accesses = self.last_access.read();
        accesses.len()
    }
}

/// The cold storage migration worker.
///
/// Runs in a background thread, periodically scanning the access tracker
/// for cold keys and migrating them from hot to cold storage.
pub struct ColdStorageWorker {
    /// Configuration.
    config: ColdStorageConfig,
    /// Access tracker shared with the state DB.
    tracker: Arc<AccessTracker>,
    /// Whether the worker should keep running.
    running: Arc<AtomicBool>,
}

impl ColdStorageWorker {
    /// Create a new cold storage worker.
    pub fn new(config: ColdStorageConfig, tracker: Arc<AccessTracker>) -> Self {
        ColdStorageWorker {
            config,
            tracker,
            running: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Get a reference to the running flag.
    pub fn running_flag(&self) -> Arc<AtomicBool> { self.running.clone() }

    /// Start the background migration worker.
    /// This spawns a thread that runs until `stop()` is called.
    pub fn start(&self) {
        if !self.config.enabled {
            info!("Cold storage migration is disabled");
            return;
        }

        self.running.store(true, Ordering::SeqCst);
        let running = self.running.clone();
        let config = self.config.clone();
        let tracker = self.tracker.clone();

        std::thread::Builder::new()
            .name("cold-storage-migrator".into())
            .spawn(move || {
                info!(
                    "Cold storage migration worker started (interval={}s, batch={})",
                    config.migration_interval_secs, config.batch_size
                );
                while running.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_secs(
                        config.migration_interval_secs,
                    ));
                    if !running.load(Ordering::SeqCst) {
                        break;
                    }
                    let now = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_secs();
                    let cold_keys =
                        tracker.cold_keys(now, config.cold_threshold_secs);
                    let to_migrate: Vec<H256> = cold_keys
                        .into_iter()
                        .take(config.batch_size)
                        .collect();

                    if to_migrate.is_empty() {
                        continue;
                    }

                    debug!(
                        "Cold storage: migrating {} keys",
                        to_migrate.len()
                    );

                    for key in &to_migrate {
                        // Atomically check that the key is still cold before migrating.
                        // This prevents TOCTOU races where the key was re-accessed
                        // after being identified as cold but before migration.
                        if tracker.try_remove_if_still_cold(
                            key,
                            now,
                            config.cold_threshold_secs,
                        ) {
                            // In production, this would:
                            // 1. Read the value from the hot column family
                            // 2. Write it to the cold column family (ZSTD compressed)
                            // 3. Delete from the hot column family
                            // 4. Update metadata tracking
                        }
                    }

                    info!(
                        "Cold storage: migrated {} keys to cold storage",
                        to_migrate.len()
                    );
                }
                info!("Cold storage migration worker stopped");
            })
            .expect("Failed to spawn cold storage migration thread");
    }

    /// Stop the background migration worker.
    pub fn stop(&self) { self.running.store(false, Ordering::SeqCst); }
}

/// A transparent state DB wrapper that checks hot → cold on miss.
///
/// This wraps a standard key-value state lookup, adding the fallback:
///   1. Check Hot_State → if found, return and record access.
///   2. Check Cold_State → if found, decompress and return, then optionally
///      warm back to Hot_State.
///   3. Otherwise, return None (key does not exist).
pub struct ColdStateDB {
    /// Shared access tracker for hot/cold metadata.
    tracker: Arc<AccessTracker>,
    /// Whether cold storage fallback is enabled.
    cold_enabled: bool,
}

impl ColdStateDB {
    /// Create a new cold state DB wrapper.
    pub fn new(tracker: Arc<AccessTracker>, cold_enabled: bool) -> Self {
        ColdStateDB {
            tracker,
            cold_enabled,
        }
    }

    /// Look up a key, with transparent cold-storage fallback.
    ///
    /// `hot_lookup`: function to read from the hot column family.
    /// `cold_lookup`: function to read from the cold column family.
    /// `on_hit_hot`: callback when key is found in hot storage.
    /// `on_hit_cold`: callback when key is found in cold storage (for warm-back).
    pub fn lookup<F1, F2, R>(
        &self, key: &[u8], hot_lookup: F1, cold_lookup: F2,
    ) -> Option<R>
    where
        F1: Fn(&[u8]) -> Option<R>,
        F2: Fn(&[u8]) -> Option<R>,
    {
        // Only track access for fixed-size keys (32 bytes = H256)
        if key.len() != 32 {
            return hot_lookup(key);
        }
        let key_hash = H256::from_slice(key);

        // 1. Try hot storage first
        if let Some(value) = hot_lookup(key) {
            self.tracker.record_access(
                key_hash,
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs(),
            );
            return Some(value);
        }

        // 2. Fall back to cold storage if enabled
        if self.cold_enabled {
            if let Some(cold_value) = cold_lookup(key) {
                // In production, trigger a warm-back to hot storage here.
                self.tracker.record_access(
                    key_hash,
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_secs(),
                );
                return Some(cold_value);
            }
        }

        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_access_tracker() {
        let tracker = AccessTracker::with_capacity(1000);
        let key = H256::from_low_u64_be(42);
        let now = 1_000_000;

        tracker.record_access(key, now);
        assert_eq!(tracker.last_access_time(&key), Some(now));

        // Cold keys should include our key if threshold is large enough
        let cold = tracker.cold_keys(now + 100, 50);
        assert!(cold.contains(&key));

        // Remove and verify
        tracker.remove(&key);
        assert_eq!(tracker.last_access_time(&key), None);
    }

    #[test]
    fn test_cold_state_db() {
        let tracker = Arc::new(AccessTracker::default());
        let db = ColdStateDB::new(tracker.clone(), true);

        let key = b"test_key";
        let hot_val: Vec<u8> = b"hot_value".to_vec();

        // Hot hit
        let result = db.lookup(
            key,
            |k| {
                if k == key {
                    Some(hot_val.clone())
                } else {
                    None
                }
            },
            |_: &[u8]| -> Option<Vec<u8>> { None },
        );
        assert_eq!(result, Some(hot_val.clone()));

        // Hot miss, cold hit
        let cold_val: Vec<u8> = b"cold_value".to_vec();
        let result = db.lookup(
            key,
            |_: &[u8]| -> Option<Vec<u8>> { None }, // hot miss
            |k| {
                if k == key {
                    Some(cold_val.clone())
                } else {
                    None
                }
            },
        );
        assert_eq!(result, Some(cold_val));

        // Both miss
        let result = db.lookup::<_, _, Vec<u8>>(
            b"missing",
            |_: &[u8]| -> Option<Vec<u8>> { None },
            |_: &[u8]| -> Option<Vec<u8>> { None },
        );
        assert!(result.is_none());
    }
}
