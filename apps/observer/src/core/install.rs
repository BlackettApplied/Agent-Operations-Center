//! `aoc install`: install the running binary to `~/.aoc/bin/` (Windows: `%USERPROFILE%\.aoc\bin\aoc.exe`)
//! and add it to the user PATH.
//!
//! - Windows: updates HKCU `Environment\Path` (preserving REG_EXPAND_SZ/REG_SZ) and broadcasts
//!   `WM_SETTINGCHANGE` ("Environment"). Also installs companion `aocw.exe` when present next to `aoc.exe`.
//! - macOS/Unix: installs executable atomically (fresh inode, safe for Apple Silicon code signing)
//!   and creates/updates symlink `~/.local/bin/aoc -> ~/.aoc/bin/aoc`.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use clap::Args;

use crate::core::platform::user_home_dir;

#[derive(Debug, Args)]
pub struct InstallArgs {
    /// Override target binary directory (defaults to ~/.aoc/bin)
    #[arg(long)]
    pub bin_dir: Option<PathBuf>,
    /// Override symlink directory on Unix/macOS (defaults to ~/.local/bin)
    #[arg(long)]
    pub symlink_dir: Option<PathBuf>,
    /// Skip modifying user PATH (Windows) or creating ~/.local/bin/aoc symlink (macOS/Unix)
    #[arg(long)]
    pub no_path: bool,
}

pub fn default_bin_dir() -> Result<PathBuf, String> {
    let home = user_home_dir().ok_or_else(|| {
        "could not determine user home directory (HOME / USERPROFILE not set)".to_string()
    })?;
    Ok(home.join(".aoc").join("bin"))
}

pub fn default_symlink_dir() -> Result<PathBuf, String> {
    let home = user_home_dir().ok_or_else(|| {
        "could not determine user home directory (HOME / USERPROFILE not set)".to_string()
    })?;
    Ok(home.join(".local").join("bin"))
}

pub fn run_install(args: InstallArgs) -> Result<(), String> {
    let current_exe =
        env::current_exe().map_err(|e| format!("failed to resolve current executable: {e}"))?;
    let current_exe = fs::canonicalize(&current_exe).unwrap_or(current_exe);

    let bin_dir = match args.bin_dir {
        Some(dir) => absolutize_path(&dir)?,
        None => default_bin_dir()?,
    };
    fs::create_dir_all(&bin_dir)
        .map_err(|e| format!("failed to create {}: {e}", bin_dir.display()))?;

    let bin_name = if cfg!(windows) { "aoc.exe" } else { "aoc" };
    let target_bin = bin_dir.join(bin_name);
    let outcome = install_binary_atomic(&current_exe, &target_bin)?;
    match outcome {
        CopyOutcome::SameFile => {
            println!(
                "Binary:  already running from installed path {}",
                display_clean_path(&target_bin)
            );
        }
        CopyOutcome::AlreadyUpToDate => {
            println!(
                "Binary:  already up to date at {}",
                display_clean_path(&target_bin)
            );
        }
        CopyOutcome::Copied => {
            println!(
                "Binary:  installed {} -> {}",
                display_clean_path(&current_exe),
                display_clean_path(&target_bin)
            );
        }
    }

    // On Windows, also install companion windowless daemon binary `aocw.exe` when available.
    #[cfg(windows)]
    {
        if let Some(src_dir) = current_exe.parent() {
            let src_aocw = src_dir.join("aocw.exe");
            let dst_aocw = bin_dir.join("aocw.exe");
            if src_aocw.exists() {
                match install_binary_atomic(&src_aocw, &dst_aocw)? {
                    CopyOutcome::SameFile => {
                        println!(
                            "Launcher: already installed at {}",
                            display_clean_path(&dst_aocw)
                        );
                    }
                    CopyOutcome::AlreadyUpToDate => {
                        println!(
                            "Launcher: already up to date at {}",
                            display_clean_path(&dst_aocw)
                        );
                    }
                    CopyOutcome::Copied => {
                        println!(
                            "Launcher: installed {} -> {}",
                            display_clean_path(&src_aocw),
                            display_clean_path(&dst_aocw)
                        );
                    }
                }
            } else {
                println!(
                    "Launcher: aocw.exe not found next to {} (build workspace or `cargo build --release -p aoc-observer` for windowless service)",
                    display_clean_path(&current_exe)
                );
            }
        }
    }

    if args.no_path {
        println!("PATH:    skipped (--no-path)");
        return Ok(());
    }

    #[cfg(windows)]
    {
        let bin_dir_str = display_clean_path(&bin_dir);
        let added = ensure_windows_user_path(&bin_dir_str)?;
        if added {
            println!("PATH:    added {bin_dir_str} to HKCU\\Environment\\Path and broadcast WM_SETTINGCHANGE");
            println!("         (new terminals will pick up `aoc` automatically)");
        } else {
            println!("PATH:    {bin_dir_str} already present in HKCU\\Environment\\Path");
        }
    }

    #[cfg(unix)]
    {
        let symlink_dir = match args.symlink_dir {
            Some(dir) => absolutize_path(&dir)?,
            None => default_symlink_dir()?,
        };
        fs::create_dir_all(&symlink_dir)
            .map_err(|e| format!("failed to create {}: {e}", symlink_dir.display()))?;
        let link_path = symlink_dir.join("aoc");
        let link_outcome = ensure_unix_symlink(&target_bin, &link_path)?;
        match link_outcome {
            LinkOutcome::AlreadyUpToDate => {
                println!(
                    "Symlink: already up to date ({} -> {})",
                    link_path.display(),
                    target_bin.display()
                );
            }
            LinkOutcome::Created => {
                println!(
                    "Symlink: created {} -> {}",
                    link_path.display(),
                    target_bin.display()
                );
            }
            LinkOutcome::Updated => {
                println!(
                    "Symlink: updated {} -> {}",
                    link_path.display(),
                    target_bin.display()
                );
            }
        }

        if !dir_in_current_path(&symlink_dir) {
            println!(
                "Note:    {} is not currently in your PATH; add `export PATH=\"{}:$PATH\"` to your shell profile if needed.",
                symlink_dir.display(),
                symlink_dir.display()
            );
        }
    }

    Ok(())
}

enum CopyOutcome {
    SameFile,
    AlreadyUpToDate,
    Copied,
}

fn install_binary_atomic(src: &Path, dst: &Path) -> Result<CopyOutcome, String> {
    if let (Ok(c_src), Ok(c_dst)) = (fs::canonicalize(src), fs::canonicalize(dst)) {
        if c_src == c_dst {
            return Ok(CopyOutcome::SameFile);
        }
    }

    if dst.exists() && files_have_same_bytes(src, dst) {
        return Ok(CopyOutcome::AlreadyUpToDate);
    }

    let parent = dst
        .parent()
        .ok_or_else(|| format!("invalid target path {}", dst.display()))?;
    let file_name = dst
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("aoc");
    let tmp_path = parent.join(format!(".{file_name}.tmp.{}", std::process::id()));

    fs::copy(src, &tmp_path).map_err(|e| {
        format!(
            "failed to copy {} to {}: {e}",
            src.display(),
            tmp_path.display()
        )
    })?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o755))
            .map_err(|e| format!("failed to chmod 0755 on {}: {e}", tmp_path.display()))?;
        fs::rename(&tmp_path, dst).map_err(|e| {
            let _ = fs::remove_file(&tmp_path);
            format!("failed to replace {}: {e}", dst.display())
        })?;
    }

    #[cfg(windows)]
    {
        if dst.exists() {
            let backup_path = parent.join(format!(".{file_name}.old.{}", std::process::id()));
            let _ = fs::remove_file(&backup_path);
            // Rename the existing file out of the way (works on Windows even if the binary is running).
            if let Err(err) = fs::rename(dst, &backup_path) {
                let _ = fs::remove_file(&tmp_path);
                return Err(format!(
                    "failed to replace {} (is it locked?): {err}",
                    dst.display()
                ));
            }
            if let Err(err) = fs::rename(&tmp_path, dst) {
                let _ = fs::rename(&backup_path, dst);
                let _ = fs::remove_file(&tmp_path);
                return Err(format!("failed to install {}: {err}", dst.display()));
            }
            let _ = fs::remove_file(&backup_path);
        } else if let Err(err) = fs::rename(&tmp_path, dst) {
            let _ = fs::remove_file(&tmp_path);
            return Err(format!("failed to install {}: {err}", dst.display()));
        }
    }

    Ok(CopyOutcome::Copied)
}

fn files_have_same_bytes(a: &Path, b: &Path) -> bool {
    let (Ok(meta_a), Ok(meta_b)) = (fs::metadata(a), fs::metadata(b)) else {
        return false;
    };
    if meta_a.len() != meta_b.len() {
        return false;
    }
    let (Ok(bytes_a), Ok(bytes_b)) = (fs::read(a), fs::read(b)) else {
        return false;
    };
    bytes_a == bytes_b
}

#[cfg(unix)]
enum LinkOutcome {
    AlreadyUpToDate,
    Created,
    Updated,
}

#[cfg(unix)]
fn ensure_unix_symlink(target: &Path, link_path: &Path) -> Result<LinkOutcome, String> {
    use std::os::unix::fs::symlink;

    if let Ok(meta) = fs::symlink_metadata(link_path) {
        if meta.file_type().is_symlink() {
            if let Ok(existing_target) = fs::read_link(link_path) {
                if existing_target == target {
                    return Ok(LinkOutcome::AlreadyUpToDate);
                }
            }
            let parent = link_path
                .parent()
                .ok_or_else(|| format!("invalid symlink path {}", link_path.display()))?;
            let tmp_link = parent.join(format!(".aoc.link.tmp.{}", std::process::id()));
            let _ = fs::remove_file(&tmp_link);
            symlink(target, &tmp_link)
                .map_err(|e| format!("failed to create symlink {}: {e}", tmp_link.display()))?;
            fs::rename(&tmp_link, link_path).map_err(|e| {
                let _ = fs::remove_file(&tmp_link);
                format!("failed to update symlink {}: {e}", link_path.display())
            })?;
            return Ok(LinkOutcome::Updated);
        }
        return Err(format!(
            "refusing to overwrite non-symlink file at {}",
            link_path.display()
        ));
    }

    symlink(target, link_path).map_err(|e| {
        format!(
            "failed to create symlink {} -> {}: {e}",
            link_path.display(),
            target.display()
        )
    })?;
    Ok(LinkOutcome::Created)
}

#[cfg(unix)]
fn dir_in_current_path(dir: &Path) -> bool {
    let target = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    env::var_os("PATH")
        .map(|path_var| {
            env::split_paths(&path_var).any(|p| {
                p == dir || fs::canonicalize(&p).map(|cp| cp == target).unwrap_or(false)
            })
        })
        .unwrap_or(false)
}

fn absolutize_path(path: &Path) -> Result<PathBuf, String> {
    if path.is_absolute() {
        Ok(path.to_path_buf())
    } else {
        let cwd = env::current_dir().map_err(|e| format!("failed to resolve current dir: {e}"))?;
        Ok(cwd.join(path))
    }
}

pub fn display_clean_path(path: &Path) -> String {
    let raw = path.to_string_lossy();
    raw.strip_prefix(r"\\?\")
        .unwrap_or(&raw)
        .to_string()
}

// ---------------------------------------------------------------------------
// Windows HKCU Environment\Path registry update + WM_SETTINGCHANGE broadcast
// ---------------------------------------------------------------------------

#[cfg(windows)]
fn ensure_windows_user_path(dir_to_add: &str) -> Result<bool, String> {
    use std::ffi::c_void;
    use std::ptr;

    type HKEY = isize;
    type HWND = isize;
    type LRESULT = isize;

    const HKEY_CURRENT_USER: HKEY = 0x8000_0001u32 as HKEY;
    const KEY_READ: u32 = 0x0002_0019;
    const KEY_SET_VALUE: u32 = 0x0000_0002;
    const REG_SZ: u32 = 1;
    const REG_EXPAND_SZ: u32 = 2;
    const ERROR_SUCCESS: u32 = 0;
    const ERROR_FILE_NOT_FOUND: u32 = 2;
    const HWND_BROADCAST: HWND = 0xffff;
    const WM_SETTINGCHANGE: u32 = 0x001A;
    const SMTO_ABORTIFHUNG: u32 = 0x0002;

    #[link(name = "advapi32")]
    extern "system" {
        fn RegOpenKeyExW(
            hkey: HKEY,
            lp_sub_key: *const u16,
            ul_options: u32,
            sam_desired: u32,
            phk_result: *mut HKEY,
        ) -> u32;
        fn RegQueryValueExW(
            hkey: HKEY,
            lp_value_name: *const u16,
            lp_reserved: *mut u32,
            lp_type: *mut u32,
            lp_data: *mut u8,
            lpcb_data: *mut u32,
        ) -> u32;
        fn RegSetValueExW(
            hkey: HKEY,
            lp_value_name: *const u16,
            reserved: u32,
            dw_type: u32,
            lp_data: *const u8,
            cb_data: u32,
        ) -> u32;
        fn RegCloseKey(hkey: HKEY) -> u32;
    }

    #[link(name = "user32")]
    extern "system" {
        fn SendMessageTimeoutW(
            hwnd: HWND,
            msg: u32,
            wparam: usize,
            lparam: isize,
            fu_flags: u32,
            u_timeout: u32,
            lpdw_result: *mut usize,
        ) -> LRESULT;
    }

    fn to_wide_null(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn normalize_entry(s: &str) -> String {
        s.trim()
            .trim_matches('"')
            .replace('/', "\\")
            .trim_end_matches('\\')
            .to_ascii_lowercase()
    }

    let subkey = to_wide_null("Environment");
    let value_name = to_wide_null("Path");
    let mut hkey: HKEY = 0;

    let open_rc = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            0,
            KEY_READ | KEY_SET_VALUE,
            &mut hkey,
        )
    };
    if open_rc != ERROR_SUCCESS {
        return Err(format!(
            "failed to open HKCU\\Environment registry key (win32 error {open_rc})"
        ));
    }

    let mut reg_type: u32 = REG_EXPAND_SZ;
    let mut byte_len: u32 = 0;
    let query_size_rc = unsafe {
        RegQueryValueExW(
            hkey,
            value_name.as_ptr(),
            ptr::null_mut(),
            &mut reg_type,
            ptr::null_mut(),
            &mut byte_len,
        )
    };

    let current_path = if query_size_rc == ERROR_FILE_NOT_FOUND {
        reg_type = REG_EXPAND_SZ;
        String::new()
    } else if query_size_rc == ERROR_SUCCESS {
        let mut buf = vec![0u8; byte_len as usize];
        let query_rc = unsafe {
            RegQueryValueExW(
                hkey,
                value_name.as_ptr(),
                ptr::null_mut(),
                &mut reg_type,
                buf.as_mut_ptr(),
                &mut byte_len,
            )
        };
        if query_rc != ERROR_SUCCESS {
            unsafe { RegCloseKey(hkey) };
            return Err(format!(
                "failed to read HKCU\\Environment\\Path (win32 error {query_rc})"
            ));
        }
        let u16s: Vec<u16> = buf
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        let end = u16s.iter().position(|&c| c == 0).unwrap_or(u16s.len());
        String::from_utf16_lossy(&u16s[..end])
    } else {
        unsafe { RegCloseKey(hkey) };
        return Err(format!(
            "failed to query HKCU\\Environment\\Path size (win32 error {query_size_rc})"
        ));
    };

    let target_norm = normalize_entry(dir_to_add);
    let already_present = current_path
        .split(';')
        .any(|entry| !entry.trim().is_empty() && normalize_entry(entry) == target_norm);

    if already_present {
        unsafe { RegCloseKey(hkey) };
        return Ok(false);
    }

    let new_path = if current_path.trim().is_empty() {
        dir_to_add.to_string()
    } else if current_path.ends_with(';') {
        format!("{current_path}{dir_to_add}")
    } else {
        format!("{current_path};{dir_to_add}")
    };

    let write_type = if reg_type == REG_SZ || reg_type == REG_EXPAND_SZ {
        reg_type
    } else {
        REG_EXPAND_SZ
    };
    let wide = to_wide_null(&new_path);
    let bytes: Vec<u8> = wide.iter().flat_map(|u| u.to_le_bytes()).collect();

    let set_rc = unsafe {
        RegSetValueExW(
            hkey,
            value_name.as_ptr(),
            0,
            write_type,
            bytes.as_ptr(),
            bytes.len() as u32,
        )
    };
    unsafe { RegCloseKey(hkey) };

    if set_rc != ERROR_SUCCESS {
        return Err(format!(
            "failed to update HKCU\\Environment\\Path (win32 error {set_rc})"
        ));
    }

    // Broadcast WM_SETTINGCHANGE so Explorer and newly opened terminals see the updated PATH.
    let env_wide = to_wide_null("Environment");
    let mut _res: usize = 0;
    let _ = unsafe {
        SendMessageTimeoutW(
            HWND_BROADCAST,
            WM_SETTINGCHANGE,
            0,
            env_wide.as_ptr() as *const c_void as isize,
            SMTO_ABORTIFHUNG,
            5_000,
            &mut _res,
        )
    };

    Ok(true)
}
