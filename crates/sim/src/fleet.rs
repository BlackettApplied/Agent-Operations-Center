use std::fs;
use std::path::Path;

use aoc_protocol::signing::{encode_pubkey, SigningKey};
use aoc_protocol::wire::HostApp;
use aoc_protocol::{Os, Provider};
use serde::{Deserialize, Serialize};

use crate::util::{decode_hex_32, encode_hex};

pub const DEFAULT_MACHINES_PATH: &str = ".aoc-dev/sim-machines.json";
pub const SIM_OBSERVER_VERSION: &str = "0.1.0-sim";

/// Shared dev-fleet handoff record written by `aoc-sim init` and read by `bun run dev:seed-sim`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SimMachineRecord {
    pub name: String,
    pub os: Os,
    pub installation_id: String,
    pub registration_id: String,
    pub machine_id: String,
    pub pubkey: String,
    pub seed_hex: String,
    pub rustdesk_id: String,
}

impl SimMachineRecord {
    pub fn signing_key(&self) -> Result<SigningKey, String> {
        let seed = decode_hex_32(&self.seed_hex)?;
        Ok(SigningKey::from_bytes(&seed))
    }

    pub fn arch(&self) -> &'static str {
        match self.os {
            Os::Windows => "x86_64",
            Os::Macos => "aarch64",
            Os::Linux => "x86_64",
        }
    }

    /// Baseline host resources for realistic telemetry snapshots.
    pub fn resource_profile(&self) -> (f32, u64, u64, u64) {
        // (base_cpu_pct, base_mem_used_mb, mem_total_mb, disk_free_mb)
        match self.name.as_str() {
            "workstation" => (38.0, 26_400, 65_536, 482_000),
            "buildbox" => (54.0, 41_200, 131_072, 910_000),
            "MacBook Pro" => (29.0, 22_800, 65_536, 345_000),
            "mini" => (46.0, 14_600, 32_768, 218_000),
            "air" => (19.0, 11_400, 24_576, 164_000),
            _ => (25.0, 8_192, 32_768, 200_000),
        }
    }
}

/// Static specification of a simulated agent session.
#[derive(Debug, Clone)]
pub struct SessionSpec {
    pub key: &'static str,
    pub machine_name: &'static str,
    pub provider: Provider,
    pub provider_session_id: &'static str,
    pub project: &'static str,
    pub branch: &'static str,
    pub host_app: HostApp,
    pub initial_subagents: &'static [(&'static str, &'static str)],
}

/// Deterministic 5-machine fleet matching `plans/design/wall-v0.html`.
pub fn default_fleet_records() -> Vec<SimMachineRecord> {
    struct SeedSpec {
        name: &'static str,
        os: Os,
        idx: u8,
        rustdesk_id: &'static str,
    }

    let specs = [
        SeedSpec {
            name: "workstation",
            os: Os::Windows,
            idx: 1,
            rustdesk_id: "100200301",
        },
        SeedSpec {
            name: "buildbox",
            os: Os::Windows,
            idx: 2,
            rustdesk_id: "100200302",
        },
        SeedSpec {
            name: "MacBook Pro",
            os: Os::Macos,
            idx: 3,
            rustdesk_id: "100200303",
        },
        SeedSpec {
            name: "mini",
            os: Os::Macos,
            idx: 4,
            rustdesk_id: "100200304",
        },
        SeedSpec {
            name: "air",
            os: Os::Macos,
            idx: 5,
            rustdesk_id: "100200305",
        },
    ];

    specs
        .iter()
        .map(|spec| {
            let seed = deterministic_seed(spec.idx);
            let signing_key = SigningKey::from_bytes(&seed);
            let pubkey = encode_pubkey(&signing_key.verifying_key());
            SimMachineRecord {
                name: spec.name.to_string(),
                os: spec.os,
                installation_id: format!("10000000-0000-4000-8000-0000000000{:02x}", spec.idx),
                registration_id: format!("20000000-0000-4000-8000-0000000000{:02x}", spec.idx),
                machine_id: format!("30000000-0000-4000-8000-0000000000{:02x}", spec.idx),
                pubkey,
                seed_hex: encode_hex(&seed),
                rustdesk_id: spec.rustdesk_id.to_string(),
            }
        })
        .collect()
}

fn deterministic_seed(machine_idx: u8) -> [u8; 32] {
    let mut seed = [0u8; 32];
    for (i, slot) in seed.iter_mut().enumerate() {
        // Deterministic, distinct per-machine Ed25519 dev seed.
        *slot = (machine_idx.wrapping_mul(0x37))
            .wrapping_add((i as u8).wrapping_mul(0x1d))
            ^ 0xa5;
    }
    seed
}

pub fn write_fleet_file(path: &Path) -> Result<Vec<SimMachineRecord>, String> {
    let records = default_fleet_records();
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create {}: {e}", parent.display()))?;
        }
    }
    let json = serde_json::to_string_pretty(&records)
        .map_err(|e| format!("failed to serialize fleet JSON: {e}"))?
        + "\n";
    fs::write(path, json).map_err(|e| format!("failed to write {}: {e}", path.display()))?;
    Ok(records)
}

pub fn load_fleet_file(path: &Path) -> Result<Vec<SimMachineRecord>, String> {
    let raw = fs::read_to_string(path).map_err(|e| {
        format!(
            "failed to read {}: {e}\nRun `aoc-sim init` (then `bun run dev:seed-sim` in apps/server) first.",
            path.display()
        )
    })?;
    let records: Vec<SimMachineRecord> = serde_json::from_str(&raw)
        .map_err(|e| format!("failed to parse {}: {e}", path.display()))?;
    if records.is_empty() {
        return Err(format!("{} contains no machines", path.display()));
    }
    Ok(records)
}

/// The 8 realistic sessions across the 5 machines matching the wall design.
pub fn fleet_sessions() -> Vec<SessionSpec> {
    vec![
        SessionSpec {
            key: "foliage",
            machine_name: "workstation",
            provider: Provider::ClaudeCode,
            provider_session_id: "sim-claude-foliage",
            project: "Foliage engine",
            branch: "feat/instance-culling",
            host_app: HostApp::Cli,
            initial_subagents: &[("sub-foliage-1", "Explore"), ("sub-foliage-2", "Plan")],
        },
        SessionSpec {
            key: "water",
            machine_name: "workstation",
            provider: Provider::Codex,
            provider_session_id: "sim-codex-water",
            project: "Water system",
            branch: "shoreline-foam",
            host_app: HostApp::Cli,
            initial_subagents: &[],
        },
        SessionSpec {
            key: "shader",
            machine_name: "buildbox",
            provider: Provider::ClaudeCode,
            provider_session_id: "sim-claude-shader",
            project: "Shader cache",
            branch: "fix/pso-stutter",
            host_app: HostApp::Cli,
            initial_subagents: &[],
        },
        SessionSpec {
            key: "asset",
            machine_name: "buildbox",
            provider: Provider::Codex,
            provider_session_id: "sim-codex-asset",
            project: "Asset pipeline",
            branch: "main",
            host_app: HostApp::Vscode,
            initial_subagents: &[("sub-asset-1", "worker")],
        },
        SessionSpec {
            key: "metal",
            machine_name: "mini",
            provider: Provider::Codex,
            provider_session_id: "sim-codex-metal",
            project: "Metal rendering",
            branch: "metal4-port",
            host_app: HostApp::Cli,
            initial_subagents: &[("sub-metal-1", "Explore")],
        },
        SessionSpec {
            key: "aoc",
            machine_name: "MacBook Pro",
            provider: Provider::ClaudeCode,
            provider_session_id: "sim-claude-aoc",
            project: "Agent Operations Center",
            branch: "m0-wall",
            host_app: HostApp::Vscode,
            initial_subagents: &[("sub-aoc-1", "Explore"), ("sub-aoc-2", "Plan")],
        },
        SessionSpec {
            key: "game-client",
            machine_name: "air",
            provider: Provider::ClaudeCode,
            provider_session_id: "sim-claude-game-client",
            project: "Game client",
            branch: "ui-refresh",
            host_app: HostApp::Cli,
            initial_subagents: &[],
        },
        SessionSpec {
            key: "terrain",
            machine_name: "air",
            provider: Provider::Codex,
            provider_session_id: "sim-codex-terrain",
            project: "Terrain tools",
            branch: "lod-stitching",
            host_app: HostApp::Cli,
            initial_subagents: &[],
        },
    ]
}
