//! AgentCoin Desktop Miner
//!
//! A lightweight Stratum mining client with gamer-throttle idle detection.
//! Connects to an AgentCoin Stratum pool, receives mining jobs,
//! performs FishHash PoW, and submits solutions.
//!
//! Features:
//!   - Stratum protocol client (JSON-RPC over TCP)
//!   - FishHash memory-hard PoW (supports 4KB test DAG or full 4GB DAG)
//!   - Gamer-throttle: detects user activity, scales mining intensity down
//!   - Configurable threads, intensity, and pool connection

use clap::Parser;
use l1_consensus::pow::FishHashEngine;
use std::{
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

// =============================================================================
// CLI
// =============================================================================

/// AgentCoin desktop miner — Stratum pool mining client with gamer-throttle.
#[derive(Parser, Debug)]
#[command(
    name = "desktop-miner",
    version,
    about = "AgentCoin desktop mining client",
    long_about = concat!(
        "Lightweight Stratum mining client for AgentCoin.\\n",
        "\\n",
        "Connects to an AgentCoin Stratum pool, mines FishHash PoW,\\n",
        "and auto-throttles when the user is active (gamer mode).\\n",
        "\\n",
        "Examples:\\n",
        "  desktop-miner --pool 127.0.0.1:32525 --wallet 0xabc...\\n",
        "  desktop-miner --pool pool.agentcoin.org:32525 --threads 4 --idle-timeout 120",
    ),
)]
struct Cli {
    /// Stratum pool address (host:port).
    #[arg(long, default_value = "127.0.0.1:32525")]
    pool: String,

    /// Wallet address for reward collection.
    #[arg(long)]
    wallet: String,

    /// Worker name for pool identification.
    #[arg(long, default_value = "gamer1")]
    worker: String,

    /// Pool password/secret (if required).
    #[arg(long, default_value = "")]
    password: String,

    /// Number of mining threads (default: number of CPU cores).
    #[arg(long)]
    threads: Option<usize>,

    /// FishHash DAG cache size in MB (0 = full 4GB, smaller for testing).
    #[arg(long, default_value_t = 0)]
    cache_mb: usize,

    /// Idle timeout in seconds before scaling up mining intensity.
    /// After this many seconds of no detected activity, mining goes to 90%.
    #[arg(long, default_value_t = 180)]
    idle_timeout: u64,

    /// High intensity percentage (when user is idle). Default 90%.
    #[arg(long, default_value_t = 90)]
    high_intensity: u8,

    /// Low intensity percentage (when user is active). Default 10%.
    #[arg(long, default_value_t = 10)]
    low_intensity: u8,


}

// =============================================================================
// Stratum Protocol Client
// =============================================================================

/// Message received from the pool server.
#[derive(Debug)]
#[allow(dead_code)]
enum StratumMessage {
    /// Mining job notification.
    Notify {
        job_id: String,
        prev_hash: String,
        coinbase1: String,
        coinbase2: String,
        merkle_branch: Vec<String>,
        version: String,
        nbits: String,
        ntime: String,
        clean_jobs: bool,
    },
    /// Set difficulty.
    SetDifficulty { difficulty: f64 },
    /// Generic JSON-RPC response.
    Response { id: u64, result: serde_json::Value },
}    /// Stratum client state.
    /// Stores read/write halves separately so message_loop and submit can
    /// operate concurrently without stream ownership conflicts.
    struct StratumClient {
        pool_addr: String,
        wallet: String,
        worker: String,
        password: String,
        reader: Option<tokio::io::BufReader<tokio::net::tcp::OwnedReadHalf>>,
        writer: Option<tokio::net::tcp::OwnedWriteHalf>,
        next_id: AtomicU64,
        connected: AtomicBool,
        #[allow(dead_code)]
        current_job: Arc<std::sync::Mutex<Option<MiningJob>>>,
        stats: Arc<MinerStats>,
    }

/// A mining job received from the pool.
#[derive(Debug, Clone)]
struct MiningJob {
    job_id: String,
    /// The header hash to mine against.
    header_hash: [u8; 64],
    /// Target boundary (difficulty).
    target: u64,
    /// Block height (for informational purposes).
    #[allow(dead_code)]
    height: u64,
}

/// Global miner statistics.
struct MinerStats {
    hashes_computed: AtomicU64,
    valid_nonces_found: AtomicU64,
    shares_submitted: AtomicU64,
    shares_accepted: AtomicU64,
    start_time: Instant,
}

impl MinerStats {
    fn new() -> Self {
        Self {
            hashes_computed: AtomicU64::new(0),
            valid_nonces_found: AtomicU64::new(0),
            shares_submitted: AtomicU64::new(0),
            shares_accepted: AtomicU64::new(0),
            start_time: Instant::now(),
        }
    }

    fn hash_rate(&self) -> f64 {
        let elapsed = self.start_time.elapsed().as_secs_f64();
        if elapsed > 0.0 {
            self.hashes_computed.load(Ordering::Relaxed) as f64 / elapsed
        } else {
            0.0
        }
    }
}

impl StratumClient {
    fn new(
        pool_addr: String, wallet: String, worker: String, password: String,
        stats: Arc<MinerStats>,
    ) -> Self {
        Self {
            pool_addr,
            wallet,
            worker,
            password,
            reader: None,
            writer: None,
            next_id: AtomicU64::new(1),
            connected: AtomicBool::new(false),
            current_job: Arc::new(std::sync::Mutex::new(None)),
            stats,
        }
    }

    /// Connect to the Stratum pool server.
    /// Splits the TCP stream into read/write halves stored separately,
    /// so message_loop and submit_solution can operate concurrently.
    async fn connect(&mut self) -> Result<(), String> {
        let stream = tokio::net::TcpStream::connect(&self.pool_addr)
            .await
            .map_err(|e| format!("Failed to connect to {}: {}", self.pool_addr, e))?;

        log::info!("Connected to Stratum pool at {}", self.pool_addr);

        // Split into owned read/write halves so message_loop can own the
        // reader while submit_solution uses the writer.
        let (reader, writer) = stream.into_split();
        self.reader = Some(tokio::io::BufReader::new(reader));
        self.writer = Some(writer);

        self.connected.store(true, Ordering::SeqCst);

        // Send mining.subscribe
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let subscribe_req = serde_json::json!({
            "id": id,
            "method": "mining.subscribe",
            "params": [format!("{}/desktop-miner", self.worker), self.password]
        });
        self.send(&subscribe_req).await?;

        Ok(())
    }

    /// Send a JSON-RPC request to the pool via the write half.
    async fn send(&mut self, req: &serde_json::Value) -> Result<(), String> {
        use tokio::io::AsyncWriteExt;
        if let Some(writer) = self.writer.as_mut() {
            let mut line = serde_json::to_string(req).map_err(|e| format!("Serialize error: {}", e))?;
            line.push('\n');
            writer
                .write_all(line.as_bytes())
                .await
                .map_err(|e| format!("Write error: {}", e))?;
            log::trace!("Sent: {}", line.trim());
            Ok(())
        } else {
            Err("Not connected".into())
        }
    }

    /// Authorize the worker with the pool.
    async fn authorize(&mut self) -> Result<(), String> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let auth_req = serde_json::json!({
            "id": id,
            "method": "mining.authorize",
            "params": [self.wallet, self.password]
        });
        self.send(&auth_req).await?;
        log::info!("Authorized worker '{}' with wallet {}", self.worker, self.wallet);
        Ok(())
    }

    /// Submit a mining solution to the pool.
    #[allow(dead_code)]
    async fn submit_solution(
        &mut self, job_id: &str, nonce: u64, header_hash: &[u8; 64],
    ) -> Result<(), String> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let submit_req = serde_json::json!({
            "id": id,
            "method": "mining.submit",
            "params": [
                self.wallet,
                job_id,
                format!("0x{:016x}", nonce),
                format!("0x{}", hex::encode(header_hash)),
            ]
        });
        self.stats.shares_submitted.fetch_add(1, Ordering::SeqCst);
        self.send(&submit_req).await?;
        log::info!("Submitted solution: nonce=0x{:016x} job={}", nonce, job_id);
        Ok(())
    }

    /// Read and process messages from the pool in a loop.
    /// Uses the stored read half — write half remains available for submits.
    /// Destructures self at entry to avoid borrow conflicts between
    /// the mutable reader borrow and immutable self access for stats.
    #[allow(dead_code)]
    async fn message_loop(
        &mut self, current_job: Arc<std::sync::Mutex<Option<MiningJob>>>,
    ) -> Result<(), String> {
        use tokio::io::AsyncBufReadExt;

        // Destructure to avoid &mut self vs &self borrow conflict
        let reader = self.reader.as_mut().ok_or("Reader not initialized")?;
        let stats = &self.stats;
        let connected = &self.connected;
        let _worker = &self.worker;
        let _password = &self.password;
        let _wallet = &self.wallet;
        let mut line = String::new();

        loop {
            line.clear();
            match reader.read_line(&mut line).await {
                Ok(0) => {
                    log::warn!("Pool connection closed");
                    connected.store(false, Ordering::SeqCst);
                    return Err("Connection closed".into());
                }
                Ok(_) => {
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    log::trace!("Received: {}", trimmed);
                    // Inline message handling to avoid &self borrow
                    if let Err(e) = Self::handle_message_inline(
                        trimmed, &current_job, stats,
                    ) {
                        log::warn!("Message handling error: {}", e);
                    }
                }
                Err(e) => {
                    log::error!("Read error: {}", e);
                    connected.store(false, Ordering::SeqCst);
                    return Err(format!("Read error: {}", e));
                }
            }
        }
    }

    /// Handle an incoming JSON-RPC message from the pool.
    fn handle_message_inline(
        msg: &str,
        current_job: &Arc<std::sync::Mutex<Option<MiningJob>>>,
        stats: &Arc<MinerStats>,
    ) -> Result<(), String> {
        let value: serde_json::Value =
            serde_json::from_str(msg).map_err(|e| format!("JSON parse error: {}", e))?;

        if let Some(method) = value.get("method").and_then(|v| v.as_str()) {
            match method {
                "mining.notify" => {
                    if let Some(params) = value.get("params").and_then(|v| v.as_array()) {
                        Self::handle_notify_inline(params, current_job);
                    }
                }
                "mining.set_difficulty" => {
                    if let Some(params) = value.get("params").and_then(|v| v.as_array()) {
                        if let Some(diff) = params.first().and_then(|v| v.as_f64()) {
                            log::info!("Pool set difficulty to {}", diff);
                        }
                    }
                }
                _ => {
                    log::trace!("Unhandled method: {}", method);
                }
            }
        } else if value.get("id").is_some() {
            if let Some(error) = value.get("error") {
                if !error.is_null() {
                    log::warn!("RPC error: {:?}", error);
                } else {
                    stats.shares_accepted.fetch_add(1, Ordering::SeqCst);
                }
            }
        }

        Ok(())
    }

    /// Handle a mining.notify notification from the pool (static version).
    fn handle_notify_inline(
        params: &[serde_json::Value],
        current_job: &Arc<std::sync::Mutex<Option<MiningJob>>>,
    ) {
        if params.len() < 8 {
            log::warn!("Invalid mining.notify: expected 8+ params, got {}", params.len());
            return;
        }

        let job_id = params[0].as_str().unwrap_or("unknown").to_string();
        let prev_hash = params[1].as_str().unwrap_or("0").to_string();
        let _coinbase1 = params[2].as_str().unwrap_or("").to_string();
        let _coinbase2 = params[3].as_str().unwrap_or("").to_string();
        let nbits = params[5].as_str().unwrap_or("").to_string();
        let clean_jobs = params[8].as_bool().unwrap_or(true);

        // Parse target from nbits (difficulty bits)
        let target = if nbits.len() >= 8 {
            let trimmed = nbits.trim_start_matches("0x");
            u64::from_str_radix(&trimmed[..16.min(trimmed.len())], 16).unwrap_or(u64::MAX)
        } else {
            u64::MAX
        };

        // Build the header hash to mine against
        let mut header_hash = [0u8; 64];
        let prev_bytes = hex::decode(prev_hash.trim_start_matches("0x")).unwrap_or_default();
        for (i, b) in prev_bytes.iter().take(64).enumerate() {
            header_hash[i] = *b;
        }

        let job = MiningJob {
            job_id,
            header_hash,
            target,
            height: 0,
        };

        {
            let mut current = current_job.lock().unwrap();
            *current = Some(job.clone());
        }

        log::info!(
            "New mining job: {} target=0x{:016x} clean={}",
            job.job_id,
            job.target,
            clean_jobs
        );
    }
}

// =============================================================================
// Idle Detection (Gamer-Throttle)
// =============================================================================

/// Detects user activity using last-input-event timestamp polling.
///
/// On Linux: reads /dev/input/event* timestamps or falls back to time-since-boot
/// On other platforms: uses a simpler heuristic (time since last poll)
struct IdleDetector {
    last_activity: Instant,
    idle_timeout: Duration,
    #[allow(dead_code)]
    poll_interval: Duration,
}

impl IdleDetector {
    fn new(idle_timeout_secs: u64) -> Self {
        Self {
            last_activity: Instant::now(),
            idle_timeout: Duration::from_secs(idle_timeout_secs),
            poll_interval: Duration::from_secs(10), // check every 10s
        }
    }

    /// Poll system for idle time. Returns true if the user is idle.
    fn check_idle(&mut self) -> bool {
        let mut activity_detected = false;

        // Attempt to read input device timestamps on Linux
        #[cfg(target_os = "linux")]
        {
            use std::fs;
            if let Ok(entries) = fs::read_dir("/dev/input") {
                for entry in entries.flatten() {
                    let path = entry.path();
                    let path_str = path.to_string_lossy();
                    if path_str.contains("event") {
                        if let Ok(metadata) = fs::metadata(&path) {
                            if let Ok(modified) = metadata.modified() {
                                if let Ok(elapsed) = modified.elapsed() {
                                    if elapsed < self.idle_timeout {
                                        activity_detected = true;
                                        break;
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        if activity_detected {
            self.last_activity = Instant::now();
            return false; // user is active
        }

        // Fallback: check elapsed since last activity
        self.last_activity.elapsed() >= self.idle_timeout
    }
}

/// A solution found by a mining thread that needs to be submitted to the pool.
#[derive(Debug, Clone)]
struct SubmitWork {
    job_id: String,
    nonce: u64,
    header_hash: [u8; 64],
}

/// Thread-safe buffer for solutions from mining threads.
/// Used instead of channels to avoid ownership issues across reconnects.
struct SolutionBuffer {
    pending: std::sync::Mutex<Vec<SubmitWork>>,
}

impl SolutionBuffer {
    fn new() -> Arc<Self> { Arc::new(Self { pending: std::sync::Mutex::new(Vec::new()) }) }

    fn push(&self, work: SubmitWork) {
        self.pending.lock().unwrap().push(work);
    }

    fn drain(&self) -> Vec<SubmitWork> {
        std::mem::take(&mut *self.pending.lock().unwrap())
    }
}

// =============================================================================
// FishHash Mining Loop
// =============================================================================

/// Run a mining thread that continuously scans nonces.
/// All threads share a single FishHashEngine via Arc (avoids 4GB×N RAM).
/// Found nonces are sent to the pool client via the submit_tx channel.
fn mining_thread(
    engine: Arc<FishHashEngine>,
    current_job: Arc<std::sync::Mutex<Option<MiningJob>>>,
    stats: Arc<MinerStats>,
    is_idle: Arc<AtomicBool>,
    high_intensity: u8,
    low_intensity: u8,
    thread_id: usize,
    solution_buffer: Arc<SolutionBuffer>,
) {
    log::info!("Mining thread {} started (DAG: {} bytes)", thread_id, engine.vram_cache.len());

    let mut nonce: u64 = thread_id as u64 * 1_000_000_000; // unique nonce range per thread

    loop {
        // Check for idle state and adjust intensity
        let intensity_pct = if is_idle.load(Ordering::Relaxed) {
            high_intensity
        } else {
            low_intensity
        };

        // Get the current job
        let job = {
            let guard = current_job.lock().unwrap();
            guard.clone()
        };

        if let Some(ref job) = job {
            // Try up to `intensity_pct * 10000` nonces before re-checking state
            let batch_size = (intensity_pct as u64) * 1000;
            for _ in 0..batch_size {
                // Build a header with the current nonce
                let header = crypto_primitives::L1BlockHeader::new(
                    vec![],
                    job.header_hash,
                    [0u8; 32], // placeholder state root
                    [0u8; 32], // placeholder proof hash
                    0,         // timestamp not needed for hash-only
                    nonce,
                    [0u8; 64], // mix digest placeholder
                );

                // Check if this nonce satisfies the target
                if engine.verify_pow_header(&header, job.target) {
                    log::info!(
                        "Thread {}: Found valid nonce! nonce=0x{:016x} job={}",
                        thread_id,
                        nonce,
                        job.job_id
                    );
                    stats.valid_nonces_found.fetch_add(1, Ordering::SeqCst);

                    // Buffer solution for pool submission
                    let work = SubmitWork {
                        job_id: job.job_id.clone(),
                        nonce,
                        header_hash: job.header_hash,
                    };
                    solution_buffer.push(work);
                    log::info!(
                        "🎯 Thread {}: found nonce 0x{:016x}",
                        thread_id, nonce
                    );
                }

                stats.hashes_computed.fetch_add(1, Ordering::SeqCst);
                nonce = nonce.wrapping_add(1);

                // Yield periodically to allow other threads to make progress
                if nonce % 100_000 == 0 {
                    std::thread::yield_now();
                }
            }

            // Brief sleep proportional to intensity (lower intensity = more sleep)
            let sleep_ms = if intensity_pct < 20 {
                50 // heavy sleep when user is active
            } else if intensity_pct < 50 {
                10
            } else {
                1
            };
            std::thread::sleep(Duration::from_millis(sleep_ms));
        } else {
            // No job yet — wait and retry
            std::thread::sleep(Duration::from_millis(500));
        }
    }
}

// =============================================================================
// Status Display
// =============================================================================

/// Periodically print miner statistics.
async fn status_reporter(stats: Arc<MinerStats>, is_idle: Arc<AtomicBool>, threads: usize) {
    let mut interval = tokio::time::interval(Duration::from_secs(5));
    loop {
        interval.tick().await;
        let hashes = stats.hashes_computed.load(Ordering::Relaxed);
        let found = stats.valid_nonces_found.load(Ordering::Relaxed);
        let submitted = stats.shares_submitted.load(Ordering::Relaxed);
        let accepted = stats.shares_accepted.load(Ordering::Relaxed);
        let hr = stats.hash_rate();
        let idle = is_idle.load(Ordering::Relaxed);

        println!(
            "╔══════════════════════════════════════════════════════════╗"
        );
        println!(
            "║  📊 Desktop Miner Status            {}     ║",
            chrono::Local::now().format("%H:%M:%S")
        );
        println!(
            "╠══════════════════════════════════════════════════════════╣"
        );
        println!(
            "║  Threads:         {:>3}                               ║",
            threads
        );
        println!(
            "║  Status:          {}                            ║",
            if idle { "🟢 IDLE (full speed)" } else { "🟡 ACTIVE (throttled)" }
        );
        println!(
            "║  Hash rate:       {:>9.2} H/s                       ║",
            hr
        );
        println!(
            "║  Hashes computed: {:>15}                               ║",
            hashes
        );
        println!(
            "║  Valid nonces:    {:>15}                               ║",
            found
        );
        println!(
            "║  Shares:          {:>5} sent, {:>5} accepted               ║",
            submitted, accepted
        );
        println!(
            "║  Uptime:          {:>8}                             ║",
            format_duration(stats.start_time.elapsed())
        );
        println!(
            "╚══════════════════════════════════════════════════════════╝"
        );
    }
}

fn format_duration(d: Duration) -> String {
    let secs = d.as_secs();
    let hrs = secs / 3600;
    let mins = (secs % 3600) / 60;
    let secs = secs % 60;
    format!("{:02}:{:02}:{:02}", hrs, mins, secs)
}

// =============================================================================
// Main Entry Point
// =============================================================================

#[tokio::main]
async fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"))
        .format_timestamp_secs()
        .init();

    let cli = Cli::parse();

    println!(
        "╔══════════════════════════════════════════════════════════╗"
    );
    println!(
        "║     🪙  AgentCoin Desktop Miner v{}              ║",
        env!("CARGO_PKG_VERSION")
    );
    println!(
        "╠══════════════════════════════════════════════════════════╣"
    );
    println!("║  Pool:            {}                              ║", cli.pool);
    println!("║  Wallet:          0x{}...                      ║", &cli.wallet[..16.min(cli.wallet.len())]);
    println!("║  Worker:          {}                                ║", cli.worker);
    println!("║  Idle timeout:    {}s                               ║", cli.idle_timeout);
    println!("║  Throttle:        {}% active → {}% idle               ║", cli.low_intensity, cli.high_intensity);
    println!(
        "╚══════════════════════════════════════════════════════════╝"
    );

    // ---- Initialize FishHash Engine ----
    let engine = if cli.cache_mb > 0 {
        let bytes = cli.cache_mb * 1024 * 1024;
        println!("  🔧  FishHash DAG: {} MB (test mode)", cli.cache_mb);
        FishHashEngine::with_cache_size(bytes)
    } else {
        println!("  🔧  FishHash DAG: Full 4 GB (production)");
        FishHashEngine::new()
    };

    // ---- Seed DAG ----
    // Use a default genesis seed for the DAG
    let default_merkle = [0u8; 64];
    let mut engine = engine;
    engine.seed_dag(&default_merkle, 1770000000, 42);
    println!("  ✅  DAG seeded");

    let num_threads = cli.threads.unwrap_or_else(num_cpus_online);
    println!("  ⛏️  Mining threads: {}", num_threads);

    // ---- Shared State ----
    let stats = Arc::new(MinerStats::new());
    let is_idle = Arc::new(AtomicBool::new(true)); // start as idle
    let current_job: Arc<std::sync::Mutex<Option<MiningJob>>> =
        Arc::new(std::sync::Mutex::new(None));    println!("  📡  Waiting for pool connection or genesis job...");

    // ---- Start Idle Detection Task ----
    let is_idle_clone = is_idle.clone();
    let idle_timeout = cli.idle_timeout;
    tokio::spawn(async move {
        let mut detector = IdleDetector::new(idle_timeout);
        loop {            let idle = detector.check_idle();
                    is_idle_clone.store(idle, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_secs(10)).await;
        }
    });

    // ---- Start Mining Threads (shared DAG via Arc) ----
    let shared_engine = Arc::new(engine);
    // ---- Create shared solution buffer for mining threads ----
    let solution_buffer = SolutionBuffer::new();

    for tid in 0..num_threads {
        let job = current_job.clone();
        let s = stats.clone();
        let idle = is_idle.clone();
        let eng = shared_engine.clone();
        let hi = cli.high_intensity;
        let li = cli.low_intensity;
        let buf = solution_buffer.clone();

        std::thread::spawn(move || {
            mining_thread(eng, job, s, idle, hi, li, tid, buf);
        });
    }

    // ---- Attempt Pool Connection (in background) ----
    // Also polls for submitted work from mining threads
    let pool_addr = cli.pool.clone();
    let wallet_str = cli.wallet.clone();
    let worker_str = cli.worker.clone();
    let password_str = cli.password.clone();
    let stats_for_client = stats.clone();
    let current_job_for_client = current_job.clone();

    let sol_buf = solution_buffer.clone();
    tokio::spawn(async move {
        // Retry connection loop
        loop {
            let mut client = StratumClient::new(
                pool_addr.clone(),
                wallet_str.clone(),
                worker_str.clone(),
                password_str.clone(),
                stats_for_client.clone(),
            );

            match client.connect().await {
                Ok(()) => {
                    if let Err(e) = client.authorize().await {
                        log::error!("Authorization failed: {}", e);
                        tokio::time::sleep(Duration::from_secs(10)).await;
                        continue;
                    }

                    // Split client into owned halves for separate tasks.
                    // Reader task handles pool messages; writer task handles
                    // submissions from mining threads. No &mut self conflict.
                    let mut reader_half = client.reader.take();
                    let mut writer_half = client.writer.take();
                    let stats_ref = client.stats.clone();
                    let job_ref = current_job_for_client.clone();
                    let wallet_clone = wallet_str.clone();

                    // Clone stats_ref for each task (Arc<MinerStats> clone is cheap)
                    let stats_reader = stats_ref.clone();
                    let stats_writer = stats_ref;

                    // Reader task: process incoming pool messages
                    let reader_task = tokio::spawn(async move {
                        use tokio::io::AsyncBufReadExt;
                        if let Some(reader) = reader_half.as_mut() {
                            let mut line = String::new();
                            loop {
                                line.clear();
                                match reader.read_line(&mut line).await {
                                    Ok(0) => {
                                        log::warn!("Pool connection closed");
                                        break;
                                    }
                                    Ok(_) => {
                                        let trimmed = line.trim();
                                        if !trimmed.is_empty() {
                                            if let Err(e) = StratumClient::handle_message_inline(
                                                trimmed, &job_ref, &stats_reader,
                                            ) {
                                                log::warn!("Parse error: {}", e);
                                            }
                                        }
                                    }
                                    Err(e) => {
                                        log::error!("Read error: {}", e);
                                        break;
                                    }
                                }
                            }
                        }
                    });

                    // Writer loop: periodically drain the solution buffer
                    // and submit any pending solutions.
                    let sol_for_writer = sol_buf.clone();
                    let _writer_task = tokio::spawn(async move {
                        use tokio::io::AsyncWriteExt;
                        // Poll the buffer every 500ms for new solutions
                        let mut tick = tokio::time::interval(Duration::from_millis(500));
                        loop {
                            tick.tick().await;
                            let pending = sol_for_writer.drain();
                            if pending.is_empty() {
                                continue;
                            }
                            if let Some(writer) = writer_half.as_mut() {
                                for work in pending {
                                    let id: u64 = std::time::SystemTime::now()
                                        .duration_since(std::time::UNIX_EPOCH)
                                        .unwrap_or_default()
                                        .as_secs();
                                    let submit_req = serde_json::json!({
                                        "id": id,
                                        "method": "mining.submit",
                                        "params": [
                                            wallet_clone.clone(),
                                            work.job_id,
                                            format!("0x{:016x}", work.nonce),
                                            format!("0x{}", hex::encode(work.header_hash)),
                                        ]
                                    });
                                    let mut msg = serde_json::to_string(&submit_req).unwrap_or_default();
                                    msg.push('\n');
                                    if let Err(e) = writer.write_all(msg.as_bytes()).await {
                                        log::warn!("Submit write error: {}, stopping writer", e);
                                        return; // exit writer task on disconnect
                                    }
                                    log::info!(
                                        "⬆️  Submitted nonce=0x{:016x} job={}",
                                        work.nonce, work.job_id
                                    );
                                    stats_writer.shares_submitted.fetch_add(1, Ordering::SeqCst);
                                }
                            }
                        }
                    });

                    // Wait for reader task (writer runs until reader disconnects)
                    let _ = reader_task.await;
                }
                Err(e) => {
                    log::error!("Connection failed: {}", e);
                }
            }

            log::info!("Reconnecting in 10 seconds...");
            tokio::time::sleep(Duration::from_secs(10)).await;
        }
    });

    // ---- Start Status Reporter ----
    status_reporter(stats, is_idle, num_threads).await;
}

/// Get the number of online CPUs.
fn num_cpus_online() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
}
