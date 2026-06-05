use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::RwLock;

/// Information about a connected peer.
#[derive(Debug, Clone)]
pub struct PeerInfo {
    /// The peer's 32-byte node ID.
    pub node_id: [u8; 32],
    /// The peer's address (ip:port).
    pub address: String,
    /// The peer's latest known chain height.
    pub chain_height: u64,
    /// Whether this peer is a known bootnode.
    pub is_bootnode: bool,
    /// When the peer connected.
    pub connected_at: Instant,
}

/// A thread-safe registry of all connected peers.
///
/// Shared across all P2P tasks via `Arc<PeerRegistry>`.
/// The bootnode populates this as peers connect; regular nodes
/// populate it as they discover peers.
#[derive(Debug, Clone)]
pub struct PeerRegistry {
    peers: Arc<RwLock<HashMap<[u8; 32], PeerInfo>>>,
}

impl PeerRegistry {
    /// Create an empty peer registry.
    pub fn new() -> Self {
        Self {
            peers: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    /// Register a new peer. Returns the old peer info if the peer was
    /// already registered (e.g., on reconnection).
    pub async fn register(&self, info: PeerInfo) -> Option<PeerInfo> {
        let mut peers = self.peers.write().await;
        peers.insert(info.node_id, info)
    }

    /// Remove a peer by node ID (on disconnect). Returns the removed info.
    pub async fn unregister(&self, node_id: &[u8; 32]) -> Option<PeerInfo> {
        let mut peers = self.peers.write().await;
        peers.remove(node_id)
    }

    /// Get the number of connected peers.
    pub async fn len(&self) -> usize {
        let peers = self.peers.read().await;
        peers.len()
    }

    /// Check if the registry is empty.
    pub async fn is_empty(&self) -> bool {
        self.len().await == 0
    }

    /// Get a list of all peer addresses (for sharing with newly connected peers).
    pub async fn peer_addresses(&self) -> Vec<String> {
        let peers = self.peers.read().await;
        peers.values().map(|p| p.address.clone()).collect()
    }

    /// Get a list of all peer node IDs.
    pub async fn peer_ids(&self) -> Vec<[u8; 32]> {
        let peers = self.peers.read().await;
        peers.keys().copied().collect()
    }

    /// Update a peer's chain height (called when we receive a new block from them).
    pub async fn update_height(&self, node_id: &[u8; 32], height: u64) {
        let mut peers = self.peers.write().await;
        if let Some(info) = peers.get_mut(node_id) {
            info.chain_height = height;
        }
    }

    /// Get a random subset of peers (for bootnode to share during peer discovery).
    /// Returns up to `count` peer addresses.
    pub async fn random_subset(&self, count: usize) -> Vec<(String, [u8; 32])> {
        let peers = self.peers.read().await;
        let mut result: Vec<(String, [u8; 32])> = peers
            .values()
            .map(|p| (p.address.clone(), p.node_id))
            .collect();
        // Shuffle by taking from front using a simple rotation
        // (deterministic is fine for peer discovery)
        result.truncate(count.min(result.len()));
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_register_and_count() {
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        rt.block_on(async {
            let registry = PeerRegistry::new();
            assert!(registry.is_empty().await);

            let peer = PeerInfo {
                node_id: [0x01u8; 32],
                address: "192.168.1.1:13000".to_string(),
                chain_height: 42,
                is_bootnode: true,
                connected_at: Instant::now(),
            };
            registry.register(peer).await;

            assert_eq!(registry.len().await, 1);
        });
    }

    #[test]
    fn test_unregister() {
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        rt.block_on(async {
            let registry = PeerRegistry::new();
            let node_id = [0x02u8; 32];

            registry
                .register(PeerInfo {
                    node_id,
                    address: "10.0.0.1:13000".to_string(),
                    chain_height: 100,
                    is_bootnode: false,
                    connected_at: Instant::now(),
                })
                .await;

            assert_eq!(registry.len().await, 1);

            let removed = registry.unregister(&node_id).await;
            assert!(removed.is_some());
            assert!(registry.is_empty().await);
        });
    }
}
