// Copyright AgentCoin Foundation. All rights reserved.
// AgentCoin is free software and distributed under GNU General Public License.
// See http://www.gnu.org/licenses/

//! A small CLI tool to sign AgentCoin-native transactions and output the raw
//! RLP-encoded hex for submission via `cfx_sendRawTransaction`.
//!
//! Usage:
//!   tx-signer <private_key_hex> <nonce> <gas_price> <gas> <to_addr_hex> <value> <storage_limit> <epoch_height> <chain_id> [data_hex]

use cfx_types::{H160, U256};
use primitives::{
    transaction::NativeTransaction,
    Action, SignedTransaction, Transaction,
};
use std::str::FromStr;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 10 {
        eprintln!(
            "Usage: {} <private_key_hex> <nonce> <gas_price> <gas> <to_addr_hex> <value> <storage_limit> <epoch_height> <chain_id> [data_hex]",
            args[0]
        );
        std::process::exit(1);
    }

    let private_key_hex = &args[1];
    let nonce = U256::from_dec_str(&args[2]).expect("invalid nonce");
    let gas_price = U256::from_dec_str(&args[3]).expect("invalid gas_price");
    let gas = U256::from_dec_str(&args[4]).expect("invalid gas");
    let to_addr_hex = &args[5];
    let value = U256::from_dec_str(&args[6]).expect("invalid value");
    let storage_limit: u64 = args[7].parse().expect("invalid storage_limit");
    let epoch_height: u64 = args[8].parse().expect("invalid epoch_height");
    let chain_id: u32 = args[9].parse().expect("invalid chain_id");
    let data = if args.len() > 10 {
        let d = &args[10];
        if d.starts_with("0x") || d.starts_with("0X") {
            hex::decode(&d[2..]).expect("invalid data hex")
        } else {
            hex::decode(d).expect("invalid data hex")
        }
    } else {
        vec![]
    };

    // Parse recipient address and convert to AgentCoin format
    // For AgentCoin native space, the first nibble must be 0x1 (user account type bits)
    let to_hex = to_addr_hex
        .strip_prefix("0x")
        .or_else(|| to_addr_hex.strip_prefix("0X"))
        .unwrap_or(to_addr_hex);
    let to_address_raw = H160::from_str(to_hex).expect("invalid to address hex");
    // Convert to AgentCoin user address: set high nibble of first byte to 0x1
    // (TYPE_BITS_USER_ACCOUNT = 0x10)
    let mut addr_bytes = [0u8; 20];
    addr_bytes.copy_from_slice(to_address_raw.as_bytes());
    addr_bytes[0] = (addr_bytes[0] & 0x0f) | 0x10;
    let to_address = H160::from(addr_bytes);

    // Parse private key
    let sk_hex = private_key_hex
        .strip_prefix("0x")
        .or_else(|| private_key_hex.strip_prefix("0X"))
        .unwrap_or(private_key_hex);
    let secret = cfxkey::Secret::from_str(sk_hex)
        .expect("invalid private key hex");

    // Build the native transaction (CIP-155 legacy format)
    let native_tx = NativeTransaction {
        nonce,
        gas_price,
        gas,
        action: Action::Call(to_address),
        value,
        storage_limit,
        epoch_height,
        chain_id,
        data: data.into(),
    };

    // Convert to Transaction and sign
    let tx: Transaction = native_tx.into();
    let signed: SignedTransaction = tx.sign(&secret);

    // RLP-encode the full transaction (with signature)
    let raw = rlp::encode(&signed.transaction);
    println!("0x{}", hex::encode(raw));
}
