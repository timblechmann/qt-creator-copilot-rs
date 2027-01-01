use crate::http::{editor_plugin_header, editor_version_header, HttpConfig};
use crate::token::SessionToken;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;

const DEFAULT_PROXY: &str = "https://proxy.individual.githubcopilot.com";
const MAX_LINE_BYTES: usize = 1 << 20;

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
    /// Set instead of `text` by chat completions.
    #[serde(default)]
    delta: Option<Delta>,
    #[serde(default)]
    index: Option<usize>,
    #[serde(default)]
    finish_reason: Option<String>,
}

#[derive(Debug, Deserialize)]
struct Delta {
    #[serde(default)]
    content: Option<String>,
}

#[derive(Debug, Default)]
struct Choice {
    text: String,
    finished: bool,
    reason: Option<String>,
}

/// Incremental parser for a streamed completions response. Bytes may be fed in
/// arbitrary pieces: only complete lines are decoded.
#[derive(Debug, Default)]
pub struct StreamParser {
    expected: usize,
    pending: Vec<u8>,
    raw: Vec<u8>,
    saw_data: bool,
    done: bool,
    choices: BTreeMap<usize, Choice>,
    newly_finished: Vec<usize>,
}

impl StreamParser {
    pub fn new(expected: usize) -> Self {
        Self {
            expected,
            ..Default::default()
        }
    }

    pub fn feed(&mut self, bytes: &[u8]) {
        if !self.saw_data && self.raw.len() < MAX_LINE_BYTES {
            self.raw.extend_from_slice(bytes);
        }
        self.pending.extend_from_slice(bytes);
        let mut start = 0;
        while let Some(len) = self.pending[start..].iter().position(|&b| b == b'\n') {
            let line = String::from_utf8_lossy(&self.pending[start..start + len]).into_owned();
            self.line(&line);
            start += len + 1;
        }
        self.pending.drain(..start);
    }

    fn line(&mut self, line: &str) {
        if self.done {
            return;
        }
        let Some(data) = line.trim().strip_prefix("data:") else {
            return;
        };
        self.saw_data = true;
        let data = data.trim();
        if data == "[DONE]" {
            self.done = true;
        } else if let Ok(chunk) = serde_json::from_str::<Chunk>(data) {
            self.apply(chunk);
        }
    }

    fn apply(&mut self, chunk: Chunk) {
        for (position, part) in chunk.choices.into_iter().enumerate() {
            let index = part.index.unwrap_or(position);
            let choice = self.choices.entry(index).or_default();
            if choice.finished {
                continue;
            }
            choice.text.push_str(&part.text);
            if let Some(content) = part.delta.and_then(|d| d.content) {
                choice.text.push_str(&content);
            }
            if part.finish_reason.is_some() {
                choice.finished = true;
                choice.reason = part.finish_reason;
                self.newly_finished.push(index);
            }
        }
    }

    /// Handles a trailing line without newline, and a plain JSON body.
    pub fn finish(&mut self) {
        if !self.pending.is_empty() {
            let line = String::from_utf8_lossy(&std::mem::take(&mut self.pending)).into_owned();
            self.line(&line);
        }
        if !self.saw_data {
            if let Ok(chunk) = serde_json::from_slice::<Chunk>(&self.raw) {
                self.apply(chunk);
                self.done = true;
            }
        }
    }

    /// True once nothing more of interest can arrive.
    pub fn is_complete(&self) -> bool {
        self.done
            || (self.choices.len() >= self.expected && self.choices.values().all(|c| c.finished))
    }

    /// The text of the first choice, unless it is cut short.
    pub fn stopped(mut self) -> Option<String> {
        let choice = self.choices.remove(&0)?;
        (choice.reason.as_deref() == Some("stop")).then_some(choice.text)
    }

    pub fn len(&self) -> usize {
        self.choices.values().map(|c| c.text.len()).sum()
    }

    pub fn take_finished(&mut self) -> Vec<(usize, String)> {
        std::mem::take(&mut self.newly_finished)
            .into_iter()
            .map(|index| (index, self.choices[&index].text.clone()))
            .collect()
    }

    pub fn into_choices(self) -> Vec<(usize, String)> {
        self.choices
            .into_iter()
            .map(|(index, choice)| (index, choice.text))
            .collect()
    }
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
    pub context: &'a [String],
    pub explicit: bool,
    pub speculative: bool,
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
        let mut payload = serde_json::json!({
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
        });
        if !self.context.is_empty() {
            payload["extra"]["context"] = serde_json::json!(self.context);
        }
        payload
    }
}

pub fn choices_for(explicit: bool) -> usize {
    if explicit {
        3
    } else {
        1
    }
}

/// The proxy host from the token exchange response.
pub fn proxy_base(session: &SessionToken) -> &str {
    let proxy = session.proxy_endpoint.trim().trim_end_matches('/');
    if proxy.is_empty() {
        DEFAULT_PROXY
    } else {
        proxy
    }
}

pub fn completions_url(session: &SessionToken, model: &str) -> String {
    // endpoints.api does not serve the legacy completions endpoint.
    format!("{}/v1/engines/{}/completions", proxy_base(session), model)
}

pub struct Streamed {
    pub choices: Vec<(usize, String)>,
    /// False if the response broke off, so the texts may be truncated.
    pub complete: bool,
}

/// Sends a completion request and reads the response as it arrives. Dropping
/// the returned future aborts the HTTP request.
pub async fn request_completions(
    client: &reqwest::Client,
    cfg: &HttpConfig,
    session: &SessionToken,
    request: &CompletionRequest<'_>,
    mut on_choice: impl FnMut(usize, &str),
) -> Result<Streamed, CompletionError> {
    let mut req = client
        .post(completions_url(session, request.model))
        .header("Authorization", format!("Bearer {}", session.token))
        .header("Content-Type", "application/json")
        .header("Copilot-Integration-Id", "vscode-chat")
        .json(&request.payload());
    if request.speculative {
        req = req
            .header("X-Copilot-Async", "true")
            .header("X-Copilot-Speculative", "true");
    }
    let ev = editor_version_header(cfg);
    if !ev.is_empty() {
        req = req.header("Editor-Version", ev);
    }
    let ep = editor_plugin_header(cfg);
    if !ep.is_empty() {
        req = req.header("Editor-Plugin-Version", ep);
    }

    let mut response = req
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

    let mut parser = StreamParser::new(request.choices());
    while !parser.is_complete() {
        match response.chunk().await {
            Ok(Some(bytes)) => parser.feed(&bytes),
            Ok(None) => {
                parser.finish();
                break;
            }
            Err(e) => {
                return Err(CompletionError(format!(
                    "failed to read completions response: {}",
                    e
                )))
            }
        }
        for (index, text) in parser.take_finished() {
            if !parser.is_complete() {
                on_choice(index, &text);
            }
        }
    }
    let complete = parser.is_complete();
    if complete {
        // Read the rest in the background so that the connection can be reused.
        tokio::spawn(async move {
            let drain = async { while let Ok(Some(_)) = response.chunk().await {} };
            let _ = tokio::time::timeout(Duration::from_secs(5), drain).await;
        });
    }
    Ok(Streamed {
        choices: parser.into_choices(),
        complete,
    })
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
            context: &[],
            explicit: false,
            speculative: false,
        };
        let payload = request.payload();
        assert_eq!(payload["n"], 1);
        assert_eq!(payload["temperature"], 0.0);
        assert_eq!(payload["stop"][0], "\ndef ");
        assert!(payload["extra"].get("context").is_none());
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

    fn body() -> Vec<u8> {
        let mut body = event(1, "gr\u{fc}n ", false);
        body += &event(0, "\u{1F600}x", true);
        body += &event(1, "\u{2713}", true);
        body.into_bytes()
    }

    #[test]
    fn parses_any_split() {
        let body = body();
        for split in 0..=body.len() {
            let mut parser = StreamParser::new(2);
            parser.feed(&body[..split]);
            parser.feed(&body[split..]);
            assert!(parser.is_complete(), "split at {split}");
            assert_eq!(
                parser.into_choices(),
                vec![
                    (0, "\u{1F600}x".to_string()),
                    (1, "gr\u{fc}n \u{2713}".to_string())
                ]
            );
        }
        let mut parser = StreamParser::new(2);
        for byte in &body {
            parser.feed(std::slice::from_ref(byte));
        }
        assert_eq!(parser.take_finished().len(), 2);
    }

    #[test]
    fn completeness() {
        let mut parser = StreamParser::new(3);
        parser.feed(event(0, "a", true).as_bytes());
        assert!(!parser.is_complete());
        parser.feed(b"data: [DONE]\n");
        assert!(parser.is_complete());
    }

    #[test]
    fn plain_json() {
        let mut parser = StreamParser::new(2);
        parser.feed(br#"{"choices":[{"text":"one"},{"text":"two"}]}"#);
        parser.finish();
        assert_eq!(
            parser.into_choices(),
            vec![(0, "one".to_string()), (1, "two".to_string())]
        );
    }
}
