use std::time::Duration;

#[derive(Debug, Clone)]
pub struct HttpConfig {
    pub github_enterprise_url: String,
    pub proxy: String,
    pub proxy_reject_unauthorized: bool,
    pub editor_name: String,
    pub editor_version: String,
    pub plugin_version: String,
}

impl Default for HttpConfig {
    fn default() -> Self {
        Self {
            github_enterprise_url: String::new(),
            proxy: String::new(),
            proxy_reject_unauthorized: true,
            editor_name: "Qt Creator".to_string(),
            editor_version: String::new(),
            plugin_version: String::new(),
        }
    }
}

impl HttpConfig {
    pub fn github_base_url(&self) -> String {
        let u = self.github_enterprise_url.trim().trim_end_matches('/');
        if u.is_empty() {
            "https://github.com".to_string()
        } else {
            u.to_string()
        }
    }
    pub fn api_base_url(&self) -> String {
        let u = self.github_enterprise_url.trim().trim_end_matches('/');
        if u.is_empty() {
            "https://api.github.com".to_string()
        } else {
            format!("{}/api/v3", u)
        }
    }
}

pub fn user_agent(cfg: &HttpConfig) -> String {
    // GitHub's REST API rejects requests without a User-Agent header.
    if !cfg.plugin_version.trim().is_empty() {
        format!("CopilotRs/{}", cfg.plugin_version.trim())
    } else if !cfg.editor_version.trim().is_empty() {
        format!("QtCreator/{}", cfg.editor_version.trim())
    } else {
        "QtCreator-CopilotRs".to_string()
    }
}

/// Editor-Version header value, e.g. "QtCreator/16.0.0".
pub fn editor_version_header(cfg: &HttpConfig) -> String {
    let v = cfg.editor_version.trim();
    if v.contains('/') {
        v.to_string()
    } else if v.is_empty() {
        String::new()
    } else {
        let name: String = cfg
            .editor_name
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        if name.is_empty() {
            v.to_string()
        } else {
            format!("{}/{}", name, v)
        }
    }
}

/// Editor-Plugin-Version header value, e.g. "CopilotRs/16.0.0".
pub fn editor_plugin_header(cfg: &HttpConfig) -> String {
    let v = cfg.plugin_version.trim();
    if v.contains('/') {
        v.to_string()
    } else if v.is_empty() {
        String::new()
    } else {
        format!("CopilotRs/{}", v)
    }
}

// aws-lc-sys fails to build on Windows, so ring is used there.
#[cfg_attr(windows, allow(deprecated))]
pub(crate) fn ensure_crypto_provider() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        #[cfg(windows)]
        let _ = rustls::crypto::ring::default_provider().install_default();
        #[cfg(not(windows))]
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    });
}

pub fn build_client(cfg: &HttpConfig) -> Result<reqwest::Client, String> {
    ensure_crypto_provider();
    let mut builder = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .user_agent(user_agent(cfg))
        .tls_danger_accept_invalid_certs(!cfg.proxy_reject_unauthorized);
    let proxy = cfg.proxy.trim();
    if !proxy.is_empty() {
        let p = reqwest::Proxy::all(proxy).map_err(|e| format!("invalid proxy: {}", e))?;
        builder = builder.proxy(p);
    }
    builder
        .build()
        .map_err(|e| format!("failed to build HTTP client: {}", e))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn base_urls_default() {
        let c = HttpConfig::default();
        assert_eq!(c.github_base_url(), "https://github.com");
        assert_eq!(c.api_base_url(), "https://api.github.com");
    }
    #[test]
    fn base_urls_ghe() {
        let c = HttpConfig {
            github_enterprise_url: "https://ghe.example/".into(),
            ..Default::default()
        };
        assert_eq!(c.github_base_url(), "https://ghe.example");
        assert_eq!(c.api_base_url(), "https://ghe.example/api/v3");
    }
    #[test]
    fn editor_headers() {
        let mut c = HttpConfig {
            editor_name: "Qt Creator".into(),
            editor_version: "16.0.0".into(),
            plugin_version: "16.0.0".into(),
            ..Default::default()
        };
        assert_eq!(editor_version_header(&c), "QtCreator/16.0.0");
        assert_eq!(editor_plugin_header(&c), "CopilotRs/16.0.0");
        c.editor_version = "Neovim/0.10.0".into();
        assert_eq!(editor_version_header(&c), "Neovim/0.10.0");
    }
    #[test]
    fn builds_client() {
        assert!(build_client(&HttpConfig::default()).is_ok());
        let mut c = HttpConfig {
            proxy: "http://127.0.0.1:3128".into(),
            proxy_reject_unauthorized: false,
            ..Default::default()
        };
        assert!(build_client(&c).is_ok());
        c.proxy = "://bad".into();
        assert!(build_client(&c).is_err());
    }
}
