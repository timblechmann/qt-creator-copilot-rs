//! Request handling.

use crate::completion::{self, CompletionRequest};
use crate::documents::{self, DocumentStore};
use crate::models::{self, ModelCatalog};
use crate::protocol::*;
use crate::{auth, http, token};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex as SyncMutex};
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::sync::{mpsc, Mutex, RwLock};
use tokio_util::sync::CancellationToken;

type Tx = mpsc::UnboundedSender<String>;

#[derive(Debug, Clone, Default)]
struct Preferences {
    model: String,
}

/// Everything needed to request completions at one place.
struct Job {
    language: String,
    text: Arc<str>,
    /// Byte offset of the cursor.
    offset: usize,
    position: TextPos,
    explicit: bool,
}

impl Job {
    fn prefix(&self) -> &str {
        &self.text[..self.offset]
    }
    fn suffix(&self) -> &str {
        &self.text[self.offset..]
    }
}

pub struct AppState {
    config: Mutex<http::HttpConfig>,
    client: RwLock<reqwest::Client>,
    preferences: SyncMutex<Preferences>,
    documents: Mutex<DocumentStore>,
    session: Mutex<Option<token::SessionToken>>,
    pending: Mutex<HashMap<String, auth::PendingDeviceAuth>>,
    cancellations: Mutex<HashMap<i64, CancellationToken>>,
    models: ModelCatalog,
    store: token::TokenStore,
    out: Tx,
}

fn parse<T: serde::de::DeserializeOwned>(v: &Value) -> Result<T, String> {
    serde_json::from_value(v.clone()).map_err(|e| format!("invalid params: {}", e))
}

fn item(job: &Job, text: String) -> CompletionItem {
    CompletionItem {
        display_text: text.clone(),
        text,
        uuid: uuid::Uuid::new_v4().to_string(),
        position: job.position,
        range: TextRange {
            start: job.position,
            end: job.position,
        },
    }
}

impl AppState {
    pub fn new(out: Tx, store: token::TokenStore) -> Arc<Self> {
        let config = http::HttpConfig::default();
        http::ensure_crypto_provider();
        let client = http::build_client(&config).unwrap_or_else(|_| reqwest::Client::new());
        Arc::new(Self {
            config: Mutex::new(config),
            client: RwLock::new(client),
            preferences: SyncMutex::default(),
            documents: Mutex::default(),
            session: Mutex::new(None),
            pending: Mutex::default(),
            cancellations: Mutex::default(),
            models: ModelCatalog::default(),
            store,
            out,
        })
    }

    fn send(&self, line: String) {
        let _ = self.out.send(line);
    }
    fn log(&self, level: &str, msg: &str) {
        self.send(log_json(level, msg));
    }
    fn logger(&self) -> models::Log {
        let out = self.out.downgrade();
        Arc::new(move |level, message| {
            if let Some(out) = out.upgrade() {
                let _ = out.send(log_json(level, message));
            }
        })
    }

    async fn connection(&self) -> (reqwest::Client, http::HttpConfig) {
        (
            self.client.read().await.clone(),
            self.config.lock().await.clone(),
        )
    }

    pub async fn cancel_all(&self) {
        for token in self.cancellations.lock().await.values() {
            token.cancel();
        }
    }

    /// Drops everything which was obtained for the current account or settings.
    async fn forget_account(&self) {
        *self.session.lock().await = None;
        self.models.clear();
    }

    async fn ensure_session(&self) -> Result<token::SessionToken, String> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        {
            let guard = self.session.lock().await;
            if let Some(s) = guard.as_ref() {
                if s.is_valid(now) {
                    return Ok(s.clone());
                }
            }
        }
        let stored = self.store.load().ok_or("not signed in")?;
        let (client, cfg) = self.connection().await;
        let sess = auth::exchange_copilot_token(&client, &cfg, &stored.oauth_token)
            .await
            .map_err(|e| e.to_string())?;
        *self.session.lock().await = Some(sess.clone());
        Ok(sess)
    }

    async fn job(&self, p: GetCompletionsParams) -> Option<Job> {
        let (mut text, mut language) = (None, p.language_id);
        {
            let documents = self.documents.lock().await;
            if let Some(doc) = documents.get(&p.uri) {
                // Prefer the text sent with the request if the stored copy is
                // not at the version the client is editing.
                if doc.version == p.version || p.text.is_empty() {
                    text = Some(doc.text.clone());
                }
                if language.is_empty() {
                    language = doc.language_id.clone();
                }
            }
        }
        let text = match text {
            Some(text) => text,
            None if !p.text.is_empty() => p.text.into(),
            None => {
                self.log(
                    "warn",
                    &format!(
                        "getCompletions for unknown document {} and no fallback text",
                        p.uri
                    ),
                );
                return None;
            }
        };
        let offset =
            documents::utf16_pos_to_byte_offset(&text, p.position.line, p.position.character)?;
        Some(Job {
            language,
            text,
            offset,
            position: p.position,
            explicit: p.explicit,
        })
    }

    async fn completions(&self, p: GetCompletionsParams) -> Result<Vec<CompletionItem>, String> {
        let Some(job) = self.job(p).await else {
            return Ok(Vec::new());
        };
        let session = self.ensure_session().await?;
        let (client, cfg) = self.connection().await;
        let preferred = self.preferences.lock().unwrap().model.clone();
        let model = self
            .models
            .select(&client, &cfg, &session, &preferred, &self.logger());
        let request = CompletionRequest {
            model: &model,
            prompt: documents::prompt_window(job.prefix()),
            suffix: documents::suffix_window(job.suffix()),
            language: &job.language,
            explicit: job.explicit,
        };
        let texts = completion::request_completions(&client, &cfg, &session, &request)
            .await
            .map_err(|e| e.to_string())?;
        let mut seen = HashSet::new();
        Ok(texts
            .iter()
            .map(|text| text.trim_end())
            .filter(|text| !text.is_empty() && seen.insert(text.trim()))
            .map(|text| item(&job, text.to_string()))
            .collect())
    }
}

pub async fn handle_line(state: &Arc<AppState>, line: &str) {
    match serde_json::from_str::<Request>(line) {
        Ok(request) => dispatch(state, request).await,
        Err(e) => {
            state.log("warn", &format!("failed to parse request: {}", e));
            let salvage_id = serde_json::from_str::<Value>(line)
                .ok()
                .and_then(|v| v.get("id")?.as_i64())
                .unwrap_or(0);
            state.send(
                Response::err(
                    salvage_id,
                    ERR_INVALID_REQUEST,
                    format!("invalid request: {}", e),
                )
                .to_line(),
            );
        }
    }
}

async fn dispatch(state: &Arc<AppState>, req: Request) {
    let id = req.id;
    macro_rules! params {
        () => {
            match parse(&req.params) {
                Ok(p) => p,
                Err(e) => return state.send(Response::err(id, ERR_INVALID_PARAMS, e).to_line()),
            }
        };
    }
    match req.method.as_str() {
        "configure" => {
            let params: ConfigureParams = params!();
            let cfg = http::HttpConfig {
                github_enterprise_url: params.github_enterprise_url,
                proxy: params.proxy,
                proxy_reject_unauthorized: params.proxy_reject_unauthorized,
                editor_name: if params.editor_name.is_empty() {
                    "Qt Creator".to_string()
                } else {
                    params.editor_name
                },
                editor_version: params.editor_version,
                plugin_version: params.plugin_version,
            };
            match http::build_client(&cfg) {
                Ok(client) => {
                    *state.preferences.lock().unwrap() = Preferences {
                        model: params.model,
                    };
                    *state.config.lock().await = cfg;
                    *state.client.write().await = client;
                    state.forget_account().await;
                }
                Err(e) => return state.send(Response::err(id, ERR_INTERNAL, e).to_line()),
            }
        }
        "documentOpen" => {
            let p: DocumentOpenParams = params!();
            state
                .documents
                .lock()
                .await
                .open(p.uri, p.language_id, p.version, p.text);
        }
        "documentChange" => {
            let p: DocumentChangeParams = params!();
            state
                .documents
                .lock()
                .await
                .change(&p.uri, p.version, p.text);
        }
        "documentClose" => {
            let p: DocumentCloseParams = params!();
            state.documents.lock().await.close(&p.uri);
        }
        "cancel" => {
            let p: CancelParams = params!();
            if let Some(t) = state.cancellations.lock().await.get(&p.id) {
                t.cancel();
            }
        }
        "checkStatus" | "signInInitiate" | "signInConfirm" | "signOut" | "getCompletions"
        | "listModels" => {
            let st = state.clone();
            let method = req.method.clone();
            let params = req.params.clone();
            // Registered here so that a cancel request which follows at once
            // cannot get lost.
            let cancel = CancellationToken::new();
            state.cancellations.lock().await.insert(id, cancel.clone());
            tokio::spawn(async move {
                let result = if method == "getCompletions" || method == "listModels" {
                    tokio::select! {
                        biased;
                        _ = cancel.cancelled() => Err((ERR_CANCELLED, "cancelled".to_string())),
                        r = handle_async(&st, &method, params, &cancel) => r,
                    }
                } else {
                    handle_async(&st, &method, params, &cancel).await
                };
                st.cancellations.lock().await.remove(&id);
                match result {
                    Ok(v) => st.send(Response::ok(id, v).to_line()),
                    Err((code, msg)) => {
                        if code != ERR_CANCELLED {
                            st.log("error", &msg);
                        }
                        st.send(Response::err(id, code, msg).to_line())
                    }
                }
            });
            return;
        }
        other => {
            return state.send(
                Response::err(
                    id,
                    ERR_METHOD_NOT_FOUND,
                    format!("method not found: {}", other),
                )
                .to_line(),
            );
        }
    }
    state.send(Response::ok(id, json!({})).to_line());
}

type AsyncResult = Result<Value, (i32, String)>;

fn status(status: &str, user: &str) -> AsyncResult {
    Ok(json!(StatusResult {
        status: status.into(),
        user: user.into(),
    }))
}

async fn handle_async(
    state: &Arc<AppState>,
    method: &str,
    params: Value,
    cancel_token: &CancellationToken,
) -> AsyncResult {
    let internal = |e| (ERR_INTERNAL, e);
    match method {
        "checkStatus" => {
            let p: CheckStatusParams = parse(&params).map_err(|e| (ERR_INVALID_PARAMS, e))?;
            let Some(stored) = state.store.load() else {
                return status("NotSignedIn", "");
            };
            if p.local_checks_only {
                return status("OK", &stored.user);
            }
            let (client, cfg) = state.connection().await;
            match auth::exchange_copilot_token(&client, &cfg, &stored.oauth_token).await {
                Ok(sess) => {
                    *state.session.lock().await = Some(sess);
                    // Backfill an empty cached user (e.g. stored when the
                    // /user fetch failed transiently during sign-in).
                    let mut user = stored.user.clone();
                    if user.is_empty() {
                        if let Ok(fetched) = auth::fetch_github_user(
                            &client,
                            &cfg.api_base_url(),
                            &stored.oauth_token,
                        )
                        .await
                        {
                            if !fetched.is_empty() {
                                let _ = state.store.save(&stored.oauth_token, &fetched);
                                user = fetched;
                            }
                        }
                    }
                    status("OK", &user)
                }
                Err(auth::ExchangeError::Unauthorized(_)) => status("NotSignedIn", ""),
                Err(auth::ExchangeError::Forbidden(_)) => status("NotAuthorized", &stored.user),
                Err(e) => Err(internal(e.to_string())),
            }
        }
        "signInInitiate" => {
            let (client, cfg) = state.connection().await;
            let base = cfg.github_base_url();
            let pending = auth::initiate_device_flow(&client, &base)
                .await
                .map_err(internal)?;
            let result = SignInInitiateResult {
                verification_uri: pending.verification_uri.clone(),
                user_code: pending.user_code.clone(),
            };
            state
                .pending
                .lock()
                .await
                .insert(pending.user_code.clone(), pending);
            Ok(json!(result))
        }
        "signInConfirm" => {
            let p: SignInConfirmParams = parse(&params).map_err(|e| (ERR_INVALID_PARAMS, e))?;
            let pending = state.pending.lock().await.get(&p.user_code).cloned();
            let Some(pending) = pending else {
                return Err(internal(format!(
                    "no pending sign-in for user code {}",
                    p.user_code
                )));
            };
            let (client, cfg) = state.connection().await;
            let base = cfg.github_base_url();
            let oauth = auth::poll_device_flow(&client, &base, &pending, cancel_token)
                .await
                .map_err(|e| {
                    if e == "cancelled" {
                        (ERR_CANCELLED, "cancelled".to_string())
                    } else {
                        internal(e)
                    }
                })?;
            state.pending.lock().await.remove(&p.user_code);
            let api = cfg.api_base_url();
            let user = auth::fetch_github_user(&client, &api, &oauth)
                .await
                .unwrap_or_default();
            state.store.save(&oauth, &user).map_err(internal)?;
            state.forget_account().await;
            // Prime session cache.
            if let Ok(sess) = auth::exchange_copilot_token(&client, &cfg, &oauth).await {
                *state.session.lock().await = Some(sess);
            }
            status("OK", &user)
        }
        "signOut" => {
            state.store.clear();
            state.forget_account().await;
            state.pending.lock().await.clear();
            status("NotSignedIn", "")
        }
        "getCompletions" => {
            let p: GetCompletionsParams = parse(&params).map_err(|e| (ERR_INVALID_PARAMS, e))?;
            let completions = state.completions(p).await.map_err(internal)?;
            Ok(json!(CompletionsResult { completions }))
        }
        "listModels" => {
            let session = state.ensure_session().await.map_err(internal)?;
            let (client, cfg) = state.connection().await;
            let list = state
                .models
                .list(&client, &cfg, &session, &state.logger())
                .await;
            Ok(json!({"models": list, "default": models::pick(&list, "")}))
        }
        _ => Err((
            ERR_METHOD_NOT_FOUND,
            format!("method not found: {}", method),
        )),
    }
}

#[cfg(test)]
#[path = "agent_tests.rs"]
mod tests;
