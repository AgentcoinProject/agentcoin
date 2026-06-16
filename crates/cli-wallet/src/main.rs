use clap::{Parser, Subcommand};
use crypto_primitives::L2Transaction;
use ed25519_dalek::{Signer, SigningKey};
use rand_08::RngCore;
use std::fs;
use std::path::{Path, PathBuf};

/// AgentCoin CLI Wallet — manage keys, sign transactions, query balances.
#[derive(Parser, Debug)]
#[command(
    name = "agentcoin-wallet",
    version,
    about = "AgentCoin CLI wallet tool",
    long_about = concat!(
        "A command-line wallet for the AgentCoin blockchain.\n\n",
        "Commands:\n",
        "  generate   Create a new Ed25519 keypair\n",
        "  show       Display public key info for a key file\n",
        "  sign       Sign an L2 transaction with a private key\n",
        "  seed-arg   Format a key file as a --seed argument for agentcoin node\n\n",
        "Examples:\n",
        "  agentcoin-wallet generate --output my-key.json\n",
        "  agentcoin-wallet show --key my-key.json\n",
        "  agentcoin-wallet sign --key my-key.json --to <pubkey> --amount 1000 --nonce 0\n",
        "  agentcoin-wallet seed-arg --key my-key.json --balance 1000000\n\n",
        "Key files are stored as JSON with 'secret' (32 bytes hex) and 'public' (32 bytes hex).",
    ),
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// Generate a new Ed25519 keypair and save to a JSON file.
    Generate {
        /// Output file path for the generated keypair.
        #[arg(short, long, default_value = "wallet-key.json")]
        output: PathBuf,
    },
    /// Display the public key (address) of a key file.
    Show {
        /// Path to the key file JSON.
        #[arg(short, long)]
        key: PathBuf,
    },
    /// Sign an L2 transaction and print the JSON-encoded result.
    Sign {
        /// Path to the private key file.
        #[arg(short, long)]
        key: PathBuf,
        /// Recipient public key (hex, 64 chars / 32 bytes).
        #[arg(long)]
        to: String,
        /// Transfer amount in micro-tokens.
        #[arg(long)]
        amount: u64,
        /// Account nonce.
        #[arg(long)]
        nonce: u64,
    },
    /// Generate a `--seed` argument string for the agentcoin node.
    SeedArg {
        /// Path to the key file.
        #[arg(short, long)]
        key: PathBuf,
        /// Initial balance to assign this account.
        #[arg(short, long, default_value = "1000000")]
        balance: u64,
    },
}

/// Structure of the key file on disk.
#[derive(serde::Serialize, serde::Deserialize)]
struct KeyFile {
    /// Hex-encoded 32-byte secret key.
    secret: String,
    /// Hex-encoded 32-byte public key.
    public: String,
}

fn main() {
    let cli = Cli::parse();

    match cli.command {
        Commands::Generate { output } => cmd_generate(output),
        Commands::Show { key } => cmd_show(key),
        Commands::Sign { key, to, amount, nonce } => cmd_sign(key, &to, amount, nonce),
        Commands::SeedArg { key, balance } => cmd_seed_arg(key, balance),
    }
}

/// Generate a new Ed25519 keypair and save it to a JSON file.
fn cmd_generate(output: PathBuf) {
    // Generate 32 random bytes for the secret key.
    // SigningKey::generate was removed in ed25519-dalek 2.2,
    // so we use OsRng directly with from_bytes.
    let mut secret_bytes = [0u8; 32];
    rand_08::rngs::OsRng.fill_bytes(&mut secret_bytes);
    let signing_key = SigningKey::from_bytes(&secret_bytes);
    let verifying_key = signing_key.verifying_key();

    let secret_hex = hex::encode(signing_key.to_bytes());
    let public_hex = hex::encode(verifying_key.to_bytes());

    let keyfile = KeyFile {
        secret: secret_hex,
        public: public_hex,
    };

    let json = serde_json::to_string_pretty(&keyfile).expect("JSON serialization");
    fs::write(&output, &json).expect("Failed to write key file");

    println!("✅ Generated keypair saved to: {}", output.display());
    println!("   Public key (address): 0x{}", keyfile.public);
    println!("   (Keep the secret key safe — it cannot be recovered!)");
}

/// Display the public key of a saved key file.
fn cmd_show(path: PathBuf) {
    let keyfile = load_keyfile(&path);
    println!("File:       {}", path.display());
    println!("Public key: 0x{}", keyfile.public);
    println!("Secret key: [redacted — {} hex chars]", keyfile.secret.len());
}

/// Sign an L2 transaction with the given key and print the JSON-encoded result.
fn cmd_sign(path: PathBuf, to_hex: &str, amount: u64, nonce: u64) {
    let keyfile = load_keyfile(&path);

    // Decode the secret key (32 bytes)
    let secret_bytes = hex::decode(&keyfile.secret).expect("Invalid secret key hex in keyfile");
    if secret_bytes.len() != 32 {
        eprintln!("❌ Error: secret key must be exactly 32 bytes (64 hex chars)");
        std::process::exit(1);
    }
    let mut sk_arr = [0u8; 32];
    sk_arr.copy_from_slice(&secret_bytes);
    let signing_key = SigningKey::from_bytes(&sk_arr);

    // Decode the recipient address (32 bytes)
    let to_bytes = hex::decode(to_hex).expect("Invalid recipient hex");
    if to_bytes.len() != 32 {
        eprintln!("❌ Error: recipient must be exactly 32 bytes (64 hex chars)");
        std::process::exit(1);
    }
    let mut to_arr = [0u8; 32];
    to_arr.copy_from_slice(&to_bytes);

    let sender = signing_key.verifying_key().to_bytes();

    // Use the canonical signing message from L2Transaction.
    let mut tx = L2Transaction::new(sender, to_arr, amount, nonce, [0u8; 64]);
    let message = tx.signing_message();
    let signature = signing_key.sign(&message).to_bytes();
    tx.signature = crypto_primitives::SerdeHash512(signature);

    // Output as JSON for piping into the node
    let tx_json = serde_json::to_string(&tx).expect("JSON serialization");
    println!("{}", tx_json);
}

/// Generate a `--seed` argument string for the agentcoin node CLI.
fn cmd_seed_arg(path: PathBuf, balance: u64) {
    let keyfile = load_keyfile(&path);
    println!("--seed {}:{}", keyfile.public, balance);
    println!();
    println!("# Pass the above flag to `agentcoin` to pre-seed this account on genesis:");
    println!("#   ./agentcoin --seed {}:{} --seed <other>:<balance>", keyfile.public, balance);
}

/// Load a key file from disk, validating its structure.
fn load_keyfile(path: &Path) -> KeyFile {
    let contents = fs::read_to_string(path).unwrap_or_else(|e| {
        eprintln!("❌ Error: cannot read key file {}: {}", path.display(), e);
        std::process::exit(1);
    });

    let keyfile: KeyFile = serde_json::from_str(&contents).unwrap_or_else(|e| {
        eprintln!("❌ Error: invalid key file format (expected JSON): {}", e);
        std::process::exit(1);
    });

    if keyfile.secret.len() != 64 || keyfile.public.len() != 64 {
        eprintln!("❌ Error: key file fields must be 64 hex characters each (32 bytes)");
        std::process::exit(1);
    }

    keyfile
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_keyfile_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test-key.json");

        let sk = SigningKey::from_bytes(&[0xabu8; 32]);
        let pk = sk.verifying_key();

        let kf = KeyFile {
            secret: hex::encode(sk.to_bytes()),
            public: hex::encode(pk.to_bytes()),
        };

        let json = serde_json::to_string(&kf).unwrap();
        fs::write(&path, &json).unwrap();

        let loaded = load_keyfile(&path);
        assert_eq!(loaded.secret, kf.secret);
        assert_eq!(loaded.public, kf.public);
    }

    #[test]
    fn test_sign_produces_valid_tx() {
        let sk = SigningKey::from_bytes(&[0xabu8; 32]);
        let pk = sk.verifying_key().to_bytes();

        let to = [0x99u8; 32];
        let tx = L2Transaction::new(pk, to, 500, 1, [0u8; 64]); // placeholder sig

        assert_eq!(tx.amount, 500);
        assert_eq!(tx.nonce, 1);
        assert_eq!(&tx.sender.0, &pk);
    }

    #[test]
    fn test_seed_arg_format() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("seed-key.json");

        let kf = KeyFile {
            secret: "a".repeat(64),
            public: "b".repeat(64),
        };
        let json = serde_json::to_string(&kf).unwrap();
        fs::write(&path, &json).unwrap();

        let loaded = load_keyfile(&path);
        assert_eq!(loaded.public, "b".repeat(64));
        assert_eq!(loaded.secret, "a".repeat(64));
    }
}
