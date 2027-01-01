use crate::http::HttpConfig;
use crate::token::SessionToken;
use serde::Deserialize;
use std::fmt;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio_util::sync::CancellationToken;

// GitHub Copilot OAuth device-flow client ID (as used by copilot.vim / VS Code).
// Verify before shipping live auth if GitHub rotates it.
pub const COPILOT_CLIENT_ID: &str = "Iv1.b507a08c87ecfe98";
const DEFAULT_API: &str = "https://api.githubcopilot.com";

#[derive(Debug, Clone)]
pub struct PendingDeviceAuth {
    pub device_code: String,
    pub user_code: String,
    pub verification_uri: String,
    pub interval: u64,
    pub expires_at_unix: i64,
}

#[derive(Debug)]
pub enum ExchangeError {
    Unauthorized(String),
    Forbidden(String),
    Other(String),
}
impl fmt::Display for ExchangeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unauthorized(m) => write!(f, "unauthorized: {}", m),
            Self::Forbidden(m) => write!(f, "forbidden: {}", m),
            Self::Other(m) => write!(f, "{}", m),
        }
    }
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[derive(Debug, Deserialize)]
struct DeviceCodeResponse {
    device_code: String,
    user_code: String,
    verification_uri: String,
    #[serde(default)]
    interval: Option<u64>,
    #[serde(default)]
    expires_in: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct AccessTokenResponse {
    #[serde(default)]
    access_token: Option<String>,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    error_description: Option<String>,
}

#[derive(Debug, Deserialize)]
struct UserResponse {
    #[serde(default)]
    login: String,
}

#[derive(Debug, Deserialize)]
struct CopilotTokenResponse {
    token: String,
    #[serde(default)]
    expires_at: i64,
    #[serde(default)]
    endpoints: Option<Endpoints>,
    #[serde(default)]
    copilotignore_enabled: Option<bool>,
    #[serde(default)]
    limited_user_quotas: Option<serde_json::Value>,
}
#[derive(Debug, Deserialize)]
struct Endpoints {
    #[serde(default)]
    api: Option<String>,
    #[serde(default)]
    proxy: Option<String>,
}

pub async fn initiate_device_flow(
    client: &reqwest::Client,
    base_url: &str,
) -> Result<PendingDeviceAuth, String> {
    let url = format!("{}/login/device/code", base_url.trim_end_matches('/'));
    let resp = client
        .post(&url)
        .header("Accept", "application/json")
        .form(&[("client_id", COPILOT_CLIENT_ID), ("scope", "read:user")])
        .send()
        .await
        .map_err(|e| format!("device code request failed: {}", e))?;
    if !resp.status().is_success() {
        return Err(format!(
            "device code request failed with HTTP {}",
            resp.status()
        ));
    }
    let body: DeviceCodeResponse = resp
        .json()
        .await
        .map_err(|e| format!("invalid device code response: {}", e))?;
    let interval = body.interval.unwrap_or(5).max(1);
    let expires_in = body.expires_in.unwrap_or(900) as i64;
    Ok(PendingDeviceAuth {
        device_code: body.device_code,
        user_code: body.user_code,
        verification_uri: body.verification_uri,
        interval,
        expires_at_unix: now_unix() + expires_in,
    })
}

pub async fn poll_device_flow(
    client: &reqwest::Client,
    base_url: &str,
    pending: &PendingDeviceAuth,
    cancel_token: &CancellationToken,
) -> Result<String, String> {
    let url = format!(
        "{}/login/oauth/access_token",
        base_url.trim_end_matches('/')
    );
    let mut interval = pending.interval.max(1);
    loop {
        if cancel_token.is_cancelled() {
            return Err("cancelled".to_string());
        }
        if now_unix() > pending.expires_at_unix {
            return Err("device code expired".to_string());
        }
        tokio::select! {
            _ = cancel_token.cancelled() => return Err("cancelled".to_string()),
            _ = tokio::time::sleep(Duration::from_secs(interval)) => {}
        }
        let resp = client
            .post(&url)
            .header("Accept", "application/json")
            .form(&[
                ("client_id", COPILOT_CLIENT_ID),
                ("device_code", pending.device_code.as_str()),
                ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
            ])
            .send()
            .await
            .map_err(|e| format!("access token request failed: {}", e))?;
        let body: AccessTokenResponse = resp
            .json()
            .await
            .map_err(|e| format!("invalid access token response: {}", e))?;
        if let Some(token) = body.access_token {
            if !token.is_empty() {
                return Ok(token);
            }
        }
        match body.error.as_deref() {
            Some("authorization_pending") => continue,
            Some("slow_down") => {
                interval += 5;
                continue;
            }
            Some("expired_token") => return Err("device code expired".to_string()),
            Some("access_denied") => return Err("access denied".to_string()),
            Some(other) => {
                return Err(body
                    .error_description
                    .clone()
                    .unwrap_or_else(|| other.to_string()))
            }
            None => return Err("invalid access token response".to_string()),
        }
    }
}

pub async fn fetch_github_user(
    client: &reqwest::Client,
    api_base_url: &str,
    oauth_token: &str,
) -> Result<String, String> {
    let url = format!("{}/user", api_base_url.trim_end_matches('/'));
    let resp = client
        .get(&url)
        .header("Authorization", format!("token {}", oauth_token))
        .header("Accept", "application/json")
        .send()
        .await
        .map_err(|e| format!("user request failed: {}", e))?;
    if !resp.status().is_success() {
        return Err(format!("user request failed with HTTP {}", resp.status()));
    }
    let body: UserResponse = resp
        .json()
        .await
        .map_err(|e| format!("invalid user response: {}", e))?;
    Ok(body.login)
}

pub async fn exchange_copilot_token(
    client: &reqwest::Client,
    cfg: &HttpConfig,
    oauth_token: &str,
) -> Result<SessionToken, ExchangeError> {
    let api = cfg.api_base_url();
    let url = format!("{}/copilot_internal/v2/token", api.trim_end_matches('/'));
    let mut req = client
        .get(&url)
        .header("Authorization", format!("token {}", oauth_token))
        .header("Accept", "application/json");
    let ev = crate::http::editor_version_header(cfg);
    if !ev.is_empty() {
        req = req.header("Editor-Version", ev);
    }
    let ep = crate::http::editor_plugin_header(cfg);
    if !ep.is_empty() {
        req = req.header("Editor-Plugin-Version", ep);
    }
    let resp = req
        .send()
        .await
        .map_err(|e| ExchangeError::Other(format!("token exchange failed: {}", e)))?;
    let status = resp.status().as_u16();
    if !(200..300).contains(&status) {
        let body = resp.text().await.unwrap_or_default();
        let detail = format!(
            "HTTP {}: {}",
            status,
            body.chars().take(300).collect::<String>()
        );
        return Err(match status {
            401 => ExchangeError::Unauthorized(detail),
            403 => ExchangeError::Forbidden(detail),
            _ => ExchangeError::Other(format!("token exchange failed with {}", detail)),
        });
    }
    let body: CopilotTokenResponse = resp
        .json()
        .await
        .map_err(|e| ExchangeError::Other(format!("invalid token response: {}", e)))?;
    let (api_endpoint, proxy_endpoint) = body.endpoints.map_or((None, None), |e| (e.api, e.proxy));
    Ok(SessionToken {
        token: body.token,
        expires_at_unix: body.expires_at,
        api_endpoint: api_endpoint.unwrap_or_else(|| DEFAULT_API.to_string()),
        proxy_endpoint: proxy_endpoint.unwrap_or_default(),
        copilotignore_enabled: body.copilotignore_enabled.unwrap_or(false),
        limited_quota: body.limited_user_quotas.is_some(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    async fn mock_server(responses: Vec<Vec<u8>>) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            for resp in responses {
                if let Ok((mut sock, _)) = listener.accept().await {
                    let mut buf = vec![0u8; 8192];
                    let _ = sock.read(&mut buf).await;
                    let _ = sock.write_all(&resp).await;
                    let _ = sock.shutdown().await;
                }
            }
        });
        format!("http://{}", addr)
    }
    fn http_json(status: &str, body: &str) -> Vec<u8> {
        format!(
            "HTTP/1.1 {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            status,
            body.len(),
            body
        )
        .into_bytes()
    }

    #[tokio::test]
    async fn initiate_parses_response() {
        let base = mock_server(vec![http_json(
            "200 OK",
            r#"{"device_code":"dev1","user_code":"ABCD-1234","verification_uri":"https://github.com/login/device","interval":5,"expires_in":900}"#,
        )])
        .await;
        let client = crate::http::build_client(&crate::http::HttpConfig::default()).unwrap();
        let pending = initiate_device_flow(&client, &base).await.unwrap();
        assert_eq!(pending.user_code, "ABCD-1234");
        assert_eq!(pending.device_code, "dev1");
        assert_eq!(pending.interval, 5);
    }

    #[tokio::test]
    async fn exchange_maps_status_codes() {
        let base = mock_server(vec![
            http_json("401 Unauthorized", "{}"),
            http_json("403 Forbidden", "{}"),
            http_json("200 OK", r#"{"token":"sess","expires_at":9999999999,"endpoints":{"api":"https://proxy.example"}}"#),
        ])
        .await;
        let client = crate::http::build_client(&crate::http::HttpConfig::default()).unwrap();
        let cfg = HttpConfig {
            github_enterprise_url: base.clone(),
            ..Default::default()
        };
        // api_base will be <base>/api/v3 ; mock ignores path.
        match exchange_copilot_token(&client, &cfg, "oauth").await {
            Err(ExchangeError::Unauthorized(_)) => {}
            other => panic!("expected Unauthorized, got {:?}", other.map(|_| ())),
        }
        match exchange_copilot_token(&client, &cfg, "oauth").await {
            Err(ExchangeError::Forbidden(_)) => {}
            other => panic!("expected Forbidden, got {:?}", other.map(|_| ())),
        }
        let sess = exchange_copilot_token(&client, &cfg, "oauth")
            .await
            .unwrap();
        assert_eq!(sess.token, "sess");
        assert_eq!(sess.api_endpoint, "https://proxy.example");
        assert!(sess.is_valid(0));
        assert!(!sess.copilotignore_enabled && !sess.limited_quota);
    }

    #[tokio::test]
    async fn exchange_reads_account_flags_and_defaults() {
        let base = mock_server(vec![http_json(
            "200 OK",
            r#"{"token":"s","expires_at":1,"copilotignore_enabled":true,"limited_user_quotas":{"chat":1}}"#,
        )])
        .await;
        let client = crate::http::build_client(&crate::http::HttpConfig::default()).unwrap();
        let cfg = HttpConfig {
            github_enterprise_url: base,
            ..Default::default()
        };
        let sess = exchange_copilot_token(&client, &cfg, "oauth")
            .await
            .unwrap();
        assert_eq!(sess.api_endpoint, "https://api.githubcopilot.com");
        assert!(sess.proxy_endpoint.is_empty());
        assert!(sess.copilotignore_enabled && sess.limited_quota);
    }
}
