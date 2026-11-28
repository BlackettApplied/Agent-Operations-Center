//! Observer request signing profile (plan §2).
//!
//! Canonical string (7 lines, LF-separated, no trailing newline):
//! `v1\n{METHOD}\n{PATH}\n{AUDIENCE}\n{TS}\n{NONCE}\n{hex(SHA256(body))}`
//!
//! - `METHOD`: uppercase ASCII HTTP method (e.g. `POST`, `GET`)
//! - `PATH`: request path including `?query` if present
//! - `AUDIENCE`: configured server identity (never from forwarded headers)
//! - `TS`: Unix timestamp in whole seconds
//! - `NONCE`: 16 random bytes encoded as unpadded base64url (22 chars)
//! - `hex(SHA256(body))`: lowercase hex SHA-256 digest of the raw body bytes
//!
//! Telemetry headers:
//!   `X-AOC-Reg`, `X-AOC-Ts`, `X-AOC-Nonce`, `X-AOC-Sig`
//!
//! Enrollment headers (before registration exists):
//!   `X-AOC-Install`, `X-AOC-Pubkey`, `X-AOC-Ts`, `X-AOC-Nonce`, `X-AOC-Sig`

use std::collections::BTreeMap;
use std::fmt;
use std::time::{SystemTime, UNIX_EPOCH};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use ed25519_dalek::{Signature, Signer, Verifier};
use rand::rngs::OsRng;
use rand::RngCore;
use sha2::{Digest, Sha256};

pub use ed25519_dalek::{SigningKey, VerifyingKey};

pub const SIGNATURE_VERSION: &str = "v1";
pub const HEADER_REG: &str = "X-AOC-Reg";
pub const HEADER_INSTALL: &str = "X-AOC-Install";
pub const HEADER_PUBKEY: &str = "X-AOC-Pubkey";
pub const HEADER_TS: &str = "X-AOC-Ts";
pub const HEADER_NONCE: &str = "X-AOC-Nonce";
pub const HEADER_SIG: &str = "X-AOC-Sig";

pub const NONCE_BYTES: usize = 16;
pub const FRESHNESS_WINDOW_SECS: i64 = 120;

#[derive(Debug)]
pub enum SigningError {
    InvalidBase64(base64::DecodeError),
    InvalidPublicKeyLength(usize),
    InvalidPublicKey,
    InvalidSignatureLength(usize),
    VerificationFailed,
}

impl fmt::Display for SigningError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidBase64(err) => write!(f, "invalid base64url encoding: {err}"),
            Self::InvalidPublicKeyLength(len) => {
                write!(f, "expected 32-byte Ed25519 public key, got {len} bytes")
            }
            Self::InvalidPublicKey => write!(f, "invalid Ed25519 public key bytes"),
            Self::InvalidSignatureLength(len) => {
                write!(f, "expected 64-byte Ed25519 signature, got {len} bytes")
            }
            Self::VerificationFailed => write!(f, "Ed25519 signature verification failed"),
        }
    }
}

impl std::error::Error for SigningError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TelemetryHeaders {
    pub reg: String,
    pub ts: String,
    pub nonce: String,
    pub sig: String,
}

impl TelemetryHeaders {
    pub fn to_header_map(&self) -> BTreeMap<String, String> {
        let mut map = BTreeMap::new();
        map.insert(HEADER_REG.to_string(), self.reg.clone());
        map.insert(HEADER_TS.to_string(), self.ts.clone());
        map.insert(HEADER_NONCE.to_string(), self.nonce.clone());
        map.insert(HEADER_SIG.to_string(), self.sig.clone());
        map
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnrollmentHeaders {
    pub install: String,
    pub pubkey: String,
    pub ts: String,
    pub nonce: String,
    pub sig: String,
}

impl EnrollmentHeaders {
    pub fn to_header_map(&self) -> BTreeMap<String, String> {
        let mut map = BTreeMap::new();
        map.insert(HEADER_INSTALL.to_string(), self.install.clone());
        map.insert(HEADER_PUBKEY.to_string(), self.pubkey.clone());
        map.insert(HEADER_TS.to_string(), self.ts.clone());
        map.insert(HEADER_NONCE.to_string(), self.nonce.clone());
        map.insert(HEADER_SIG.to_string(), self.sig.clone());
        map
    }
}

/// Generate a fresh Ed25519 signing keypair using OS randomness.
pub fn generate_signing_key() -> SigningKey {
    SigningKey::generate(&mut OsRng)
}

/// Generate 16 random bytes encoded as unpadded base64url.
pub fn generate_nonce() -> String {
    let mut buf = [0u8; NONCE_BYTES];
    OsRng.fill_bytes(&mut buf);
    URL_SAFE_NO_PAD.encode(buf)
}

/// Current Unix timestamp in seconds.
pub fn current_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock before UNIX_EPOCH")
        .as_secs() as i64
}

/// Lowercase hex-encoded SHA-256 digest of `body`.
pub fn sha256_hex(body: &[u8]) -> String {
    let digest = Sha256::digest(body);
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

/// Build the v1 canonical string to be signed.
pub fn canonical_string(
    method: &str,
    path: &str,
    audience: &str,
    ts: i64,
    nonce: &str,
    body: &[u8],
) -> String {
    let method_upper = method.to_ascii_uppercase();
    let body_hash = sha256_hex(body);
    format!("{SIGNATURE_VERSION}\n{method_upper}\n{path}\n{audience}\n{ts}\n{nonce}\n{body_hash}")
}

/// Compute the human-verifiable key fingerprint of a raw 32-byte Ed25519 public key:
/// SHA-256 of the raw pubkey bytes, first 16 bytes lowercase hex grouped in 4s (`xxxx:xxxx:...`).
pub fn key_fingerprint(key: &VerifyingKey) -> String {
    let digest = Sha256::digest(key.to_bytes());
    let mut out = String::with_capacity(39);
    for (i, byte) in digest[..16].iter().enumerate() {
        if i > 0 && i % 2 == 0 {
            out.push(':');
        }
        use std::fmt::Write;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

/// Encode raw 32-byte Ed25519 public key as unpadded base64url.
pub fn encode_pubkey(key: &VerifyingKey) -> String {
    URL_SAFE_NO_PAD.encode(key.to_bytes())
}

/// Decode unpadded base64url raw 32-byte Ed25519 public key.
pub fn decode_pubkey(encoded: &str) -> Result<VerifyingKey, SigningError> {
    let bytes = URL_SAFE_NO_PAD
        .decode(encoded)
        .map_err(SigningError::InvalidBase64)?;
    let raw: [u8; 32] = bytes
        .try_into()
        .map_err(|v: Vec<u8>| SigningError::InvalidPublicKeyLength(v.len()))?;
    VerifyingKey::from_bytes(&raw).map_err(|_| SigningError::InvalidPublicKey)
}

/// Sign a pre-built canonical string and return unpadded base64url signature.
pub fn sign_canonical(key: &SigningKey, canonical: &str) -> String {
    let sig = key.sign(canonical.as_bytes());
    URL_SAFE_NO_PAD.encode(sig.to_bytes())
}

/// Verify an unpadded base64url Ed25519 signature over a canonical string.
pub fn verify_canonical(
    key: &VerifyingKey,
    canonical: &str,
    sig_b64url: &str,
) -> Result<(), SigningError> {
    let bytes = URL_SAFE_NO_PAD
        .decode(sig_b64url)
        .map_err(SigningError::InvalidBase64)?;
    let raw: [u8; 64] = bytes
        .try_into()
        .map_err(|v: Vec<u8>| SigningError::InvalidSignatureLength(v.len()))?;
    let sig = Signature::from_bytes(&raw);
    key.verify(canonical.as_bytes(), &sig)
        .map_err(|_| SigningError::VerificationFailed)
}

/// Sign a telemetry request using the current Unix timestamp and a random nonce.
pub fn sign_telemetry(
    key: &SigningKey,
    reg_id: &str,
    method: &str,
    path: &str,
    audience: &str,
    body: &[u8],
) -> TelemetryHeaders {
    let ts = current_unix_secs();
    let nonce = generate_nonce();
    sign_telemetry_with(key, reg_id, method, path, audience, ts, &nonce, body)
}

/// Deterministic variant of `sign_telemetry` with explicit `ts` and `nonce`.
pub fn sign_telemetry_with(
    key: &SigningKey,
    reg_id: &str,
    method: &str,
    path: &str,
    audience: &str,
    ts: i64,
    nonce: &str,
    body: &[u8],
) -> TelemetryHeaders {
    let canonical = canonical_string(method, path, audience, ts, nonce, body);
    let sig = sign_canonical(key, &canonical);
    TelemetryHeaders {
        reg: reg_id.to_string(),
        ts: ts.to_string(),
        nonce: nonce.to_string(),
        sig,
    }
}

/// Sign an enrollment request using the current Unix timestamp and a random nonce.
pub fn sign_enrollment(
    key: &SigningKey,
    install_id: &str,
    method: &str,
    path: &str,
    audience: &str,
    body: &[u8],
) -> EnrollmentHeaders {
    let ts = current_unix_secs();
    let nonce = generate_nonce();
    sign_enrollment_with(key, install_id, method, path, audience, ts, &nonce, body)
}

/// Deterministic variant of `sign_enrollment` with explicit `ts` and `nonce`.
pub fn sign_enrollment_with(
    key: &SigningKey,
    install_id: &str,
    method: &str,
    path: &str,
    audience: &str,
    ts: i64,
    nonce: &str,
    body: &[u8],
) -> EnrollmentHeaders {
    let canonical = canonical_string(method, path, audience, ts, nonce, body);
    let sig = sign_canonical(key, &canonical);
    let pubkey = encode_pubkey(&key.verifying_key());
    EnrollmentHeaders {
        install: install_id.to_string(),
        pubkey,
        ts: ts.to_string(),
        nonce: nonce.to_string(),
        sig,
    }
}
