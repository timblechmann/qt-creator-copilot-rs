//! Next edit suggestions: predicts the change which follows the user's edits.

use super::{display_path, file_name, is_code, AppState};
use crate::completion::{self, StreamParser};
use crate::documents;
use crate::edits::Edit;
use crate::exclusion::{FileRef, Verdict};
use crate::http::{editor_plugin_header, editor_version_header, HttpConfig};
use crate::models::{Listed, ModelCatalog};
use crate::nes_prompt::{self as prompt, RecentFile};
use crate::nes_response::{self as response, LineEdit};
use crate::protocol::{GetNextEditParams, NextEdit};
use crate::token::SessionToken;
use rustc_hash::FxHasher;
use serde::Deserialize;
use serde_json::json;
use std::collections::{HashMap, VecDeque};
use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tokio_util::sync::CancellationToken;

const ANSWERS: usize = 8;
const DISMISSED: usize = 8;
const RECENT_FILES: usize = 5;
const MAX_REPLY_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone)]
pub struct Model {
    name: String,
}

impl Listed for Model {
    const WHAT: &'static str = "next edit models";

    fn id(&self) -> &str {
        &self.name
    }

    /// Only those whose prompt format can be produced.
    async fn fetch(
        client: &reqwest::Client,
        cfg: &HttpConfig,
        session: &SessionToken,
    ) -> Result<Vec<Self>, String> {
        #[derive(Deserialize)]
        struct Models {
            models: Vec<Data>,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Data {
            #[serde(default)]
            service_type: String,
            #[serde(default)]
            name: String,
            #[serde(default)]
            capabilities: Capabilities,
        }
        #[derive(Default, Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Capabilities {
            #[serde(default)]
            prompt_strategy: String,
        }

        let url = format!("{}/models", completion::proxy_base(session));
        let response = with_editor_headers(client.get(url), cfg, session)
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if !response.status().is_success() {
            return Err(format!("HTTP {}", response.status()));
        }
        let body: Models = response.json().await.map_err(|e| e.to_string())?;
        Ok(body
            .models
            .into_iter()
            .filter(|m| {
                m.service_type == "NESChat" && m.capabilities.prompt_strategy == prompt::STRATEGY
            })
            .map(|m| Model { name: m.name })
            .collect())
    }
}

fn with_editor_headers(
    mut request: reqwest::RequestBuilder,
    cfg: &HttpConfig,
    session: &SessionToken,
) -> reqwest::RequestBuilder {
    request = request
        .header("Authorization", format!("Bearer {}", session.token))
        .header("Copilot-Integration-Id", "vscode-chat");
    for (name, value) in [
        ("Editor-Version", editor_version_header(cfg)),
        ("Editor-Plugin-Version", editor_plugin_header(cfg)),
    ] {
        if !value.is_empty() {
            request = request.header(name, value);
        }
    }
    request
}

/// Streams the model's reply. None if it is cut short. Dropping the future
/// aborts the HTTP request.
async fn request_reply(
    client: &reqwest::Client,
    cfg: &HttpConfig,
    session: &SessionToken,
    model: &str,
    user_prompt: &str,
    predicted: &str,
) -> Result<Option<String>, String> {
    let mut payload = json!({
        "model": model,
        "messages": [
            {"role": "system", "content": prompt::SYSTEM_PROMPT},
            {"role": "user", "content": user_prompt},
        ],
        "temperature": 0,
        "stream": true,
    });
    // An empty prediction is rejected.
    if predicted.is_empty() {
        payload["max_tokens"] = json!(4096);
    } else {
        payload["prediction"] = json!({"type": "content", "content": predicted});
    }
    let id = uuid::Uuid::new_v4().to_string();
    let url = format!("{}/chat/completions", completion::proxy_base(session));
    let mut response = with_editor_headers(client.post(url), cfg, session)
        .header("X-Request-Id", &id)
        .header("X-Agent-Task-Id", &id)
        .header("OpenAI-Intent", "conversation-other")
        .header("X-Interaction-Type", "conversation-other")
        .header("X-GitHub-Api-Version", "2026-01-09")
        .json(&payload)
        .send()
        .await
        .map_err(|e| format!("next edit request failed: {e}"))?;
    let status = response.status();
    if !status.is_success() {
        return Err(format!("next edit request failed with HTTP {status}"));
    }
    let mut parser = StreamParser::new(1);
    while !parser.is_complete() {
        match response.chunk().await {
            Ok(Some(bytes)) => parser.feed(&bytes),
            Ok(None) => {
                parser.finish();
                break;
            }
            Err(e) => return Err(format!("failed to read next edit response: {e}")),
        }
        if parser.len() > MAX_REPLY_BYTES {
            return Ok(None);
        }
    }
    Ok(parser.stopped())
}

/// What makes a request the same as an earlier one.
#[derive(Clone, PartialEq, Eq)]
struct Key {
    uri: String,
    text_len: usize,
    text_hash: u64,
    window: Range<usize>,
}

struct Answer {
    key: Key,
    id: String,
    /// The lines the edit replaces.
    old: Vec<String>,
    edit: Option<LineEdit>,
}

struct Dismissed {
    uri: String,
    old: Vec<String>,
    new: Vec<String>,
}

#[derive(Default)]
struct Memory {
    answers: VecDeque<Answer>,
    dismissed: VecDeque<Dismissed>,
    /// The latest request of each document.
    latest: HashMap<String, CancellationToken>,
}

#[derive(Default)]
pub struct NextEdits {
    models: ModelCatalog<Model>,
    memory: Mutex<Memory>,
    no_model_logged: AtomicBool,
    quota_logged: AtomicBool,
}

impl NextEdits {
    /// Cancels the request which `cancel`'s one replaces.
    pub fn supersede(&self, uri: &str, cancel: CancellationToken) {
        let previous = self
            .memory
            .lock()
            .unwrap()
            .latest
            .insert(uri.to_string(), cancel);
        if let Some(previous) = previous {
            previous.cancel();
        }
    }

    pub fn dismiss(&self, id: &str) {
        let mut memory = self.memory.lock().unwrap();
        let Some(answer) = memory.answers.iter_mut().find(|a| a.id == id) else {
            return;
        };
        let Some(edit) = answer.edit.take() else {
            return;
        };
        let dismissed = Dismissed {
            uri: answer.key.uri.clone(),
            old: std::mem::take(&mut answer.old),
            new: edit.lines,
        };
        if memory.dismissed.len() >= DISMISSED {
            memory.dismissed.pop_front();
        }
        memory.dismissed.push_back(dismissed);
    }

    pub fn close(&self, uri: &str) {
        let mut memory = self.memory.lock().unwrap();
        memory.answers.retain(|a| a.key.uri != uri);
        memory.dismissed.retain(|d| d.uri != uri);
        memory.latest.remove(uri);
    }

    pub fn clear(&self) {
        self.models.clear();
        let mut memory = self.memory.lock().unwrap();
        memory.answers.clear();
        memory.dismissed.clear();
        self.no_model_logged.store(false, Ordering::Relaxed);
        self.quota_logged.store(false, Ordering::Relaxed);
    }

    fn is_dismissed(&self, uri: &str, document: &[&str], edit: &LineEdit) -> bool {
        self.memory
            .lock()
            .unwrap()
            .dismissed
            .iter()
            .any(|d| d.uri == uri && d.new == edit.lines && d.old == document[edit.start..edit.end])
    }
}

/// Another open document with recent edits.
struct Other {
    uri: String,
    path: String,
    text: Arc<str>,
}

impl AppState {
    fn debug_once(&self, logged: &AtomicBool, message: &str) {
        if !logged.swap(true, Ordering::Relaxed) {
            self.log("debug", message);
        }
    }

    /// The recent edits and the other files they were made to, as far as these
    /// may be sent.
    async fn edit_context(&self, session: &SessionToken, uri: &str) -> (Vec<Edit>, Vec<Other>) {
        let use_open_files = self.preferences.lock().unwrap().use_open_file_context;
        // Only take snapshots while the documents are locked.
        let mut edits = Vec::new();
        let mut others: Vec<Other> = Vec::new();
        {
            let documents = self.documents.lock().await;
            for edit in documents.edits.newest() {
                if edit.uri != uri {
                    if !use_open_files || prompt::is_sensitive(&edit.uri) {
                        continue;
                    }
                    let Some(doc) = documents.get(&edit.uri) else {
                        continue;
                    };
                    if !is_code(&doc.language_id) {
                        continue;
                    }
                    if !others.iter().any(|o| o.uri == edit.uri) {
                        others.push(Other {
                            uri: edit.uri.clone(),
                            path: display_path(&doc.relative_path, &edit.uri),
                            text: doc.text.clone(),
                        });
                    }
                }
                edits.push(edit.clone());
            }
        }
        let files: Vec<FileRef> = others
            .iter()
            .map(|o| FileRef {
                uri: o.uri.clone(),
                content: o.text.clone(),
            })
            .collect();
        let mut verdicts = self.verdicts(session, &files).await.into_iter();
        others.retain(|_| verdicts.next() == Some(Verdict::Allowed));
        edits.retain(|e| e.uri == uri || others.iter().any(|o| o.uri == e.uri));
        (edits, others)
    }

    pub(super) async fn next_edit(&self, p: GetNextEditParams) -> Result<Option<NextEdit>, String> {
        let (text, path) = {
            let documents = self.documents.lock().await;
            match documents.get(&p.uri) {
                Some(doc) if doc.version == p.version => {
                    (doc.text.clone(), display_path(&doc.relative_path, &p.uri))
                }
                _ => return Ok(None),
            }
        };
        let Some(offset) =
            documents::utf16_pos_to_byte_offset(&text, p.position.line, p.position.character)
        else {
            return Ok(None);
        };
        let session = self.ensure_session().await?;
        let state = &self.next_edits;
        // A quota is better spent on what the user sees being requested.
        if session.limited_quota {
            self.debug_once(
                &state.quota_logged,
                "no next edit suggestions on a plan with a limited quota",
            );
            return Ok(None);
        }
        if !self.may_send(&session, &p.uri, &path, &text).await {
            return Ok(None);
        }
        let (client, cfg) = self.connection().await;
        let models = state
            .models
            .list(&client, &cfg, &session, &self.logger())
            .await;
        let Some(model) = models.first() else {
            self.debug_once(
                &state.no_model_logged,
                &format!(
                    "no next edit suggestions: no model for {} offered",
                    prompt::STRATEGY
                ),
            );
            return Ok(None);
        };

        let lines: Vec<&str> = text.split('\n').map(|l| l.trim_end_matches('\r')).collect();
        let cursor_line = p.position.line as usize;
        let window = prompt::edit_window(lines.len(), cursor_line);
        let mut hasher = FxHasher::default();
        text.hash(&mut hasher);
        let key = Key {
            uri: p.uri.clone(),
            text_len: text.len(),
            text_hash: hasher.finish(),
            window: window.clone(),
        };

        let cached = state
            .memory
            .lock()
            .unwrap()
            .answers
            .iter()
            .find(|a| a.key == key)
            .map(|a| (a.id.clone(), a.edit.clone()));
        if let Some((id, edit)) = cached {
            let documents = self.documents.lock().await;
            let last = documents.edits.newest().find(|e| e.uri == p.uri);
            let edit = edit.filter(|edit| {
                !last
                    .and_then(Edit::lines)
                    .is_some_and(|last| response::reverts(&lines, last, edit))
            });
            return Ok(edit.map(|edit| next_edit(id, &edit)));
        }

        let (edits, others) = self.edit_context(&session, &p.uri).await;
        let path_of = |uri: &str| {
            others
                .iter()
                .find(|o| o.uri == uri)
                .map_or(path.as_str(), |o| o.path.as_str())
        };
        let history = edits
            .iter()
            .filter_map(|e| Some((path_of(&e.uri), e.hunk()?)))
            .collect();
        let recent = others
            .iter()
            .take(RECENT_FILES)
            .filter_map(|other| {
                let latest = edits.iter().find(|e| e.uri == other.uri)?;
                Some(RecentFile {
                    path: &other.path,
                    lines: other.text.split('\n').collect(),
                    edited: latest.range(),
                })
            })
            .collect();
        let line_start = text[..offset].rfind('\n').map_or(0, |i| i + 1);
        let input = prompt::Input {
            path: &path,
            lines: &lines,
            cursor_line,
            cursor: offset - line_start,
            recent,
            history,
        };
        let Some(user_prompt) = prompt::user_prompt(&input) else {
            return Ok(None);
        };
        drop(input);

        let predicted = lines[window.clone()].join("\n");
        let reply = request_reply(
            &client,
            &cfg,
            &session,
            model.id(),
            &user_prompt,
            &predicted,
        )
        .await?;
        let Some(reply) = reply else {
            self.log(
                "debug",
                &format!("truncated next edit for {}", file_name(&p.uri)),
            );
            return Ok(None);
        };
        let last = edits.iter().find(|e| e.uri == p.uri).and_then(Edit::lines);
        let edit = response::parse(&lines, window, &reply, |edit| {
            !last.is_some_and(|last| response::reverts(&lines, last, edit))
                && !state.is_dismissed(&p.uri, &lines, edit)
        });

        let id = uuid::Uuid::new_v4().to_string();
        let result = edit.as_ref().map(|edit| next_edit(id.clone(), edit));
        let old = edit.as_ref().map_or_else(Vec::new, |e| {
            lines[e.start..e.end]
                .iter()
                .map(|l| l.to_string())
                .collect()
        });
        let mut memory = state.memory.lock().unwrap();
        if memory.answers.len() >= ANSWERS {
            memory.answers.pop_front();
        }
        memory.answers.push_back(Answer { key, id, old, edit });
        Ok(result)
    }
}

fn next_edit(id: String, edit: &LineEdit) -> NextEdit {
    NextEdit {
        id,
        start_line: edit.start,
        end_line: edit.end,
        text: edit.text(),
    }
}
