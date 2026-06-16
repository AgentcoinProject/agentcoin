//! Key management for AgentCoin.
//!
//! Supports two key types:
//! - **Ed25519** (legacy) — fast, small keys (32 bytes), quantum-vulnerable
//! - **ML-DSA-65** (PQC) — post-quantum secure, larger keys
//!
//! Addresses are derived via domain-separated BLAKE3 hashes, ensuring
//! cross-protocol security even if the same public key material is reused.

use crypto_primitives::{
    derive_ed25519_address, derive_mldsa65_address,
    generate_mldsa65_keypair_os, verify_mldsa65, AddressType, Hash256,
};
use ed25519_dalek::{Signer, SigningKey};
use rand_08::RngCore;
use serde::{Deserialize, Serialize};

// =============================================================================
// AgentCoin Key
// =============================================================================

/// A loaded AgentCoin keypair, supporting both Ed25519 and ML-DSA-65.
#[derive(Clone, Debug)]
pub enum AgentCoinKey {
    /// Ed25519 keypair (legacy, quantum-vulnerable).
    Ed25519 {
        /// Ed25519 signing key.
        signing_key: SigningKey,
        /// Cached 32-byte address (derived on construction).
        address: Hash256,
    },
    /// ML-DSA-65 post-quantum keypair.
    Mldsa65 {
        /// ML-DSA-65 secret key bytes.
        secret_key: Vec<u8>,
        /// ML-DSA-65 public key bytes.
        public_key: Vec<u8>,
        /// Cached 32-byte PQC address (derived on construction).
        address: Hash256,
    },
}

/// Serialized key file format.
#[derive(Serialize, Deserialize)]
pub struct KeyFile {
    /// Hex-encoded key material.
    pub secret: String,
    /// Hex-encoded public key.
    pub public: String,
    /// Address type ("ed25519" or "mldsa65").
    #[serde(default = "default_key_type")]
    pub key_type: String,
}

fn default_key_type() -> String {
    "ed25519".to_string()
}

impl AgentCoinKey {
    /// Generate a new Ed25519 keypair using OS randomness.
    pub fn generate() -> Self {
        let mut secret_bytes = [0u8; 32];
        rand_08::rngs::OsRng.fill_bytes(&mut secret_bytes);
        let signing_key = SigningKey::from_bytes(&secret_bytes);
        let public_key = signing_key.verifying_key().to_bytes();
        let address = derive_ed25519_address(&public_key);

        Self::Ed25519 {
            signing_key,
            address,
        }
    }

    /// Generate a new ML-DSA-65 (post-quantum) keypair using OS randomness.
    pub fn generate_pqc() -> Self {
        let (public_key, secret_key) = generate_mldsa65_keypair_os();
        let address = derive_mldsa65_address(&public_key);

        Self::Mldsa65 {
            secret_key,
            public_key,
            address,
        }
    }

    /// Create an Ed25519 key from raw 32-byte Ed25519 secret key bytes.
    pub fn from_secret_bytes(bytes: &[u8; 32]) -> Self {
        let signing_key = SigningKey::from_bytes(bytes);
        let public_key = signing_key.verifying_key().to_bytes();
        let address = derive_ed25519_address(&public_key);

        Self::Ed25519 {
            signing_key,
            address,
        }
    }

    /// Create an ML-DSA-65 key from explicit secret and public key bytes.
    pub fn from_pqc_bytes(secret_key: Vec<u8>, public_key: Vec<u8>) -> Self {
        let address = derive_mldsa65_address(&public_key);
        Self::Mldsa65 {
            secret_key,
            public_key,
            address,
        }
    }

    /// Load a key from a JSON key file on disk.
    pub fn load(path: impl AsRef<std::path::Path>) -> Result<Self, String> {
        let contents =
            std::fs::read_to_string(path).map_err(|e| format!("Read error: {}", e))?;
        let keyfile: KeyFile =
            serde_json::from_str(&contents).map_err(|e| format!("Parse error: {}", e))?;

        match keyfile.key_type.as_str() {
            "ed25519" => {
                let secret_bytes = hex::decode(&keyfile.secret)
                    .map_err(|e| format!("Hex decode error: {}", e))?;
                if secret_bytes.len() != 32 {
                    return Err("Ed25519 secret key must be 32 bytes".to_string());
                }
                let mut arr = [0u8; 32];
                arr.copy_from_slice(&secret_bytes);
                Ok(Self::from_secret_bytes(&arr))
            }
            "mldsa65" => {
                let sk = hex::decode(&keyfile.secret)
                    .map_err(|e| format!("Hex decode error: {}", e))?;
                let pk = hex::decode(&keyfile.public)
                    .map_err(|e| format!("Hex decode error: {}", e))?;
                if sk.len() != crypto_primitives::MLDSA65_SECRETKEYBYTES {
                    return Err(format!(
                        "ML-DSA-65 secret key must be {} bytes",
                        crypto_primitives::MLDSA65_SECRETKEYBYTES
                    ));
                }
                if pk.len() != crypto_primitives::MLDSA65_PUBLICKEYBYTES {
                    return Err(format!(
                        "ML-DSA-65 public key must be {} bytes",
                        crypto_primitives::MLDSA65_PUBLICKEYBYTES
                    ));
                }
                Ok(Self::from_pqc_bytes(sk, pk))
            }
            other => Err(format!("Unsupported key type '{}'", other)),
        }
    }

    /// Save this key to a JSON file on disk.
    pub fn save(&self, path: impl AsRef<std::path::Path>) -> Result<(), String> {
        let (key_type, secret_hex, public_hex) = match self {
            Self::Ed25519 { signing_key, .. } => (
                "ed25519".to_string(),
                hex::encode(signing_key.to_bytes()),
                hex::encode(signing_key.verifying_key().to_bytes()),
            ),
            Self::Mldsa65 { secret_key, public_key, .. } => (
                "mldsa65".to_string(),
                hex::encode(secret_key),
                hex::encode(public_key),
            ),
        };
        let keyfile = KeyFile {
            secret: secret_hex,
            public: public_hex,
            key_type,
        };
        let json = serde_json::to_string_pretty(&keyfile)
            .map_err(|e| format!("Serialize error: {}", e))?;
        std::fs::write(path, &json).map_err(|e| format!("Write error: {}", e))?;
        Ok(())
    }

    /// Get the address type this key uses.
    pub fn address_type(&self) -> AddressType {
        match self {
            Self::Ed25519 { .. } => AddressType::Ed25519,
            Self::Mldsa65 { .. } => AddressType::Mldsa65,
        }
    }

    /// Get the 32-byte derived address.
    pub fn address(&self) -> &Hash256 {
        match self {
            Self::Ed25519 { address, .. } => address,
            Self::Mldsa65 { address, .. } => address,
        }
    }

    /// Get the public key bytes.
    pub fn public_key(&self) -> Vec<u8> {
        match self {
            Self::Ed25519 { signing_key, .. } => {
                signing_key.verifying_key().to_bytes().to_vec()
            }
            Self::Mldsa65 { public_key, .. } => public_key.clone(),
        }
    }

    /// Get the raw secret key bytes.
    pub fn secret_bytes(&self) -> Vec<u8> {
        match self {
            Self::Ed25519 { signing_key, .. } => signing_key.to_bytes().to_vec(),
            Self::Mldsa65 { secret_key, .. } => secret_key.clone(),
        }
    }

    /// Sign a message with the key.
    pub fn sign(&self, message: &[u8]) -> Vec<u8> {
        match self {
            Self::Ed25519 { signing_key, .. } => {
                signing_key.sign(message).to_bytes().to_vec()
            }
            Self::Mldsa65 { secret_key, .. } => {
                crypto_primitives::sign_mldsa65(message, secret_key)
            }
        }
    }

    /// Verify a signature produced by this key's public key.
    pub fn verify(&self, message: &[u8], signature: &[u8]) -> bool {
        match self {
            Self::Ed25519 { signing_key, .. } => {
                let pk = signing_key.verifying_key();
                let sig = match ed25519_dalek::Signature::from_slice(signature) {
                    Ok(s) => s,
                    Err(_) => return false,
                };
                pk.verify_strict(message, &sig).is_ok()
            }
            Self::Mldsa65 { public_key, .. } => {
                verify_mldsa65(signature, message, public_key)
            }
        }
    }
}

// =============================================================================
// Utilities
// =============================================================================

/// Format an address as a human-readable hex string.
pub fn format_address(addr: &Hash256) -> String {
    format!("0x{}", hex::encode(addr))
}

/// Format an address with an explicit address type prefix.
pub fn format_typed_address(addr: &Hash256, addr_type: AddressType) -> String {
    let prefix = match addr_type {
        AddressType::Ed25519 => "ed",
        AddressType::Mldsa65 => "pq",
    };
    format!("{}:0x{}", prefix, hex::encode(addr))
}

/// Parse a formatted address string back into bytes.
pub fn parse_address(s: &str) -> Result<Hash256, String> {
    let hex_str = if let Some(stripped) = s.strip_prefix("ed:0x") {
        stripped
    } else if let Some(stripped) = s.strip_prefix("pq:0x") {
        stripped
    } else if let Some(stripped) = s.strip_prefix("0x") {
        stripped
    } else {
        s
    };

    let bytes = hex::decode(hex_str).map_err(|e| format!("Hex decode error: {}", e))?;
    if bytes.len() != 32 {
        return Err(format!("Address must be 32 bytes, got {}", bytes.len()));
    }
    let mut addr = [0u8; 32];
    addr.copy_from_slice(&bytes);
    Ok(addr)
}

// =============================================================================
// Tests
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crypto_primitives::generate_mldsa65_keypair;

    #[test]
    fn test_generate_and_derive_address() {
        let key = AgentCoinKey::generate();
        assert_eq!(key.address_type(), AddressType::Ed25519);
        assert_eq!(key.address().len(), 32);
    }

    #[test]
    fn test_from_secret_bytes_deterministic() {
        let secret = [0xabu8; 32];
        let key = AgentCoinKey::from_secret_bytes(&secret);
        let key2 = AgentCoinKey::from_secret_bytes(&secret);
        assert_eq!(key.address(), key2.address());
    }

    #[test]
    fn test_save_and_load_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test-key.json");

        let key = AgentCoinKey::from_secret_bytes(&[0xabu8; 32]);
        key.save(&path).unwrap();

        let loaded = AgentCoinKey::load(&path).unwrap();
        assert_eq!(key.address(), loaded.address());
        assert_eq!(key.secret_bytes(), loaded.secret_bytes());
    }

    #[test]
    fn test_sign_and_verify() {
        let key = AgentCoinKey::generate();
        let message = b"hello world";
        let signature = key.sign(message);
        assert!(key.verify(message, &signature));
    }

    #[test]
    fn test_format_and_parse_address() {
        let key = AgentCoinKey::generate();
        let formatted = format_address(key.address());
        let parsed = parse_address(&formatted).unwrap();
        assert_eq!(*key.address(), parsed);
    }

    #[test]
    fn test_parse_raw_hex() {
        let addr = [0x42u8; 32];
        let formatted = format!("0x{}", hex::encode(addr));
        let parsed = parse_address(&formatted).unwrap();
        assert_eq!(addr, parsed);
    }

    #[test]
    fn test_pqc_address_derivation() {
        let key = AgentCoinKey::generate_pqc();
        let addr = *key.address();
        assert_eq!(addr.len(), 32);

        // Domain separation: Ed25519 and PQC should produce different addresses
        let ed_addr = derive_ed25519_address(&[0x99u8; 32]);
        assert_ne!(addr, ed_addr, "Domain separation must prevent cross-protocol attacks");
    }

    #[test]
    fn test_generate_pqc_keypair() {
        let key = AgentCoinKey::generate_pqc();
        assert_eq!(key.address_type(), AddressType::Mldsa65);
        assert_eq!(key.address().len(), 32);
        assert_eq!(key.public_key().len(), crypto_primitives::MLDSA65_PUBLICKEYBYTES);
        assert_eq!(key.secret_bytes().len(), crypto_primitives::MLDSA65_SECRETKEYBYTES);
    }

    #[test]
    fn test_pqc_sign_and_verify() {
        let key = AgentCoinKey::generate_pqc();
        let message = b"post-quantum test message";
        let signature = key.sign(message);

        // ML-DSA-65 signatures are 3309 bytes
        assert_eq!(signature.len(), crypto_primitives::MLDSA65_SIGNBYTES,
            "ML-DSA-65 sig should be {} bytes", crypto_primitives::MLDSA65_SIGNBYTES);

        // Verify using the key's own verify method
        assert!(key.verify(message, &signature));

        // Tampered message should fail
        assert!(!key.verify(b"tampered message", &signature));
    }

    #[test]
    fn test_pqc_save_and_load_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pqc-test-key.json");

        let key = AgentCoinKey::generate_pqc();
        key.save(&path).unwrap();

        let loaded = AgentCoinKey::load(&path).unwrap();
        assert_eq!(key.address(), loaded.address());
        assert_eq!(key.secret_bytes(), loaded.secret_bytes());
        assert_eq!(key.public_key(), loaded.public_key());
        assert_eq!(loaded.address_type(), AddressType::Mldsa65);
    }

    #[test]
    fn test_pqc_deterministic_signing() {
        let seed = [0x42u8; 32];
        let (pk1, sk1) = generate_mldsa65_keypair(&seed);
        let (pk2, sk2) = generate_mldsa65_keypair(&seed);

        assert_eq!(pk1, pk2);
        assert_eq!(sk1, sk2);

        let key1 = AgentCoinKey::from_pqc_bytes(sk1, pk1);
        let key2 = AgentCoinKey::from_pqc_bytes(sk2, pk2);

        let msg = b"deterministic test";
        let sig1 = key1.sign(msg);
        let sig2 = key2.sign(msg);

        assert_eq!(sig1, sig2, "ML-DSA-65 deterministic mode must produce identical sigs");
    }
}
