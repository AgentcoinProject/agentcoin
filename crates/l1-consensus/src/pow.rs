use crypto_primitives::L1BlockHeader;

/// The full 4 GB FishHash DAG size used for memory-hard PoW verification.
pub const FOUR_GIGABYTES: usize = 4_294_967_296;

/// FishHash memory-hard Proof-of-Work verification engine.
///
/// Uses a 4 GB pseudo-random cache (pre-filled with genesis seeds) and a
/// sequential 64-round memory-hard lookup loop to verify block headers.
#[derive(Clone)]
pub struct FishHashEngine {
    /// Pre-filled pseudo-random VRAM cache (4 GB).
    pub vram_cache: Vec<u8>,
}

impl FishHashEngine {
    /// Create a new FishHash engine with a zero-initialized 4 GB cache.
    pub fn new() -> Self {
        Self {
            vram_cache: vec![0u8; FOUR_GIGABYTES],
        }
    }

    /// Create an engine with a custom cache size (useful for testing).
    pub fn with_cache_size(size: usize) -> Self {
        Self {
            vram_cache: vec![0u8; size],
        }
    }

    /// Seed the VRAM cache with genesis-derived pseudo-random data.
    ///
    /// Uses BLAKE3 seeded by the genesis block fields to produce a deterministic
    /// pseudo-random cache that all nodes can independently regenerate.
    /// The seeding algorithm works as follows:
    ///   1. Compute a 64-byte seed from the genesis Merkle root + timestamp + nonce.
    ///   2. Divide the cache into 128-byte pages.
    ///   3. For each page, BLAKE3-hash the seed + page index to generate
    ///      deterministic pseudo-random data.
    ///
    /// For the full 4 GB DAG with 128-byte pages, this performs 33,554,432
    /// sequential hash operations — approximately 10–30 seconds on modern hardware.
    pub fn seed_dag(&mut self, merkle_root: &[u8; 64], genesis_timestamp: u64, genesis_nonce: u64) {
        // Compute the master seed from genesis fields.
        let mut master_hasher = blake3::Hasher::new();
        master_hasher.update(merkle_root);
        master_hasher.update(&genesis_timestamp.to_le_bytes());
        master_hasher.update(&genesis_nonce.to_le_bytes());
        let master_seed = master_hasher.finalize();

        let cache_size = self.vram_cache.len();
        let page_size: usize = 128;
        let num_pages = cache_size / page_size;

        for page_idx in 0..num_pages {
            // Use BLAKE3 XOF to produce 128 unique bytes per page.
            let mut page_hasher = blake3::Hasher::new();
            page_hasher.update(master_seed.as_bytes());
            page_hasher.update(&(page_idx as u64).to_le_bytes());
            let offset = page_idx * page_size;
            page_hasher.finalize_xof().fill(&mut self.vram_cache[offset..offset + page_size]);
        }
    }

    /// Verify that `header` satisfies the PoW difficulty target.
    ///
    /// Returns `true` if the block's PoW is valid under `target_difficulty`.
    pub fn verify_pow_header(
        &self,
        header: &L1BlockHeader,
        target_difficulty: u64,
    ) -> bool {
        let cache_size = self.vram_cache.len();
        if cache_size < 64 {
            return false;
        }

        // Step 1: Compute the initial seed hash from the header's Merkle root and nonce.
        let mut seed_hasher = blake3::Hasher::new();
        seed_hasher.update(&header.merkle_root.0);
        seed_hasher.update(&header.nonce.to_le_bytes());
        let seed_hash = seed_hasher.finalize();

        // Step 2: Expand the seed hash into the initial 64-byte mix state.
        // Use BLAKE3 XOF to produce a 64-byte output (BLAKE3 native output is 32 bytes).
        let mut hasher = blake3::Hasher::new();
        hasher.update(seed_hash.as_bytes());
        let mut mix = [0u8; 64];
        hasher.finalize_xof().fill(&mut mix);

        // Step 3: Memory-hard sequential lookup matrix loop (64 rounds).
        for round in 0..64 {
            // Derive a deterministic index safely inside the cache window.
            let index_bytes: [u8; 8] = match mix[0..8].try_into() {
                Ok(b) => b,
                Err(_) => [0u8; 8],
            };
            let memory_index =
                (u64::from_le_bytes(index_bytes) as usize) % cache_size.saturating_sub(64);

            // Fetch the VRAM cache lane (64 bytes at the computed index).
            let cache_lane = &self.vram_cache[memory_index..memory_index + 64];

            // Mutate the mix state to force hardware memory dependencies.
            for i in 0..64 {
                mix[i] = mix[i].rotate_left(3) ^ cache_lane[i] ^ (round as u8);
            }
        }

        // Step 4: Final hash and difficulty comparison.
        let final_hash = blake3::hash(&mix);
        let final_numeric = match final_hash.as_bytes()[0..8].try_into() {
            Ok(b) => u64::from_le_bytes(b),
            Err(_) => return false,
        };

        // Block is accepted if the final output falls below the target threshold.
        final_numeric < target_difficulty
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crypto_primitives::L1BlockHeader;

    #[test]
    fn test_pow_accepts_high_target() {
        let engine = FishHashEngine::with_cache_size(4096);
        let header = L1BlockHeader::new(
            vec![],
            [0u8; 64],
            [0u8; 32],
            [0u8; 32],
            1770000000,
            42,
            [0u8; 64],
        );

        assert!(engine.verify_pow_header(&header, u64::MAX));
    }

    #[test]
    fn test_pow_rejects_zero_target() {
        let engine = FishHashEngine::with_cache_size(4096);
        let header = L1BlockHeader::new(
            vec![],
            [0u8; 64],
            [0u8; 32],
            [0u8; 32],
            1770000000,
            42,
            [0u8; 64],
        );

        assert!(!engine.verify_pow_header(&header, 0));
    }

    #[test]
    fn test_cache_size_enforced() {
        let engine = FishHashEngine::with_cache_size(4096);
        assert_eq!(engine.vram_cache.len(), 4096);
    }
}
