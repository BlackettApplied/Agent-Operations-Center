//! Hook registration installer/remover (`plans/protocol-v0.md` §7).
//!
//! Claude Code (`~/.claude/settings.json` or `--settings PATH`):
//! - Append-only merge: one AOC-owned group per hook event.
//! - Deduplicates by normalized command; idempotent across repeated runs.
//! - Preserves every other key, group, ordering (via `serde_json` `preserve_order`),
//!   and unknown fields.
//! - Creates `<settings_path>.aoc-bak` backup before writing changes.
//! - Remove deletes ONLY AOC-owned entries/groups.
//! - Command format:
//!   - Unix: `"<abs path to aoc>" emit --provider claude_code --event X`
//!   - Windows: Git-Bash form with forward slashes: `"C:/Users/<u>/.aoc/bin/aoc.exe" emit --provider claude_code --event X`

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};

use super::cli::{HooksAction, HooksArgs, HooksTargetArgs};
use super::emit::normalize_provider_name;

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

/// Read-only status summary used by `aoc doctor`.
#[derive(Debug, Clone)]
pub struct ClaudeHooksStatus {
    pub settings_path: PathBuf,
    pub settings_exists: bool,
    pub parse_error: Option<String>,
    pub installed_events: usize,
    pub total_events: usize,
    pub missing_events: Vec<&'static str>,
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
    if provider != "claude_code" {
        return Err(format!(
            "hook installation for provider '{}' is not implemented yet (M2)",
            target.provider
        ));
    }

    let settings_path = target
        .settings
        .unwrap_or_else(default_claude_settings_path);
    let aoc_bin = resolve_aoc_bin_path(target.aoc_bin)?;
    let (mut root, existed) = read_settings_json(&settings_path)?;

    let changed = merge_claude_hooks(&mut root, &aoc_bin)?;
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
    Ok(())
}

fn remove_hooks(target: HooksTargetArgs) -> Result<(), String> {
    let provider = normalize_provider_name(&target.provider);
    if provider != "claude_code" {
        return Err(format!(
            "hook removal for provider '{}' is not implemented yet (M2)",
            target.provider
        ));
    }

    let settings_path = target
        .settings
        .unwrap_or_else(default_claude_settings_path);
    if !settings_path.exists() {
        println!(
            "No settings file found at {}; nothing to remove",
            settings_path.display()
        );
        return Ok(());
    }

    let (mut root, existed) = read_settings_json(&settings_path)?;
    let removed = strip_claude_aoc_hooks(&mut root);
    if removed > 0 {
        write_settings_with_backup(&settings_path, &root, existed)?;
        println!(
            "Removed {} AOC hook entr{} from {}",
            removed,
            if removed == 1 { "y" } else { "ies" },
            settings_path.display()
        );
    } else {
        println!(
            "No AOC hooks found in {}; file untouched",
            settings_path.display()
        );
    }
    Ok(())
}

/// Strictly read-only inspection of Claude settings for `aoc doctor`.
pub fn check_claude_hooks_status(settings_path: Option<&Path>) -> ClaudeHooksStatus {
    let path = settings_path
        .map(Path::to_path_buf)
        .unwrap_or_else(default_claude_settings_path);

    if !path.exists() {
        return ClaudeHooksStatus {
            settings_path: path,
            settings_exists: false,
            parse_error: None,
            installed_events: 0,
            total_events: CLAUDE_HOOK_EVENTS.len(),
            missing_events: CLAUDE_HOOK_EVENTS.to_vec(),
        };
    }

    let raw = match fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) => {
            return ClaudeHooksStatus {
                settings_path: path,
                settings_exists: true,
                parse_error: Some(format!("read error: {e}")),
                installed_events: 0,
                total_events: CLAUDE_HOOK_EVENTS.len(),
                missing_events: CLAUDE_HOOK_EVENTS.to_vec(),
            };
        }
    };

    let parsed: Value = match serde_json::from_str(&raw) {
        Ok(v) => v,
        Err(e) => {
            return ClaudeHooksStatus {
                settings_path: path,
                settings_exists: true,
                parse_error: Some(format!("invalid JSON: {e}")),
                installed_events: 0,
                total_events: CLAUDE_HOOK_EVENTS.len(),
                missing_events: CLAUDE_HOOK_EVENTS.to_vec(),
            };
        }
    };

    let hooks_obj = parsed.get("hooks").and_then(Value::as_object);
    let mut missing = Vec::new();
    let mut installed = 0;

    for &event in CLAUDE_HOOK_EVENTS {
        let found = hooks_obj
            .and_then(|m| m.get(event))
            .and_then(Value::as_array)
            .map(|groups| {
                groups.iter().any(|group| {
                    group
                        .get("hooks")
                        .and_then(Value::as_array)
                        .map(|entries| {
                            entries.iter().any(|entry| {
                                entry
                                    .get("command")
                                    .and_then(Value::as_str)
                                    .map(|cmd| is_aoc_claude_command_for_event(cmd, event))
                                    .unwrap_or(false)
                            })
                        })
                        .unwrap_or(false)
                })
            })
            .unwrap_or(false);

        if found {
            installed += 1;
        } else {
            missing.push(event);
        }
    }

    ClaudeHooksStatus {
        settings_path: path,
        settings_exists: true,
        parse_error: None,
        installed_events: installed,
        total_events: CLAUDE_HOOK_EVENTS.len(),
        missing_events: missing,
    }
}

/// Default Claude settings path: `~/.claude/settings.json` (Windows: `%USERPROFILE%\.claude\settings.json`).
pub fn default_claude_settings_path() -> PathBuf {
    if let Ok(home) = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")) {
        return PathBuf::from(home).join(".claude").join("settings.json");
    }
    PathBuf::from(".claude").join("settings.json")
}

/// Build the Claude hook command string.
///
/// - Unix: `"<abs path to aoc>" emit --provider claude_code --event <Event>`
/// - Windows (Git Bash): `"C:/Users/<u>/.aoc/bin/aoc.exe" emit --provider claude_code --event <Event>`
pub fn format_claude_hook_command(aoc_bin: &Path, event: &str) -> String {
    let raw = aoc_bin.to_string_lossy();
    let cleaned = raw
        .strip_prefix(r"\\?\")
        .or_else(|| raw.strip_prefix("//?/"))
        .unwrap_or(&raw);

    let bin_str = if cfg!(windows) || cleaned.contains('\\') {
        cleaned.replace('\\', "/")
    } else {
        cleaned.to_string()
    };

    format!("\"{bin_str}\" emit --provider claude_code --event {event}")
}

/// Append-only merge of AOC hook groups into a Claude settings JSON object.
///
/// Returns `Ok(true)` if any changes were made, `Ok(false)` if already up to date.
pub fn merge_claude_hooks(root: &mut Value, aoc_bin: &Path) -> Result<bool, String> {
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
        let desired_cmd = format_claude_hook_command(aoc_bin, event);
        let desired_norm = normalize_command(&desired_cmd);

        if !hooks_obj.contains_key(event) {
            hooks_obj.insert(event.to_string(), Value::Array(Vec::new()));
        }
        let groups = hooks_obj
            .get_mut(event)
            .and_then(Value::as_array_mut)
            .ok_or_else(|| format!("settings.json \"hooks.{event}\" must be an array"))?;

        // 1. Exact dedupe by normalized command.
        let exact_exists = groups.iter().any(|group| {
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
        });
        if exact_exists {
            continue;
        }

        // 2. If an AOC-owned command for this event already exists (e.g. moved binary path),
        //    update it in place rather than appending a duplicate AOC invocation.
        let mut updated_existing = false;
        for group in groups.iter_mut() {
            if let Some(entries) = group.get_mut("hooks").and_then(Value::as_array_mut) {
                for entry in entries.iter_mut() {
                    let is_ours = entry
                        .get("command")
                        .and_then(Value::as_str)
                        .map(|c| is_aoc_claude_command_for_event(c, event))
                        .unwrap_or(false);
                    if is_ours {
                        if let Some(obj) = entry.as_object_mut() {
                            obj.insert("command".to_string(), Value::String(desired_cmd.clone()));
                            changed = true;
                            updated_existing = true;
                            break;
                        }
                    }
                }
            }
            if updated_existing {
                break;
            }
        }
        if updated_existing {
            continue;
        }

        // 3. Append one new AOC-owned group at the end, leaving all existing groups untouched.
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

    Ok(changed)
}

/// Remove ONLY AOC-owned Claude hook entries/groups from `root`, preserving everything else.
///
/// Returns the number of AOC hook entries removed.
pub fn strip_claude_aoc_hooks(root: &mut Value) -> usize {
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
                    .map(is_aoc_claude_command)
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

/// Normalize a hook command string for deduplication (collapse whitespace, unify path slashes).
pub fn normalize_command(cmd: &str) -> String {
    let tokens = split_shell_tokens(cmd);
    let mut normalized = Vec::with_capacity(tokens.len());
    for (idx, tok) in tokens.into_iter().enumerate() {
        if idx == 0 {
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
            normalized.push(tok);
        }
    }
    normalized.join(" ")
}

/// True if `cmd` invokes `aoc`/`aoc.exe emit --provider claude_code|claude --event ...`.
pub fn is_aoc_claude_command(cmd: &str) -> bool {
    parse_aoc_claude_event(cmd).is_some()
}

fn is_aoc_claude_command_for_event(cmd: &str, expected_event: &str) -> bool {
    parse_aoc_claude_event(cmd).as_deref() == Some(expected_event)
}

fn parse_aoc_claude_event(cmd: &str) -> Option<String> {
    let tokens = split_shell_tokens(cmd);
    if tokens.len() < 4 {
        return None;
    }

    let bin = tokens[0]
        .rsplit(|c| c == '/' || c == '\\')
        .next()
        .unwrap_or(&tokens[0])
        .to_ascii_lowercase();
    if bin != "aoc" && bin != "aoc.exe" {
        return None;
    }
    if tokens[1] != "emit" {
        return None;
    }

    let mut provider_ok = false;
    let mut event_val = None;
    let mut i = 2;
    while i < tokens.len() {
        match tokens[i].as_str() {
            "--provider" if i + 1 < tokens.len() => {
                let p = normalize_provider_name(&tokens[i + 1]);
                provider_ok = p == "claude_code";
                i += 2;
            }
            "--event" if i + 1 < tokens.len() => {
                event_val = Some(tokens[i + 1].clone());
                i += 2;
            }
            _ => i += 1,
        }
    }

    if provider_ok {
        event_val
    } else {
        None
    }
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
        return Ok(p);
    }
    let exe = std::env::current_exe().map_err(|e| format!("resolve current executable: {e}"))?;
    Ok(fs::canonicalize(&exe).unwrap_or(exe))
}

fn read_settings_json(path: &Path) -> Result<(Value, bool), String> {
    if !path.exists() {
        return Ok((Value::Object(Map::new()), false));
    }
    let raw = fs::read_to_string(path)
        .map_err(|e| format!("read {}: {e}", path.display()))?;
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

fn write_settings_with_backup(path: &Path, root: &Value, existed: bool) -> Result<(), String> {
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

    // Write BOM-free UTF-8.
    fs::write(path, serialized.as_bytes())
        .map_err(|e| format!("write {}: {e}", path.display()))?;
    Ok(())
}
