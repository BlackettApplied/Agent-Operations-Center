//! Fast, subprocess-free derivation of project (repo) name and git branch from `cwd`.
//!
//! Walks upward looking for `.git` (supporting normal repositories, git worktrees, and
//! submodules where `.git` is a file containing `gitdir: <path>`). Reads `.git/HEAD`
//! directly without spawning `git`. Falls back to the basename of `cwd` when not inside
//! a git repository (or when `cwd` does not exist on the local filesystem).

use std::collections::HashMap;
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

/// Entries looked at in a folder that isn't a repository itself.
const FOLDER_ENTRIES: usize = 256;

/// The owner (GitHub organization or account) in the `origin` URL of the repository around `cwd`.
/// With `scan_folder`, a plain folder of two or more repositories that share one owner has it too.
pub fn derive_org(cwd: &str, scan_folder: bool) -> Option<String> {
    let path = Path::new(cwd.trim());
    if !path.is_dir() {
        return None;
    }
    if let Some((_, git_dir)) = find_git_dir(path) {
        return origin_owner(&git_dir);
    }
    if !scan_folder {
        return None;
    }
    // Lowercased owner -> (as written, repositories).
    let mut owners: HashMap<String, (String, u32)> = HashMap::new();
    for entry in fs::read_dir(path).ok()?.take(FOLDER_ENTRIES).flatten() {
        let Some(owner) = own_git_dir(&entry.path()).and_then(|git_dir| origin_owner(&git_dir)) else {
            continue;
        };
        owners.entry(owner.to_ascii_lowercase()).or_insert((owner, 0)).1 += 1;
    }
    if owners.len() != 1 {
        return None;
    }
    owners.into_values().next().filter(|(_, repos)| *repos >= 2).map(|(owner, _)| owner)
}

fn origin_owner(git_dir: &Path) -> Option<String> {
    // A linked worktree keeps its remotes in the main repository.
    let shared = fs::read_to_string(git_dir.join("commondir"))
        .ok()
        .and_then(|rel| rel.lines().next().map(|rel| git_dir.join(rel.trim())));
    let config = fs::read_to_string(shared.as_deref().unwrap_or(git_dir).join("config")).ok()?;
    let mut in_origin = false;
    for line in config.lines().map(str::trim) {
        if line.starts_with('[') {
            in_origin = line.replace(char::is_whitespace, "").eq_ignore_ascii_case("[remote\"origin\"]");
        } else if in_origin {
            if let Some((key, url)) = line.split_once('=') {
                if key.trim().eq_ignore_ascii_case("url") {
                    return url_owner(url.trim().trim_matches('"'));
                }
            }
        }
    }
    None
}

/// `https://host/owner/repo`, `ssh://git@host/owner/repo` and `git@host:owner/repo`. Only the owner
/// is ever kept: the rest of a URL can hold credentials.
fn url_owner(url: &str) -> Option<String> {
    let path = match url.split_once("://") {
        Some((scheme, rest)) => {
            if !["http", "https", "ssh", "git", "git+ssh"].contains(&scheme.to_ascii_lowercase().as_str()) {
                return None;
            }
            rest.split_once('/')?.1
        }
        None => {
            let (host, path) = url.split_once(':')?;
            // `C:\repo` and `./a:b` are local paths.
            if host.len() < 2 || host.contains(['/', '\\']) {
                return None;
            }
            path
        }
    };
    let (owner, repo) = path.trim_start_matches('/').split_once('/')?;
    let named = (1..=100).contains(&owner.len())
        && owner.chars().all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.'));
    (named && !repo.trim_matches('/').is_empty()).then(|| owner.to_string())
}

/// The git dir of a repository whose top folder is `dir` itself.
fn own_git_dir(dir: &Path) -> Option<PathBuf> {
    let dot_git = dir.join(".git");
    if dot_git.is_dir() {
        Some(dot_git)
    } else if dot_git.is_file() {
        parse_gitdir_file(dir, &dot_git)
    } else {
        None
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
        if let Some(git_dir) = own_git_dir(cur) {
            return Some((cur.to_path_buf(), git_dir));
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

    #[test]
    fn the_owner_comes_from_either_form_of_url() {
        for (url, owner) in [
            ("https://github.com/Example-Org/app.git", Some("Example-Org")),
            ("https://user:secret@github.com/Example-Org/app", Some("Example-Org")),
            ("git@github.com:Example-Org/app.git", Some("Example-Org")),
            ("ssh://git@github.com:22/Example-Org/app.git", Some("Example-Org")),
            ("work-alias:Example-Org/app.git", Some("Example-Org")),
            ("https://github.com/app.git", None),
            ("C:\\repos\\app", None),
            ("C:/repos/app", None),
            ("/srv/git/app.git", None),
            ("file:///srv/git/app.git", None),
        ] {
            assert_eq!(url_owner(url).as_deref(), owner, "{url}");
        }
    }

    /// A repository with this `origin` (none when empty).
    fn repo(dir: &Path, origin: &str) {
        fs::create_dir_all(dir.join(".git")).unwrap();
        let remote = if origin.is_empty() {
            String::new()
        } else {
            format!("[remote \"upstream\"]\n\turl = https://github.com/other/x.git\n[remote \"origin\"]\n\turl = {origin}\n")
        };
        fs::write(dir.join(".git/config"), format!("[core]\n\tbare = false\n{remote}")).unwrap();
    }

    #[test]
    fn a_worktree_and_a_folder_of_repositories_have_an_owner() {
        let root = scratch("org");
        let of = |dir: &Path, scan| derive_org(dir.to_str().unwrap(), scan);
        let shared = root.join("shared");
        repo(&shared.join("a"), "https://github.com/Example-Org/a.git");
        assert_eq!(of(&shared, true), None, "one repository is not a workspace");
        repo(&shared.join("b"), "git@github.com:example-org/b.git");
        repo(&shared.join("scratch"), "");
        assert!(of(&shared, true).unwrap().eq_ignore_ascii_case("example-org"));
        assert_eq!(of(&shared, false), None);

        let wt_git = shared.join("a/.git/worktrees/fix");
        fs::create_dir_all(&wt_git).unwrap();
        fs::write(wt_git.join("commondir"), "../..\n").unwrap();
        let wt = root.join("elsewhere/fix");
        fs::create_dir_all(wt.join("src")).unwrap();
        fs::write(wt.join(".git"), format!("gitdir: {}\n", wt_git.display())).unwrap();
        assert_eq!(of(&wt.join("src"), false).as_deref(), Some("Example-Org"));

        repo(&shared.join("c"), "https://github.com/someone-else/c.git");
        assert_eq!(of(&shared, true), None);
        let _ = fs::remove_dir_all(root);
    }
}
