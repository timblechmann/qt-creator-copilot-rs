use crate::http::{editor_plugin_header, editor_version_header, HttpConfig};
use crate::protocol::{CompletionItem, GetCompletionsParams, TextRange};
use crate::token::SessionToken;
use serde::Deserialize;
use std::collections::{BTreeMap, HashSet};
use tokio_util::sync::CancellationToken;

#[derive(Debug)]
pub enum CompletionError {
    Cancelled,
    Other(String),
}
impl std::fmt::Display for CompletionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cancelled => write!(f, "cancelled"),
            Self::Other(m) => write!(f, "{}", m),
        }
    }
}

#[derive(Debug, Deserialize)]
struct CompletionsApiResponse {
    #[serde(default)]
    choices: Vec<Choice>,
}
#[derive(Debug, Deserialize)]
struct Choice {
    #[serde(default)]
    text: String,
    #[serde(default)]
    index: usize,
}

/// Parse a completions response body into one text per choice.
///
/// The proxy endpoint requires streaming: the body is SSE with `data: {...}`
/// lines whose choice text fragments are deltas to concatenate per choice
/// index, terminated by `data: [DONE]`. A plain JSON body (single chunk) is
/// handled by the same accumulation.
pub fn parse_completions_body(body: &str) -> Vec<String> {
    let mut by_index: BTreeMap<usize, String> = BTreeMap::new();
    let mut saw_data = false;
    for line in body.lines() {
        let line = line.trim();
        let Some(data) = line.strip_prefix("data:") else {
            continue;
        };
        saw_data = true;
        let data = data.trim();
        if data == "[DONE]" {
            break;
        }
        let Ok(resp) = serde_json::from_str::<CompletionsApiResponse>(data) else {
            continue;
        };
        for choice in resp.choices {
            by_index
                .entry(choice.index)
                .or_default()
                .push_str(&choice.text);
        }
    }
    if !saw_data {
        if let Ok(resp) = serde_json::from_str::<CompletionsApiResponse>(body) {
            for (i, choice) in resp.choices.into_iter().enumerate() {
                let idx = if body.matches("\"index\"").count() > 1 {
                    choice.index
                } else {
                    i
                };
                by_index.insert(idx, choice.text);
            }
        }
    }
    by_index.into_values().collect()
}

/// Map raw choice texts to CompletionItems, deduplicating by trimmed text.
pub fn map_choices(texts: Vec<String>, params: &GetCompletionsParams) -> Vec<CompletionItem> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for text in texts {
        if !seen.insert(text.trim().to_string()) {
            continue;
        }
        out.push(CompletionItem {
            text: text.clone(),
            display_text: text,
            uuid: uuid::Uuid::new_v4().to_string(),
            position: params.position,
            range: TextRange {
                start: params.position,
                end: params.position,
            },
        });
    }
    out
}

pub fn completions_url(session: &SessionToken) -> String {
    // The legacy completions endpoint lives on the proxy host from the token
    // exchange response (e.g. https://proxy.business.githubcopilot.com);
    // endpoints.api only serves chat completions.
    let base = if !session.proxy_endpoint.trim().is_empty() {
        session.proxy_endpoint.trim_end_matches('/').to_string()
    } else if !session.api_endpoint.trim().is_empty() {
        session.api_endpoint.trim_end_matches('/').to_string()
    } else {
        "https://proxy.individual.githubcopilot.com".to_string()
    };
    format!("{}/v1/engines/copilot-codex/completions", base)
}

pub async fn request_completions(
    client: &reqwest::Client,
    cfg: &HttpConfig,
    session: &SessionToken,
    params: &GetCompletionsParams,
    prefix: &str,
    suffix: &str,
    cancel_token: &CancellationToken,
) -> Result<Vec<CompletionItem>, CompletionError> {
    let language = if params.language_id.is_empty() {
        "unknown".to_string()
    } else {
        params.language_id.clone()
    };
    let payload = serde_json::json!({
        "prompt": prefix,
        "suffix": suffix,
        "max_tokens": 500,
        "temperature": 0.0,
        "top_p": 1.0,
        "n": 3,
        "stop": ["\n\n\n"],
        "stream": true,
        "extra": {
            "language": language,
            "next_indent": 0,
            "trim_by_indentation": true,
        }
    });
    let url = completions_url(session);
    let mut req = client
        .post(&url)
        .header("Authorization", format!("Bearer {}", session.token))
        .header("Content-Type", "application/json")
        .header("Copilot-Integration-Id", "vscode-chat")
        .json(&payload);
    let ev = editor_version_header(cfg);
    if !ev.is_empty() {
        req = req.header("Editor-Version", ev);
    }
    let ep = editor_plugin_header(cfg);
    if !ep.is_empty() {
        req = req.header("Editor-Plugin-Version", ep);
    }

    let fut = async {
        let resp = req
            .send()
            .await
            .map_err(|e| CompletionError::Other(format!("completions request failed: {}", e)))?;
        let status = resp.status();
        let body_text = resp.text().await.map_err(|e| {
            CompletionError::Other(format!("failed to read completions response: {}", e))
        })?;
        if !status.is_success() {
            return Err(CompletionError::Other(format!(
                "completions request failed with HTTP {}: {}",
                status,
                body_text.chars().take(300).collect::<String>()
            )));
        }
        Ok::<Vec<CompletionItem>, CompletionError>(map_choices(
            parse_completions_body(&body_text),
            params,
        ))
    };
    tokio::select! {
        _ = cancel_token.cancelled() => Err(CompletionError::Cancelled),
        r = fut => r,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::TextPos;

    fn params() -> GetCompletionsParams {
        GetCompletionsParams {
            uri: "file:///a.cpp".into(),
            version: 1,
            position: TextPos {
                line: 0,
                character: 4,
            },
            language_id: "cpp".into(),
            _tab_size: 4,
            _insert_spaces: true,
            text: String::new(),
        }
    }
    #[test]
    fn dedup_and_map() {
        let items = map_choices(
            vec![" foo ".into(), "foo".into(), " bar".into(), " foo ".into()],
            &params(),
        );
        assert_eq!(items.len(), 2);
        assert_eq!(
            items[0].position,
            TextPos {
                line: 0,
                character: 4
            }
        );
        assert_eq!(items[0].range.start, items[0].range.end);
        assert!(!items[0].uuid.is_empty());
        assert_ne!(items[0].uuid, items[1].uuid);
    }
    #[test]
    fn url_fallback_and_suffix() {
        let s = SessionToken {
            token: "t".into(),
            expires_at_unix: 0,
            api_endpoint: String::new(),
            proxy_endpoint: String::new(),
        };
        assert_eq!(
            completions_url(&s),
            "https://proxy.individual.githubcopilot.com/v1/engines/copilot-codex/completions"
        );
        let s2 = SessionToken {
            token: "t".into(),
            expires_at_unix: 0,
            api_endpoint: "https://api.example".into(),
            proxy_endpoint: "https://proxy.example/".into(),
        };
        assert_eq!(
            completions_url(&s2),
            "https://proxy.example/v1/engines/copilot-codex/completions"
        );
    }
    #[test]
    fn parse_sse_deltas() {
        let body = "data: {\"choices\":[{\"index\":0,\"finish_reason\":null}]}\n\ndata: {\"choices\":[{\"text\":\"return\",\"index\":1,\"finish_reason\":null}]}\n\ndata: {\"choices\":[{\"text\":\" a\",\"index\":1,\"finish_reason\":null}]}\n\ndata: {\"choices\":[{\"text\":\"return a;\",\"index\":0,\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n";
        assert_eq!(
            parse_completions_body(body),
            vec!["return a;".to_string(), "return a".to_string()]
        );
    }
    #[test]
    fn parse_plain_json() {
        let body = r#"{"choices":[{"text":"one"},{"text":"two"}]}"#;
        assert_eq!(
            parse_completions_body(body),
            vec!["one".to_string(), "two".to_string()]
        );
    }
}
