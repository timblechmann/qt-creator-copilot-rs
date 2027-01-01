use crate::http::{editor_plugin_header, editor_version_header, HttpConfig};
use crate::token::SessionToken;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::fmt;

const DEFAULT_PROXY: &str = "https://proxy.individual.githubcopilot.com";

#[derive(Debug)]
pub struct CompletionError(pub String);

impl fmt::Display for CompletionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Debug, Deserialize)]
struct Chunk {
    #[serde(default)]
    choices: Vec<ChunkChoice>,
}

#[derive(Debug, Deserialize)]
struct ChunkChoice {
    #[serde(default)]
    text: String,
    #[serde(default)]
    index: Option<usize>,
}

/// Parse a completions response body into one text per choice.
///
/// The proxy endpoint requires streaming: the body is SSE with `data: {...}`
/// lines whose choice text fragments are deltas to concatenate per choice
/// index, terminated by `data: [DONE]`. A plain JSON body is accepted as well.
pub fn parse_completions_body(body: &str) -> Vec<String> {
    let mut choices: BTreeMap<usize, String> = BTreeMap::new();
    let mut apply = |json: &str| {
        if let Ok(chunk) = serde_json::from_str::<Chunk>(json) {
            for (position, part) in chunk.choices.into_iter().enumerate() {
                let index = part.index.unwrap_or(position);
                choices.entry(index).or_default().push_str(&part.text);
            }
        }
    };
    let data: Vec<&str> = body
        .lines()
        .filter_map(|line| line.trim().strip_prefix("data:"))
        .map(str::trim)
        .collect();
    if data.is_empty() {
        apply(body);
    }
    data.into_iter()
        .take_while(|data| *data != "[DONE]")
        .for_each(&mut apply);
    choices.into_values().collect()
}

pub fn stops_for_language(language: &str) -> &'static [&'static str] {
    match language {
        "markdown" => &["\n\n\n"],
        "python" => &["\ndef ", "\nclass ", "\nif ", "\n\n#"],
        _ => &["\n\n\n", "\n```"],
    }
}

/// Indentation of the first non-blank line after the cursor's line.
pub fn next_indent(suffix: &str) -> usize {
    suffix
        .split('\n')
        .skip(1)
        .find(|line| !line.trim().is_empty())
        .map_or(0, |line| {
            line.chars().take_while(|c| c.is_whitespace()).count()
        })
}

pub struct CompletionRequest<'a> {
    pub model: &'a str,
    pub prompt: &'a str,
    pub suffix: &'a str,
    pub language: &'a str,
    pub explicit: bool,
}

impl CompletionRequest<'_> {
    pub fn choices(&self) -> usize {
        choices_for(self.explicit)
    }

    pub fn payload(&self) -> serde_json::Value {
        let language = if self.language.is_empty() {
            "unknown"
        } else {
            self.language
        };
        serde_json::json!({
            "prompt": self.prompt,
            "suffix": self.suffix,
            "max_tokens": 500,
            "temperature": if self.explicit { 0.2 } else { 0.0 },
            "top_p": 1.0,
            "n": self.choices(),
            "stop": stops_for_language(language),
            "stream": true,
            "extra": {
                "language": language,
                "next_indent": next_indent(self.suffix),
                "trim_by_indentation": true,
            }
        })
    }
}

pub fn choices_for(explicit: bool) -> usize {
    if explicit {
        3
    } else {
        1
    }
}

pub fn completions_url(session: &SessionToken, model: &str) -> String {
    // The legacy completions endpoint lives on the proxy host from the token
    // exchange response; endpoints.api does not serve it.
    let proxy = session.proxy_endpoint.trim().trim_end_matches('/');
    let base = if proxy.is_empty() {
        DEFAULT_PROXY
    } else {
        proxy
    };
    format!("{}/v1/engines/{}/completions", base, model)
}

/// Dropping the returned future aborts the HTTP request.
pub async fn request_completions(
    client: &reqwest::Client,
    cfg: &HttpConfig,
    session: &SessionToken,
    request: &CompletionRequest<'_>,
) -> Result<Vec<String>, CompletionError> {
    let mut req = client
        .post(completions_url(session, request.model))
        .header("Authorization", format!("Bearer {}", session.token))
        .header("Content-Type", "application/json")
        .header("Copilot-Integration-Id", "vscode-chat")
        .json(&request.payload());
    let ev = editor_version_header(cfg);
    if !ev.is_empty() {
        req = req.header("Editor-Version", ev);
    }
    let ep = editor_plugin_header(cfg);
    if !ep.is_empty() {
        req = req.header("Editor-Plugin-Version", ep);
    }

    let response = req
        .send()
        .await
        .map_err(|e| CompletionError(format!("completions request failed: {}", e)))?;
    let status = response.status();
    if !status.is_success() {
        let body = response.text().await.unwrap_or_default();
        return Err(CompletionError(format!(
            "completions request failed with HTTP {}: {}",
            status,
            body.chars().take(300).collect::<String>()
        )));
    }

    let body = response
        .text()
        .await
        .map_err(|e| CompletionError(format!("failed to read completions response: {}", e)))?;
    Ok(parse_completions_body(&body))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::event;

    fn session(proxy: &str) -> SessionToken {
        SessionToken {
            proxy_endpoint: proxy.into(),
            ..SessionToken::for_test("t")
        }
    }

    #[test]
    fn url_uses_proxy_and_model() {
        assert_eq!(
            completions_url(&session(""), "m"),
            "https://proxy.individual.githubcopilot.com/v1/engines/m/completions"
        );
        assert_eq!(
            completions_url(&session("https://proxy.example/"), "m"),
            "https://proxy.example/v1/engines/m/completions"
        );
    }

    #[test]
    fn automatic_and_explicit_parameters() {
        let mut request = CompletionRequest {
            model: "m",
            prompt: "a",
            suffix: "",
            language: "python",
            explicit: false,
        };
        let payload = request.payload();
        assert_eq!(payload["n"], 1);
        assert_eq!(payload["temperature"], 0.0);
        assert_eq!(payload["stop"][0], "\ndef ");
        assert!(payload.get("prompt_tokens").is_none());
        request.explicit = true;
        request.language = "cpp";
        let payload = request.payload();
        assert_eq!(payload["n"], 3);
        assert_eq!(payload["temperature"], 0.2);
        assert_eq!(payload["stop"], serde_json::json!(["\n\n\n", "\n```"]));
        assert_eq!(stops_for_language("markdown"), ["\n\n\n"]);
    }

    #[test]
    fn next_indentation() {
        assert_eq!(next_indent(""), 0);
        assert_eq!(next_indent(") {\n\n        x();\n    }"), 8);
        assert_eq!(next_indent("rest\n}"), 0);
        assert_eq!(next_indent("\n\t\tfoo"), 2);
        assert_eq!(next_indent("    only the current line"), 0);
    }

    #[test]
    fn parses_deltas_and_plain_json() {
        let body = event(1, "return", false)
            + &event(0, "first", true)
            + &event(1, " a", true)
            + "data: [DONE]\n";
        assert_eq!(parse_completions_body(&body), ["first", "return a"]);
        let body = r#"{"choices":[{"text":"one"},{"text":"two"}]}"#;
        assert_eq!(parse_completions_body(body), ["one", "two"]);
    }
}
