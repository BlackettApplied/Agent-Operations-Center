//! Hook registration installer/remover (`plans/protocol-v0.md` §7; M2 BL #9).
//!
//! Supported providers:
//! - Claude Code (`~/.claude/settings.json` or `--settings PATH`):
//!   - Unix: `"<abs path to aoc>" emit --provider claude_code --event X [--data-dir "<abs dir>"]`
//!   - Windows (Git Bash): `"C:/Users/<u>/.aoc/bin/aoc.exe" emit --provider claude_code --event X [--data-dir "C:/..."]`
//! - Codex (`$CODEX_HOME/hooks.json`, `~/.codex/hooks.json`, or `--settings PATH`):
//!   - Unix: `"<abs path to aoc>" emit --provider codex --event X [--data-dir "<abs dir>"]`
//!   - Windows (PowerShell): `& "C:\Users\<u>\.aoc\bin\aoc.exe" emit --provider codex --event X [--data-dir "C:\..."]`
//!   - Written as BOM-free UTF-8.
//!   - Never writes trust hashes; leaves `notify` and `config.toml` untouched.
//!
//! Grok runs its own file in $GROK_HOME/hooks/aoc.json.
//!
//! For Claude Code and Codex:
//! - Append-only merge: one AOC-owned group per hook event.
//! - Deduplicates by normalized command; idempotent across repeated runs.
//! - Preserves every other key, group, ordering (via `serde_json` `preserve_order`),
//!   and unknown fields (e.g. Orca entries in `~/.codex/hooks.json`).
//! - Creates `<settings_path>.aoc-bak` backup before writing changes.
//! - Remove deletes ONLY AOC-owned entries/groups for the chosen provider.

use std::fs;
use std::path::{Component, Path, PathBuf};

use serde_json::{json, Map, Value};

use super::cli::{HooksAction, HooksArgs, HooksTargetArgs};
use super::emit::normalize_provider_name;
use super::store;

/// All Claude Code lifecycle events required for v0 normalization.
pub const CLAUDE_HOOK_EVENTS: &[&str] = &[
    "SessionStart",
    "SessionEnd",
    "UserPromptSubmit",
    "Stop",
    "StopFailure",
    "PreToolUse",
    "PostToolUse",
    "PostToolUseFailure",
    "PostToolBatch",
    "PermissionRequest",
    "SubagentStart",
    "SubagentStop",
];

const GROK_HOOK_EVENTS: &[&str] = &[
    "SessionStart",
    "SessionEnd",
    "UserPromptSubmit",
    "Stop",
    "StopFailure",
    "StopCancelled",
    "PreToolUse",
    "PostToolUse",
    "PostToolUseFailure",
    "PermissionDenied",
    "Notification",
    "SubagentStart",
    "SubagentStop",
];

pub fn grok_hooks_path() -> Option<PathBuf> {
    crate::core::platform::grok_home().map(|home| home.join("hooks/aoc.json"))
}

pub fn grok_status(data_dir: &Path) -> Option<ProviderHooksStatus> {
    grok_status_in(&crate::core::platform::grok_home()?, data_dir)
}

fn grok_status_in(home: &Path, data_dir: &Path) -> Option<ProviderHooksStatus> {
    home.is_dir()
        .then(|| check_provider_hooks_status("grok", GROK_HOOK_EVENTS, home.join("hooks/aoc.json"), data_dir))
}

pub(super) fn grok_hook_installed(path: &Path, event: &str) -> bool {
    let Ok((root, true)) = read_settings_json(path) else {
        return false;
    };
    parse_hook(&root["hooks"][event][0]["hooks"][0])
        .is_some_and(|cmd| cmd.provider == "grok" && cmd.event.as_deref() == Some(event))
}

/// All 9 Codex native hook events.
pub const CODEX_HOOK_EVENTS: &[&str] = &[
    "SessionStart",
    "UserPromptSubmit",
    "PreToolUse",
    "PermissionRequest",
    "PostToolUse",
    "SubagentStart",
    "SubagentStop",
    "Stop",
    "Interrupt",
];

/// Read-only status summary shared by `aoc doctor` and `adapters::provider_coverage`.
#[derive(Debug, Clone)]
pub struct ProviderHooksStatus {
    pub provider: &'static str,
    pub settings_path: PathBuf,
    pub settings_exists: bool,
    pub parse_error: Option<String>,
    pub installed_events: usize,
    pub total_events: usize,
    pub missing_events: Vec<&'static str>,
    /// Distinct effective data dirs targeted by installed AOC hooks for this provider.
    pub targeted_data_dirs: Vec<PathBuf>,
    /// Count of installed AOC hook events whose effective data dir does not match
    /// the observer's expected `data_dir`.
    pub data_dir_mismatches: usize,
}

impl ProviderHooksStatus {
    /// True only when all required hooks for this provider are present, valid, AND target
    /// the observer's active `data_dir` (BL #9).
    pub fn is_fully_wired(&self) -> bool {
        self.parse_error.is_none()
            && self.settings_exists
            && self.installed_events == self.total_events
            && self.data_dir_mismatches == 0
    }
}

/// Entry point for `aoc hooks install|remove`.
pub fn run_hooks(args: HooksArgs) -> Result<(), String> {
    match args.action {
        HooksAction::Install(target) => install_hooks(target),
        HooksAction::Remove(target) => remove_hooks(target),
    }
}

fn install_hooks(target: HooksTargetArgs) -> Result<(), String> {
    let provider = normalize_provider_name(&target.provider);
    let aoc_bin = resolve_aoc_bin_path(target.aoc_bin)?;
    let bound_data_dir = resolve_explicit_hook_data_dir(target.data_dir)?;

    match provider.as_str() {
        "claude_code" => {
            let settings_path = target
                .settings
                .unwrap_or_else(default_claude_settings_path);
            let (mut root, existed) = read_settings_json(&settings_path)?;
            let changed = merge_claude_hooks(&mut root, &aoc_bin, bound_data_dir.as_deref())?;
            if changed || !existed {
                write_settings_with_backup(&settings_path, &root, existed)?;
                println!(
                    "Installed AOC hooks for claude_code ({} events) in {}",
                    CLAUDE_HOOK_EVENTS.len(),
                    settings_path.display()
                );
            } else {
                println!(
                    "AOC hooks for claude_code already up to date in {}",
                    settings_path.display()
                );
            }
            if let Some(dir) = &bound_data_dir {
                println!("  data dir bound: {}", dir.display());
            }
            Ok(())
        }
        "grok" => {
            let path = target.settings.or_else(grok_hooks_path).ok_or("cannot locate Grok home")?;
            let root = grok_hooks(&strip_unc_prefix(&aoc_bin), bound_data_dir.as_deref().map(strip_unc_prefix));
            let (old, exists) = read_settings_json(&path)?;
            if old != root {
                if exists && !owns_grok_hooks(&old) {
                    return Err(format!("{} contains other hooks", path.display()));
                }
                write_settings_with_backup(&path, &root, false)?;
            }
            println!("Installed AOC hooks for Grok in {}", path.display());
            Ok(())
        }
        "codex" => {
            let hooks_path = target.settings.unwrap_or_else(default_codex_hooks_path);
            let (mut root, existed) = read_settings_json(&hooks_path)?;
            let changed = merge_codex_hooks(&mut root, &aoc_bin, bound_data_dir.as_deref())?;
            if changed || !existed {
                write_settings_with_backup(&hooks_path, &root, existed)?;
                println!(
                    "Installed AOC hooks for codex ({} events) in {}",
                    CODEX_HOOK_EVENTS.len(),
                    hooks_path.display()
                );
            } else {
                println!(
                    "AOC hooks for codex already up to date in {}",
                    hooks_path.display()
                );
            }
            if let Some(dir) = &bound_data_dir {
                println!("  data dir bound: {}", dir.display());
            }
            Ok(())
        }
        _ => Err(format!(
            "unsupported provider '{}'; expected `claude_code` (or `claude`), `codex` or `grok`",
            target.provider
        )),
    }
}

fn remove_hooks(target: HooksTargetArgs) -> Result<(), String> {
    let provider = normalize_provider_name(&target.provider);
    let (canonical, settings_path) = match provider.as_str() {
        "claude_code" => (
            "claude_code",
            target
                .settings
                .unwrap_or_else(default_claude_settings_path),
        ),
        "grok" => ("grok", target.settings.or_else(grok_hooks_path).ok_or("cannot locate Grok home")?),
        "codex" => (
            "codex",
            target.settings.unwrap_or_else(default_codex_hooks_path),
        ),
        _ => {
            return Err(format!(
                "unsupported provider '{}'; expected `claude_code` (or `claude`), `codex` or `grok`",
                target.provider
            ));
        }
    };

    if !settings_path.exists() {
        println!(
            "No settings file found at {}; nothing to remove",
            settings_path.display()
        );
        return Ok(());
    }

    let (mut root, existed) = read_settings_json(&settings_path)?;
    if canonical == "grok" {
        if !owns_grok_hooks(&root) {
            return Err(format!("{} contains other hooks", settings_path.display()));
        }
        fs::remove_file(&settings_path).map_err(|e| format!("remove Grok hooks: {e}"))?;
        println!("Removed AOC hooks for Grok from {}", settings_path.display());
        return Ok(());
    }
    let mut removed = strip_provider_aoc_hooks(&mut root, canonical);
    if canonical == "claude_code" {
        removed += strip_claude_signal_allow_rules(&mut root);
    }
    if removed > 0 {
        write_settings_with_backup(&settings_path, &root, existed)?;
        println!(
            "Removed {} AOC {} hook entr{} from {}",
            removed,
            canonical,
            if removed == 1 { "y" } else { "ies" },
            settings_path.display()
        );
    } else {
        println!(
            "No AOC {} hooks found in {}; file untouched",
            canonical,
            settings_path.display()
        );
    }
    Ok(())
}

/// Strictly read-only inspection of Claude settings against an expected `data_dir`.
pub fn check_claude_hooks_status(
    settings_path: Option<&Path>,
    expected_data_dir: &Path,
) -> ProviderHooksStatus {
    let path = settings_path
        .map(Path::to_path_buf)
        .unwrap_or_else(default_claude_settings_path);
    check_provider_hooks_status("claude_code", CLAUDE_HOOK_EVENTS, path, expected_data_dir)
}

/// Strictly read-only inspection of Codex `hooks.json` against an expected `data_dir`.
pub fn check_codex_hooks_status(
    hooks_path: Option<&Path>,
    expected_data_dir: &Path,
) -> ProviderHooksStatus {
    let path = hooks_path
        .map(Path::to_path_buf)
        .unwrap_or_else(default_codex_hooks_path);
    check_provider_hooks_status("codex", CODEX_HOOK_EVENTS, path, expected_data_dir)
}

fn grok_hooks(bin: &str, data_dir: Option<String>) -> Value {
    // Direct execution keeps paths literal under both PowerShell and sh.
    let mut hooks = Map::new();
    for &event in GROK_HOOK_EVENTS {
        let mut args = vec!["emit", "--provider", "grok", "--event", event];
        if let Some(dir) = &data_dir {
            args.extend(["--data-dir", dir.as_str()]);
        }
        hooks.insert(event.into(), json!([{"hooks":[{
            "type":"command", "command":bin, "args":args, "timeout":5
        }]}]));
    }
    json!({"hooks": hooks})
}

fn owns_grok_hooks(root: &Value) -> bool {
    let entry = &root["hooks"]["SessionStart"][0]["hooks"][0];
    let Some(cmd) = parse_hook(entry) else { return false };
    let Some(bin) = entry["command"].as_str() else { return false };
    Path::new(bin).is_absolute() && *root == grok_hooks(bin, cmd.data_dir)
}

fn parse_hook(entry: &Value) -> Option<ParsedAocCommand> {
    let cmd = entry.get("command")?.as_str()?;
    let Some(args) = entry.get("args") else { return parse_aoc_emit_command(cmd) };
    let mut tokens = vec![cmd.to_string()];
    for arg in args.as_array()? {
        tokens.push(arg.as_str()?.to_string());
    }
    parse_emit_tokens(&tokens)
}

fn check_provider_hooks_status(
    provider: &'static str,
    events: &[&'static str],
    path: PathBuf,
    expected_data_dir: &Path,
) -> ProviderHooksStatus {
    if !path.exists() {
        return ProviderHooksStatus {
            provider,
            settings_path: path,
            settings_exists: false,
            parse_error: None,
            installed_events: 0,
            total_events: events.len(),
            missing_events: events.to_vec(),
            targeted_data_dirs: Vec::new(),
            data_dir_mismatches: 0,
        };
    }

    let raw = match fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) => {
            return ProviderHooksStatus {
                provider,
                settings_path: path,
                settings_exists: true,
                parse_error: Some(format!("read error: {e}")),
                installed_events: 0,
                total_events: events.len(),
                missing_events: events.to_vec(),
                targeted_data_dirs: Vec::new(),
                data_dir_mismatches: 0,
            };
        }
    };

    let trimmed = raw.trim().trim_start_matches('\u{feff}');
    let parsed: Value = match serde_json::from_str(trimmed) {
        Ok(v) => v,
        Err(e) => {
            return ProviderHooksStatus {
                provider,
                settings_path: path,
                settings_exists: true,
                parse_error: Some(format!("invalid JSON: {e}")),
                installed_events: 0,
                total_events: events.len(),
                missing_events: events.to_vec(),
                targeted_data_dirs: Vec::new(),
                data_dir_mismatches: 0,
            };
        }
    };

    let hooks_obj = parsed.get("hooks").and_then(Value::as_object);
    let default_dir = store::default_data_dir();
    let expected_norm = normalize_path_for_compare(expected_data_dir);

    let mut missing = Vec::new();
    let mut installed = 0usize;
    let mut targeted_data_dirs: Vec<PathBuf> = Vec::new();
    let mut data_dir_mismatches = 0usize;

    for &event in events {
        let mut matched_for_event: Vec<ParsedAocCommand> = Vec::new();

        if let Some(groups) = hooks_obj.and_then(|m| m.get(event)).and_then(Value::as_array) {
            for group in groups {
                if let Some(entries) = group.get("hooks").and_then(Value::as_array) {
                    for entry in entries {
                        if let Some(cmd) = parse_hook(entry) {
                            if cmd.provider == provider && cmd.event.as_deref() == Some(event) {
                                matched_for_event.push(cmd);
                            }
                        }
                    }
                }
            }
        }

        if matched_for_event.is_empty() {
            missing.push(event);
            continue;
        }

        installed += 1;
        let mut any_matches_expected = false;
        for m in &matched_for_event {
            let effective_dir = m
                .data_dir
                .as_ref()
                .map(PathBuf::from)
                .unwrap_or_else(|| default_dir.clone());
            let effective_norm = normalize_path_for_compare(&effective_dir);
            if effective_norm == expected_norm {
                any_matches_expected = true;
            }
            if !targeted_data_dirs
                .iter()
                .any(|p| normalize_path_for_compare(p) == effective_norm)
            {
                targeted_data_dirs.push(effective_dir);
            }
        }
        if !any_matches_expected {
            data_dir_mismatches += 1;
        }
    }

    ProviderHooksStatus {
        provider,
        settings_path: path,
        settings_exists: true,
        parse_error: None,
        installed_events: installed,
        total_events: events.len(),
        missing_events: missing,
        targeted_data_dirs,
        data_dir_mismatches,
    }
}

/// Default Claude settings path: `~/.claude/settings.json` (Windows: `%USERPROFILE%\.claude\settings.json`).
pub fn default_claude_settings_path() -> PathBuf {
    if let Some(home) = user_home_dir() {
        return home.join(".claude").join("settings.json");
    }
    PathBuf::from(".claude").join("settings.json")
}

/// Default Codex hooks path: `$CODEX_HOME/hooks.json` or `~/.codex/hooks.json`.
pub fn default_codex_hooks_path() -> PathBuf {
    if let Ok(codex_home) = std::env::var("CODEX_HOME") {
        let trimmed = codex_home.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed).join("hooks.json");
        }
    }
    if let Some(home) = user_home_dir() {
        return home.join(".codex").join("hooks.json");
    }
    PathBuf::from(".codex").join("hooks.json")
}

fn user_home_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        if let Ok(profile) = std::env::var("USERPROFILE") {
            let trimmed = profile.trim();
            if !trimmed.is_empty() {
                return Some(PathBuf::from(trimmed));
            }
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        let trimmed = home.trim();
        if !trimmed.is_empty() {
            return Some(PathBuf::from(trimmed));
        }
    }
    #[cfg(not(windows))]
    {
        if let Ok(profile) = std::env::var("USERPROFILE") {
            let trimmed = profile.trim();
            if !trimmed.is_empty() {
                return Some(PathBuf::from(trimmed));
            }
        }
    }
    None
}

/// Build the Claude hook command string.
///
/// - Unix: `"<abs path to aoc>" emit --provider claude_code --event <Event> [--data-dir "<dir>"]`
/// - Windows (Git Bash): forward slashes for both binary and data-dir paths.
pub fn format_claude_hook_command(aoc_bin: &Path, event: &str, data_dir: Option<&Path>) -> String {
    let bin_str = format_path_for_posix_or_git_bash(aoc_bin);
    match data_dir {
        Some(dir) => {
            let dir_str = format_path_for_posix_or_git_bash(dir);
            format!("\"{bin_str}\" emit --provider claude_code --event {event} --data-dir \"{dir_str}\"")
        }
        None => format!("\"{bin_str}\" emit --provider claude_code --event {event}"),
    }
}

/// Build the Codex hook command string.
///
/// - Unix: `"<abs path to aoc>" emit --provider codex --event <Event> [--data-dir "<dir>"]`
/// - Windows (PowerShell): `& "C:\...\aoc.exe" emit --provider codex --event <Event> [--data-dir "C:\..."]`
pub fn format_codex_hook_command(aoc_bin: &Path, event: &str, data_dir: Option<&Path>) -> String {
    format_codex_hook_command_for_os(aoc_bin, event, data_dir, cfg!(windows))
}

pub fn format_codex_hook_command_for_os(
    aoc_bin: &Path,
    event: &str,
    data_dir: Option<&Path>,
    windows_powershell: bool,
) -> String {
    if windows_powershell {
        let bin_str = strip_unc_prefix(aoc_bin).replace('/', "\\");
        match data_dir {
            Some(dir) => {
                let dir_str = strip_unc_prefix(dir).replace('/', "\\");
                format!(
                    "& \"{bin_str}\" emit --provider codex --event {event} --data-dir \"{dir_str}\""
                )
            }
            None => format!("& \"{bin_str}\" emit --provider codex --event {event}"),
        }
    } else {
        let bin_str = strip_unc_prefix(aoc_bin);
        match data_dir {
            Some(dir) => {
                let dir_str = strip_unc_prefix(dir);
                format!(
                    "\"{bin_str}\" emit --provider codex --event {event} --data-dir \"{dir_str}\""
                )
            }
            None => format!("\"{bin_str}\" emit --provider codex --event {event}"),
        }
    }
}

fn strip_unc_prefix(path: &Path) -> String {
    let raw = path.to_string_lossy();
    raw.strip_prefix(r"\\?\")
        .or_else(|| raw.strip_prefix("//?/"))
        .unwrap_or(&raw)
        .to_string()
}

fn format_path_for_posix_or_git_bash(path: &Path) -> String {
    let cleaned = strip_unc_prefix(path);
    if cfg!(windows) || cleaned.contains('\\') {
        cleaned.replace('\\', "/")
    } else {
        cleaned
    }
}

/// Append-only merge of AOC hook groups into a Claude settings JSON object.
///
/// Returns `Ok(true)` if any changes were made, `Ok(false)` if already up to date.
pub fn merge_claude_hooks(
    root: &mut Value,
    aoc_bin: &Path,
    data_dir: Option<&Path>,
) -> Result<bool, String> {
    let root_obj = root
        .as_object_mut()
        .ok_or_else(|| "settings.json top-level value must be a JSON object".to_string())?;

    if !root_obj.contains_key("hooks") {
        root_obj.insert("hooks".to_string(), Value::Object(Map::new()));
    }
    let hooks_obj = root_obj
        .get_mut("hooks")
        .and_then(Value::as_object_mut)
        .ok_or_else(|| "settings.json \"hooks\" field must be a JSON object".to_string())?;

    let mut changed = false;

    for &event in CLAUDE_HOOK_EVENTS {
        let desired_cmd = format_claude_hook_command(aoc_bin, event, data_dir);
        let desired_norm = normalize_command(&desired_cmd);

        if !hooks_obj.contains_key(event) {
            hooks_obj.insert(event.to_string(), Value::Array(Vec::new()));
        }
        let groups = hooks_obj
            .get_mut(event)
            .and_then(Value::as_array_mut)
            .ok_or_else(|| format!("settings.json \"hooks.{event}\" must be an array"))?;

        if has_normalized_command(groups, &desired_norm) {
            continue;
        }

        if update_existing_aoc_command(groups, "claude_code", event, &desired_cmd) {
            changed = true;
            continue;
        }

        // Append one new AOC-owned group at the end, leaving all existing groups untouched.
        groups.push(json!({
            "matcher": "*",
            "hooks": [
                {
                    "type": "command",
                    "command": desired_cmd,
                    "timeout": 5
                }
            ]
        }));
        changed = true;
    }

    if ensure_claude_signal_allow_rules(root)? {
        changed = true;
    }

    Ok(changed)
}

/// `permissions.allow` rules so agents can run `aoc signal` without a permission prompt
/// (Claude runs shell commands through `Bash`, or `PowerShell` on Windows). `aoc signal` only
/// writes a local inbox row, so allowing it is safe; without it every signal interrupts the
/// owner interactively and is denied outright in headless `claude -p` runs.
pub const CLAUDE_SIGNAL_ALLOW_RULES: &[&str] = &["Bash(aoc signal:*)", "PowerShell(aoc signal:*)"];

fn ensure_claude_signal_allow_rules(root: &mut Value) -> Result<bool, String> {
    let root_obj = root
        .as_object_mut()
        .ok_or_else(|| "settings.json top-level value must be a JSON object".to_string())?;
    let permissions = root_obj
        .entry("permissions")
        .or_insert_with(|| Value::Object(Map::new()))
        .as_object_mut()
        .ok_or_else(|| "settings.json \"permissions\" field must be a JSON object".to_string())?;
    let allow = permissions
        .entry("allow")
        .or_insert_with(|| Value::Array(Vec::new()))
        .as_array_mut()
        .ok_or_else(|| "settings.json \"permissions.allow\" must be an array".to_string())?;
    let mut changed = false;
    for rule in CLAUDE_SIGNAL_ALLOW_RULES {
        if !allow.iter().any(|v| v.as_str() == Some(rule)) {
            allow.push(Value::String((*rule).to_string()));
            changed = true;
        }
    }
    Ok(changed)
}

/// Remove exactly the rules `ensure_claude_signal_allow_rules` adds. Returns how many were removed.
fn strip_claude_signal_allow_rules(root: &mut Value) -> usize {
    let Some(allow) = root
        .get_mut("permissions")
        .and_then(|p| p.get_mut("allow"))
        .and_then(Value::as_array_mut)
    else {
        return 0;
    };
    let before = allow.len();
    allow.retain(|v| !v.as_str().is_some_and(|s| CLAUDE_SIGNAL_ALLOW_RULES.contains(&s)));
    before - allow.len()
}

/// Append-only merge of AOC hook groups into a Codex `hooks.json` object.
///
/// Preserves existing third-party groups (e.g. Orca), their order, and unknown fields.
/// Never touches `notify` or writes trust hashes.
pub fn merge_codex_hooks(
    root: &mut Value,
    aoc_bin: &Path,
    data_dir: Option<&Path>,
) -> Result<bool, String> {
    let root_obj = root
        .as_object_mut()
        .ok_or_else(|| "hooks.json top-level value must be a JSON object".to_string())?;

    if !root_obj.contains_key("hooks") {
        root_obj.insert("hooks".to_string(), Value::Object(Map::new()));
    }
    let hooks_obj = root_obj
        .get_mut("hooks")
        .and_then(Value::as_object_mut)
        .ok_or_else(|| "hooks.json \"hooks\" field must be a JSON object".to_string())?;

    let mut changed = false;

    for &event in CODEX_HOOK_EVENTS {
        let desired_cmd = format_codex_hook_command(aoc_bin, event, data_dir);
        let desired_norm = normalize_command(&desired_cmd);

        if !hooks_obj.contains_key(event) {
            hooks_obj.insert(event.to_string(), Value::Array(Vec::new()));
        }
        let groups = hooks_obj
            .get_mut(event)
            .and_then(Value::as_array_mut)
            .ok_or_else(|| format!("hooks.json \"hooks.{event}\" must be an array"))?;

        if has_normalized_command(groups, &desired_norm) {
            continue;
        }

        if update_existing_aoc_command(groups, "codex", event, &desired_cmd) {
            changed = true;
            continue;
        }

        // Codex hook groups use `{ "hooks": [ { "type": "command", "command": ..., "timeout": ... } ] }`.
        let timeout = if event == "Interrupt" { 3 } else { 5 };
        groups.push(json!({
            "hooks": [
                {
                    "type": "command",
                    "command": desired_cmd,
                    "timeout": timeout
                }
            ]
        }));
        changed = true;
    }

    Ok(changed)
}

fn has_normalized_command(groups: &[Value], desired_norm: &str) -> bool {
    groups.iter().any(|group| {
        group
            .get("hooks")
            .and_then(Value::as_array)
            .map(|entries| {
                entries.iter().any(|entry| {
                    entry
                        .get("command")
                        .and_then(Value::as_str)
                        .map(|c| normalize_command(c) == desired_norm)
                        .unwrap_or(false)
                })
            })
            .unwrap_or(false)
    })
}

fn update_existing_aoc_command(
    groups: &mut [Value],
    provider: &str,
    event: &str,
    desired_cmd: &str,
) -> bool {
    for group in groups.iter_mut() {
        if let Some(entries) = group.get_mut("hooks").and_then(Value::as_array_mut) {
            for entry in entries.iter_mut() {
                let is_ours = entry
                    .get("command")
                    .and_then(Value::as_str)
                    .and_then(parse_aoc_emit_command)
                    .map(|p| p.provider == provider && p.event.as_deref() == Some(event))
                    .unwrap_or(false);
                if is_ours {
                    if let Some(obj) = entry.as_object_mut() {
                        obj.insert("command".to_string(), Value::String(desired_cmd.to_string()));
                        return true;
                    }
                }
            }
        }
    }
    false
}

/// Remove ONLY AOC-owned hook entries/groups for `provider` from `root`, preserving everything else.
///
/// Returns the number of AOC hook entries removed.
pub fn strip_provider_aoc_hooks(root: &mut Value, provider: &str) -> usize {
    let Some(hooks_obj) = root.get_mut("hooks").and_then(Value::as_object_mut) else {
        return 0;
    };

    let mut total_removed = 0usize;
    let mut keys_to_prune = Vec::new();

    for (event_name, val) in hooks_obj.iter_mut() {
        let Some(groups) = val.as_array_mut() else {
            continue;
        };

        let mut removed_here = 0usize;
        groups.retain_mut(|group| {
            let Some(entries) = group.get_mut("hooks").and_then(Value::as_array_mut) else {
                return true;
            };
            let before = entries.len();
            entries.retain(|entry| {
                let is_ours = entry
                    .get("command")
                    .and_then(Value::as_str)
                    .and_then(parse_aoc_emit_command)
                    .map(|p| p.provider == provider)
                    .unwrap_or(false);
                !is_ours
            });
            let diff = before - entries.len();
            removed_here += diff;
            // Drop the group only if we removed AOC entries and no non-AOC entries remain.
            !(diff > 0 && entries.is_empty())
        });

        total_removed += removed_here;
        if removed_here > 0 && groups.is_empty() {
            keys_to_prune.push(event_name.clone());
        }
    }

    for k in keys_to_prune {
        hooks_obj.shift_remove(&k);
    }

    total_removed
}

/// Normalize a hook command string for deduplication (collapse whitespace, unify path slashes,
/// handle leading PowerShell `&`).
pub fn normalize_command(cmd: &str) -> String {
    let tokens = split_shell_tokens(cmd);
    let mut normalized = Vec::with_capacity(tokens.len());
    let bin_idx = if tokens.first().map(String::as_str) == Some("&") {
        1
    } else {
        0
    };
    let mut next_is_path = false;

    for (idx, tok) in tokens.into_iter().enumerate() {
        if idx == bin_idx || next_is_path {
            next_is_path = false;
            let clean = tok
                .strip_prefix(r"\\?\")
                .or_else(|| tok.strip_prefix("//?/"))
                .unwrap_or(&tok)
                .replace('\\', "/");
            if cfg!(windows) {
                normalized.push(clean.to_ascii_lowercase());
            } else {
                normalized.push(clean);
            }
        } else {
            if tok == "--data-dir" {
                next_is_path = true;
            }
            normalized.push(tok);
        }
    }
    normalized.join(" ")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedAocCommand {
    pub provider: String,
    pub event: Option<String>,
    pub data_dir: Option<String>,
}

/// Parse an `aoc emit ...` command (Unix, Git Bash, or PowerShell `& "..."` form).
pub fn parse_aoc_emit_command(cmd: &str) -> Option<ParsedAocCommand> {
    parse_emit_tokens(&split_shell_tokens(cmd))
}

fn parse_emit_tokens(tokens: &[String]) -> Option<ParsedAocCommand> {
    let start = if tokens.first().map(String::as_str) == Some("&") {
        1
    } else {
        0
    };
    if tokens.len() < start + 4 {
        return None;
    }

    let bin = tokens[start]
        .rsplit(|c| c == '/' || c == '\\')
        .next()
        .unwrap_or(&tokens[start])
        .to_ascii_lowercase();
    if bin != "aoc" && bin != "aoc.exe" {
        return None;
    }
    if tokens[start + 1] != "emit" {
        return None;
    }

    let mut provider: Option<String> = None;
    let mut event: Option<String> = None;
    let mut data_dir: Option<String> = None;
    let mut i = start + 2;
    while i < tokens.len() {
        let tok = tokens[i].as_str();
        if tok == "--provider" && i + 1 < tokens.len() {
            provider = Some(normalize_provider_name(&tokens[i + 1]));
            i += 2;
        } else if let Some(val) = tok.strip_prefix("--provider=") {
            provider = Some(normalize_provider_name(val));
            i += 1;
        } else if tok == "--event" && i + 1 < tokens.len() {
            event = Some(tokens[i + 1].clone());
            i += 2;
        } else if let Some(val) = tok.strip_prefix("--event=") {
            event = Some(val.to_string());
            i += 1;
        } else if tok == "--data-dir" && i + 1 < tokens.len() {
            data_dir = Some(tokens[i + 1].clone());
            i += 2;
        } else if let Some(val) = tok.strip_prefix("--data-dir=") {
            data_dir = Some(val.to_string());
            i += 1;
        } else {
            i += 1;
        }
    }

    let provider = provider?;
    if provider != "claude_code" && provider != "codex" && provider != "grok" {
        return None;
    }

    Some(ParsedAocCommand {
        provider,
        event,
        data_dir,
    })
}

/// Minimal shell-like tokenizer handling double/single quotes (for command matching/dedupe).
fn split_shell_tokens(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_single = false;
    let mut in_double = false;

    for ch in s.chars() {
        match ch {
            '\'' if !in_double => in_single = !in_single,
            '"' if !in_single => in_double = !in_double,
            c if c.is_ascii_whitespace() && !in_single && !in_double => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn resolve_aoc_bin_path(explicit: Option<PathBuf>) -> Result<PathBuf, String> {
    if let Some(p) = explicit {
        return Ok(absolutize_path(&p));
    }
    let exe = std::env::current_exe().map_err(|e| format!("resolve current executable: {e}"))?;
    Ok(fs::canonicalize(&exe).unwrap_or(exe))
}

/// Resolve an explicit `--data-dir` or `AOC_DATA_DIR` into an absolute path for embedding in
/// hook commands (BL #9). Returns `None` when using the implicit default `~/.aoc`.
fn resolve_explicit_hook_data_dir(cli_override: Option<PathBuf>) -> Result<Option<PathBuf>, String> {
    if let Some(p) = cli_override {
        return Ok(Some(absolutize_path(&p)));
    }
    if let Some(env_dir) = std::env::var_os("AOC_DATA_DIR") {
        let s = env_dir.to_string_lossy();
        let trimmed = s.trim();
        if !trimmed.is_empty() {
            return Ok(Some(absolutize_path(Path::new(trimmed))));
        }
    }
    Ok(None)
}

/// Convert a possibly relative path into a clean absolute path (even if it does not yet exist).
///
/// Canonicalizes the deepest existing ancestor so symlinked prefixes (such as `/tmp` -> `/private/tmp`
/// on macOS) match consistently before and after the directory is created.
pub fn absolutize_path(path: &Path) -> PathBuf {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else if let Ok(cwd) = std::env::current_dir() {
        cwd.join(path)
    } else {
        path.to_path_buf()
    };

    // Lexical normalization first so `..` doesn't defeat ancestor lookup.
    let mut normalized = PathBuf::new();
    for comp in abs.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }

    if let Ok(canon) = fs::canonicalize(&normalized) {
        return PathBuf::from(strip_unc_prefix(&canon));
    }

    // Walk up to the nearest existing ancestor, canonicalize it, and re-append the non-existent tail.
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    let mut cur = normalized.as_path();
    while let Some(parent) = cur.parent() {
        if let Some(name) = cur.file_name() {
            tail.push(name.to_os_string());
        }
        if parent.exists() {
            if let Ok(mut canon) = fs::canonicalize(parent) {
                for seg in tail.into_iter().rev() {
                    canon.push(seg);
                }
                return PathBuf::from(strip_unc_prefix(&canon));
            }
            break;
        }
        if parent == cur {
            break;
        }
        cur = parent;
    }

    PathBuf::from(strip_unc_prefix(&normalized))
}

/// Canonical string form for cross-shell path comparison (e.g. Git Bash `C:/...` vs `C:\...`).
pub fn normalize_path_for_compare(path: &Path) -> String {
    let abs = absolutize_path(path);
    let mut s = strip_unc_prefix(&abs).replace('\\', "/");
    while s.len() > 1 && s.ends_with('/') {
        s.pop();
    }
    if cfg!(windows) {
        s.to_ascii_lowercase()
    } else {
        s
    }
}

pub(crate) fn read_settings_json(path: &Path) -> Result<(Value, bool), String> {
    if !path.exists() {
        return Ok((Value::Object(Map::new()), false));
    }
    let raw =
        fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    let trimmed = raw.trim().trim_start_matches('\u{feff}');
    if trimmed.is_empty() {
        return Ok((Value::Object(Map::new()), true));
    }
    let val: Value = serde_json::from_str(trimmed)
        .map_err(|e| format!("parse {}: {e}", path.display()))?;
    if !val.is_object() {
        return Err(format!(
            "{} must contain a top-level JSON object",
            path.display()
        ));
    }
    Ok((val, true))
}

pub(crate) fn write_settings_with_backup(path: &Path, root: &Value, existed: bool) -> Result<(), String> {
    write_settings_using(path, root, existed, |bytes| fs::write(path, bytes))
}

pub(crate) fn write_settings_using(
    path: &Path,
    root: &Value,
    existed: bool,
    write: impl FnOnce(&[u8]) -> std::io::Result<()>,
) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("create dir {}: {e}", parent.display()))?;
        }
    }

    if existed {
        let mut bak_os = path.as_os_str().to_os_string();
        bak_os.push(".aoc-bak");
        let bak_path = PathBuf::from(bak_os);
        fs::copy(path, &bak_path).map_err(|e| {
            format!(
                "backup {} to {}: {e}",
                path.display(),
                bak_path.display()
            )
        })?;
    }

    let mut serialized = serde_json::to_string_pretty(root)
        .map_err(|e| format!("serialize settings JSON: {e}"))?;
    serialized.push('\n');

    // Always write BOM-free UTF-8 (critical for Codex hooks.json on Windows).
    write(serialized.as_bytes())
        .map_err(|e| format!("write {}: {e}", path.display()))?;
    Ok(())
}

#[cfg(test)]
mod grok_tests {
    use super::*;

    #[test]
    fn install_update_and_remove_only_our_file() {
        let dir = std::env::temp_dir().join(crate::outbox::time::new_uuid_v4());
        let path = dir.join("hooks/aoc.json");
        let data = dir.join("data with spaces");
        let target = || HooksTargetArgs {
            provider: "grok".into(),
            settings: Some(path.clone()),
            aoc_bin: Some(dir.join("tool dir/aoc.exe")),
            data_dir: Some(data.clone()),
        };
        install_hooks(target()).unwrap();
        assert!(grok_status_in(&dir.join("missing"), &data).is_none());
        assert!(grok_hook_installed(&path, "Stop"));
        let check = |data: &Path| grok_status_in(&dir, data).unwrap();
        assert!(check(&data).is_fully_wired());
        assert!(!check(&dir).is_fully_wired());
        let before = fs::read(&path).unwrap();
        let hooks: Value = serde_json::from_slice(&before).unwrap();
        let groups = &hooks["hooks"];
        assert!(groups["PermissionRequest"].is_null() && groups["PostToolBatch"].is_null());
        assert!(groups["StopCancelled"].is_array() && groups["Notification"].is_array());
        assert!(groups["PreCompact"].is_null() && groups["PostCompact"].is_null());
        for extra in [json!("--extra"), json!("&& do-other-work")] {
            let mut custom = hooks.clone();
            let entry = &mut custom["hooks"]["Stop"][0]["hooks"][0];
            if extra == "--extra" {
                entry["args"].as_array_mut().unwrap().push(extra);
            } else {
                *entry = json!({"type":"command","command":"aoc emit --provider grok --event Stop && do-other-work"});
            }
            fs::write(&path, custom.to_string()).unwrap();
            assert!(install_hooks(target()).is_err());
            assert!(remove_hooks(target()).is_err());
            assert_eq!(fs::read_to_string(&path).unwrap(), custom.to_string());
        }
        fs::write(&path, &before).unwrap();
        let other = dir.join("hooks/other.json");
        fs::write(&other, "{}").unwrap();
        install_hooks(target()).unwrap();
        assert_eq!(fs::read(&path).unwrap(), before);
        install_hooks(HooksTargetArgs {
            data_dir: Some(dir.clone()),
            ..target()
        })
        .unwrap();
        assert!(check(&dir).is_fully_wired());
        remove_hooks(target()).unwrap();
        assert!(!path.exists());
        assert_eq!(fs::read_to_string(&other).unwrap(), "{}");
        fs::write(&path, r#"{"hooks":{"Stop":[{"hooks":[{"command":"other"}]}]}}"#).unwrap();
        assert!(!grok_hook_installed(&path, "Stop"));
        assert!(install_hooks(target()).is_err());
        assert!(remove_hooks(target()).is_err());
        fs::remove_dir_all(dir).unwrap();
    }
}
