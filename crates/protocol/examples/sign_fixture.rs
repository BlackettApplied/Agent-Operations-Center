use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use aoc_protocol::signing::{
    encode_pubkey, sign_enrollment_with, sign_telemetry_with, SigningKey,
};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use serde::Serialize;

const TEST_SEED: [u8; 32] = [
    0x42, 0x19, 0x87, 0x3a, 0x5c, 0xe1, 0x0f, 0x9b,
    0x24, 0x68, 0xac, 0xf0, 0x13, 0x57, 0x9b, 0xdf,
    0x71, 0x62, 0x53, 0x44, 0x35, 0x26, 0x17, 0x08,
    0xfe, 0xdc, 0xba, 0x98, 0x76, 0x54, 0x32, 0x10,
];

#[derive(Serialize)]
struct SigningFixture {
    kind: &'static str,
    method: &'static str,
    path: &'static str,
    audience: &'static str,
    ts: i64,
    nonce: String,
    body: &'static str,
    headers: BTreeMap<String, String>,
    pubkey: String,
}

fn main() {
    let signing_key = SigningKey::from_bytes(&TEST_SEED);
    let pubkey = encode_pubkey(&signing_key.verifying_key());

    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let out_dir = manifest_dir.join("../../fixtures/signing");
    fs::create_dir_all(&out_dir).expect("create fixtures/signing");

    // 1. Telemetry fixture (includes query string in path to exercise exact path+query signing)
    let telemetry_nonce = URL_SAFE_NO_PAD.encode([
        0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08,
        0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x0e, 0x0f, 0x10,
    ]);
    let telemetry_ts = 1_764_288_000_i64;
    let telemetry_method = "POST";
    let telemetry_path = "/api/v1/telemetry/events?batch=1";
    let telemetry_audience = "http://127.0.0.1:3001";
    let telemetry_body = r#"{"schema_version":1,"events":[]}"#;
    let telemetry_reg = "reg_01JDEV00000000000000000001";

    let telemetry_headers = sign_telemetry_with(
        &signing_key,
        telemetry_reg,
        telemetry_method,
        telemetry_path,
        telemetry_audience,
        telemetry_ts,
        &telemetry_nonce,
        telemetry_body.as_bytes(),
    );

    let telemetry_fixture = SigningFixture {
        kind: "telemetry",
        method: telemetry_method,
        path: telemetry_path,
        audience: telemetry_audience,
        ts: telemetry_ts,
        nonce: telemetry_nonce,
        body: telemetry_body,
        headers: telemetry_headers.to_header_map(),
        pubkey: pubkey.clone(),
    };

    // 2. Enrollment fixture (uses X-AOC-Install + X-AOC-Pubkey instead of X-AOC-Reg)
    let enrollment_nonce = URL_SAFE_NO_PAD.encode([
        0x11, 0x12, 0x13, 0x14, 0x15, 0x16, 0x17, 0x18,
        0x19, 0x1a, 0x1b, 0x1c, 0x1d, 0x1e, 0x1f, 0x20,
    ]);
    let enrollment_ts = 1_764_288_060_i64;
    let enrollment_method = "POST";
    let enrollment_path = "/api/v1/enrollment/requests";
    let enrollment_audience = "http://127.0.0.1:3001";
    let enrollment_body =
        r#"{"installation_id":"11111111-2222-4333-8444-555555555555","hostname":"workstation"}"#;
    let enrollment_install = "11111111-2222-4333-8444-555555555555";

    let enrollment_headers = sign_enrollment_with(
        &signing_key,
        enrollment_install,
        enrollment_method,
        enrollment_path,
        enrollment_audience,
        enrollment_ts,
        &enrollment_nonce,
        enrollment_body.as_bytes(),
    );

    let enrollment_fixture = SigningFixture {
        kind: "enrollment",
        method: enrollment_method,
        path: enrollment_path,
        audience: enrollment_audience,
        ts: enrollment_ts,
        nonce: enrollment_nonce,
        body: enrollment_body,
        headers: enrollment_headers.to_header_map(),
        pubkey,
    };

    let telemetry_out = out_dir.join("telemetry.json");
    let enrollment_out = out_dir.join("enrollment.json");

    fs::write(
        &telemetry_out,
        serde_json::to_string_pretty(&telemetry_fixture).expect("serialize telemetry fixture")
            + "\n",
    )
    .expect("write telemetry.json");

    fs::write(
        &enrollment_out,
        serde_json::to_string_pretty(&enrollment_fixture).expect("serialize enrollment fixture")
            + "\n",
    )
    .expect("write enrollment.json");

    println!("Wrote {}", telemetry_out.display());
    println!("Wrote {}", enrollment_out.display());
}
