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
            // A linked worktree (e.g. `.claude/worktrees/agent-…`) belongs to its main
            // repository: name the project after that, not the worktree folder. The branch
            // still comes from the worktree's own HEAD.
            let project_root = main_repo_root(&git_dir).unwrap_or(repo_root);
            let project = project_root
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

/// For a linked worktree's git dir (`<repo>/.git/worktrees/<name>`), the main working tree:
/// `commondir` points at the shared `.git`, whose parent is the repository. None for a normal
/// repository or a submodule (no `commondir`), and for a bare main repository (no working tree).
fn main_repo_root(git_dir: &Path) -> Option<PathBuf> {
    let rel = fs::read_to_string(git_dir.join("commondir")).ok()?;
    let rel = rel.lines().next()?.trim();
    if rel.is_empty() {
        return None;
    }
    let common = fs::canonicalize(git_dir.join(rel)).ok()?;
    if common.file_name()? != ".git" {
        return None;
    }
    common.parent().map(Path::to_path_buf)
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

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("aoc-git-info-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::canonicalize(dir).unwrap()
    }

    #[test]
    fn worktree_is_named_after_its_main_repository() {
        let root = scratch("wt");
        let repo = root.join("backplane-server");
        let wt_git = repo.join(".git/worktrees/agent-ac36");
        fs::create_dir_all(&wt_git).unwrap();
        fs::write(repo.join(".git/HEAD"), "ref: refs/heads/dev\n").unwrap();
        fs::write(wt_git.join("HEAD"), "ref: refs/heads/worktree-agent-ac36\n").unwrap();
        fs::write(wt_git.join("commondir"), "../..\n").unwrap();
        let wt = repo.join(".claude/worktrees/agent-ac36");
        fs::create_dir_all(wt.join("src")).unwrap();
        fs::write(wt.join(".git"), format!("gitdir: {}\n", wt_git.display())).unwrap();

        let info = derive_git_info(Some(wt.join("src").to_str().unwrap()));
        assert_eq!(info.project, "backplane-server");
        assert_eq!(info.branch.as_deref(), Some("worktree-agent-ac36"));

        let main = derive_git_info(Some(repo.to_str().unwrap()));
        assert_eq!(main.project, "backplane-server");
        assert_eq!(main.branch.as_deref(), Some("dev"));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn submodule_keeps_its_own_name() {
        let root = scratch("sub");
        let modules = root.join("outer/.git/modules/inner");
        fs::create_dir_all(&modules).unwrap();
        fs::write(modules.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        let inner = root.join("outer/inner");
        fs::create_dir_all(&inner).unwrap();
        fs::write(inner.join(".git"), "gitdir: ../.git/modules/inner\n").unwrap();

        let info = derive_git_info(Some(inner.to_str().unwrap()));
        assert_eq!(info.project, "inner");
        assert_eq!(info.branch.as_deref(), Some("main"));
        let _ = fs::remove_dir_all(root);
    }
}
