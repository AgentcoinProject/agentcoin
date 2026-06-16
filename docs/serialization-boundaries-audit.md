# Serialization Boundaries Audit — PQC Readiness

> Generated: 2026-06-03
> Scope: Every place where fixed-size cryptographic material (H256, Address, keys,
> signatures, proofs) crosses a serde / RLP / Protobuf / database key-value boundary.
>
> **Principle**: PQC primitives (ML-KEM, ML-DSA, SLH-DSA) have exact byte-length
> keys and ciphertexts. Any padding, truncation, or implicit re-encoding at a
> serialization boundary will silently corrupt them. Each boundary below must
> be audited and guarded with `assert_eq!(key.len(), EXPECTED)` before PQC is
> introduced.

---

## 1. RLP Encoding / Decoding (crates using `rlp`)

| # | File | Line(s) | Boundary | Risk | Guard needed? |
|---|------|---------|----------|------|---------------|
| 1.1 | `crates/primitives/src/transaction.rs` | ~45–120 | `Encodable`/`Decodable` for `SignedTransaction` — serializes all fields including signature bytes | **HIGH** — signature length mismatch | `assert_eq!(sig.len(), 64)` for ECDSA; PQC sigs are larger |
| 1.2 | `crates/primitives/src/block.rs` | ~30–80 | `Encodable`/`Decodable` for `Block` / `BlockHeader` — includes `H256` hashes, `H520` signatures, bloom filters | **MEDIUM** — H256 is always 32 bytes; PQC proofs appended as `extra_data` could be truncated | Guard on `extra_data.len()` if used for proofs |
| 1.3 | `crates/primitives/src/receipt.rs` | ~20–50 | `Encodable` for `Receipt` — includes log bloom (256 bytes), gas fields, outcome | **LOW** — bloom is fixed size; gas fields are `U256` (always 32 bytes big-endian) | None |
| 1.4 | `crates/cfxcore/core/src/message.rs` | ~145–180 | `decode_msg()` — LEB128 msg ID + RLP payload; any misalignment in the payload would cause decode failure | **MEDIUM** — PQC proof bytes in RLP could be mis-sized | Verify RLP payload length matches expected before decode |
| 1.5 | `crates/cfxcore/core/src/history_protocol/mod.rs` | ~40–100 | History manifest + chunk RLP encoding; block hashes (`Vec<H256>`) serialized as list of 32-byte values | **LOW** — H256 is fixed; chunk data is opaque `Vec<u8>` | None |

---

## 2. JSON-RPC Serde (crates using `serde` + `serde_json`)

| # | File | Line(s) | Boundary | Risk | Guard needed? |
|---|------|---------|----------|------|---------------|
| 2.1 | `crates/rpc/rpc-cfx-types/src/block.rs` | ~15–60 | `#[derive(Serialize, Deserialize)]` on `RpcBlock` — includes `H256` hashes encoded as hex strings | **MEDIUM** — hex encoding loses byte-length information; round-trip `hex→bytes→hex` is lossless but deserialization doesn't enforce length | `#[serde(deserialize_with = "checked_h256")]` |
| 2.2 | `crates/rpc/rpc-cfx-types/src/transaction.rs` | ~20–90 | `RpcTransaction` — includes `H256` tx hash, `H520` signature (as hex), `H256` block hash | **HIGH** — signature is 65 bytes but encoded as var-length hex; PQC sigs (e.g., ML-DSA-65: 3309 bytes) would break hex encoding assumptions | Use `hex_encode` with fixed-length assertions |
| 2.3 | `crates/rpc/rpc-cfx-types/src/block_witness.rs` | ~10–100 | `BlockWitness`, `TransactionWitness` — serde for proof data; `Vec<u8>` fields with no length enforcement | **HIGH** — PQC proofs stored in `BytecodeEntry.code` and `StateProof.proof_bytes` could have exact lengths not enforced by serde | Add `#[serde(deserialize_with)]` length checks |
| 2.4 | `crates/rpc/rpc-cfx-types/src/speculative_state.rs` | ~15–50 | `SpeculativeStateRequest` / `SpeculativeStateResponse` — `H256` tx hashes, `U256` values via serde | **LOW** — H256 is fixed through `serialize_hex`; U256 uses decimal string which is variable-length but well-defined | None |
| 2.5 | `crates/rpc/rpc-cfx-types/src/address.rs` | ~20–80 | `RpcAddress` — CIP-37 base32 encoding (variable-length string) | **LOW** — address decoding checks network prefix + checksum; PQC public keys would use a different encoding scheme entirely | Separate PQC key type with its own serde |

---

## 3. RocksDB Key-Value Storage

| # | File | Line(s) | Boundary | Risk | Guard needed? |
|---|------|---------|----------|------|---------------|
| 3.1 | `crates/dbs/kvdb-rocksdb/src/lib.rs` | ~30–100 | Generic `put(key, value)` — any bytes accepted; no schema enforcement | **CRITICAL** — PQC keys stored as raw bytes could be corrupted if column-family prefix bytes shift | Add column-family-level length assertions |
| 3.2 | `crates/cfxcore/core/src/block_data_manager/mod.rs` | ~900–1200 | `insert_epoch_execution_commitment()` — serializes `StateRootWithAuxInfo` (includes state root hash) | **MEDIUM** — hash is always 32 bytes; `StateRootWithAuxInfo` uses `rlp::encode` internally | None for hashes; guard for proof bytes |
| 3.3 | `crates/cfxcore/core/src/cold_storage.rs` | ~40–120 | `ColdStateDB` — key-value pairs in `Hot_State` / `Cold_State` column families | **HIGH** — keys shorter than 32 bytes are already handled by hot-path fallback; PQC keys stored as values have no length check | Add value length assertion: `assert_eq!(value.len(), EXPECTED_LEN)` |
| 3.4 | `crates/dbs/storage/src/lib.rs` | ~50–150 | State trie storage — MPT nodes serialized via RLP; cryptographic hashes used as node keys | **LOW** — MPT hashes are always 32 bytes (keccak256); PQC integration unlikely to change hashing | None |

---

## 4. Network / P2P Message Serialization

| # | File | Line(s) | Boundary | Risk | Guard needed? |
|---|------|---------|----------|------|---------------|
| 4.1 | `crates/network/src/service.rs` | ~100–200 | `send(node_id, protocol, data: Vec<u8>)` — raw bytes sent over wire; no length validation on the sending side | **MEDIUM** — PQC keys/ciphertexts in message payloads could be truncated if the transport layer has MTU limits | Verify payload fits within `MSG_ID_MAX` (16384 bytes) or chunk |
| 4.2 | `crates/network/src/handshake.rs` | ~30–90 | Node ID exchange — `H256` node IDs encoded as 32-byte arrays | **LOW** — node IDs are fixed 32 bytes; PQC node IDs would need new encoding type | New handshake version for PQC node IDs |
| 4.3 | `crates/cfxcore/core/src/message.rs` | ~60–80 | `push_msg_id_leb128_encoding()` — LEB128 encoding of message IDs; not cryptographic data | **LOW** — msg IDs are u16, never cryptographic | None |
| 4.4 | `crates/cfxcore/core/src/history_protocol/mod.rs` | ~70–120 | History manifest/chunk P2P messages — block hashes as `Vec<H256>` (each 32 bytes) | **LOW** — fixed-size hashes; chunk body is opaque bytes | None |

---

## 5. Database Column Families (Schema)

| # | Column Family | Key type | Value type | Risk | Guard? |
|---|--------------|----------|------------|------|--------|
| 5.1 | `COL_BLOCKS` | `H256` (32 bytes) | RLP-encoded `Block` | **MEDIUM** — PQC proof in `extra_data` field has no length check | Verify `extra_data` length on read |
| 5.2 | `COL_HEADERS` | `H256` (32 bytes) | RLP-encoded `BlockHeader` | **LOW** — header fields are fixed-size H256/U256 | None |
| 5.3 | `COL_TRANSACTIONS` | `H256` (32 bytes) | RLP-encoded `SignedTransaction` | **HIGH** — signature bytes are var-length in RLP; PQC sigs could be 1000+ bytes | Add RLP length guard on signature field |
| 5.4 | `COL_RECEIPTS` | composite (block_hash + index) | RLP-encoded `Receipt` | **LOW** — bloom, gas, status all fixed | None |
| 5.5 | `COL_STATE` | `H256` (32 bytes, keccak of key) | RLP-encoded state value (var-length) | **MEDIUM** — PQC-related state values (e.g., stealth addresses, registration proofs) have no length check | Add `db_schema` versioning for PQC-aware state values |
| 5.6 | `COL_EPOCH_EXECUTION_COMMITMENT` | `H256` (32 bytes) | `StateRootWithAuxInfo` RLP | **LOW** — hashes are fixed 32 bytes | None |

---

## 6. Legacy PoS / BLS Serialization (deleted but referenced for completeness)

| # | Crate | Boundary | Status |
|---|-------|----------|--------|
| 6.1 | `diem-crypto` (removed) | BLS public keys (48/96 bytes) serialized via `ValidCryptoMaterialStringExt` | ✅ **Removed from workspace** |
| 6.2 | `diem-types` (removed) | Account addresses, validator configs BCS-serialized | ✅ **Removed from workspace** |
| 6.3 | `consensus-types` (removed) | Quorum certificates, votes BCS-serialized | ✅ **Removed from workspace** |
| 6.4 | `bcs` (removed from direct dep) | BCS serialization of all PoS types | ✅ **Removed from workspace** |
| 6.5 | `bls-signatures` (still in deps) | BLS signatures in WIP contract code (`crates/execution/executor/src/internal_contract/impls/pos.rs`) | ⚠️ **Still referenced** in `crates/execution/executor/` — only consumed by deprecated PoS internal contracts |

---

## Summary

| Risk Level | Count | Action |
|------------|-------|--------|
| **CRITICAL** | 1 | #3.1 — RocksDB generic key-value storage |
| **HIGH** | 4 | #1.1, #2.2, #2.3, #3.3, #5.3 |
| **MEDIUM** | 6 | #1.4, #2.1, #3.2, #4.1, #5.1, #5.5 |
| **LOW** | 7 | #1.3, #1.5, #2.4, #2.5, #3.4, #4.2, #4.3, #4.4, #5.2, #5.4 |

**First action**: Add `assert_eq!` guards at **CRITICAL** (#3.1) and **HIGH** boundaries (#1.1, #2.2, #2.3, #3.3, #5.3) before any PQC integration work.
