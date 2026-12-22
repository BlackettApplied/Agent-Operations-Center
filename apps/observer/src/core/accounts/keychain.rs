use serde_json::Value;
use sha2::{Digest, Sha256};

use super::{Home, Result};

pub(super) const ERROR: &str = "Cannot access the login Keychain. Unlock it and retry.";

pub(super) trait Keychain {
    fn read(&self, service: &str) -> Result<Option<Value>>;
    fn validate(&self, _service: &str, _value: &Value) -> Result<()> {
        Ok(())
    }
    fn write(&self, service: &str, value: Option<&Value>) -> Result<()>;
}

pub(super) fn service(home: &Home) -> Result<String> {
    let mut service = "Claude Code-credentials".to_string();
    if home.config.as_ref() == Some(&home.dir.join(".claude.json")) {
        let path = home.dir.to_str().ok_or("Invalid Claude folder name.")?;
        let hash = format!("{:x}", Sha256::digest(path.as_bytes()));
        service.push('-');
        service.push_str(&hash[..8]);
    }
    Ok(service)
}

#[cfg(any(target_os = "macos", test))]
pub(super) fn command(user: &str, service: &str, value: &Value, path: &str) -> Result<String> {
    // security -i splits quoted arguments itself, including backslash escapes.
    fn quote(s: &str) -> Result<String> {
        if s.is_empty() || s.chars().any(char::is_control) {
            return Err("Invalid Keychain argument.");
        }
        Ok(format!(
            "'{}'",
            s.replace('\\', "\\\\").replace('\'', "\\'")
        ))
    }
    let line = format!(
        "add-generic-password -U -a {} -s {} -w {} {}\n",
        quote(user)?,
        quote(service)?,
        quote(&value.to_string())?,
        quote(path)?
    );
    if line.len() >= 4096 {
        return Err("Claude credentials exceed the Keychain command limit.");
    }
    Ok(line)
}

// security -w renders binary (including non-ASCII) values as plain hex.
#[cfg(any(target_os = "macos", test))]
pub(super) fn decode(bytes: &[u8]) -> Option<Value> {
    let bytes = bytes.trim_ascii();
    if let Ok(value) = serde_json::from_slice(bytes) {
        return Some(value);
    }
    let (pairs, rest) = bytes.as_chunks::<2>();
    if !rest.is_empty() || !bytes.iter().all(u8::is_ascii_hexdigit) {
        return None;
    }
    let raw = pairs
        .iter()
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok())
        .collect::<Option<Vec<_>>>()?;
    serde_json::from_slice(&raw).ok()
}

#[cfg(target_os = "macos")]
mod mac {
    use super::*;
    use std::io::Write;
    use std::process::{Command, Stdio};

    const SECURITY: &str = "/usr/bin/security";

    #[derive(Default)]
    pub(crate) struct Login(std::sync::OnceLock<Result<(String, String)>>);

    fn login() -> Result<(String, String)> {
        let mut buf = [0u8; 4096];
        let mut entry = std::mem::MaybeUninit::uninit();
        let mut out = std::ptr::null_mut();
        // SAFETY: getpwuid_r fills entry and buf, both live through the copy.
        let user = unsafe {
            if libc::getpwuid_r(
                libc::geteuid(),
                entry.as_mut_ptr(),
                buf.as_mut_ptr().cast(),
                buf.len(),
                &mut out,
            ) != 0
                || out.is_null()
            {
                return Err(ERROR);
            }
            std::ffi::CStr::from_ptr((*out).pw_name)
                .to_str()
                .map_err(|_| ERROR)?
                .to_owned()
        };
        let result = Command::new(SECURITY)
            .arg("login-keychain")
            .output()
            .map_err(|_| ERROR)?;
        let path = std::str::from_utf8(&result.stdout)
            .map_err(|_| ERROR)?
            .trim()
            .trim_matches('"');
        if !result.status.success() || !path.starts_with('/') || user.is_empty() {
            return Err(ERROR);
        }
        Ok((user, path.into()))
    }

    // security has no non-interactive "is unlocked" command. Ask only for lock
    // state here. All item access still goes through /usr/bin/security.
    fn unlocked(path: &str) -> Result<()> {
        use std::ffi::{c_char, c_void, CString};
        #[link(name = "Security", kind = "framework")]
        unsafe extern "C" {
            fn SecKeychainOpen(path: *const c_char, keychain: *mut *const c_void) -> i32;
            fn SecKeychainGetStatus(keychain: *const c_void, status: *mut u32) -> i32;
        }
        #[link(name = "CoreFoundation", kind = "framework")]
        unsafe extern "C" {
            fn CFRelease(object: *const c_void);
        }
        let path = CString::new(path).map_err(|_| ERROR)?;
        let mut keychain = std::ptr::null();
        let mut status = 0;
        // SAFETY: the path and outputs outlive the calls. Open returns a retained reference.
        unsafe {
            if SecKeychainOpen(path.as_ptr(), &mut keychain) != 0 || keychain.is_null() {
                return Err(ERROR);
            }
            let result = SecKeychainGetStatus(keychain, &mut status);
            CFRelease(keychain);
            if result != 0 || status & 1 == 0 {
                return Err(ERROR);
            }
        }
        Ok(())
    }

    impl Keychain for Login {
        fn read(&self, service: &str) -> Result<Option<Value>> {
            let (user, path) = self.0.get_or_init(login).as_ref().map_err(|e| *e)?;
            unlocked(path)?;
            let result = Command::new(SECURITY)
                .args([
                    "find-generic-password",
                    "-a",
                    user,
                    "-s",
                    service,
                    "-w",
                    path,
                ])
                .output()
                .map_err(|_| ERROR)?;
            match result.status.code() {
                Some(0) => decode(&result.stdout)
                    .map(Some)
                    .ok_or("Invalid Keychain credentials."),
                Some(44) => Ok(None), // errSecItemNotFound
                _ => Err(ERROR),
            }
        }

        fn validate(&self, service: &str, value: &Value) -> Result<()> {
            let (user, path) = self.0.get_or_init(login).as_ref().map_err(|e| *e)?;
            command(user, service, value, path).map(drop)
        }

        fn write(&self, service: &str, value: Option<&Value>) -> Result<()> {
            let (user, path) = self.0.get_or_init(login).as_ref().map_err(|e| *e)?;
            unlocked(path)?;
            let ok = if let Some(value) = value {
                let line = command(user, service, value, path)?;
                let mut child = Command::new(SECURITY)
                    .arg("-i")
                    .stdin(Stdio::piped())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                    .map_err(|_| ERROR)?;
                let written = child.stdin.take().ok_or(ERROR)?.write_all(line.as_bytes());
                child.wait().is_ok_and(|s| s.success()) && written.is_ok()
            } else {
                Command::new(SECURITY)
                    .args(["delete-generic-password", "-a", user, "-s", service, path])
                    .output()
                    .is_ok_and(|o| o.status.success())
            };
            if !ok || self.read(service)?.as_ref() != value {
                return Err(ERROR);
            }
            Ok(())
        }
    }
}

#[cfg(target_os = "macos")]
pub(super) use mac::Login;
