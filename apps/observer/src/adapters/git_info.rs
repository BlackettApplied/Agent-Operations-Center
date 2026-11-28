//! Fast, subprocess-free derivation of project (repo) name and git branch from `cwd`.
//!
//! Walks upward looking for `.git` (supporting normal repositories, git worktrees, and
//! submodules where `.git` is a file containing `gitdir: <path>`). Reads `.git/HEAD`
//! directly without spawning `git`. Falls back to the basename of `cwd` when not inside
//! a git repository (or when `cwd` does not exist on the local filesystem).

use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitInfo {
    pub project: String,
    pub branch: Option<String>,
}

/// Derive local project name and optional git branch from `cwd`.
pub fn derive_git_info(cwd: Option<&str>) -> GitInfo {
    let Some(raw_cwd) = cwd.map(str::trim).filter(|s| !s.is_empty()) else {
        return GitInfo {
            project: "unknown".to_string(),
            branch: None,
        };
    };

    let path = Path::new(raw_cwd);
    if path.exists() {
        if let Some((repo_root, git_dir)) = find_git_dir(path) {
            let project = repo_root
                .file_name()
                .and_then(|n| n.to_str())
                .filter(|s| !s.is_empty())
                .map(String::from)
                .unwrap_or_else(|| basename_cross_os(raw_cwd));
            let branch = read_head_branch(&git_dir);
            return GitInfo { project, branch };
        }
    }

    GitInfo {
        project: basename_cross_os(raw_cwd),
        branch: None,
    }
}

fn find_git_dir(start: &Path) -> Option<(PathBuf, PathBuf)> {
    let mut cur = if start.is_file() {
        start.parent()?
    } else {
        start
    };

    loop {
        if cur.as_os_str().is_empty() {
            return None;
        }
        let dot_git = cur.join(".git");
        if dot_git.is_dir() {
            return Some((cur.to_path_buf(), dot_git));
        }
        if dot_git.is_file() {
            if let Some(resolved) = parse_gitdir_file(cur, &dot_git) {
                return Some((cur.to_path_buf(), resolved));
            }
        }
        match cur.parent() {
            Some(parent) if parent != cur => cur = parent,
            _ => return None,
        }
    }
}

fn parse_gitdir_file(repo_root: &Path, dot_git_file: &Path) -> Option<PathBuf> {
    let content = fs::read_to_string(dot_git_file).ok()?;
    for line in content.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("gitdir:") {
            let target = rest.trim();
            if target.is_empty() {
                return None;
            }
            let candidate = PathBuf::from(target);
            if candidate.is_absolute() {
                return Some(candidate);
            }
            return Some(repo_root.join(candidate));
        }
    }
    None
}

fn read_head_branch(git_dir: &Path) -> Option<String> {
    let head = fs::read_to_string(git_dir.join("HEAD")).ok()?;
    let line = head.lines().next()?.trim();
    if let Some(branch) = line.strip_prefix("ref: refs/heads/") {
        let b = branch.trim();
        if !b.is_empty() {
            return Some(b.to_string());
        }
    }
    if let Some(reference) = line.strip_prefix("ref:") {
        let r = reference.trim();
        if !r.is_empty() {
            return Some(r.to_string());
        }
    }
    // Detached HEAD: return short 7-char SHA if it looks like a hex commit hash.
    if line.len() >= 7 && line.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Some(line[..7].to_string());
    }
    None
}

/// Extract the final path component regardless of `/` or `\` separators.
pub fn basename_cross_os(raw: &str) -> String {
    let trimmed = raw.trim_end_matches(|c| c == '/' || c == '\\');
    if trimmed.is_empty() {
        return "unknown".to_string();
    }
    let last = trimmed
        .rsplit(|c| c == '/' || c == '\\')
        .next()
        .unwrap_or(trimmed);
    if last.is_empty() || (last.len() == 2 && last.ends_with(':')) {
        "unknown".to_string()
    } else {
        last.to_string()
    }
}
