use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredToken {
    pub oauth_token: String,
    #[serde(default)]
    pub user: String,
}

#[derive(Debug, Clone)]
pub struct SessionToken {
    pub token: String,
    pub expires_at_unix: i64,
    pub api_endpoint: String,
    pub proxy_endpoint: String,
    /// Content exclusion rules apply to the account.
    pub copilotignore_enabled: bool,
    /// The account has a quota, as on the free plan.
    pub limited_quota: bool,
}
impl SessionToken {
    #[cfg(test)]
    pub fn for_test(token: &str) -> Self {
        Self {
            token: token.into(),
            expires_at_unix: 0,
            api_endpoint: String::new(),
            proxy_endpoint: String::new(),
            copilotignore_enabled: false,
            limited_quota: false,
        }
    }

    pub fn is_valid(&self, now_unix: i64) -> bool {
        self.expires_at_unix > now_unix + 60
    }
}

#[derive(Debug, Clone)]
pub struct TokenStore {
    path: Option<PathBuf>,
}

impl Default for TokenStore {
    fn default() -> Self {
        Self {
            path: default_token_path(),
        }
    }
}

pub fn default_token_path() -> Option<PathBuf> {
    if let Some(dirs) = directories::ProjectDirs::from("io", "qt", "QtCreator") {
        return Some(dirs.config_dir().join("copilotrs-token.json"));
    }
    directories::BaseDirs::new().map(|b| {
        b.config_dir()
            .join("qtcreator")
            .join("copilotrs-token.json")
    })
}

impl TokenStore {
    #[cfg(test)]
    pub fn new_with_path(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }
    pub fn load(&self) -> Option<StoredToken> {
        let p = self.path.as_ref()?;
        let data = std::fs::read_to_string(p).ok()?;
        serde_json::from_str(&data).ok()
    }
    pub fn save(&self, oauth_token: &str, user: &str) -> Result<(), String> {
        let p = self.path.clone().ok_or("no config directory available")?;
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let stored = StoredToken {
            oauth_token: oauth_token.to_string(),
            user: user.to_string(),
        };
        let json = serde_json::to_string(&stored).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            let mut opts = std::fs::OpenOptions::new();
            opts.write(true).create(true).truncate(true).mode(0o600);
            let mut f = opts.open(&p).map_err(|e| e.to_string())?;
            use std::io::Write;
            f.write_all(json.as_bytes()).map_err(|e| e.to_string())?;
        }
        #[cfg(not(unix))]
        {
            std::fs::write(&p, json).map_err(|e| e.to_string())?;
        }
        Ok(())
    }
    pub fn clear(&self) {
        if let Some(p) = &self.path {
            let _ = std::fs::remove_file(p);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn session_validity() {
        let s = SessionToken {
            expires_at_unix: 1000,
            ..SessionToken::for_test("t")
        };
        assert!(s.is_valid(900));
        assert!(!s.is_valid(950));
        assert!(!s.is_valid(1000));
    }
    #[test]
    fn store_roundtrip_and_clear() {
        let dir = std::env::temp_dir().join(format!("qtc-copilot-test-{}", std::process::id()));
        let path = dir.join("copilotrs-token.json");
        let store = TokenStore::new_with_path(path.clone());
        store.clear();
        assert!(store.load().is_none());
        store.save("tok123", "octocat").unwrap();
        let loaded = store.load().unwrap();
        assert_eq!(loaded.oauth_token, "tok123");
        assert_eq!(loaded.user, "octocat");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        store.clear();
        assert!(store.load().is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
