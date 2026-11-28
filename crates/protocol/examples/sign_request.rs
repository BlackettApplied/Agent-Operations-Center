//! Tiny CLI helper using `aoc_protocol::signing` for manual/scripted enrollment & telemetry verification.
//!
//! Usage:
//!   cargo run -p aoc-protocol --example sign_request -- keygen
//!     -> prints JSON `{ seed_b64, pubkey, key_fingerprint }`
//!   cargo run -p aoc-protocol --example sign_request -- sign-enrollment <seed_b64> <install_id> <method> <path> <audience> [body]
//!     -> prints JSON header map (`X-AOC-Install`, `X-AOC-Pubkey`, `X-AOC-Ts`, `X-AOC-Nonce`, `X-AOC-Sig`)
//!   cargo run -p aoc-protocol --example sign_request -- sign-telemetry <seed_b64> <reg_id> <method> <path> <audience> [body]
//!     -> prints JSON header map (`X-AOC-Reg`, `X-AOC-Ts`, `X-AOC-Nonce`, `X-AOC-Sig`)

use aoc_protocol::signing::{
    encode_pubkey, generate_signing_key, key_fingerprint, sign_enrollment, sign_telemetry, SigningKey,
};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;

fn decode_seed(seed_b64: &str) -> SigningKey {
    let bytes = URL_SAFE_NO_PAD
        .decode(seed_b64)
        .expect("invalid base64url seed");
    let raw: [u8; 32] = bytes.try_into().expect("seed must be 32 bytes");
    SigningKey::from_bytes(&raw)
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let cmd = args.get(1).map(String::as_str).unwrap_or("");

    match cmd {
        "keygen" => {
            let key = generate_signing_key();
            let seed_b64 = URL_SAFE_NO_PAD.encode(key.to_bytes());
            let vk = key.verifying_key();
            let out = serde_json::json!({
                "seed_b64": seed_b64,
                "pubkey": encode_pubkey(&vk),
                "key_fingerprint": key_fingerprint(&vk),
            });
            println!("{out}");
        }
        "sign-enrollment" => {
            if args.len() < 7 {
                eprintln!(
                    "usage: sign-enrollment <seed_b64> <install_id> <method> <path> <audience> [body]"
                );
                std::process::exit(2);
            }
            let key = decode_seed(&args[2]);
            let body = args.get(7).map(String::as_bytes).unwrap_or(b"");
            let headers = sign_enrollment(&key, &args[3], &args[4], &args[5], &args[6], body);
            println!(
                "{}",
                serde_json::to_string(&headers.to_header_map()).expect("serialize headers")
            );
        }
        "sign-telemetry" => {
            if args.len() < 7 {
                eprintln!(
                    "usage: sign-telemetry <seed_b64> <reg_id> <method> <path> <audience> [body]"
                );
                std::process::exit(2);
            }
            let key = decode_seed(&args[2]);
            let body = args.get(7).map(String::as_bytes).unwrap_or(b"");
            let headers = sign_telemetry(&key, &args[3], &args[4], &args[5], &args[6], body);
            println!(
                "{}",
                serde_json::to_string(&headers.to_header_map()).expect("serialize headers")
            );
        }
        _ => {
            eprintln!("unknown subcommand (expected: keygen | sign-enrollment | sign-telemetry)");
            std::process::exit(2);
        }
    }
}
