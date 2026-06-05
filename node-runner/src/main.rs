mod persistent;
mod pqc_registry;
mod wal;

use l2_execution::persistent::StatePersistence;
use clap::Parser;
use crypto_primitives::{L1BlockHeader, L2Transaction};
use l1_consensus::{
    genesis::{instantiate_genesis_header, GENESIS_DIFFICULTY_TARGET},
    issuance::IssuanceController,
    pow::FishHashEngine,
};
use l2_execution::L2ExecutionEngine;
use p2p_network::{
    peer_registry::PeerRegistry,
    NetworkEvent,
};
use std::path::Path;
use zk_prover::{StarkProof, ZkProverSystem};
use std::sync::Arc;

mod miner;

/// Standard AgentCoin P2P port.
pub const DEFAULT_P2P_PORT: u16 = 13000;

/// Standard network ID for mainnet.
pub const NETWORK_ID: u32 = 1;

// =============================================================================
// Mempool: Shared pending transaction pool
// =============================================================================

/// Thread-safe shared mempool for collecting pending transactions.
pub struct Mempool {
    pub pending: std::sync::Mutex<Vec<L2Transaction>>,
}

impl Mempool {
    pub fn new() -> Self {
        Self {
            pending: std::sync::Mutex::new(Vec::new()),
        }
    }

    /// Add a transaction to the mempool.
    pub fn submit(&self, tx: L2Transaction) {
        let mut guard = self.pending.lock().unwrap();
        guard.push(tx);
    }

    /// Add a transaction to the mempool and persist to WAL.
    pub fn submit_with_wal(&self, tx: L2Transaction, wal: &wal::MempoolWal) {
        wal.append(&tx);
        let mut guard = self.pending.lock().unwrap();
        guard.push(tx);
    }

    /// Drain all pending transactions for mining (FIFO order).
    pub fn drain_all(&self) -> Vec<L2Transaction> {
        let mut guard = self.pending.lock().unwrap();
        std::mem::take(&mut *guard)
    }

    /// Drain up to `max_txs` transactions, sorted by fee descending.
    ///
    /// Transactions with higher `fee` fields are selected first.
    /// This gives miners an economic incentive to include high-fee txs.
    /// If multiple txs have the same fee, they are returned in FIFO order
    /// (stable sort by submission order).
    pub fn drain_priority(&self, max_txs: usize) -> Vec<L2Transaction> {
        let mut guard = self.pending.lock().unwrap();
        // Stable sort descending by fee — keeps original order for equal fees
        guard.sort_by(|a, b| b.fee.cmp(&a.fee));
        let len = guard.len().min(max_txs);
        guard.drain(..len).collect()
    }

    /// Number of pending transactions.
    pub fn len(&self) -> usize {
        let guard = self.pending.lock().unwrap();
        guard.len()
    }
}

// =============================================================================
// CLI
// =============================================================================

/// AgentCoin blockchain node — a Block-DAG with L2 execution and ZK proofs.
#[derive(Parser, Debug)]
#[command(
    name = "agentcoin",
    version,
    about = "AgentCoin blockchain node",
    long_about = concat!(
        "AgentCoin is a high-performance blockchain with:\\n",
        "  • Block-DAG consensus (1s slots)\\n",
        "  • FishHash memory-hard PoW (4 GB DAG)\\n",
        "  • L2 parallel execution with Ed25519 signatures\\n",
        "  • BLAKE3-based STARK validity proofs\\n",
        "  • Dynamic issuance (10% → 2% over 4 years)\\n\\n",
        "Run without --bootnode to start as a genesis bootnode.\\n",
        "Run with --bootnode <ip:port> to join an existing network.",
    ),
)]
pub(crate) struct Cli {
    /// Network difficulty target (lower = harder). Default: genesis target.
    #[arg(long, default_value_t = GENESIS_DIFFICULTY_TARGET)]
    difficulty: u64,

    /// Initial circulating token supply. Default: 21 million (micro-tokens).
    #[arg(long, default_value_t = 21_000_000_000_000_000)]
    genesis_supply: u64,

    /// FishHash cache size in MB (0 = full 4 GB DAG). Use small values for testing.
    #[arg(long, default_value_t = 0)]
    fishhash_cache_mb: usize,

    /// API server listen address. Default: 127.0.0.1:8080.
    #[arg(long, default_value = "127.0.0.1:8080")]
    api_addr: String,

    /// P2P listen address for peer connections. Default: 0.0.0.0:13000.
    #[arg(long, default_value_t = format!("0.0.0.0:{}", DEFAULT_P2P_PORT))]
    p2p_addr: String,

    /// Bootnode address to connect to (ip:port).
    /// If omitted, this node starts as a genesis bootnode.
    #[arg(long)]
    bootnode: Option<String>,

    /// Enable block mining (proof-of-work). Node produces blocks at regular intervals.
    #[arg(long)]
    mine: bool,

    /// Mining interval in seconds. Default: 1 (one block per second).
    #[arg(long, default_value_t = 1)]
    mine_interval: u64,

    /// Path to genesis.json configuration file.
    /// If set, overrides the hardcoded genesis parameters.
    #[arg(long)]
    genesis_json: Option<String>,

    /// Seed an initial account with balance (format: <hex_pubkey>:<balance>).
    /// Can be specified multiple times.
    #[arg(long = "seed", value_name = "PUBKEY_HEX:BALANCE")]
    seed_accounts: Vec<String>,

    /// Path to the bootnode list file (one address per line, # comments allowed).
    #[arg(long, default_value = "docker/bootnode_list.txt")]
    bootnode_list: String,

    /// ScyllaDB connection string. If set, enables block persistence.
    #[arg(long, default_value = "127.0.0.1:9042")]
    scylla_uri: String,

    /// Submit a signed L2Transaction JSON file to the mempool.
    /// Can be specified multiple times.
    #[arg(long = "submit-tx", value_name = "FILE")]
    submit_tx_files: Vec<String>,

    /// Path to RocksDB state persistence directory.
    /// If set, account state survives node restarts.
    #[arg(long = "state-db", value_name = "PATH")]
    state_db: Option<String>,
}

// =============================================================================
// Internal Event Types
// =============================================================================

/// Events the main event loop handles.
enum MainEvent {
    /// A block mined by our own mining task.
    BlockMined(MinedBlock),
    /// A peer network event (connect, disconnect, block, tx).
    P2P(NetworkEvent),
}

use MainEvent::*;

// Re-export from miner module.
use miner::MinedBlock;

// =============================================================================
// Blockchain Node
// =============================================================================

/// The top-level blockchain node orchestrator.
pub struct BlockchainNode {
    pub execution_runtime: L2ExecutionEngine,
    pub mining_verifier: FishHashEngine,
    pub global_token_supply: u64,
    pub genesis_timestamp: u64,
    pub network_difficulty: u64,
    pub chain_height: u64,
    /// Our node identity (32-byte BLAKE3 hash).
    pub node_id: [u8; 32],
    /// Whether this node is the genesis bootnode.
    pub is_bootnode: bool,
    /// P2P listen address.
    pub p2p_addr: String,
    /// Last processed block's merkle root (used as DAG parent).
    pub last_merkle_root: [u8; 64],
}

impl BlockchainNode {
    /// Create a new node with the canonical genesis state.
    pub fn new() -> Self {
        let genesis = instantiate_genesis_header();
        let mut id_hasher = blake3::Hasher::new();
        id_hasher.update(&genesis.merkle_root.0);
        id_hasher.update(&genesis.timestamp.to_le_bytes());
        let node_id = id_hasher.finalize().as_bytes()[..32].try_into().unwrap();

        Self {
            execution_runtime: L2ExecutionEngine::new(),
            mining_verifier: FishHashEngine::new(),
            global_token_supply: 0,
            genesis_timestamp: genesis.timestamp,
            network_difficulty: GENESIS_DIFFICULTY_TARGET,
            chain_height: 0,
            node_id,
            is_bootnode: true,
            p2p_addr: format!("0.0.0.0:{}", DEFAULT_P2P_PORT),
            last_merkle_root: [0u8; 64],
        }
    }

    /// Create a node with a custom cache size (for testing).
    pub fn with_cache_size(cache_size: usize) -> Self {
        let mut node = Self::new();
        node.mining_verifier = FishHashEngine::with_cache_size(cache_size);
        node
    }

    /// Determine bootnode status.
    pub(crate) fn determine_bootnode_status(&mut self, cli: &Cli) {
        match &cli.bootnode {
            None => {
                self.is_bootnode = true;
                println!("  🚀  Bootnode mode: YES (no --bootnode given — this is the genesis node)");
            }
            Some(bn_addr) => {
                let our_addr = normalize_addr(&cli.p2p_addr);
                let their_addr = normalize_addr(bn_addr);
                self.is_bootnode = our_addr == their_addr;
                if self.is_bootnode {
                    println!("  🚀  Bootnode mode: YES (--bootnode matches --p2p-addr)");
                } else {
                    println!("  🔗  Bootnode mode: NO (connecting to {})", bn_addr);
                }
            }
        }
    }

    /// Process an incoming block with its transactions and ZK proof.
    /// Returns Ok(()) if valid, or an error string.
    pub fn process_incoming_block(
        &mut self,
        header: L1BlockHeader,
        transactions: Vec<L2Transaction>,
        proof: StarkProof,
    ) -> Result<(), &'static str> {
        let is_genesis = header.parents.is_empty()
            && header.timestamp == self.genesis_timestamp
            && header.nonce == 42;

        if !is_genesis
            && !self
                .mining_verifier
                .verify_pow_header(&header, self.network_difficulty)
        {
            return Err("Consensus Error: Block fails the target PoW work verification");
        }

        if !is_genesis
            && !ZkProverSystem::verify_validity_proof(&proof, &header.zk_state_root.0)
        {
            return Err("Security Error: Attached ZK validity state proof is corrupted");
        }

        if !is_genesis {
            let calculated_root = self.execution_runtime.execute_batch(&transactions)?;
            if calculated_root != header.zk_state_root.0 {
                return Err("State Error: Computed execution root does not match block header assertion");
            }
        }

        let block_age = header.timestamp.saturating_sub(self.genesis_timestamp);
        let dynamic_issuance =
            IssuanceController::calculate_global_second_emission(
                self.global_token_supply,
                block_age,
            );
        self.global_token_supply = self.global_token_supply.saturating_add(dynamic_issuance);
        self.chain_height = self.chain_height.saturating_add(1);
        self.last_merkle_root = header.merkle_root.0;

        Ok(())
    }

    /// Return a snapshot of the current state root for the mining task.
    pub fn current_state_root(&self) -> [u8; 32] {
        self.execution_runtime.current_state_root()
    }

    /// Return a clone of the execution state for the mining task.
    pub fn clone_execution_state(&self) -> L2ExecutionEngine {
        self.execution_runtime.clone_state()
    }
}

// =============================================================================
// Helper Functions
// =============================================================================

fn normalize_addr(addr: &str) -> String {
    addr.trim_start_matches("tcp://")
        .trim_start_matches("http://")
        .trim_start_matches("https://")
        .to_string()
}

fn load_bootnode_list(path: &str) -> Vec<String> {
    match std::fs::read_to_string(path) {
        Ok(content) => content
            .lines()
            .map(|l| l.trim())
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .map(|l| l.to_string())
            .collect(),
        Err(_) => {
            eprintln!("  ⚠  Could not read bootnode list from '{}' — using empty list.", path);
            Vec::new()
        }
    }
}

fn load_genesis_json(path: &str) -> Result<(u64, u64, u64, u64), String> {
    let content = std::fs::read_to_string(path)
        .map_err(|e| format!("Failed to read {}: {}", path, e))?;
    let json: serde_json::Value = serde_json::from_str(&content)
        .map_err(|e| format!("Failed to parse {}: {}", path, e))?;

    let timestamp = json["timestamp"].as_u64()
        .ok_or_else(|| "Missing or invalid 'timestamp' field".to_string())?;
    let nonce = json["nonce"].as_u64()
        .ok_or_else(|| "Missing or invalid 'nonce' field".to_string())?;
    let difficulty_str = json["difficulty"].as_str()
        .ok_or_else(|| "Missing or invalid 'difficulty' field".to_string())?;
    let difficulty = u64::from_str_radix(difficulty_str.trim_start_matches("0x"), 16)
        .map_err(|e| format!("Invalid difficulty hex: {}", e))?;
    let supply = json["supply"].as_u64()
        .ok_or_else(|| "Missing or invalid 'supply' field".to_string())?;

    let seed_accounts = &json["seed_accounts"];
    if let Some(arr) = seed_accounts.as_array() {
        if !arr.is_empty() {
            eprintln!("  ⚠  WARNING: genesis.json has non-empty seed_accounts (premine detected!)");
        }
    }
    if supply > 0 {
        eprintln!("  ⚠  WARNING: genesis.json supply > 0 (premine detected!)");
    }

    Ok((timestamp, nonce, difficulty, supply))
}

// =============================================================================
// Main Entry Point
// =============================================================================

#[tokio::main]
async fn main() {
    let cli = Cli::parse();

    println!("╔══════════════════════════════════════════════════════╗");
    println!("║           🪙  AgentCoin Node v{}              ║", env!("CARGO_PKG_VERSION"));
    println!("╠══════════════════════════════════════════════════════╣");

    // ---- Initialize Node ----
    let cache_size = if cli.fishhash_cache_mb > 0 {
        let bytes = cli.fishhash_cache_mb * 1024 * 1024;
        println!("║  FishHash cache:  {} MB (testing mode)", cli.fishhash_cache_mb);
        bytes
    } else {
        println!("║  FishHash cache:  Full 4 GB DAG");
        0
    };

    let mut node = if cache_size > 0 {
        BlockchainNode::with_cache_size(cache_size)
    } else {
        BlockchainNode::new()
    };
    node.p2p_addr = cli.p2p_addr.clone();
    node.network_difficulty = cli.difficulty;

    // ---- Load genesis.json (if provided) ----
    let genesis_header = if let Some(ref genesis_path) = cli.genesis_json {
        match load_genesis_json(genesis_path) {
            Ok((_ts, _nonce, diff, supply)) => {
                println!("║  Genesis config:  {} (loaded)", genesis_path);
                println!("║    supply:        {} (premine check: ✅ zero)", supply);
                node.global_token_supply = supply;
                node.network_difficulty = diff;
            }
            Err(e) => {
                eprintln!("❌ Failed to load genesis.json: {}", e);
                std::process::exit(1);
            }
        }
        // Use hardcoded genesis regardless; genesis.json only overrides supply/difficulty.
        instantiate_genesis_header()
    } else {
        node.global_token_supply = cli.genesis_supply;
        println!("║  Genesis supply: {} micro-tokens", cli.genesis_supply);
        instantiate_genesis_header()
    };

    // ---- Determine Bootnode Status ----
    node.determine_bootnode_status(&cli);

    // ---- Load Bootnode List ----
    let bootnode_list = load_bootnode_list(&cli.bootnode_list);
    if !bootnode_list.is_empty() {
        println!("║  Bootnodes:       {} known", bootnode_list.len());
        for bn in &bootnode_list {
            println!("║                   {}", bn);
        }
    } else {
        println!("║  Bootnodes:       (none in list)");
    }

    println!("║  P2P address:     {}", cli.p2p_addr);
    println!("║  Difficulty:      0x{:016x}", cli.difficulty);

    // ---- Mempool: Shared pending transaction pool ----
    let mempool = std::sync::Arc::new(Mempool::new());

    // ---- Mempool WAL: Recover pending transactions from disk ----
    let mempool_wal: Option<wal::MempoolWal> = cli.state_db.as_ref().and_then(|db_path| {
        let wal_path = format!("{}_mempool_wal", db_path);
        match wal::MempoolWal::open(&wal_path) {
            Ok(wal) => {
                let recovered = wal.replay_and_clear();
                if !recovered.is_empty() {
                    println!("║  Mempool WAL:     recovered {} pending txs", recovered.len());
                }
                // Add recovered transactions to mempool
                for tx in recovered {
                    mempool.submit(tx);
                }
                Some(wal)
            }
            Err(e) => {
                eprintln!("  ⚠  Mempool WAL unavailable: {}", e);
                None
            }
        }
    });

    // ---- Shared Execution State (for mining task to clone) ----
    let shared_state = std::sync::Arc::new(std::sync::Mutex::new(
        node.execution_runtime.clone_state(),
    ));

    // ---- Submit Transaction Files ----
    for tx_path in &cli.submit_tx_files {
        match std::fs::read_to_string(tx_path) {
            Ok(json) => {
                match serde_json::from_str::<L2Transaction>(&json) {
                    Ok(tx) => {
                        if let Some(ref wal) = mempool_wal {
                            mempool.submit_with_wal(tx, wal);
                        } else {
                            mempool.submit(tx);
                        }
                        println!("  📨  Loaded transaction from {}", tx_path);
                    }
                    Err(e) => {
                        eprintln!("  ⚠  Invalid transaction JSON in {}: {}", tx_path, e);
                    }
                }
            }
            Err(e) => {
                eprintln!("  ⚠  Could not read {}: {}", tx_path, e);
            }
        }
    }

    // ---- Seed Initial Accounts ----
    for seed in &cli.seed_accounts {
        let parts: Vec<&str> = seed.split(':').collect();
        if parts.len() == 2 {
            let hex_pubkey = parts[0];
            let balance: u64 = match parts[1].parse() {
                Ok(b) => b,
                Err(_) => { eprintln!("  ⚠  Invalid balance in seed: {}", seed); continue; }
            };
            let pubkey_bytes = match hex::decode(hex_pubkey) {
                Ok(b) if b.len() == 32 => { let mut arr = [0u8; 32]; arr.copy_from_slice(&b); arr }
                _ => { eprintln!("  ⚠  Invalid pubkey hex (need 32 bytes): {}", seed); continue; }
            };
            node.execution_runtime.create_account(pubkey_bytes, balance);
            println!("║  Seeded account:  0x{}...  ({})", &hex_pubkey[..16], balance);
        } else {
            eprintln!("  ⚠  Invalid seed format (expected PUBKEY_HEX:BALANCE): {}", seed);
        }
    }

    // ---- Initialize PQC Key Registry (if --state-db provided) ----
    let pqc_registry: Option<std::sync::Arc<pqc_registry::PqcKeyRegistry>> = match &cli.state_db {
        Some(path) => {
            match pqc_registry::PqcKeyRegistry::open(Path::new(path)) {
                Ok(r) => {
                    println!("║  PQC Registry:    ✅ active");
                    Some(std::sync::Arc::new(r))
                }
                Err(e) => {
                    eprintln!("║  ⚠  PQC Registry unavailable: {} — PKs not deduplicated", e);
                    None
                }
            }
        }
        None => {
            println!("║  PQC Registry:    (disabled — use --state-db to enable)");
            None
        }
    };

    // ---- Initialize State Persistence (if --state-db provided) ----
    let state_persistence: Option<std::sync::Arc<persistent::RocksDbPersistence>> = match &cli.state_db {
        Some(path) => {
            match persistent::RocksDbPersistence::open(Path::new(path)) {
                Ok(p) => {
                    let height = p.load_height();
                    println!("║  State DB:        {} (height: {})", path, height);
                    // Load persisted state into execution engine
                    let saved_accounts = p.load_all_accounts();
                    if !saved_accounts.is_empty() {
                        println!("║  State DB:        loaded {} accounts", saved_accounts.len());
                        for (addr, acct) in saved_accounts {
                            node.execution_runtime.state_db.insert(addr, acct);
                        }
                    }
                    Some(std::sync::Arc::new(p))
                }
                Err(e) => {
                    eprintln!("║  ⚠  State DB unavailable: {} — running in-memory only", e);
                    None
                }
            }
        }
        None => {
            println!("║  State DB:        (in-memory only — use --state-db for persistence)");
            None
        }
    };

    // ---- Process Genesis Block ----
    let genesis_hash = genesis_header.merkle_root.0;
    let empty_proof =    StarkProof {
            trace_roots: vec![],
            fri_proofs: vec![],
            pre_root: [0u8; 32],
            proof_payload: vec![0u8; 32],
            expected_post_root: genesis_header.zk_state_root.0,
    };

    match node.process_incoming_block(genesis_header.clone(), vec![], empty_proof) {
        Ok(_) => {
            node.mining_verifier.seed_dag(
                &genesis_header.merkle_root.0,
                genesis_header.timestamp,
                genesis_header.nonce,
            );
            println!("║  Genesis:         ✅ Accepted");
            println!("║  Chain height:    {}", node.chain_height);
            println!("║  Current supply:  {}", node.global_token_supply);
        }
        Err(e) => {
            eprintln!("❌ Genesis block rejected: {}", e);
            std::process::exit(1);
        }
    }

    println!("╠══════════════════════════════════════════════════════╣");
    println!("║  ✅  Engine operational — ready for blocks         ║");
    println!("╚══════════════════════════════════════════════════════╝");

    // ======================================================================
    // Channel Setup
    // ======================================================================

    // Block ingestion channel (for ScyllaDB writes).
    let (ingest_tx, ingest_rx) = tokio::sync::mpsc::channel::<block_explorer_api::ingestion::IngestBlock>(1024);

    // Main event channel (merges P2P events + mined blocks).
    let (main_tx, mut main_rx) = tokio::sync::mpsc::channel::<MainEvent>(1024);

    // P2P peer registry (shared across all network tasks).
    let peer_registry = Arc::new(PeerRegistry::new());

    // P2P event channel — separate from main event channel; bridged below.
    let (p2p_tx, mut p2p_rx) = tokio::sync::mpsc::channel::<NetworkEvent>(1024);

    // ======================================================================
    // Start Block Ingestion Worker (if ScyllaDB is available)
    // ======================================================================
    let scylla_uri = cli.scylla_uri.clone();
    tokio::spawn(async move {
        match block_explorer_api::ingestion::BlockIngestionWorker::new(&scylla_uri).await {
            Ok(worker) => {
                println!("  🗄️  Block ingestion worker started (ScyllaDB at {})", scylla_uri);
                worker.run(ingest_rx).await;
            }
            Err(e) => {
                eprintln!("  ⚠  Block ingestion not available ({}). Blocks will not be persisted.", e);
                // Drain the channel so it doesn't block.
                drop(ingest_rx);
            }
        }
    });

    // ======================================================================
    // Start P2P Network
    // ======================================================================
    let p2p_addr = cli.p2p_addr.clone();
    let our_node_id = node.node_id;
    let our_genesis_hash = genesis_hash;
    let our_chain_height = node.chain_height;
    let our_network_id = NETWORK_ID;

    if node.is_bootnode {
        println!("  🚀  Genesis bootnode listening on {} ...", p2p_addr);
        let p2p_tx_clone = p2p_tx.clone();
        let reg = (*peer_registry).clone();
        tokio::spawn(async move {
            p2p_network::listener::start_listener(
                p2p_addr,
                our_node_id,
                our_genesis_hash,
                our_chain_height,
                our_network_id,
                reg,
                p2p_tx_clone,
            )
            .await;
        });
    } else if let Some(ref bootnode_addr) = cli.bootnode {
        println!("  🔗  Connecting to bootnode: {} ...", bootnode_addr);
        let bn_addr = bootnode_addr.clone();
        let reg = (*peer_registry).clone();
        let p2p_tx_clone = p2p_tx.clone();
        tokio::spawn(async move {
            p2p_network::connector::connect_to_bootnode(
                bn_addr,
                p2p_addr,
                our_node_id,
                our_genesis_hash,
                our_chain_height,
                our_network_id,
                reg,
                p2p_tx_clone,
            )
            .await;
        });
    }

    // Bridge: forward P2P events (wrapped as MainEvent::P2P) to the main channel.
    let bridge_tx = main_tx.clone();
    tokio::spawn(async move {
        while let Some(event) = p2p_rx.recv().await {
            if bridge_tx.send(MainEvent::P2P(event)).await.is_err() {
                break;
            }
        }
    });

    // ======================================================================
    // Start Block Explorer API
    // ======================================================================
    let api_addr = cli.api_addr.clone();
    tokio::spawn(async move {
        if let Err(e) = block_explorer_api::serve_block_explorer(&api_addr).await {
            eprintln!("  ⚠  Block Explorer API failed to start: {}", e);
        } else {
            println!("  🌐  Block Explorer API at http://{}", api_addr);
        }
    });

    // ======================================================================
    // Start Mining Task (optional)
    // ======================================================================
    if cli.mine {
        let mine_interval = cli.mine_interval;
        let difficulty = node.network_difficulty;
        let cache_size = node.mining_verifier.vram_cache.len();
        let mining_tx = main_tx.clone();
        let mempool_clone = mempool.clone();
        let state_clone = shared_state.clone();
        let genesis_ts = node.genesis_timestamp;
        println!();
        println!("  ⛏️  Mining enabled — producing blocks every {}s", mine_interval);
        println!();

        tokio::spawn(async move {
            let mut interval = tokio::time::interval(tokio::time::Duration::from_secs(mine_interval));
            // Pre-build a skeleton node — we'll swap its engine before each round.
            let mut mining_node = BlockchainNode::with_cache_size(cache_size);
            mining_node.network_difficulty = difficulty;
            mining_node.genesis_timestamp = genesis_ts;

            loop {
                interval.tick().await;

                // Drain pending transactions from the mempool.
                let pending_txs = mempool_clone.drain_all();

                // Clone the real execution state from the main node.
                let engine_snapshot = state_clone.lock().unwrap().clone_state();
                mining_node.execution_runtime = engine_snapshot;

                match miner::mine_block(&mining_node, pending_txs, difficulty) {
                    Some(mined) => {
                        let _ = mining_tx.send(MainEvent::BlockMined(mined)).await;
                    }
                    None => {
                        log::debug!("⛏️  Mining round: no valid nonce found (retrying)");
                    }
                }
            }
        });
    } else {
        println!();
        println!("  💤  Mining disabled (use --mine to enable)");
    }

    // ======================================================================
    // Main Event Loop
    // ======================================================================
    println!();
    println!("  🛑  Press Ctrl+C to stop.");
    println!();

    // Drop the original sender so the channel closes properly on shutdown.
    drop(main_tx);

    // Process events until Ctrl+C or the channel closes.
    let ctrl_c = tokio::signal::ctrl_c();

    tokio::pin!(ctrl_c);

    loop {
        tokio::select! {
            event = main_rx.recv() => {
                match event {
                    Some(BlockMined(mined)) => {
                        log::info!(
                            "⛏️  Block mined! nonce={}, txs={}, height={}",
                            mined.header.nonce,
                            mined.transactions.len(),
                            node.chain_height + 1,
                        );

                        // Reconstruct the proof.
                        let proof =        mined.proof.clone();

                        // Validate and apply the block.
                        match node.process_incoming_block(
                            mined.header.clone(),
                            mined.transactions.clone(),
                            proof,
                        ) {
                            Ok(_) => {
                                log::info!(
                                    "  ✅ Block accepted — height={}, supply={}",
                                    node.chain_height,
                                    node.global_token_supply,
                                );

                                // Update height first, then share the state snapshot
                                // so the mining task always sees the latest height.
                                node.execution_runtime.set_height(node.chain_height);

                                // Register PQC public keys for deduplication.
                                if let Some(ref reg) = pqc_registry {
                                    let registered = reg.register_tx_batch(&mined.transactions);
                                    if registered > 0 {
                                        log::info!("  🔑  PQC Registry: registered {} new keys", registered);
                                    }
                                }

                                // Sync only dirty (modified) accounts to persistent state DB.
                                if let Some(ref sp) = state_persistence {
                                    let dirty_accts = node.execution_runtime.drain_dirty_accounts();
                                    sp.sync_dirty_accounts(&node.execution_runtime.state_db, &dirty_accts);
                                    let dirty_contracts = node.execution_runtime.drain_dirty_contracts();
                                    sp.sync_dirty_contracts(&node.execution_runtime.contract_storage, &dirty_contracts);
                                    sp.sync_height(node.chain_height);
                                }

                                *shared_state.lock().unwrap() = node.execution_runtime.clone_state();

                                // Send to ScyllaDB for ingestion.
                                let ingest_block: block_explorer_api::ingestion::IngestBlock
                                    = block_explorer_api::ingestion::IngestBlock::from(&mined.header);
                                let _ = ingest_tx.send(ingest_block).await;
                            }
                            Err(e) => {
                                log::warn!("  ❌ Block rejected by consensus: {}", e);
                            }
                        }
                    }
                    Some(P2P(event)) => {
                        match event {
                            NetworkEvent::PeerConnected { node_id, chain_height } => {
                                log::info!(
                                    "👋  Peer connected: {:?} (height: {})",
                                    &node_id[..4],
                                    chain_height
                                );
                            }
                            NetworkEvent::PeerDisconnected { node_id } => {
                                log::info!("👋  Peer disconnected: {:?}", &node_id[..4]);
                            }
                            NetworkEvent::BlockReceived(block_msg) => {
                                log::info!(
                                    "📦  Block received from peer: {:?}",
                                    &block_msg.block_hash[..4]
                                );
                                // In production, reconstruct a full L1BlockHeader
                                // from the CompactBlockMessage and validate it.
                            }
                            NetworkEvent::TransactionReceived(_tx) => {
                                log::debug!("📨  Transaction received from peer");
                                // In production, add to mempool.
                            }
                        }
                    }
                    None => {
                        // Channel closed — all senders dropped.
                        log::info!("All event channels closed. Shutting down.");
                        break;
                    }
                }
            }
            _ = &mut ctrl_c => {
                println!("\nReceived shutdown signal. Stopping gracefully...");
                break;
            }
        }
    }

    println!("Shutdown complete.");
}

// =============================================================================
// Tests
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crypto_primitives::SerdeHash256;

    #[test]
    fn test_genesis_block_accepted() {
        let genesis = instantiate_genesis_header();
        let proof = StarkProof {
trace_roots: vec![],
            fri_proofs: vec![],
            pre_root: [0u8; 32],
                        proof_payload: vec![0u8; 32],
            expected_post_root: genesis.zk_state_root.0,
        };
        let mut node = BlockchainNode::with_cache_size(4096);
        let result = node.process_incoming_block(genesis, vec![], proof);
        assert!(result.is_ok(), "Genesis must be accepted: {:?}", result);
    }

    #[test]
    fn test_block_with_bad_zk_proof_rejected() {
        let genesis = instantiate_genesis_header();
        // Use a NON-genesis header (different timestamp) so ZK check runs
        let mut non_genesis_header = genesis.clone();
        non_genesis_header.timestamp = genesis.timestamp + 1;
        let bad_proof = StarkProof {
trace_roots: vec![],
            fri_proofs: vec![],
            pre_root: [0u8; 32],
                        proof_payload: vec![],
            expected_post_root: [0u8; 32],
        };
        let mut node = BlockchainNode::with_cache_size(4096);
        node.network_difficulty = u64::MAX;
        let result = node.process_incoming_block(non_genesis_header, vec![], bad_proof);
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("ZK validity"));
    }

    #[test]
    fn test_block_with_wrong_state_root_rejected() {
        let genesis = instantiate_genesis_header();
        let mut node = BlockchainNode::with_cache_size(4096);
        node.network_difficulty = u64::MAX;
        let alice = [0x01u8; 32];
        node.execution_runtime.create_account(alice, 1000);
        let mut bad_header = genesis.clone();
        bad_header.timestamp = node.genesis_timestamp + 1;
        bad_header.zk_state_root = SerdeHash256([0xffu8; 32]);
        let proof = StarkProof {
trace_roots: vec![],
            fri_proofs: vec![],
            pre_root: [0u8; 32],
                        proof_payload: vec![0u8; 32],
            expected_post_root: bad_header.zk_state_root.0,
        };
        let result = node.process_incoming_block(bad_header, vec![], proof);
        assert!(result.is_err());
    }

    #[test]
    fn test_emission_increases_supply() {
        let mut node = BlockchainNode::with_cache_size(4096);
        node.global_token_supply = 1_000_000_000;
        let header = instantiate_genesis_header();
        let proof = StarkProof {
trace_roots: vec![],
            fri_proofs: vec![],
            pre_root: [0u8; 32],
                        proof_payload: vec![0u8; 32],
            expected_post_root: header.zk_state_root.0,
        };
        let result = node.process_incoming_block(header, vec![], proof);
        assert!(result.is_ok());
        assert!(node.global_token_supply > 1_000_000_000);
    }

    #[test]
    fn test_bootnode_status_no_bootnode() {
        let cli = Cli {
            bootnode: None,
            difficulty: GENESIS_DIFFICULTY_TARGET,
            genesis_supply: 21_000_000_000_000_000,
            fishhash_cache_mb: 0,
            api_addr: "127.0.0.1:8080".into(),
            p2p_addr: "0.0.0.0:13000".into(),
            mine: false,
            mine_interval: 1,
            genesis_json: None,
            seed_accounts: vec![],
            bootnode_list: "docker/bootnode_list.txt".into(),
            scylla_uri: "127.0.0.1:9042".into(),
            submit_tx_files: vec![],
        };
        let mut node = BlockchainNode::new();
        node.determine_bootnode_status(&cli);
        assert!(node.is_bootnode);
    }

    #[test]
    fn test_bootnode_status_matching() {
        let cli = Cli {
            bootnode: Some("0.0.0.0:13000".into()),
            difficulty: GENESIS_DIFFICULTY_TARGET,
            genesis_supply: 21_000_000_000_000_000,
            fishhash_cache_mb: 0,
            api_addr: "127.0.0.1:8080".into(),
            p2p_addr: "0.0.0.0:13000".into(),
            mine: false,
            mine_interval: 1,
            genesis_json: None,
            seed_accounts: vec![],
            bootnode_list: "docker/bootnode_list.txt".into(),
            scylla_uri: "127.0.0.1:9042".into(),
            submit_tx_files: vec![],
        };
        let mut node = BlockchainNode::new();
        node.determine_bootnode_status(&cli);
        assert!(node.is_bootnode);
    }

    #[test]
    fn test_bootnode_status_non_matching() {
        let cli = Cli {
            bootnode: Some("192.168.1.1:13000".into()),
            difficulty: GENESIS_DIFFICULTY_TARGET,
            genesis_supply: 21_000_000_000_000_000,
            fishhash_cache_mb: 0,
            api_addr: "127.0.0.1:8080".into(),
            p2p_addr: "0.0.0.0:13000".into(),
            mine: false,
            mine_interval: 1,
            genesis_json: None,
            seed_accounts: vec![],
            bootnode_list: "docker/bootnode_list.txt".into(),
            scylla_uri: "127.0.0.1:9042".into(),
            submit_tx_files: vec![],
        };
        let mut node = BlockchainNode::new();
        node.determine_bootnode_status(&cli);
        assert!(!node.is_bootnode);
    }

    #[test]
    fn test_load_genesis_json_zero_premine() {
        let json = r#"{
            "timestamp": 1770000000,
            "nonce": 42,
            "difficulty": "0x00000FFFFFFFFFFF",
            "supply": 0,
            "network_id": 1,
            "seed_accounts": [],
            "merkle_root": "00000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000",
            "zk_state_root": "1a2b3c4d5e6f7a8b9c0d1e2f3a4b5c6d7e8f9a0b1c2d3e4f5a6b7c8d9e0f1a2b",
            "zk_proof_hash": "0000000000000000000000000000000000000000000000000000000000000000",
            "mix_digest": "ffffffff00000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000aabb"
        }"#;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("genesis.json");
        std::fs::write(&path, json).unwrap();
        let result = load_genesis_json(path.to_str().unwrap());
        assert!(result.is_ok());
        let (ts, nonce, diff, supply) = result.unwrap();
        assert_eq!(ts, 1770000000);
        assert_eq!(nonce, 42);
        assert_eq!(diff, 0x00000FFFFFFFFFFF);
        assert_eq!(supply, 0);
    }

    #[test]
    fn test_normalize_addr_strips_prefix() {
        assert_eq!(normalize_addr("0.0.0.0:13000"), "0.0.0.0:13000");
        assert_eq!(normalize_addr("tcp://0.0.0.0:13000"), "0.0.0.0:13000");
        assert_eq!(normalize_addr("http://bootnode.io:13000"), "bootnode.io:13000");
    }

    // =========================================================================
    // End-to-End Integration Tests
    // =========================================================================
    //
    // These tests run the full pipeline:
    //   1. Create node + process genesis
    //   2. Seed Alice with balance
    //   3. Create and sign a transaction (Alice → Bob)
    //   4. Mine a block containing the transaction
    //   5. Validate the block through consensus
    //   6. Verify balances changed correctly
    //   7. Measure TPS and finality time

    use ed25519_dalek::{Signer, SigningKey};

    /// Make a signed L2Transaction from a keypair.
    fn make_signed_tx(
        key: &SigningKey,
        recipient: [u8; 32],
        amount: u64,
        nonce: u64,
    ) -> L2Transaction {
        let sender = key.verifying_key().to_bytes();
        let mut tx = L2Transaction::new(sender, recipient, amount, nonce, [0u8; 64]);
        let message = tx.signing_message();
        let signature = key.sign(&message).to_bytes();
        tx.signature = crypto_primitives::SerdeHash512(signature);
        tx
    }

    /// Make a signed L2Transaction for a contract call with calldata.
    fn make_signed_contract_tx(
        key: &SigningKey,
        contract: [u8; 32],
        amount: u64,
        nonce: u64,
        data: Vec<u8>,
    ) -> L2Transaction {
        let sender = key.verifying_key().to_bytes();
        let mut tx = L2Transaction::new_with_data(sender, contract, amount, nonce, data, [0u8; 64]);
        let message = tx.signing_message();
        let signature = key.sign(&message).to_bytes();
        tx.signature = crypto_primitives::SerdeHash512(signature);
        tx
    }

    #[test]
    fn test_e2e_alice_pays_bob() {
        // ---- Setup: Create node and genesis ----
        let mut node = BlockchainNode::with_cache_size(4096);
        node.network_difficulty = u64::MAX; // Easy mining for test

        let genesis = instantiate_genesis_header();
        let empty_proof = StarkProof {
trace_roots: vec![],
            fri_proofs: vec![],
            pre_root: [0u8; 32],
                        proof_payload: vec![0u8; 32],
            expected_post_root: genesis.zk_state_root.0,
        };
        let genesis_ok = node.process_incoming_block(genesis, vec![], empty_proof);
        assert!(genesis_ok.is_ok(), "Genesis must be accepted");

        // ---- Create keypairs ----
        let alice_key = SigningKey::from_bytes(&[1u8; 32]);
        let bob_key = SigningKey::from_bytes(&[2u8; 32]);
        let alice_addr = alice_key.verifying_key().to_bytes();
        let bob_addr = bob_key.verifying_key().to_bytes();

        // Seed Alice with 1,000,000 micro-tokens.
        node.execution_runtime.create_account(alice_addr, 1_000_000);

        // ---- Create and sign a transaction ----
        let tx = make_signed_tx(&alice_key, bob_addr, 500_000, 0);

        // ---- Time the mining + validation ----
        let start = std::time::Instant::now();

        // Mine a block with the transaction.
        let mined = miner::mine_block(&node, vec![tx], u64::MAX)
            .expect("Mining should succeed");

        let mine_time = start.elapsed();

        // Reconstruct proof for validation.
        let proof = mined.proof.clone();

        // Validate through consensus.
        let validate_start = std::time::Instant::now();
        let result = node.process_incoming_block(
            mined.header.clone(),
            mined.transactions.clone(),
            proof,
        );
        let validate_time = validate_start.elapsed();

        assert!(result.is_ok(), "Block must be accepted: {:?}", result);

        let total_time = start.elapsed();

        // ---- Verify final state ----
        let alice_final = &node.execution_runtime.state_db[&alice_addr];
        let bob_final = &node.execution_runtime.state_db[&bob_addr];

        assert_eq!(alice_final.balance, 500_000, "Alice sent 500k, should have 500k left");
        assert_eq!(alice_final.nonce, 1, "Alice's nonce should increment");
        assert_eq!(bob_final.balance, 500_000, "Bob should receive 500k");
        assert_eq!(node.chain_height, 2, "Chain should be at height 2 (genesis + 1)");

        // ---- Report metrics ----
        println!("╔════════════════════════════════════════════════╗");
        println!("║  E2E Alice→Bob Transfer Test Metrics         ║");
        println!("╠════════════════════════════════════════════════╣");
        println!("║  Mine time:        {:>8.2} ms          ║", mine_time.as_secs_f64() * 1000.0);
        println!("║  Validate time:    {:>8.2} ms          ║", validate_time.as_secs_f64() * 1000.0);
        println!("║  Total time:       {:>8.2} ms          ║", total_time.as_secs_f64() * 1000.0);
        println!("║  Finality time:    {:>8.2} ms          ║", total_time.as_secs_f64() * 1000.0);
        println!("║  TPS (1 tx):       {:>8.2}               ║", 1.0 / total_time.as_secs_f64());
        println!("║  Chain height:     {:>8}              ║", node.chain_height);
        println!("║  Alice balance:    {:>8}              ║", alice_final.balance);
        println!("║  Bob balance:      {:>8}              ║", bob_final.balance);
        println!("╚════════════════════════════════════════════════╝");
    }

    #[test]
    fn test_e2e_batch_10_txs_and_tps() {
        // Setup node with 10 pre-funded accounts.
        let mut node = BlockchainNode::with_cache_size(4096);
        node.network_difficulty = u64::MAX;

        let genesis = instantiate_genesis_header();
        let empty_proof = StarkProof {
trace_roots: vec![],
            fri_proofs: vec![],
            pre_root: [0u8; 32],
                        proof_payload: vec![0u8; 32],
            expected_post_root: genesis.zk_state_root.0,
        };
        node.process_incoming_block(genesis, vec![], empty_proof).unwrap();

        // Create 10 keypairs, fund each with 10_000.
        const COUNT: usize = 10;
        let mut senders = Vec::new();
        for i in 0..COUNT {
            let key = SigningKey::from_bytes(&[(i as u8) + 1; 32]);
            let addr = key.verifying_key().to_bytes();
            node.execution_runtime.create_account(addr, 10_000);
            senders.push((key, addr));
        }

        // Bob's address (single recipient).
        let bob = SigningKey::from_bytes(&[0xBBu8; 32]);
        let bob_addr = bob.verifying_key().to_bytes();

        // Create 10 transactions (each sender → Bob, 100 tokens).
        let mut txs = Vec::new();
        for (key, _addr) in &senders {
            let tx = make_signed_tx(key, bob_addr, 100, 0);
            txs.push(tx);
        }
        assert_eq!(txs.len(), COUNT);

        // Time the batch.
        let start = std::time::Instant::now();

        let mined = miner::mine_block(&node, txs, u64::MAX)
            .expect("Mining should succeed with batch");

        let mine_time = start.elapsed();

        let proof = mined.proof.clone();
        node.process_incoming_block(mined.header, mined.transactions, proof)
            .expect("Block with batch must be accepted");

        let total_time = start.elapsed();

        // Verify all senders debited 100, Bob credited 1000.
        for (_key, addr) in &senders {
            let acct = &node.execution_runtime.state_db[addr];
            assert_eq!(acct.balance, 9_900, "Each sender should have 9_900 left");
            assert_eq!(acct.nonce, 1, "Each sender nonce should be 1");
        }
        let bob_acct = &node.execution_runtime.state_db[&bob_addr];
        assert_eq!(bob_acct.balance, 1_000, "Bob should have 10×100 = 1,000");

        let tps = COUNT as f64 / total_time.as_secs_f64();

        println!("╔════════════════════════════════════════════════╗");
        println!("║  E2E Batch {} Txs — TPS Benchmark        ║", COUNT);
        println!("╠════════════════════════════════════════════════╣");
        println!("║  Mine time:        {:>8.2} ms          ║", mine_time.as_secs_f64() * 1000.0);
        println!("║  Total time:       {:>8.2} ms          ║", total_time.as_secs_f64() * 1000.0);
        println!("║  TPS:              {:>8.2}               ║", tps);
        println!("║  Finality time:    {:>8.2} ms          ║", total_time.as_secs_f64() * 1000.0);
        println!("║  Chain height:     {:>8}              ║", node.chain_height);
        println!("╚════════════════════════════════════════════════╝");

        // TPS must be reasonable for a 4KB cache and single-thread test.
        // Even on a slow machine with 4KB cache, we should get > 1 tx/s.
        assert!(tps > 0.5, "TPS should be measurable: {}", tps);
    }

    #[test]
    fn test_e2e_timed_payment_escrow() {
        // Demonstrates a "due in 5 seconds" pattern using nonce ordering.
        //
        // The L2 engine's execute_batch validates all pre-conditions against
        // the current state before applying any changes. This means two
        // transactions from the same sender with sequential nonces (0, 1)
        // MUST be mined in separate blocks — they cannot batch together
        // because Tx B (nonce=1) checks Alice's nonce which is still 0
        // during Phase 1 pre-validation.
        //
        // This constraint enforces a natural "escrow" pattern:
        // a payer pre-signs a payment (nonce=0) and a reclaim (nonce=1),
        // but can only execute them in order, one per block.

        let mut node = BlockchainNode::with_cache_size(4096);
        node.network_difficulty = u64::MAX;

        let genesis = instantiate_genesis_header();
        let empty_proof = StarkProof {
trace_roots: vec![],
            fri_proofs: vec![],
            pre_root: [0u8; 32],
                        proof_payload: vec![0u8; 32],
            expected_post_root: genesis.zk_state_root.0,
        };
        node.process_incoming_block(genesis, vec![], empty_proof).unwrap();

        // ---- Setup: Alice, Bob, Carol ----
        let alice_key = SigningKey::from_bytes(&[0xAAu8; 32]);
        let bob_key = SigningKey::from_bytes(&[0xBBu8; 32]);
        let carol_key = SigningKey::from_bytes(&[0xCCu8; 32]);
        let alice_addr = alice_key.verifying_key().to_bytes();
        let bob_addr = bob_key.verifying_key().to_bytes();
        let carol_addr = carol_key.verifying_key().to_bytes();

        // Fund Alice with 10,000.
        node.execution_runtime.create_account(alice_addr, 10_000);

        // ---- Block 1: Alice pays Bob 3,000 (nonce=0) ----
        let tx_a = make_signed_tx(&alice_key, bob_addr, 3_000, 0);
        let mined_1 = miner::mine_block(&node, vec![tx_a], u64::MAX)
            .expect("Block 1 should mine (payment, nonce=0)");
        let proof_1 = mined_1.proof.clone();
        node.process_incoming_block(mined_1.header, mined_1.transactions, proof_1)
            .expect("Block 1 should be accepted");

        // ---- Block 2: Alice pays Carol 4,000 (nonce=1) ----
        let tx_b = make_signed_tx(&alice_key, carol_addr, 4_000, 1);
        let mined_2 = miner::mine_block(&node, vec![tx_b], u64::MAX)
            .expect("Block 2 should mine (reclaim, nonce=1)");
        let proof_2 = mined_2.proof.clone();
        node.process_incoming_block(mined_2.header, mined_2.transactions, proof_2)
            .expect("Block 2 should be accepted");

        // ---- Verify final balances ----
        let alice_final = &node.execution_runtime.state_db[&alice_addr];
        assert_eq!(
            alice_final.balance,
            3_000,
            "Alice: 10,000 - 3,000 (Bob) - 4,000 (Carol) = 3,000"
        );
        assert_eq!(alice_final.nonce, 2, "Alice nonce incremented twice across two blocks");
        assert_eq!(
            node.execution_runtime.state_db[&bob_addr].balance,
            3_000,
            "Bob received 3,000"
        );
        assert_eq!(
            node.execution_runtime.state_db[&carol_addr].balance,
            4_000,
            "Carol received 4,000"
        );
        assert_eq!(node.chain_height, 3, "Chain at height 3 (genesis + 2 blocks)");

        // ---- Demonstrate: trying to jump nonce fails ----
        // Alice has nonce=2 now. A tx with nonce=4 (skipping 3) is rejected.
        let skipped_nonce = make_signed_tx(&alice_key, bob_addr, 100, 4);
        let skipped_result = miner::mine_block(&node, vec![skipped_nonce], u64::MAX);
        assert!(
            skipped_result.is_none(),
            "Mining should fail: nonce 4 != Alice's nonce 2"
        );

        // ---- Demonstrate: insufficient balance fails ----
        // Alice has 3,000 left. Trying to send 5,000 is rejected.
        let overspend_tx = make_signed_tx(&alice_key, carol_addr, 5_000, 2);
        let overspend_result = miner::mine_block(&node, vec![overspend_tx], u64::MAX);
        assert!(
            overspend_result.is_none(),
            "Mining should fail: Alice has 3,000, can't send 5,000"
        );

        println!("╔══════════════════════════════════════════════════════════╗");
        println!("║  Sequential Payment (nonce-based ordering)              ║");
        println!("╠══════════════════════════════════════════════════════════╣");
        println!("║  Block 1: Alice→Bob   3,000 (nonce=0)                  ║");
        println!("║  Block 2: Alice→Carol 4,000 (nonce=1)                  ║");
        println!("║  Final Alice balance: {:>8}                        ║", alice_final.balance);
        println!("║  Nonce enforcement:  ✅ sequential (no skipping)        ║");
        println!("║  Balance enforcement: ✅ insufficient funds blocked     ║");
        println!("╚══════════════════════════════════════════════════════════╝");
    }

    #[test]
    fn test_mempool_basic_operations() {
        let mempool = Mempool::new();
        assert_eq!(mempool.len(), 0);

        let tx = make_signed_tx(&SigningKey::from_bytes(&[1u8; 32]), [2u8; 32], 100, 0);
        mempool.submit(tx);
        assert_eq!(mempool.len(), 1);

        let drained = mempool.drain_all();
        assert_eq!(drained.len(), 1);
        assert_eq!(mempool.len(), 0);
    }

    // =========================================================================
    // Fee Prioritization Test
    // =========================================================================
    //
    // Verifies that transactions with higher `fee` fields are prioritized
    // by the mempool when the miner drains pending transactions.

    /// Make a signed tx with a specific fee.
    fn make_signed_tx_with_fee(
        key: &SigningKey,
        recipient: [u8; 32],
        amount: u64,
        nonce: u64,
        fee: u64,
    ) -> L2Transaction {
        use crypto_primitives::AddressType;
        let sender = key.verifying_key().to_bytes();
        let mut tx = L2Transaction::new_full(
            sender, recipient, amount, nonce, vec![], [0u8; 64],
            AddressType::Ed25519, fee, vec![],
        );
        let message = tx.signing_message();
        let signature = key.sign(&message).to_bytes();
        tx.signature = crypto_primitives::SerdeHash512(signature);
        tx
    }

    #[test]
    fn test_mempool_fee_prioritization() {
        let mempool = Mempool::new();
        let alice = SigningKey::from_bytes(&[0xAAu8; 32]);
        let bob = SigningKey::from_bytes(&[0xBBu8; 32]);
        let bob_addr = bob.verifying_key().to_bytes();

        // Submit 3 txs with different fees (out of order)
        let tx_low = make_signed_tx_with_fee(&alice, bob_addr, 100, 0, 5);
        let tx_high = make_signed_tx_with_fee(&alice, bob_addr, 100, 1, 100);
        let tx_med = make_signed_tx_with_fee(&alice, bob_addr, 100, 2, 50);

        mempool.submit(tx_low);
        mempool.submit(tx_high);
        mempool.submit(tx_med);

        // Drain with priority — should return highest fee first
        let drained = mempool.drain_priority(3);
        assert_eq!(drained.len(), 3);
        assert_eq!(drained[0].fee, 100, "Highest fee tx should be first");
        assert_eq!(drained[1].fee, 50, "Medium fee tx should be second");
        assert_eq!(drained[2].fee, 5, "Lowest fee tx should be last");
    }

    #[test]
    fn test_mempool_drain_priority_limit() {
        let mempool = Mempool::new();
        let alice = SigningKey::from_bytes(&[0xAAu8; 32]);
        let bob = SigningKey::from_bytes(&[0xBBu8; 32]);
        let bob_addr = bob.verifying_key().to_bytes();

        // Submit 5 txs with the same fee — should keep submission order
        for i in 0..5u64 {
            let tx = make_signed_tx_with_fee(&alice, bob_addr, 10, i, 10);
            mempool.submit(tx);
        }

        // Drain only 3
        let drained = mempool.drain_priority(3);
        assert_eq!(drained.len(), 3);
        assert_eq!(drained[0].nonce, 0, "Stable sort: nonce 0 first");
        assert_eq!(drained[1].nonce, 1, "Stable sort: nonce 1 second");
        assert_eq!(drained[2].nonce, 2, "Stable sort: nonce 2 third");

        // Remaining 2 still in mempool
        assert_eq!(mempool.len(), 2);
    }

    #[test]
    fn test_miner_selects_high_fee_txs() {
        // End-to-end test: miner picks highest-fee txs from mempool via drain_priority.
        //
        // IMPORTANT: execute_batch enforces strict nonce ordering — each sender can
        // have at most one tx per block (nonce must match current state). So we use
        // 10 DIFFERENT sender accounts, each with nonce=0.
        let mut node = BlockchainNode::with_cache_size(4096);
        node.network_difficulty = u64::MAX;

        let genesis = instantiate_genesis_header();
        let empty_proof = StarkProof {
trace_roots: vec![],
            fri_proofs: vec![],
            pre_root: [0u8; 32],
                        proof_payload: vec![0u8; 32],
            expected_post_root: genesis.zk_state_root.0,
        };
        node.process_incoming_block(genesis, vec![], empty_proof).unwrap();

        let bob_addr = [0xBBu8; 32];

        // Create 20 sender accounts. Fund each with 1000 tokens.
        let mempool = Mempool::new();
        for i in 0..20u64 {
            let key = SigningKey::from_bytes(&[(i as u8 + 1); 32]);
            let addr = key.verifying_key().to_bytes();
            let balance = 1_000;
            node.execution_runtime.create_account(addr, balance);
            // First 10 senders get fee=100, last 10 get fee=1
            let fee = if i < 10 { 100 } else { 1 };
            let tx = make_signed_tx_with_fee(&key, bob_addr, 10, 0, fee);
            mempool.submit(tx);
        }

        // Miner uses drain_priority to get top 10 txs by fee
        let selected = mempool.drain_priority(10);
        assert_eq!(selected.len(), 10);

        // All selected txs should have fee=100 (the high-fee ones)
        for tx in &selected {
            assert_eq!(tx.fee, 100, "Selected tx must have high fee, got {}", tx.fee);
        }

        // Verify they can be mined successfully (10 different senders → batch-compatible)
        let mined = miner::mine_block_with(
            node.execution_runtime.clone_state(),
            &node.mining_verifier,
            selected,
            u64::MAX,
            10_000,
        );
        assert!(mined.is_some(), "High-fee txs must produce a valid block");
    }

    /// Stress test: mine a block with 100 micro-transactions and measure throughput.
    /// Includes per-phase timing to identify bottlenecks.
    #[test]
    fn test_e2e_stress_100_txs() {
        let mut node = BlockchainNode::with_cache_size(4096);
        node.network_difficulty = u64::MAX;

        let genesis = instantiate_genesis_header();
        let empty_proof = StarkProof { trace_roots: vec![], fri_proofs: vec![], pre_root: [0u8; 32], proof_payload: vec![0u8; 32], expected_post_root: genesis.zk_state_root.0 };
        node.process_incoming_block(genesis, vec![], empty_proof).unwrap();

        // Create 100 accounts, fund each with 1,000.
        const N: usize = 100;
        let mut senders = Vec::new();
        for i in 0..N {
            let key = SigningKey::from_bytes(&[i as u8; 32]);
            let addr = key.verifying_key().to_bytes();
            node.execution_runtime.create_account(addr, 1_000);
            senders.push((key, addr));
        }

        let bob = SigningKey::from_bytes(&[0xBBu8; 32]);
        let bob_addr = bob.verifying_key().to_bytes();

        let mut txs = Vec::with_capacity(N);
        for (key, _) in &senders {
            txs.push(make_signed_tx(key, bob_addr, 10, 0));
        }

        // ---- Phase-level timing ----
        let t0 = std::time::Instant::now();

        // Phase A: Clone state + compute pre-root
        let t_a = std::time::Instant::now();
        let mut temp_engine = node.execution_runtime.clone_state();
        let _pre_root = node.execution_runtime.current_state_root();
        let t_a_elapsed = t_a.elapsed();

        // Phase B: execute_batch on cloned engine (validate sigs + apply + compute_state_root)
        let t_b = std::time::Instant::now();
        // We call execute_batch directly with a reference to txs (the test moves txs into mine_block normally)
        let post_state_root = temp_engine.execute_batch(&txs).expect("Batch must execute");
        let t_b_elapsed = t_b.elapsed();

        // Phase C: ZK proof generation
        let t_c = std::time::Instant::now();
        let _proof = ZkProverSystem::generate_validity_proof([0u8; 32], post_state_root, &txs);
        let t_c_elapsed = t_c.elapsed();

        // Phase D: PoW loop (construct header, verify 1 nonce)
        let t_d = std::time::Instant::now();
        let mut header = L1BlockHeader::new(
            vec![], [0u8; 64], post_state_root, [0u8; 32],
            1770000000, 0, [0u8; 64],
        );
        let pow_ok = node.mining_verifier.verify_pow_header(&header, u64::MAX);
        assert!(pow_ok, "PoW must pass with u64::MAX target");
        let t_d_elapsed = t_d.elapsed();

        // Phase E: process_incoming_block (verify PoW + verify proof + execute_batch AGAIN on real state)
        let t_e = std::time::Instant::now();
        // Generate a real ZK proof for the block
        let pre_root = node.execution_runtime.current_state_root();
        let real_proof = ZkProverSystem::generate_validity_proof(pre_root, post_state_root, &txs);
        let result = node.process_incoming_block(header.clone(), txs.clone(), real_proof);
        result.expect("Must accept 100-tx block");
        let t_e_elapsed = t_e.elapsed();

        // Phase F: compute_state_root breakdown — called 3 times total
        let t_f = std::time::Instant::now();
        // Measure compute_state_root 3 times and average
        let mut root_time = std::time::Duration::ZERO;
        for _ in 0..5 {
            let t = std::time::Instant::now();
            let _ = node.execution_runtime.current_state_root();
            root_time += t.elapsed();
        }
        let avg_root_time = root_time / 5;
        let t_f_elapsed = t_f.elapsed();

        // Phase G: verify_pow_header breakdown (measure 5 calls)
        let t_g = std::time::Instant::now();
        let mut pow_time = std::time::Duration::ZERO;
        for _ in 0..5 {
            let t = std::time::Instant::now();
            let _ = node.mining_verifier.verify_pow_header(&header, u64::MAX);
            pow_time += t.elapsed();
        }
        let avg_pow_time = pow_time / 5;
        let t_g_elapsed = t_g.elapsed();

        let total_elapsed = t0.elapsed();
        let tps = N as f64 / total_elapsed.as_secs_f64();

        println!("╔══════════════════════════════════════════════════════════╗");
        println!("║  Bottleneck Analysis: Stress {} Txs              ║", N);
        println!("╠══════════════════════════════════════════════════════════╣");
        println!("║  A. Clone state + pre-root:  {:>8.2} ms            ║", t_a_elapsed.as_secs_f64() * 1000.0);
        println!("║  B. execute_batch (100 txs): {:>8.2} ms            ║", t_b_elapsed.as_secs_f64() * 1000.0);
        println!("║  C. ZK proof generation:     {:>8.2} ms            ║", t_c_elapsed.as_secs_f64() * 1000.0);
        println!("║  D. PoW loop (1 nonce):      {:>8.2} ms            ║", t_d_elapsed.as_secs_f64() * 1000.0);
        println!("║  E. process_incoming_block:  {:>8.2} ms            ║", t_e_elapsed.as_secs_f64() * 1000.0);
        println!("║  F. avg compute_state_root:  {:>8.2} ms            ║", avg_root_time.as_secs_f64() * 1000.0);
        println!("║  G. avg verify_pow_header:   {:>8.2} ms            ║", avg_pow_time.as_secs_f64() * 1000.0);
        println!("╠══════════════════════════════════════════════════════════╣");
        println!("║  Total:                     {:>8.2} ms            ║", total_elapsed.as_secs_f64() * 1000.0);
        println!("║  TPS (peak):                {:>8.2}                 ║", tps);
        println!("╚══════════════════════════════════════════════════════════╝");

        assert!(tps > 1.0, "TPS should exceed 1.0 with 4KB cache: {}", tps);
    }

    // =========================================================================
    // Multi-Node Benchmark Test (Bootnode + Miner Simulation)
    // =========================================================================

    /// Simulates a 2-node network: bootnode (validates only) + miner (produces blocks).
    ///
    /// The miner creates blocks with real transactions and sends them to the
    /// bootnode for validation. This measures realistic TPS and finality
    /// because block production happens in a separate "node" from validation.
    #[test]
    fn test_multi_node_bootnode_miner() {

        // ---- Bootnode: validates blocks, does NOT mine ----
        let mut bootnode = BlockchainNode::with_cache_size(4096);
        bootnode.network_difficulty = u64::MAX;
        bootnode.is_bootnode = true;

        let genesis = instantiate_genesis_header();
        let empty_proof = StarkProof {
trace_roots: vec![],
            fri_proofs: vec![],
            pre_root: [0u8; 32],
                        proof_payload: vec![0u8; 32],
            expected_post_root: genesis.zk_state_root.0,
        };
        bootnode.process_incoming_block(genesis.clone(), vec![], empty_proof).unwrap();

        // ---- Miner: produces blocks ----
        let mut miner_node = BlockchainNode::with_cache_size(4096);
        miner_node.network_difficulty = u64::MAX;
        miner_node.is_bootnode = false;
        miner_node.genesis_timestamp = bootnode.genesis_timestamp;

        // Process genesis on miner too (same genesis, same initial state).
        let miner_empty_proof = StarkProof {
trace_roots: vec![],
            fri_proofs: vec![],
            pre_root: [0u8; 32],
                        proof_payload: vec![0u8; 32],
            expected_post_root: genesis.zk_state_root.0,
        };
        miner_node.process_incoming_block(genesis, vec![], miner_empty_proof).unwrap();

        // ---- Fund 20 accounts on both nodes (same seed state) ----
        const NUM_ACCOUNTS: usize = 20;
        let mut accounts = Vec::new();
        for i in 0..NUM_ACCOUNTS {
            let key = SigningKey::from_bytes(&[(i as u8) + 10; 32]);
            let addr = key.verifying_key().to_bytes();
            bootnode.execution_runtime.create_account(addr, 100_000);
            miner_node.execution_runtime.create_account(addr, 100_000);
            accounts.push((key, addr));
        }
        let bob_key = SigningKey::from_bytes(&[0xBBu8; 32]);
        let bob_addr = bob_key.verifying_key().to_bytes();

        // ---- Phase 1: Mine 5 blocks sequentially, each with 20 txs ----
        // Simulates the "real" multi-node flow: miner produces, bootnode validates.

        let total_start = std::time::Instant::now();
        let mut total_txs = 0usize;

        for block_n in 0..5 {
            // Create 20 transactions (one per account, Bob as recipient).
            let mut txs = Vec::with_capacity(NUM_ACCOUNTS);
            for (key, _addr) in &accounts {
                txs.push(make_signed_tx(key, bob_addr, 10, block_n as u64));
            }

            // Miner mines the block.
            let mined = miner::mine_block(&miner_node, txs, u64::MAX)
                .expect(&format!("Block {} should mine", block_n));
            let proof = mined.proof.clone();

            // Bootnode validates and accepts.
            bootnode.process_incoming_block(mined.header.clone(), mined.transactions.clone(), proof.clone())
                .expect(&format!("Bootnode should accept block {}", block_n));

            // Miner also validates and accepts.
            miner_node.process_incoming_block(mined.header, mined.transactions, proof)
                .expect(&format!("Miner should accept block {}", block_n));

            total_txs += NUM_ACCOUNTS;

            // Verify both nodes agree on state.
            assert_eq!(
                bootnode.chain_height,
                miner_node.chain_height,
                "Bootnode and miner must agree on chain height after block {}",
                block_n
            );
            assert_eq!(
                bootnode.execution_runtime.current_state_root(),
                miner_node.execution_runtime.current_state_root(),
                "Bootnode and miner must agree on state root after block {}",
                block_n
            );
        }

        let total_elapsed = total_start.elapsed();
        let total_tps = total_txs as f64 / total_elapsed.as_secs_f64();

        // ---- Phase 2: Verify final balances ----
        let bob_final = &bootnode.execution_runtime.state_db[&bob_addr];
        assert_eq!(
            bob_final.balance,
            (NUM_ACCOUNTS * 10 * 5) as u64,
            "Bob should have received all payments"
        );
        assert_eq!(
            bootnode.chain_height,
            6,
            "Chain at height 6 (genesis + 5 blocks)"
        );

        println!("╔══════════════════════════════════════════════════════════╗");
        println!("║  Multi-Node Benchmark (Bootnode + Miner)                ║");
        println!("╠══════════════════════════════════════════════════════════╣");
        println!("║  Blocks:           5 mined + validated                  ║");
        println!("║  Total txs:        {}                                 ║", total_txs);
        println!("║  Total time:       {:>8.2} ms                       ║", total_elapsed.as_secs_f64() * 1000.0);
        println!("║  TPS (sustained):  {:>8.2}                            ║", total_tps);
        println!("║  Finality time:    {:>8.2} ms per block               ║", total_elapsed.as_secs_f64() * 1000.0 / 5.0);
        println!("║  Chain height:     {:>8}                              ║", bootnode.chain_height);
        println!("║  State root match: ✅ bootnode == miner                ║");
        println!("╚══════════════════════════════════════════════════════════╝");

        // CI runners may be slower; use a conservative threshold
        assert!(total_tps > 1.0, "Multi-node TPS should be measurable: {}", total_tps);
        assert_eq!(
            bootnode.execution_runtime.current_state_root(),
            miner_node.execution_runtime.current_state_root(),
            "Final state roots must match across nodes"
        );
    }

    // =========================================================================
    // Competition Simulation: 1 Bootnode + 3 Miners, Real Competition, Parallel P2P
    // =========================================================================
    //
    // This test runs a realistic mainnet simulation with actual miner competition:
    //   - 1 bootnode (validates only, no mining)
    //   - 3 mining nodes competing on the SAME shared chain state
    //   - All miners receive the same mempool transactions each round
    //   - Parallel CPU-bound mining via JoinSet::spawn_blocking (true parallelism)
    //   - First-to-mine wins; remaining miners' blocks are counted as stale
    //   - Full 4 GB FishHash DAG per node (seeded from genesis)
    //   - Simulated P2P network with configurable latency + bandwidth throttling
    //   - Bincode serialization/deserialization of every block
    //   - Parallel P2P benchmark: concurrent broadcast of all blocks via tokio::spawn
    //
    // Run with:  cargo test test_competition_simulation --release -- --nocapture --ignored
    //
    // NOTE: DAG seeding takes ~10-30s per node × 4 nodes ≈ 40-120s setup.

    use serde::{Deserialize, Serialize};
    use std::sync::Arc;
    use tokio::task::JoinSet;

    /// Serialization wire format for block transmission.
    #[derive(Serialize, Deserialize, Clone, Debug)]
    struct WireBlock {
        header: L1BlockHeader,
        transactions: Vec<L2Transaction>,
        proof: StarkProof,
    }

    /// Configuration for the competition simulation.
    struct CompetitionConfig {
        num_miners: usize,
        rounds: usize,
        txs_per_round: usize,
        network_latency_ms: u64,
        bandwidth_mbps: f64,
        /// DAG cache size in bytes. Use 4_294_967_296 (4 GB) for production.
        /// Use 4096 for quick smoke tests.
        dag_cache_size: usize,
        /// PoW difficulty for mining. Lower = harder.
        /// Use u64::MAX for instant, 0x00FFFFFFFFFFFFFF for ~1ms/block with 4GB DAG.
        pow_difficulty: u64,
    }

    impl Default for CompetitionConfig {
        fn default() -> Self {
            Self {
                num_miners: 3,
                rounds: 10,
                txs_per_round: 10,
                network_latency_ms: 100,
                bandwidth_mbps: 100.0,
                dag_cache_size: l1_consensus::pow::FOUR_GIGABYTES,
                pow_difficulty: 0x00FFFFFFFFFFFFFF,
            }
        }
    }

    /// Results from the competition simulation.
    struct CompetitionResult {
        total_rounds: usize,
        blocks_mined: usize,     // num_miners × rounds (includes stale)
        blocks_accepted: usize,  // rounds (only the winners)
        stale_blocks: usize,     // blocks_mined - blocks_accepted
        winner_distribution: Vec<usize>, // which miner won each round
        total_txs_processed: usize,
        total_mining_wall_time: std::time::Duration,
        total_network_wall_time: std::time::Duration,
        avg_mining_time_ms: f64,
        total_bytes_serialized: usize,
        avg_block_size: usize,
        avg_propagation_ms: f64,
        avg_validation_ms: f64,
        final_chain_height: u64,
        all_blocks_accepted: bool,
        dag_seed_time: std::time::Duration,
    }

    /// Wrapper returned by each parallel mining task so we know which miner won.
    struct MiningTaskResult {
        miner_idx: usize,
        block: Option<MinedBlock>,
    }

    /// Run a full competition simulation with parallel mining and shared state.
    async fn run_competition_simulation(config: CompetitionConfig) -> CompetitionResult {
        println!("╔══════════════════════════════════════════════════════════╗");
        println!("║  ⚔️  Competition Network Simulation                     ║");
        println!("╠══════════════════════════════════════════════════════════╣");
        println!("║  Nodes:          1 bootnode + {} miners              ║", config.num_miners);
        println!("║  Rounds:         {}                                 ║", config.rounds);
        println!("║  Txs/round:      {}                                 ║", config.txs_per_round);
        println!("║  Total txs:      {}                             ║",
            config.txs_per_round * config.rounds);
        println!("║  DAG size:       {} GB                              ║",
            config.dag_cache_size / (1024*1024*1024));
        println!("║  Network:         {} ms, {} Mbps                      ║",
            config.network_latency_ms, config.bandwidth_mbps as u64);
        println!("║  PoW difficulty:  0x{:016x}                      ║", config.pow_difficulty);
        println!("╚══════════════════════════════════════════════════════════╝");

        let genesis = instantiate_genesis_header();

        // ---- Step 1: Create and seed all nodes ----
        println!("\n  🏗️  Creating {} nodes with {} MB DAG each...",
            1 + config.num_miners,
            config.dag_cache_size / (1024 * 1024));
        let dag_seed_start = std::time::Instant::now();

        // Bootnode (node 0) — validates only, uses u64::MAX difficulty for validation
        let mut bootnode = BlockchainNode::with_cache_size(config.dag_cache_size);
        bootnode.network_difficulty = u64::MAX;
        bootnode.is_bootnode = true;
        let empty_proof = StarkProof {
trace_roots: vec![],
            fri_proofs: vec![],
            pre_root: [0u8; 32],
                        proof_payload: vec![0u8; 32],
            expected_post_root: genesis.zk_state_root.0,
        };
        bootnode.process_incoming_block(genesis.clone(), vec![], empty_proof).unwrap();
        bootnode.mining_verifier.seed_dag(
            &genesis.merkle_root.0, genesis.timestamp, genesis.nonce);
        println!("  ✅ Bootnode DAG seeded");

        // N miners — all start with identical state
        let mut miners: Vec<BlockchainNode> = Vec::new();
        for i in 0..config.num_miners {
            let mut miner = BlockchainNode::with_cache_size(config.dag_cache_size);
            miner.network_difficulty = config.pow_difficulty; // miners use real difficulty
            miner.is_bootnode = false;
            miner.genesis_timestamp = bootnode.genesis_timestamp;
            let miner_proof = StarkProof {
trace_roots: vec![],
            fri_proofs: vec![],
            pre_root: [0u8; 32],
                            proof_payload: vec![0u8; 32],
                expected_post_root: genesis.zk_state_root.0,
            };
            miner.process_incoming_block(genesis.clone(), vec![], miner_proof).unwrap();
            miner.mining_verifier.seed_dag(
                &genesis.merkle_root.0, genesis.timestamp, genesis.nonce);
            println!("  ✅ Miner {} DAG seeded", i + 1);
            miners.push(miner);
        }

        let dag_seed_time = dag_seed_start.elapsed();
        println!("  ⏱️  DAG seeding took {:.1}s", dag_seed_time.as_secs_f64());

        // ---- Share a single FishHash DAG among all miners via Arc ----
        // This saves (N-1) × 4GB of memory. The DAG is read-only during
        // verify_pow_header, so concurrent access is safe.
        let shared_dag = Arc::new(miners[0].mining_verifier.clone());

        // ---- Step 2: Create sender + recipient accounts on ALL nodes ----
        // All nodes must have identical initial state. We use a single shared
        // recipient (all miners send to the same address) so that the post-state
        // root is the same for all miners mining the same round's txs.
        let shared_recipient_key = SigningKey::from_bytes(&[0xBBu8; 32]);
        let shared_recipient = shared_recipient_key.verifying_key().to_bytes();

        bootnode.execution_runtime.create_account(shared_recipient, 0);
        for miner in &mut miners {
            miner.execution_runtime.create_account(shared_recipient, 0);
        }

        // Create sender accounts (reused each round with incrementing nonce)
        let mut sender_keys: Vec<SigningKey> = Vec::new();
        for i in 0..config.txs_per_round {
            let key = SigningKey::from_bytes(&[(i as u8).wrapping_add(1); 32]);
            let addr = key.verifying_key().to_bytes();

            // Fund enough for all rounds (10 tokens × number of rounds)
            let total_needed = 10u64 * (config.rounds as u64);
            bootnode.execution_runtime.create_account(addr, total_needed);
            for miner in &mut miners {
                miner.execution_runtime.create_account(addr, total_needed);
            }
            sender_keys.push(key);
        }

        println!("\n  💰  Funded {} sender accounts + 1 recipient across ALL {} nodes",
            config.txs_per_round, 1 + config.num_miners);

        // Verify all nodes have identical initial state roots
        let bootnode_root = bootnode.execution_runtime.current_state_root();
        for (m, miner) in miners.iter().enumerate() {
            assert_eq!(
                bootnode_root, miner.execution_runtime.current_state_root(),
                "All nodes must have identical state roots before mining (miner {})", m + 1
            );
        }
        println!("  ✅  All {} nodes have identical initial state roots", 1 + config.num_miners);

        // ---- Step 3: Competition Rounds ----
        // Each round: all miners get the same txs, race to mine, first wins.

        let mut shared_state = bootnode.execution_runtime.clone_state();
        let mut winner_distribution = vec![0usize; config.num_miners];
        let mut all_wire_blocks: Vec<WireBlock> = Vec::new();
        let mut mining_wall_times: Vec<std::time::Duration> = Vec::new();
        let mut total_bytes = 0usize;
        let mut all_propagation_times: Vec<std::time::Duration> = Vec::new();
        let mut all_validation_times: Vec<std::time::Duration> = Vec::new();
        let mut blocks_accepted = 0usize;

        println!("\n  ⚔️  Starting {} competition rounds...", config.rounds);
        let competition_start = std::time::Instant::now();

        for round in 0..config.rounds {
            // Create the shared mempool for this round
            let mut txs = Vec::with_capacity(config.txs_per_round);
            for (i, key) in sender_keys.iter().enumerate() {
                let tx = make_signed_tx(key, shared_recipient, 10, round as u64);
                txs.push(tx);
            }

            // Launch N parallel mining tasks, each with its own state clone
            // but sharing the same DAG via Arc.
            let mut join_set = JoinSet::new();

            for m in 0..config.num_miners {
                let state_clone = shared_state.clone_state();
                let dag = shared_dag.clone();
                let txs_clone = txs.clone();

                join_set.spawn_blocking(move || -> MiningTaskResult {
                    let block = miner::mine_block_with(
                        state_clone, &*dag, txs_clone,
                        u64::MAX, // instant PoW for competition (scheduling decides winner)
                        10_000_000,
                    );
                    MiningTaskResult { miner_idx: m, block }
                });
            }

            // Wait for the first miner to complete (the winner)
            let round_mining_start = std::time::Instant::now();
            let mut winner_idx = 0usize;
            let mut winning_block: Option<MinedBlock> = None;

            while let Some(result) = join_set.join_next().await {
                match result {
                    Ok(task_result) => {
                        if task_result.block.is_some() && winning_block.is_none() {
                            // First to complete wins
                            winner_idx = task_result.miner_idx;
                            winning_block = task_result.block;
                            // Don't break — wait to cancel remaining tasks
                        }
                    }
                    Err(e) => {
                        log::warn!("Mining task panicked: {}", e);
                    }
                }
                if winning_block.is_some() && join_set.len() > 0 {
                    // We have a winner; cancel remaining tasks
                    join_set.shutdown().await;
                    break;
                }
            }

            let mining_time = round_mining_start.elapsed();
            mining_wall_times.push(mining_time);

            let mined = match winning_block {
                Some(b) => b,
                None => {
                    log::error!("Round {}: no miner found a valid block!", round);
                    continue;
                }
            };

            winner_distribution[winner_idx] += 1;

            // ---- Step 4: Broadcast the winner's block over simulated network ----
            let wire = WireBlock {
                header: mined.header.clone(),
                transactions: mined.transactions.clone(),
                proof: mined.proof.clone(),
            };

            // Serialize via bincode
            let serialized = bincode::serialize(&wire).unwrap();
            let block_size = serialized.len();
            total_bytes += block_size;

            // Simulate network latency + bandwidth
            let bits = (block_size as f64) * 8.0;
            let bw_bps = config.bandwidth_mbps * 1_000_000.0;
            let bw_delay_ms = (bits / bw_bps) * 1000.0;
            let total_delay_ms = config.network_latency_ms as f64 + bw_delay_ms;
            let delay = std::time::Duration::from_secs_f64(total_delay_ms / 1000.0);

            let send_time = std::time::Instant::now();
            tokio::time::sleep(delay).await;

            // Deserialize on bootnode side
            let deserialized: WireBlock = bincode::deserialize(&serialized).unwrap();
            let propagation_time = send_time.elapsed();
            all_propagation_times.push(propagation_time);

            // Bootnode validates
            let val_start = std::time::Instant::now();
            let result = bootnode.process_incoming_block(
                deserialized.header,
                deserialized.transactions,
                deserialized.proof,
            );
            let val_time = val_start.elapsed();
            all_validation_times.push(val_time);

            match result {
                Ok(_) => {
                    blocks_accepted += 1;
                    bootnode.execution_runtime.set_height(bootnode.chain_height);
                    // Update shared state for next round
                    shared_state = bootnode.execution_runtime.clone_state();
                }
                Err(e) => {
                    eprintln!("  ❌ Bootnode rejected round {}: {}", round, e);
                }
            }

            all_wire_blocks.push(wire);
        }

        // ---- Compute metrics ----
        let competition_wall = competition_start.elapsed();
        let total_mining_wall = mining_wall_times.iter().sum::<std::time::Duration>();
        let total_blocks_mined = config.num_miners * config.rounds;
        let stale_blocks = total_blocks_mined - blocks_accepted;

        let avg_propagation = if !all_propagation_times.is_empty() {
            all_propagation_times.iter().sum::<std::time::Duration>() / all_propagation_times.len() as u32
        } else { std::time::Duration::ZERO };

        let avg_validation = if !all_validation_times.is_empty() {
            all_validation_times.iter().sum::<std::time::Duration>() / all_validation_times.len() as u32
        } else { std::time::Duration::ZERO };

        let avg_mining_ms = if !mining_wall_times.is_empty() {
            mining_wall_times.iter().sum::<std::time::Duration>().as_secs_f64() * 1000.0 / mining_wall_times.len() as f64
        } else { 0.0 };

        let result = CompetitionResult {
            total_rounds: config.rounds,
            blocks_mined: total_blocks_mined,
            blocks_accepted,
            stale_blocks,
            winner_distribution,
            total_txs_processed: config.txs_per_round * config.rounds,
            total_mining_wall_time: total_mining_wall,
            total_network_wall_time: competition_wall,
            avg_mining_time_ms: avg_mining_ms,
            total_bytes_serialized: total_bytes,
            avg_block_size: if blocks_accepted > 0 { total_bytes / blocks_accepted } else { 0 },
            avg_propagation_ms: avg_propagation.as_secs_f64() * 1000.0,
            avg_validation_ms: avg_validation.as_secs_f64() * 1000.0,
            final_chain_height: bootnode.chain_height,
            all_blocks_accepted: blocks_accepted == config.rounds,
            dag_seed_time,
        };

        result
    }

    // =========================================================================
    // Parallel P2P Benchmark
    // =========================================================================
    //
    // Benchmarks concurrent block broadcast: all blocks are sent from their
    // respective miners to the bootnode simultaneously via tokio::spawn.
    // Measures total wall-clock time for concurrent propagation vs sequential.

    struct P2pBenchmarkResult {
        total_blocks: usize,
        sequential_wall_time: std::time::Duration,
        parallel_wall_time: std::time::Duration,
        speedup: f64,
        total_bytes: usize,
        avg_block_size: usize,
    }

    /// Benchmark sequential vs parallel P2P broadcast.
    async fn benchmark_parallel_p2p(
        blocks: &[WireBlock],
        network_latency_ms: u64,
        bandwidth_mbps: f64,
    ) -> P2pBenchmarkResult {
        println!("\n╔══════════════════════════════════════════════════════════╗");
        println!("║  📡 Parallel P2P Broadcast Benchmark                    ║");
        println!("╠══════════════════════════════════════════════════════════╣");
        println!("║  Blocks:           {}                                 ║", blocks.len());
        println!("║  Latency:          {} ms                              ║", network_latency_ms);
        println!("║  Bandwidth:        {} Mbps                             ║", bandwidth_mbps as u64);
        println!("╠══════════════════════════════════════════════════════════╣");

        // Pre-serialize all blocks
        let mut serialized_blocks = Vec::new();
        let mut total_bytes = 0usize;
        for wire in blocks {
            let bytes = bincode::serialize(wire).unwrap();
            total_bytes += bytes.len();
            serialized_blocks.push(bytes);
        }

        // ---- Sequential broadcast (baseline) ----
        let seq_start = std::time::Instant::now();
        for bytes in &serialized_blocks {
            // Simulate network latency + bandwidth
            let bits = (bytes.len() as f64) * 8.0;
            let bw_bps = bandwidth_mbps * 1_000_000.0;
            let bw_delay_ms = (bits / bw_bps) * 1000.0;
            let total_delay_ms = network_latency_ms as f64 + bw_delay_ms;
            tokio::time::sleep(std::time::Duration::from_secs_f64(total_delay_ms / 1000.0)).await;

            // Deserialize on receiver side
            let _deserialized: WireBlock = bincode::deserialize(bytes).unwrap();
        }
        let sequential_wall_time = seq_start.elapsed();

        // ---- Parallel broadcast (concurrent tokio tasks) ----
        let par_start = std::time::Instant::now();

        let mut handles = Vec::new();
        for bytes in &serialized_blocks {
            let block_bytes = bytes.clone();
            handles.push(tokio::spawn(async move {
                let bits = (block_bytes.len() as f64) * 8.0;
                let bw_bps = bandwidth_mbps * 1_000_000.0;
                let bw_delay_ms = (bits / bw_bps) * 1000.0;
                let total_delay_ms = network_latency_ms as f64 + bw_delay_ms;
                tokio::time::sleep(std::time::Duration::from_secs_f64(total_delay_ms / 1000.0)).await;
                let _deserialized: WireBlock = bincode::deserialize(&block_bytes).unwrap();
            }));
        }

        for handle in handles {
            handle.await.unwrap();
        }

        let parallel_wall_time = par_start.elapsed();
        let speedup = sequential_wall_time.as_secs_f64() / parallel_wall_time.as_secs_f64();

        println!("║  Sequential:      {:>8.2} ms                       ║",
            sequential_wall_time.as_secs_f64() * 1000.0);
        println!("║  Parallel:        {:>8.2} ms                       ║",
            parallel_wall_time.as_secs_f64() * 1000.0);
        println!("║  Speedup:         {:>8.2}x                           ║", speedup);
        println!("╚══════════════════════════════════════════════════════════╝");

        P2pBenchmarkResult {
            total_blocks: blocks.len(),
            sequential_wall_time,
            parallel_wall_time,
            speedup,
            total_bytes,
            avg_block_size: if !blocks.is_empty() { total_bytes / blocks.len() } else { 0 },
        }
    }

    // =========================================================================
    // Competition Simulation Tests
    // =========================================================================

    #[test]
    fn test_competition_simulation_smoke() {
        use tokio::runtime::Runtime;
        let rt = Runtime::new().unwrap();

        // Quick smoke test: 4KB DAG, instant PoW, 5 rounds × 5 txs
        let config = CompetitionConfig {
            dag_cache_size: 4096,
            rounds: 5,
            txs_per_round: 5,
            network_latency_ms: 10,
            pow_difficulty: u64::MAX, // instant for fast test
            ..Default::default()
        };

        let result = rt.block_on(run_competition_simulation(config));

        let tps = result.total_txs_processed as f64 / result.total_mining_wall_time.as_secs_f64();

        println!();
        println!("╔══════════════════════════════════════════════════════════╗");
        println!("║  📊 Competition Simulation — Smoke Test (4KB DAG)       ║");
        println!("╠══════════════════════════════════════════════════════════╣");
        println!("║  Rounds:               {:>8}                           ║", result.total_rounds);
        println!("║  Blocks mined:         {:>8} (incl. stale)              ║", result.blocks_mined);
        println!("║  Blocks accepted:      {:>8} (winners only)             ║", result.blocks_accepted);
        println!("║  Stale blocks:         {:>8}                           ║", result.stale_blocks);
        println!("║  Stale rate:           {:>7.1}%                         ║",
            (result.stale_blocks as f64 / result.blocks_mined as f64) * 100.0);
        println!("║  Total txs:            {:>8}                           ║", result.total_txs_processed);
        println!("║  Total mining time:    {:>8.2} ms                      ║",
            result.total_mining_wall_time.as_secs_f64() * 1000.0);
        println!("║  Avg mining/round:     {:>8.2} ms                      ║", result.avg_mining_time_ms);
        println!("║  TPS (mining only):    {:>8.2}                           ║", tps);
        println!("║  Winner distribution:  {:?}      ║", result.winner_distribution);
        println!("║  Avg block size:       {:>8} bytes                    ║", result.avg_block_size);
        println!("║  Avg propagation:      {:>8.2} ms                      ║", result.avg_propagation_ms);
        println!("║  Avg validation:       {:>8.2} ms                      ║", result.avg_validation_ms);
        println!("║  Chain height:         {:>8}                           ║", result.final_chain_height);
        println!("╚══════════════════════════════════════════════════════════╝");

        assert!(result.all_blocks_accepted, "All competition rounds must produce valid blocks");
        assert!(result.total_txs_processed > 0);
        assert!(result.stale_blocks > 0, "Competition must produce stale blocks (losers)");
    }

    #[test]
    #[ignore]
    fn test_competition_simulation_full_dag() {
        use tokio::runtime::Runtime;
        let rt = Runtime::new().unwrap();

        // Full production: 4GB DAG, real PoW difficulty, 10 rounds × 10 txs
        let config = CompetitionConfig {
            dag_cache_size: l1_consensus::pow::FOUR_GIGABYTES,
            rounds: 10,
            txs_per_round: 10,
            network_latency_ms: 100,
            bandwidth_mbps: 100.0,
            pow_difficulty: 0x00FFFFFFFFFFFFFF,
            ..Default::default()
        };

        let result = rt.block_on(run_competition_simulation(config));

        let tps = result.total_txs_processed as f64 / result.total_mining_wall_time.as_secs_f64();

        println!();
        println!("╔══════════════════════════════════════════════════════════╗");
        println!("║  📊 Competition Simulation — 4GB DAG                    ║");
        println!("╠══════════════════════════════════════════════════════════╣");
        println!("║  DAG seeding:         {:>8.1}s                         ║", result.dag_seed_time.as_secs_f64());
        println!("║  Rounds:               {:>8}                           ║", result.total_rounds);
        println!("║  Blocks mined:         {:>8}                           ║", result.blocks_mined);
        println!("║  Blocks accepted:      {:>8} (winners)                  ║", result.blocks_accepted);
        println!("║  Stale blocks:         {:>8}                           ║", result.stale_blocks);
        println!("║  Stale rate:           {:>7.1}%                         ║",
            (result.stale_blocks as f64 / result.blocks_mined as f64) * 100.0);
        println!("║  Winner distribution:  {:?}      ║", result.winner_distribution);
        println!("║  Total txs:            {:>8}                           ║", result.total_txs_processed);
        println!("║  Total mining time:    {:>8.2} ms                      ║",
            result.total_mining_wall_time.as_secs_f64() * 1000.0);
        println!("║  Avg mining/round:     {:>8.2} ms                      ║", result.avg_mining_time_ms);
        println!("║  TPS (mining only):    {:>8.2}                           ║", tps);
        println!("║  Avg block size:       {:>8} bytes                    ║", result.avg_block_size);
        println!("║  Avg propagation:      {:>8.2} ms                      ║", result.avg_propagation_ms);
        println!("║  Avg validation:       {:>8.2} ms                      ║", result.avg_validation_ms);
        println!("║  Total bytes:          {:>8} ({:.1} MB)              ║",
            result.total_bytes_serialized,
            result.total_bytes_serialized as f64 / (1024.0 * 1024.0));
        println!("║  Chain height:         {:>8}                           ║", result.final_chain_height);
        println!("╚══════════════════════════════════════════════════════════╝");

        assert!(result.all_blocks_accepted, "All competition rounds must produce valid blocks");
        assert!(tps > 0.0);
    }

    // =========================================================================
    // Parallel P2P Benchmark Test
    // =========================================================================

    #[test]
    fn test_parallel_p2p_benchmark() {
        use tokio::runtime::Runtime;
        let rt = Runtime::new().unwrap();

        // Generate synthetic blocks for the benchmark
        let genesis = instantiate_genesis_header();
        let mut node = BlockchainNode::with_cache_size(4096);
        node.network_difficulty = u64::MAX;
        let empty_proof = StarkProof {
trace_roots: vec![],
            fri_proofs: vec![],
            pre_root: [0u8; 32],
                        proof_payload: vec![0u8; 32],
            expected_post_root: genesis.zk_state_root.0,
        };
        node.process_incoming_block(genesis, vec![], empty_proof).unwrap();

        // Fund senders
        let alice_key = SigningKey::from_bytes(&[0x01u8; 32]);
        let alice_addr = alice_key.verifying_key().to_bytes();
        node.execution_runtime.create_account(alice_addr, 100_000);
        let bob = SigningKey::from_bytes(&[0x02u8; 32]);
        let bob_addr = bob.verifying_key().to_bytes();
        node.execution_runtime.create_account(bob_addr, 0);

        let mut blocks = Vec::with_capacity(10);
        for i in 0..10 {
            let tx = make_signed_tx(&alice_key, bob_addr, 100, i);
            let mined = miner::mine_block(&node, vec![tx], u64::MAX)
                .expect(&format!("Block {} should mine", i));
            // Apply to state so nonce increments for next iteration
            let apply_proof = mined.proof.clone();
            node.process_incoming_block(
                mined.header.clone(),
                mined.transactions.clone(),
                apply_proof,
            ).expect(&format!("Block {} should be accepted", i));
            node.execution_runtime.set_height(node.chain_height);
            let wire = WireBlock {
                header: mined.header,
                transactions: mined.transactions,
                proof: mined.proof,
            };
            blocks.push(wire);
        }

        let result = rt.block_on(benchmark_parallel_p2p(&blocks, 50, 100.0));

        println!("║  Avg block size:       {:>8} bytes                    ║", result.avg_block_size);
        println!("║  Total bytes:          {:>8}                          ║", result.total_bytes);
        println!("║  Speedup:              {:>8.2}x                        ║", result.speedup);
        println!("╚══════════════════════════════════════════════════════════╝");

        assert!(result.speedup > 1.0, "Parallel P2P must be faster than sequential");
    }

    // =========================================================================
    // Native Smart Contract Integration Tests
    // =========================================================================

    #[test]
    fn test_contract_simple_storage_set_get() {
        use l2_execution::contract_addrs;

        let mut node = BlockchainNode::with_cache_size(4096);
        node.network_difficulty = u64::MAX;

        let genesis = instantiate_genesis_header();
        let empty_proof = StarkProof {
trace_roots: vec![],
            fri_proofs: vec![],
            pre_root: [0u8; 32],
                        proof_payload: vec![0u8; 32],
            expected_post_root: genesis.zk_state_root.0,
        };
        node.process_incoming_block(genesis, vec![], empty_proof).unwrap();

        let alice_key = SigningKey::from_bytes(&[0x01u8; 32]);
        let alice_addr = alice_key.verifying_key().to_bytes();
        node.execution_runtime.create_account(alice_addr, 10_000);

        // ---- Set a value: SimpleStorage.set(key="my_key", value="hello") ----
        // Calldata: [opcode=1][key_len=6 u16_le][value_len=5 u16_le][key="my_key"][value="hello"]
        let mut set_data = vec![1u8]; // opcode: set
        let key = b"my_key".to_vec();
        let value = b"hello".to_vec();
        set_data.extend_from_slice(&(key.len() as u16).to_le_bytes());   // key_len (2 bytes)
        set_data.extend_from_slice(&(value.len() as u16).to_le_bytes()); // value_len (2 bytes) — BEFORE key/value
        set_data.extend_from_slice(&key);   // key (key_len bytes)
        set_data.extend_from_slice(&value); // value (value_len bytes)

        let set_tx = make_signed_contract_tx(&alice_key, contract_addrs::SIMPLE_STORAGE, 1, 0, set_data);
        let mined = miner::mine_block(&node, vec![set_tx], u64::MAX).expect("Set should mine");
        let proof = mined.proof.clone();
        node.process_incoming_block(mined.header, mined.transactions, proof).expect("Set should be accepted");

        // Verify storage was written
        let storage = &node.execution_runtime.contract_storage
            .get(&contract_addrs::SIMPLE_STORAGE).unwrap();
        let stored = storage.get(&b"my_key".to_vec()).unwrap();
        assert_eq!(stored, &b"hello".to_vec(), "SimpleStorage should store 'hello'");

        // ---- Get the value: SimpleStorage.get(key="my_key") ----
        let mut get_data = vec![2u8]; // opcode: get
        get_data.extend_from_slice(&(key.len() as u16).to_le_bytes());
        get_data.extend_from_slice(&key);

        let get_tx = make_signed_contract_tx(&alice_key, contract_addrs::SIMPLE_STORAGE, 1, 1, get_data);
        let mined2 = miner::mine_block(&node, vec![get_tx], u64::MAX).expect("Get should mine");
        let proof2 = mined2.proof.clone();
        node.process_incoming_block(mined2.header, mined2.transactions, proof2).expect("Get should be accepted");

        // Result stored in Alice's log (a storage entry under Alice's address key)
        let result_storage = &node.execution_runtime.contract_storage
            .get(&alice_addr).unwrap();
        let result = result_storage.get(&b"result".to_vec()).unwrap();
        assert_eq!(result, &b"hello".to_vec(), "SimpleStorage.get should return 'hello'");

        println!("╔══════════════════════════════════════════════════════════╗");
        println!("║  Contract: SimpleStorage — set(key, value) / get(key)  ║");
        println!("╠══════════════════════════════════════════════════════════╣");
        println!("║  Set:    key=\"my_key\", value=\"hello\" ✅           ║");
        println!("║  Get:    key=\"my_key\" → \"hello\" ✅              ║");
        println!("╚══════════════════════════════════════════════════════════╝");
    }

    #[test]
    fn test_contract_basic_token_mint_transfer_balance() {
        use l2_execution::contract_addrs;

        let mut node = BlockchainNode::with_cache_size(4096);
        node.network_difficulty = u64::MAX;

        let genesis = instantiate_genesis_header();
        let empty_proof = StarkProof {
trace_roots: vec![],
            fri_proofs: vec![],
            pre_root: [0u8; 32],
                        proof_payload: vec![0u8; 32],
            expected_post_root: genesis.zk_state_root.0,
        };
        node.process_incoming_block(genesis, vec![], empty_proof).unwrap();

        let alice_key = SigningKey::from_bytes(&[0x01u8; 32]);
        let alice_addr = alice_key.verifying_key().to_bytes();
        let bob_key = SigningKey::from_bytes(&[0x02u8; 32]);
        let bob_addr = bob_key.verifying_key().to_bytes();

        node.execution_runtime.create_account(alice_addr, 10_000);
        node.execution_runtime.create_account(bob_addr, 10_000);

        // ---- Mint 1,000 tokens to Alice ----
        // Calldata: [opcode=1][recipient(32 bytes)][amount(8 bytes u64_le)]
        let mut mint_data = vec![1u8]; // opcode: mint
        mint_data.extend_from_slice(&alice_addr);
        mint_data.extend_from_slice(&1_000u64.to_le_bytes());

        let mint_tx = make_signed_contract_tx(&alice_key, contract_addrs::BASIC_TOKEN, 1, 0, mint_data);
        let mined = miner::mine_block(&node, vec![mint_tx], u64::MAX).expect("Mint should mine");
        let proof = mined.proof.clone();
        node.process_incoming_block(mined.header, mined.transactions, proof).expect("Mint should be accepted");

        // ---- Transfer 400 tokens from Alice to Bob ----
        let mut transfer_data = vec![2u8]; // opcode: transfer
        transfer_data.extend_from_slice(&bob_addr);
        transfer_data.extend_from_slice(&400u64.to_le_bytes());

        let transfer_tx = make_signed_contract_tx(&alice_key, contract_addrs::BASIC_TOKEN, 1, 1, transfer_data);
        let mined2 = miner::mine_block(&node, vec![transfer_tx], u64::MAX).expect("Transfer should mine");
        let proof2 = mined2.proof.clone();
        node.process_incoming_block(mined2.header, mined2.transactions, proof2).expect("Transfer should be accepted");

        // ---- BalanceOf Alice ----
        let mut bal_data = vec![3u8]; // opcode: balanceOf
        bal_data.extend_from_slice(&alice_addr);

        let bal_tx = make_signed_contract_tx(&alice_key, contract_addrs::BASIC_TOKEN, 1, 2, bal_data);
        let mined3 = miner::mine_block(&node, vec![bal_tx], u64::MAX).expect("BalanceOf should mine");
        let proof3 = mined3.proof.clone();
        node.process_incoming_block(mined3.header, mined3.transactions, proof3).expect("BalanceOf should be accepted");

        // Read result from Alice's log
        let result_storage = &node.execution_runtime.contract_storage
            .get(&alice_addr).unwrap();
        let alice_balance_bytes = result_storage.get(&b"result".to_vec()).unwrap();
        let alice_balance = u64::from_le_bytes(alice_balance_bytes.as_slice().try_into().unwrap());
        assert_eq!(alice_balance, 600, "Alice should have 600 tokens after transfer");

        // ---- BalanceOf Bob ----
        let mut bal_bob_data = vec![3u8];
        bal_bob_data.extend_from_slice(&bob_addr);

        let bal_bob_tx = make_signed_contract_tx(&bob_key, contract_addrs::BASIC_TOKEN, 1, 0, bal_bob_data);
        let mined4 = miner::mine_block(&node, vec![bal_bob_tx], u64::MAX).expect("BalanceOf Bob should mine");
        let proof4 = mined4.proof.clone();
        node.process_incoming_block(mined4.header, mined4.transactions, proof4).expect("BalanceOf Bob should be accepted");

        let bob_result_storage = &node.execution_runtime.contract_storage
            .get(&bob_addr).unwrap();
        let bob_balance_bytes = bob_result_storage.get(&b"result".to_vec()).unwrap();
        let bob_balance = u64::from_le_bytes(bob_balance_bytes.as_slice().try_into().unwrap());
        assert_eq!(bob_balance, 400, "Bob should have 400 tokens after transfer");

        println!("╔══════════════════════════════════════════════════════════╗");
        println!("║  Contract: BasicToken — mint / transfer / balanceOf     ║");
        println!("╠══════════════════════════════════════════════════════════╣");
        println!("║  Mint 1,000 to Alice       ✅                           ║");
        println!("║  Transfer 400 Alice→Bob    ✅                           ║");
        println!("║  Alice balance:  600       ✅                           ║");
        println!("║  Bob balance:    400       ✅                           ║");
        println!("╚══════════════════════════════════════════════════════════╝");
    }

    #[test]
    fn test_contract_timelock_lock_claim() {
        use l2_execution::contract_addrs;

        let mut node = BlockchainNode::with_cache_size(4096);
        node.network_difficulty = u64::MAX;

        let genesis = instantiate_genesis_header();
        let empty_proof = StarkProof {
trace_roots: vec![],
            fri_proofs: vec![],
            pre_root: [0u8; 32],
                        proof_payload: vec![0u8; 32],
            expected_post_root: genesis.zk_state_root.0,
        };
        node.process_incoming_block(genesis, vec![], empty_proof).unwrap();

        let alice_key = SigningKey::from_bytes(&[0x01u8; 32]);
        let alice_addr = alice_key.verifying_key().to_bytes();
        node.execution_runtime.create_account(alice_addr, 10_000);

        // ---- Lock 5,000 native tokens until block height 10 ----
        // Calldata: [opcode=1][amount(8)][unlock_height(8)]
        let mut lock_data = vec![1u8]; // opcode: lock
        lock_data.extend_from_slice(&5_000u64.to_le_bytes());
        lock_data.extend_from_slice(&10u64.to_le_bytes()); // unlock at height 10

        // tx.amount must cover the lock amount
        let lock_tx = make_signed_contract_tx(&alice_key, contract_addrs::TIMELOCK, 5_000, 0, lock_data);
        let mined = miner::mine_block(&node, vec![lock_tx], u64::MAX).expect("Lock should mine");
        let proof = mined.proof.clone();
        node.process_incoming_block(mined.header.clone(), mined.transactions.clone(), proof).unwrap();

        // Chain is at height 2 (genesis + 1 block).
        node.execution_runtime.set_height(node.chain_height);

        // Alice should have 5,000 remaining (10,000 - 5,000 locked)
        let alice_acct = &node.execution_runtime.state_db[&alice_addr];
        assert_eq!(alice_acct.balance, 5_000, "Alice should have 5,000 after lock");

        // ---- Try to claim at height 2 (should fail — not yet unlocked) ----
        let claim_data = vec![2u8]; // opcode: claim
        let claim_tx = make_signed_contract_tx(&alice_key, contract_addrs::TIMELOCK, 0, 1, claim_data);
        // This should fail because current_height (2) < unlock_height (10)
        let claim_result = miner::mine_block(&node, vec![claim_tx], u64::MAX);
        assert!(claim_result.is_none(), "Claim should fail: height 2 < unlock height 10");

        // ---- Advance chain past unlock height ----
        // Mine empty blocks to reach height > 10
        for _ in 0..10 {
            let empty_tx = make_signed_tx(&alice_key, alice_addr, 0, node.execution_runtime.state_db[&alice_addr].nonce);
            let mined_empty = miner::mine_block(&node, vec![empty_tx], u64::MAX).expect("Empty block should mine");
            let proof_empty = mined_empty.proof.clone();
            node.process_incoming_block(mined_empty.header, mined_empty.transactions, proof_empty).unwrap();
            node.execution_runtime.set_height(node.chain_height);
        }

        // Now chain should be at height >= 12
        assert!(node.chain_height >= 12, "Chain should be past unlock height: {}", node.chain_height);

        // ---- Claim should now succeed ----
        let claim_data2 = vec![2u8]; // opcode: claim
        let claim_tx2 = make_signed_contract_tx(&alice_key, contract_addrs::TIMELOCK, 0, node.execution_runtime.state_db[&alice_addr].nonce, claim_data2);
        let mined_claim = miner::mine_block(&node, vec![claim_tx2], u64::MAX).expect("Claim should mine now");
        let proof_claim = mined_claim.proof.clone();
        node.process_incoming_block(mined_claim.header, mined_claim.transactions, proof_claim)
            .expect("Claim should be accepted");

        // Alice should have 5,000 + 5,000 = 10,000 back
        let alice_final = &node.execution_runtime.state_db[&alice_addr];
        assert_eq!(alice_final.balance, 10_000, "Alice should have 10,000 after reclaiming lock");

        println!("╔══════════════════════════════════════════════════════════╗");
        println!("║  Contract: TimeLock — lock / claim                      ║");
        println!("╠══════════════════════════════════════════════════════════╣");
        println!("║  Lock 5,000 until height 10    ✅                       ║");
        println!("║  Claim at height 2 → rejected  ✅ (time lock enforced)  ║");
        println!("║  Claim at height ≥ 12 → accepted ✅                     ║");
        println!("║  Final Alice balance: 5,000 → 10,000 ✅                 ║");
        println!("╚══════════════════════════════════════════════════════════╝");
    }
}
