use crypto_primitives::L1BlockHeader;

/// A validated block ready to be ingested into ScyllaDB.
#[derive(Debug)]
pub struct IngestBlock {
    pub epoch_slot: i64,
    pub block_hash: Vec<u8>,
    pub parent_hashes: Vec<Vec<u8>>,
    pub zk_state_root: Vec<u8>,
    pub zk_proof_hash: Vec<u8>,
    pub timestamp: i64,
    pub nonce: i64,
    pub mix_digest: Vec<u8>,
}

impl From<&L1BlockHeader> for IngestBlock {
    fn from(h: &L1BlockHeader) -> Self {
        let epoch_slot = h.timestamp as i64;
        let mut hasher = blake3::Hasher::new();
        for p in &h.parents {
            hasher.update(p.as_ref());
        }
        hasher.update(&h.merkle_root.0);
        hasher.update(&h.zk_state_root.0);
        hasher.update(&h.zk_proof_hash.0);
        hasher.update(&h.timestamp.to_le_bytes());
        hasher.update(&h.nonce.to_le_bytes());
        hasher.update(&h.mix_digest.0);
        let block_hash = hasher.finalize().as_bytes()[..32].to_vec();

        IngestBlock {
            epoch_slot,
            block_hash,
            parent_hashes: h.parents.iter().map(|p| p.as_ref().to_vec()).collect(),
            zk_state_root: h.zk_state_root.as_ref().to_vec(),
            zk_proof_hash: h.zk_proof_hash.as_ref().to_vec(),
            timestamp: h.timestamp as i64,
            nonce: h.nonce as i64,
            mix_digest: h.mix_digest.as_ref().to_vec(),
        }
    }
}

/// Background worker that ingests validated blocks into ScyllaDB.
///
/// Uses `query_unpaged` (the public ScyllaDB API) for all operations.
pub struct BlockIngestionWorker {
    scylla_uri: String,
}

impl BlockIngestionWorker {
    /// Create a new ingestion worker. Connects lazily on first block.
    pub async fn new(scylla_uri: &str) -> Result<Self, String> {
        // Test the connection by doing a quick probe.
        let session = scylla::SessionBuilder::new()
            .known_node(scylla_uri)
            .build()
            .await
            .map_err(|e| format!("Failed to connect to ScyllaDB: {}", e))?;

        // Create keyspace and table using query_unpaged (public API).
        session
            .query_unpaged(
                "CREATE KEYSPACE IF NOT EXISTS l1_dag_ledger \
                 WITH replication = {'class': 'SimpleStrategy', 'replication_factor': 1}",
                (),
            )
            .await
            .map_err(|e| format!("Failed to create keyspace: {}", e))?;

        session
            .query_unpaged(
                "CREATE TABLE IF NOT EXISTS l1_dag_ledger.blocks_summary (\
                 logical_epoch_slot bigint,\
                 block_hash_id blob,\
                 parent_hashes list<blob>,\
                 zk_state_root blob,\
                 zk_proof_hash blob,\
                 unix_timestamp bigint,\
                 mining_nonce bigint,\
                 pow_mix_digest blob,\
                 PRIMARY KEY (logical_epoch_slot, block_hash_id)\
                 )",
                (),
            )
            .await
            .map_err(|e| format!("Failed to create table: {}", e))?;

        drop(session);

        Ok(Self {
            scylla_uri: scylla_uri.to_string(),
        })
    }

    /// Start the ingestion loop. Creates a fresh session per block (for simplicity).
    pub async fn run(self, mut rx: tokio::sync::mpsc::Receiver<IngestBlock>) {
        log::info!("Block ingestion worker started (lazy connect per block)");

        // Reconnect on every block — acceptable for low-throughput nodes.
        // In production, hold a persistent session and prepared statement.
        while let Some(block) = rx.recv().await {
            let session = match scylla::SessionBuilder::new()
                .known_node(&self.scylla_uri)
                .build()
                .await
            {
                Ok(s) => s,
                Err(e) => {
                    log::warn!("ScyllaDB connection failed, skipping block: {}", e);
                    continue;
                }
            };

            let result = session
                .query_unpaged(
                    "INSERT INTO l1_dag_ledger.blocks_summary (\
                     logical_epoch_slot, block_hash_id, parent_hashes, \
                     zk_state_root, unix_timestamp, mining_nonce, pow_mix_digest\
                     ) VALUES (?, ?, ?, ?, ?, ?, ?)",
                    (
                        block.epoch_slot,
                        block.block_hash,
                        block.parent_hashes,
                        block.zk_state_root,
                        block.timestamp,
                        block.nonce,
                        block.mix_digest,
                    ),
                )
                .await;

            if let Err(e) = result {
                log::warn!("Failed to ingest block: {}", e);
            }
        }
    }
}
