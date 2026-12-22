use std::io;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::{files, keychain, locks::Locks, quota, Provider, Result, CHANGED};
use crate::outbox::time::{ms_to_rfc3339_utc, rfc3339_to_ms};

pub(super) const CODEX_ONLY: &str =
    "Codex needs a ChatGPT login in auth.json. API keys and keyring logins are unsupported.";
pub(super) const RENEWING: &str = "Codex may be renewing this login. Retry in a few minutes.";
const CLAUDE_ONLY: &str = "Claude needs a subscription sign-in with an account ID.";

#[derive(Clone)]
pub(super) struct Home {
    pub dir: PathBuf,
    pub config: Option<PathBuf>,
}

impl Home {
    pub fn parked(dir: PathBuf, provider: Provider) -> Self {
        let config = (provider == Provider::Claude).then(|| dir.join(".claude.json"));
        Self { dir, config }
    }

    pub fn credentials(&self) -> PathBuf {
        self.dir.join(if self.config.is_some() {
            ".credentials.json"
        } else {
            "auth.json"
        })
    }

    pub fn clear_temps(&self) -> Result<()> {
        files::remove(&files::temporary(&self.credentials()))?;
        if let Some(config) = &self.config {
            files::remove(&files::temporary(config))?;
        }
        Ok(())
    }

    pub fn check_codex_store(&self) -> Result<()> {
        if self.config.is_none() {
            if self.credentials().is_symlink() {
                return Err("Codex auth.json is a symlink. Use a regular file to switch accounts.");
            }
            if let Some(bytes) = files::read(&self.dir.join("config.toml"))? {
                let config = std::str::from_utf8(&bytes).map_err(|_| CODEX_ONLY)?;
                for line in config.lines().map(|s| s.split('#').next().unwrap().trim()) {
                    if line.contains("cli_auth_credentials_store")
                        && !line
                            .split_once('=')
                            .is_some_and(|(_, v)| matches!(v.trim(), "\"file\"" | "'file'"))
                    {
                        return Err(CODEX_ONLY);
                    }
                }
            }
        }
        Ok(())
    }
}

#[derive(Default, Clone, PartialEq)]
pub(super) struct Login {
    pub auth: Value,
    pub profile: Value,
}

#[derive(Clone)]
pub(super) struct Identity {
    pub id: String,
    pub label: String,
    pub expires: Option<String>,
}

impl Identity {
    pub fn expired(&self) -> bool {
        self.expires
            .as_deref()
            .and_then(rfc3339_to_ms)
            .is_some_and(|at| at <= crate::outbox::time::now_ms())
    }
}

fn text<'a>(value: &'a Value, pointer: &str) -> Option<&'a str> {
    value.pointer(pointer)?.as_str().filter(|s| !s.is_empty())
}

fn deadline(value: &Value) -> Option<String> {
    let at = value.get("loginExpiresAt")?;
    let ms = at.as_str().and_then(rfc3339_to_ms).or_else(|| {
        let at = at.as_i64()?;
        if at < 10_000_000_000 {
            at.checked_mul(1000)
        } else {
            Some(at)
        }
    })?;
    Some(ms_to_rfc3339_utc(ms))
}

impl Login {
    // Codex renews over the network before taking its file locks.
    pub fn check_renewal(&self, now: i64) -> Result<()> {
        let expiry = text(&self.auth, "/tokens/access_token")
            .and_then(quota::jwt_claims)
            .and_then(|claims| claims["exp"].as_i64())
            .and_then(|seconds| seconds.checked_mul(1000));
        if expiry.is_some_and(|at| (now - 120_000..=now + 360_000).contains(&at)) {
            return Err(RENEWING);
        }
        Ok(())
    }

    pub fn identity(&self, provider: Provider) -> Result<Option<Identity>> {
        if self.auth.is_null() {
            return Ok(None);
        }
        let claims;
        let (id, email) = match provider {
            Provider::Claude => {
                let id = text(&self.profile, "/accountUuid").ok_or(CLAUDE_ONLY)?;
                if text(&self.auth, "/accessToken").is_none()
                    || text(&self.auth, "/refreshToken").is_none()
                    || !matches!(
                        text(&self.auth, "/subscriptionType"),
                        Some("pro" | "max" | "team" | "enterprise" | "ultra")
                    )
                    || text(&self.auth, "/accountUuid").is_some_and(|other| other != id)
                {
                    return Err(CLAUDE_ONLY);
                }
                (
                    quota::account_key("claude_code", id),
                    text(&self.profile, "/emailAddress"),
                )
            }
            Provider::Codex => {
                if self.auth["auth_mode"] != "chatgpt"
                    || !self.auth["OPENAI_API_KEY"].is_null()
                    || text(&self.auth, "/tokens/access_token").is_none()
                    || text(&self.auth, "/tokens/refresh_token").is_none()
                {
                    return Err(CODEX_ONLY);
                }
                claims = text(&self.auth, "/tokens/id_token")
                    .and_then(quota::jwt_claims)
                    .unwrap_or_default();
                let claim = text(
                    &claims,
                    "/https:~1~1api.openai.com~1auth/chatgpt_account_id",
                );
                let id = text(&self.auth, "/tokens/account_id")
                    .or(claim)
                    .ok_or(CODEX_ONLY)?;
                if claim.is_some_and(|other| other != id) {
                    return Err(CHANGED);
                }
                (quota::account_key("codex", id), text(&claims, "/email"))
            }
        };
        let label = email
            .filter(|s| s.len() <= 254 && s.contains('@') && !s.chars().any(char::is_control))
            .unwrap_or(&id)
            .to_owned();
        Ok(Some(Identity {
            id,
            label,
            expires: self.auth["refreshTokenExpiresAt"]
                .as_i64()
                .map(ms_to_rfc3339_utc)
                .or_else(|| deadline(&self.auth))
                .or_else(|| deadline(&self.profile)),
        }))
    }

    pub fn verified(&self, provider: Provider, status: &Value) -> Result<Identity> {
        let mut who = self.identity(provider)?.ok_or(super::SIGN_IN)?;
        if provider == Provider::Codex && status.as_str() != Some(&who.id) {
            return Err(CHANGED);
        }
        if provider == Provider::Claude {
            if status["loggedIn"] != true
                || text(status, "/authMethod").is_some_and(|s| s != "claude.ai")
                || self.auth["expiresAt"]
                    .as_i64()
                    .is_some_and(|at| at <= crate::outbox::time::now_ms())
                || text(status, "/accountUuid").is_some_and(|id| self.profile["accountUuid"] != id)
                || text(status, "/email").is_some_and(|mail| !who.label.eq_ignore_ascii_case(mail))
            {
                return Err(super::SIGN_IN);
            }
            who.expires = deadline(status).or(who.expires);
        }
        if who.expired() {
            return Err(super::SIGNED_OUT);
        }
        Ok(who)
    }
}

pub(super) fn digest(value: &[u8]) -> String {
    format!("{:x}", Sha256::digest(value))
}

pub(super) struct Storage<'a> {
    pub keys: Option<&'a dyn keychain::Keychain>,
    pub rename: fn(&Path, &Path) -> io::Result<()>,
}

#[derive(PartialEq)]
struct Document {
    root: Value,
    service: Option<String>,
}

impl Storage<'_> {
    fn credentials(&self, home: &Home) -> Result<Document> {
        home.check_codex_store()?;
        let file = files::json::<Value>(&home.credentials())?;
        if home.config.is_none()
            && file.as_ref().is_some_and(|v| {
                v["other_sessions"]
                    .as_array()
                    .is_some_and(|sessions| !sessions.is_empty())
            })
        {
            return Err("Codex auth.json has multiple saved sessions. Use a single login to switch accounts.");
        }
        if home.config.is_some() {
            if let Some(keys) = self.keys {
                let service = keychain::service(home)?;
                let value = keys.read(&service)?;
                if file.is_none() {
                    return Ok(Document {
                        root: value.unwrap_or_else(|| json!({})),
                        service: Some(service),
                    });
                }
                if value.is_some() {
                    return Err("Claude has both file and Keychain credentials. Resolve this before switching.");
                }
            }
        }
        if file.as_ref().is_some_and(|v| !v.is_object()) {
            return Err("Invalid credentials file.");
        }
        Ok(Document {
            root: file.unwrap_or_default(),
            service: None,
        })
    }

    fn profile(&self, home: &Home) -> Result<Value> {
        let Some(path) = &home.config else {
            return Ok(Value::Null);
        };
        let config = files::json::<Value>(path)?.unwrap_or_else(|| json!({}));
        if !config.is_object() {
            return Err("Invalid Claude configuration.");
        }
        Ok(config)
    }

    pub fn load(&self, home: &Home) -> Result<Login> {
        let root = self.credentials(home)?.root;
        if home.config.is_none() {
            return Ok(Login {
                auth: root,
                profile: Value::Null,
            });
        }
        if !root.is_null() && !root.is_object() {
            return Err("Invalid Claude credentials.");
        }
        Ok(Login {
            auth: root["claudeAiOauth"].clone(),
            profile: self.profile(home)?["oauthAccount"].clone(),
        })
    }

    // Compare both parts before either write. Keep machine-specific fields local.
    pub fn put(&self, home: &Home, before: &Login, after: &Login, locks: &Locks) -> Result<()> {
        let mut expected = before.clone();
        if before.auth != after.auth {
            let doc = self.credentials(home)?;
            let mut next = doc.root.clone();
            if home.config.is_some() {
                update(&mut next, "claudeAiOauth", &after.auth)?;
            } else {
                next = after.auth.clone();
            }
            let check = || {
                locks.check()?;
                if self.load(home)? != expected || self.credentials(home)? != doc {
                    return Err(CHANGED);
                }
                Ok(())
            };
            if let Some(service) = &doc.service {
                let keys = self.keys.ok_or(CHANGED)?;
                // An update must fit in both directions in case we need to undo it.
                if !next.is_null() {
                    keys.validate(service, &doc.root)?;
                }
                check()?;
                keys.write(service, (!next.is_null()).then_some(&next))?;
            } else {
                self.write(&home.credentials(), &next, check)?;
            }
            expected.auth = after.auth.clone();
        }
        if before.profile != after.profile {
            let original = self.profile(home)?;
            let mut next = original.clone();
            update(&mut next, "oauthAccount", &after.profile)?;
            self.write(home.config.as_ref().ok_or(CHANGED)?, &next, || {
                locks.check()?;
                if self.load(home)? != expected || self.profile(home)? != original {
                    return Err(CHANGED);
                }
                Ok(())
            })?;
        }
        Ok(())
    }

    fn write(&self, path: &Path, next: &Value, check: impl Fn() -> Result<()>) -> Result<()> {
        let bytes = (!next.is_null()).then(|| next.to_string().into_bytes());
        files::replace(path, bytes.as_deref(), check, self.rename)
    }
}

fn update(root: &mut Value, key: &str, value: &Value) -> Result<()> {
    if root.is_null() {
        *root = json!({});
    }
    let obj = root.as_object_mut().ok_or(CHANGED)?;
    if value.is_null() {
        obj.remove(key);
        if obj.is_empty() {
            *root = Value::Null;
        }
    } else {
        obj.insert(key.into(), value.clone());
    }
    Ok(())
}
