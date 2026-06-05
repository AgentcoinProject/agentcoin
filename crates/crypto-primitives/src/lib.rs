use serde::de::{self, Deserializer, SeqAccess, Visitor};
use serde::ser::{SerializeTuple, Serializer};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::ops::{Deref, DerefMut};

// =============================================================================
// Hash Types
// =============================================================================

/// 512-bit hash used for L1 DAG linking and Address Space/coinbase Merkle roots.
pub type Hash512 = [u8; 64];
/// 256-bit hash used for L2 State Roots and ZK commitments.
pub type Hash256 = [u8; 32];

// =============================================================================
// Address Type — Code-switched between Ed25519 and PQC (ML-DSA-65)
// =============================================================================

/// Identifies which cryptographic scheme an address was derived from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u8)]
pub enum AddressType {
    /// Address derived from an Ed25519 public key (legacy).
    /// Domain: BLAKE3(b"agentcoin-ed25519" || public_key)
    #[default]
    Ed25519 = 0x00,
    /// Address derived from an ML-DSA-65 public key (post-quantum).
    /// Domain: BLAKE3(b"agentcoin-mldsa65" || public_key)
    Mldsa65 = 0x01,
}

impl AddressType {
    /// Domain separator bytes used for address derivation.
    ///
    /// Each address type uses a **unique domain separator** to prevent
    /// cross-protocol key reuse attacks. Even if an attacker knows the
    /// Ed25519 public key and its derived address, they cannot predict
    /// the ML-DSA-65 address for the same key material.
    pub fn domain_separator(&self) -> &'static [u8] {
        match self {
            AddressType::Ed25519 => b"agentcoin-ed25519",
            AddressType::Mldsa65 => b"agentcoin-mldsa65",
        }
    }

    /// Derive an address (32 bytes) from a public key using domain separation.
    ///
    /// `public_key` must be:
    /// - 32 bytes for Ed25519 (standard Ed25519 public key)
    /// - 96 bytes for ML-DSA-65 (standard ML-DSA public key per FIPS 204)
    pub fn derive_address(&self, public_key: &[u8]) -> Hash256 {
        let mut hasher = blake3::Hasher::new();
        hasher.update(self.domain_separator());
        hasher.update(public_key);
        let result = hasher.finalize();
        let mut addr = [0u8; 32];
        addr.copy_from_slice(result.as_bytes());
        addr
    }
}

/// Derive an Ed25519 address from a 32-byte public key.
/// Domain-separated: `BLAKE3("agentcoin-ed25519" || public_key)`
pub fn derive_ed25519_address(public_key: &[u8; 32]) -> Hash256 {
    AddressType::Ed25519.derive_address(public_key)
}

/// Derive a PQC (ML-DSA-65) address from a public key.
/// Domain-separated: `BLAKE3("agentcoin-mldsa65" || public_key)`
pub fn derive_mldsa65_address(public_key: &[u8]) -> Hash256 {
    AddressType::Mldsa65.derive_address(public_key)
}

/// Note: Address type is NOT embedded in the 32-byte hash output.
/// BLAKE3 outputs are uniformly random — the first byte has no type signal.
/// Address type is determined from the transaction signature scheme
/// or from metadata stored in the account state.

// =============================================================================
// ML-DSA-65 Key Generation and Signing (Post-Quantum)
// =============================================================================

/// ML-DSA-65 public key size (1952 bytes per FIPS 204).
pub const MLDSA65_PUBLICKEYBYTES: usize = crystals_dilithium::ml_dsa_65::PUBLICKEYBYTES;
/// ML-DSA-65 secret key size (4032 bytes per FIPS 204).
pub const MLDSA65_SECRETKEYBYTES: usize = crystals_dilithium::ml_dsa_65::SECRETKEYBYTES;
/// ML-DSA-65 signature size (3309 bytes per FIPS 204).
pub const MLDSA65_SIGNBYTES: usize = crystals_dilithium::ml_dsa_65::SIGNBYTES;

/// Generate an ML-DSA-65 keypair from a 32-byte seed.
/// Returns (public_key: Vec<u8>, secret_key: Vec<u8>).
pub fn generate_mldsa65_keypair(seed: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let kp = crystals_dilithium::ml_dsa_65::Keypair::generate(Some(seed))
        .expect("ML-DSA-65 key generation from seed");
    (kp.public.to_bytes().to_vec(), kp.secret.to_bytes().to_vec())
}

/// Generate an ML-DSA-65 keypair from OS randomness.
pub fn generate_mldsa65_keypair_os() -> (Vec<u8>, Vec<u8>) {
    let kp = crystals_dilithium::ml_dsa_65::Keypair::generate(None)
        .expect("ML-DSA-65 key generation");
    (kp.public.to_bytes().to_vec(), kp.secret.to_bytes().to_vec())
}

/// Sign a message with an ML-DSA-65 secret key.
pub fn sign_mldsa65(message: &[u8], secret_key: &[u8]) -> Vec<u8> {
    let sk = crystals_dilithium::ml_dsa_65::SecretKey::from_bytes(secret_key)
        .expect("Valid ML-DSA-65 secret key");
    sk.sign(message, None, crystals_dilithium::RandomMode::Deterministic)
        .expect("ML-DSA-65 deterministic signing")
        .to_vec()
}

/// Verify an ML-DSA-65 signature.
pub fn verify_mldsa65(
    signature: &[u8],
    message: &[u8],
    public_key: &[u8],
) -> bool {
    if public_key.len() != MLDSA65_PUBLICKEYBYTES {
        return false;
    }
    let pk = match crystals_dilithium::ml_dsa_65::PublicKey::from_bytes(public_key) {
        Ok(pk) => pk,
        Err(_) => return false,
    };
    pk.verify(message, signature, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_domain_separation() {
        // Same bytes, different lengths = different addresses
        let ed_pk = [0x42u8; 32];
        let ed_addr = derive_ed25519_address(&ed_pk);

        let mut pq_pk = [0x00u8; 96];
        pq_pk[..32].copy_from_slice(&ed_pk);
        let pq_addr = derive_mldsa65_address(&pq_pk);

        assert_ne!(
            ed_addr, pq_addr,
            "Domain separation must produce different addresses"
        );
    }

    #[test]
    fn test_ed25519_address_length() {
        let pk = [0x42u8; 32];
        let addr = derive_ed25519_address(&pk);
        assert_eq!(addr.len(), 32);
    }

    #[test]
    fn test_mldsa65_address_length() {
        let pk = [0x42u8; 96];
        let addr = derive_mldsa65_address(&pk);
        assert_eq!(addr.len(), 32);
    }

    #[test]
    fn test_deterministic_address() {
        let pk = [0x42u8; 32];
        let addr1 = derive_ed25519_address(&pk);
        let addr2 = derive_ed25519_address(&pk);
        assert_eq!(addr1, addr2);
    }

    #[test]
    fn test_different_keys_different_addresses() {
        let addr1 = derive_ed25519_address(&[0x42u8; 32]);
        let addr2 = derive_ed25519_address(&[0x99u8; 32]);
        assert_ne!(addr1, addr2);
    }

    #[test]
    fn test_address_type_enum() {
        assert_eq!(
            AddressType::Ed25519.domain_separator(),
            b"agentcoin-ed25519"
        );
        assert_eq!(
            AddressType::Mldsa65.domain_separator(),
            b"agentcoin-mldsa65"
        );
    }

    #[test]
    fn test_derive_address_api() {
        let addr = AddressType::Ed25519.derive_address(&[0x42u8; 32]);
        assert_eq!(addr.len(), 32);
    }

    #[test]
    fn test_address_type_domain_separators_are_unique() {
        assert_ne!(
            AddressType::Ed25519.domain_separator(),
            AddressType::Mldsa65.domain_separator()
        );
    }
}

// =============================================================================
// Serde Wrappers
// =============================================================================

/// Serde-safe wrapper for `[u8; 64]`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SerdeHash512(pub Hash512);

impl Deref for SerdeHash512 {
    type Target = Hash512;
    fn deref(&self) -> &Self::Target { &self.0 }
}

impl DerefMut for SerdeHash512 {
    fn deref_mut(&mut self) -> &mut Self::Target { &mut self.0 }
}

impl From<Hash512> for SerdeHash512 {
    fn from(arr: Hash512) -> Self { Self(arr) }
}

impl AsRef<[u8]> for SerdeHash512 {
    fn as_ref(&self) -> &[u8] { &self.0 }
}

/// Serde-safe wrapper for `[u8; 32]`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SerdeHash256(pub Hash256);

impl Deref for SerdeHash256 {
    type Target = Hash256;
    fn deref(&self) -> &Self::Target { &self.0 }
}

impl DerefMut for SerdeHash256 {
    fn deref_mut(&mut self) -> &mut Self::Target { &mut self.0 }
}

impl From<Hash256> for SerdeHash256 {
    fn from(arr: Hash256) -> Self { Self(arr) }
}

impl AsRef<[u8]> for SerdeHash256 {
    fn as_ref(&self) -> &[u8] { &self.0 }
}

// --- Serde for SerdeHash512 ---
impl Serialize for SerdeHash512 {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut seq = serializer.serialize_tuple(64)?;
        for byte in &self.0 {
            seq.serialize_element(byte)?;
        }
        seq.end()
    }
}

impl<'de> Deserialize<'de> for SerdeHash512 {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ArrayVisitor;
        impl<'de> Visitor<'de> for ArrayVisitor {
            type Value = SerdeHash512;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a 64-byte array")
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut arr = [0u8; 64];
                for i in 0..64 {
                    arr[i] = seq
                        .next_element()?
                        .ok_or_else(|| de::Error::invalid_length(i, &self))?;
                }
                Ok(SerdeHash512(arr))
            }
        }
        deserializer.deserialize_tuple(64, ArrayVisitor)
    }
}

// --- Serde for SerdeHash256 ---
impl Serialize for SerdeHash256 {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut seq = serializer.serialize_tuple(32)?;
        for byte in &self.0 {
            seq.serialize_element(byte)?;
        }
        seq.end()
    }
}

impl<'de> Deserialize<'de> for SerdeHash256 {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ArrayVisitor;
        impl<'de> Visitor<'de> for ArrayVisitor {
            type Value = SerdeHash256;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a 32-byte array")
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut arr = [0u8; 32];
                for i in 0..32 {
                    arr[i] = seq
                        .next_element()?
                        .ok_or_else(|| de::Error::invalid_length(i, &self))?;
                }
                Ok(SerdeHash256(arr))
            }
        }
        deserializer.deserialize_tuple(32, ArrayVisitor)
    }
}

/// An L2 transaction — the fundamental unit of state change in the execution layer.
///
/// Supports two modes:
/// - **Simple transfer**: `data` is empty, `recipient` is a user address.
/// - **Contract call**: `data` is non-empty, `recipient` is a native contract address.
///
/// # Key Types
///
/// - **Ed25519** (`address_type = Ed25519`, default): `sender` is the 32-byte
///   Ed25519 public key. `signature` is an Ed25519 signature.
/// - **ML-DSA-65** (`address_type = Mldsa65`): `sender` is the 32-byte derived
///   PQC address (`BLAKE3("agentcoin-mldsa65" || pqc_public_key)`).
///   `pqc_public_key` must contain the 96-byte ML-DSA-65 public key, and
///   `signature` is a placeholder (ML-DSA-65 sig verification not yet implemented).
///
/// # Fee Prioritization
///
/// The `fee` field is paid to the block producer (miner). Higher fee = higher
/// priority during block assembly.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct L2Transaction {
    /// Sender address (32 bytes).
    /// - Ed25519: the Ed25519 public key
    /// - ML-DSA-65: the derived PQC address
    pub sender: SerdeHash256,
    /// Account state key (32 bytes) — user address or native contract address.
    pub recipient: SerdeHash256,
    /// Transfer amount in the smallest atomic unit (micro-tokens).
    pub amount: u64,
    /// Account nonce, enabling multi-tx parallel execution.
    pub nonce: u64,
    /// Optional calldata for smart contract interactions (empty = simple transfer).
    #[serde(default)]
    pub data: Vec<u8>,
    /// Cryptographic signature proving intent.
    /// - Ed25519: 64-byte Ed25519 signature
    /// - ML-DSA-65: reserved (future ML-DSA-65 signature, ~3,309 bytes)
    pub signature: SerdeHash512,
    /// Address type — determines signature scheme and address derivation.
    /// Defaults to `Ed25519` for backward compatibility.
    #[serde(default)]
    pub address_type: AddressType,
    /// Priority fee paid to block producer (miner) in micro-tokens.
    /// Higher fee = higher priority during block assembly.
    #[serde(default)]
    pub fee: u64,
    /// ML-DSA-65 public key (96 bytes). Required when `address_type = Mldsa65`.
    /// Empty for Ed25519 transactions.
    #[serde(default)]
    pub pqc_public_key: Vec<u8>,
    /// ML-DSA-65 signature (variable length ~3,309 bytes for ML-DSA-65).
    /// Empty for Ed25519 transactions (where `signature` is used instead).
    #[serde(default)]
    pub pqc_signature: Vec<u8>,
}

impl L2Transaction {
    /// Create a new L2Transaction from raw byte arrays (simple transfer, no calldata).
    /// Defaults to Ed25519 address type with zero fee.
    pub fn new(
        sender: [u8; 32],
        recipient: [u8; 32],
        amount: u64,
        nonce: u64,
        signature: [u8; 64],
    ) -> Self {
        Self {
            sender: SerdeHash256(sender),
            recipient: SerdeHash256(recipient),
            amount,
            nonce,
            data: Vec::new(),
            signature: SerdeHash512(signature),
            address_type: AddressType::Ed25519,
            fee: 0,
            pqc_public_key: Vec::new(),
            pqc_signature: Vec::new(),
        }
    }

    /// Create a new L2Transaction with calldata for contract interaction.
    /// Defaults to Ed25519 address type with zero fee.
    pub fn new_with_data(
        sender: [u8; 32],
        recipient: [u8; 32],
        amount: u64,
        nonce: u64,
        data: Vec<u8>,
        signature: [u8; 64],
    ) -> Self {
        Self {
            sender: SerdeHash256(sender),
            recipient: SerdeHash256(recipient),
            amount,
            nonce,
            data,
            signature: SerdeHash512(signature),
            address_type: AddressType::Ed25519,
            fee: 0,
            pqc_public_key: Vec::new(),
            pqc_signature: Vec::new(),
        }
    }

    /// Create a new L2Transaction with explicit address type and fee.
    pub fn new_full(
        sender: [u8; 32],
        recipient: [u8; 32],
        amount: u64,
        nonce: u64,
        data: Vec<u8>,
        signature: [u8; 64],
        address_type: AddressType,
        fee: u64,
        pqc_public_key: Vec<u8>,
    ) -> Self {
        Self {
            sender: SerdeHash256(sender),
            recipient: SerdeHash256(recipient),
            amount,
            nonce,
            data,
            signature: SerdeHash512(signature),
            address_type,
            fee,
            pqc_public_key,
            pqc_signature: Vec::new(),
        }
    }

    /// Return raw sender bytes.
    pub fn sender_bytes(&self) -> &[u8; 32] { &self.sender.0 }
    /// Return raw recipient bytes.
    pub fn recipient_bytes(&self) -> &[u8; 32] { &self.recipient.0 }
    /// Return raw signature bytes.
    pub fn signature_bytes(&self) -> &[u8; 64] { &self.signature.0 }

    /// Canonical message for signing: sender || recipient || amount || nonce || data_len || data || address_type || fee.
    /// Includes address type and fee to prevent malleability.
    pub fn signing_message(&self) -> Vec<u8> {
        let mut msg = Vec::with_capacity(32 + 32 + 8 + 8 + 8 + self.data.len() + 1 + 8);
        msg.extend_from_slice(self.sender_bytes());
        msg.extend_from_slice(self.recipient_bytes());
        msg.extend_from_slice(&self.amount.to_le_bytes());
        msg.extend_from_slice(&self.nonce.to_le_bytes());
        msg.extend_from_slice(&(self.data.len() as u64).to_le_bytes());
        msg.extend_from_slice(&self.data);
        msg.push(self.address_type as u8);
        msg.extend_from_slice(&self.fee.to_le_bytes());
        msg
    }
}

/// A Layer 1 block header in the Block-DAG consensus.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct L1BlockHeader {
    /// References to multiple graph parents (Block-DAG structure).
    pub parents: Vec<SerdeHash512>,
    /// Coinbase reward transaction tracking (Blake3-512 of reward distribution).
    pub merkle_root: SerdeHash512,
    /// Global state balance root after this block's L2 transactions.
    pub zk_state_root: SerdeHash256,
    /// Proof identifier validating the state transitions.
    pub zk_proof_hash: SerdeHash256,
    /// Unix time in seconds for reward calculations.
    pub timestamp: u64,
    /// The mined nonce integer.
    pub nonce: u64,
    /// Result verifying the 4 GB memory-hard path (FishHash).
    pub mix_digest: SerdeHash512,
}

impl L1BlockHeader {
    /// Create a new L1BlockHeader from raw byte arrays.
    pub fn new(
        parents: Vec<[u8; 64]>,
        merkle_root: [u8; 64],
        zk_state_root: [u8; 32],
        zk_proof_hash: [u8; 32],
        timestamp: u64,
        nonce: u64,
        mix_digest: [u8; 64],
    ) -> Self {
        Self {
            parents: parents.into_iter().map(SerdeHash512).collect(),
            merkle_root: SerdeHash512(merkle_root),
            zk_state_root: SerdeHash256(zk_state_root),
            zk_proof_hash: SerdeHash256(zk_proof_hash),
            timestamp,
            nonce,
            mix_digest: SerdeHash512(mix_digest),
        }
    }
}
