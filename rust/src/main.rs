mod auth;
mod completion;
mod documents;
mod http;
mod protocol;
mod token;

use protocol::*;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, Mutex, RwLock};
use tokio_util::sync::CancellationToken;

type Tx = mpsc::UnboundedSender<String>;

struct AppState {
    config: Mutex<http::HttpConfig>,
    client: RwLock<reqwest::Client>,
    documents: Mutex<documents::DocumentStore>,
    session: Mutex<Option<token::SessionToken>>,
    pending: Mutex<HashMap<String, auth::PendingDeviceAuth>>,
    cancellations: Mutex<HashMap<i64, CancellationToken>>,
    store: token::TokenStore,
    out: Tx,
}

impl AppState {
    fn send(&self, line: String) {
        let _ = self.out.send(line);
    }
    fn log(&self, level: &str, msg: &str) {
        self.send(log_json(level, msg));
    }
    async fn register_cancel(&self, id: i64) -> CancellationToken {
        let t = CancellationToken::new();
        self.cancellations.lock().await.insert(id, t.clone());
        t
    }
    async fn unregister_cancel(&self, id: i64) {
        self.cancellations.lock().await.remove(&id);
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
        let (client, cfg) = {
            let c = self.client.read().await.clone();
            let cfg = self.config.lock().await.clone();
            (c, cfg)
        };
        let sess = auth::exchange_copilot_token(&client, &cfg, &stored.oauth_token)
            .await
            .map_err(|e| e.to_string())?;
        *self.session.lock().await = Some(sess.clone());
        Ok(sess)
    }
}

fn parse<T: serde::de::DeserializeOwned>(v: &Value) -> Result<T, String> {
    serde_json::from_value(v.clone()).map_err(|e| format!("invalid params: {}", e))
}

#[tokio::main]
async fn main() {
    let (tx, mut rx) = mpsc::unbounded_channel::<String>();
    let writer = tokio::spawn(async move {
        let mut stdout = tokio::io::stdout();
        while let Some(line) = rx.recv().await {
            let _ = stdout.write_all(line.as_bytes()).await;
            let _ = stdout.write_all(b"\n").await;
            let _ = stdout.flush().await;
        }
    });

    let initial_cfg = http::HttpConfig::default();
    http::ensure_crypto_provider();
    let initial_client =
        http::build_client(&initial_cfg).unwrap_or_else(|_| reqwest::Client::new());
    let state = Arc::new(AppState {
        config: Mutex::new(initial_cfg),
        client: RwLock::new(initial_client),
        documents: Mutex::new(documents::DocumentStore::default()),
        session: Mutex::new(None),
        pending: Mutex::new(HashMap::new()),
        cancellations: Mutex::new(HashMap::new()),
        store: token::TokenStore::default(),
        out: tx,
    });

    let stdin = BufReader::new(tokio::io::stdin());
    let mut lines = stdin.lines();
    while let Ok(Some(line)) = lines.next_line().await {
        if line.trim().is_empty() {
            continue;
        }
        let req: Request = match serde_json::from_str(&line) {
            Ok(r) => r,
            Err(e) => {
                state.log("warn", &format!("failed to parse request: {}", e));
                let salvage_id = serde_json::from_str::<Value>(&line)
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
                continue;
            }
        };
        dispatch(state.clone(), req).await;
    }
    // EOF: cancel everything, drop writer sender, flush.
    {
        let map = state.cancellations.lock().await;
        for t in map.values() {
            t.cancel();
        }
    }
    drop(state.out.clone());
    // Drop our Arc's sender by dropping state reference to channel: writer ends when all senders dropped.
    // AppState is still held here; explicitly drop it.
    let state_clone = state.clone();
    drop(state);
    drop(state_clone);
    let _ = writer.await;
}

async fn dispatch(state: Arc<AppState>, req: Request) {
    let id = req.id;
    match req.method.as_str() {
        "configure" => {
            let params: ConfigureParams = match parse(&req.params) {
                Ok(p) => p,
                Err(e) => return state.send(Response::err(id, ERR_INVALID_PARAMS, e).to_line()),
            };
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
                    *state.config.lock().await = cfg;
                    *state.client.write().await = client;
                    *state.session.lock().await = None;
                    state.send(Response::ok(id, json!({})).to_line());
                }
                Err(e) => state.send(Response::err(id, ERR_INTERNAL, e).to_line()),
            }
        }
        "documentOpen" => {
            let p: DocumentOpenParams = match parse(&req.params) {
                Ok(p) => p,
                Err(e) => return state.send(Response::err(id, ERR_INVALID_PARAMS, e).to_line()),
            };
            state
                .documents
                .lock()
                .await
                .open(p.uri, p.language_id, p.version, p.text);
            state.send(Response::ok(id, json!({})).to_line());
        }
        "documentChange" => {
            let p: DocumentChangeParams = match parse(&req.params) {
                Ok(p) => p,
                Err(e) => return state.send(Response::err(id, ERR_INVALID_PARAMS, e).to_line()),
            };
            state
                .documents
                .lock()
                .await
                .change(&p.uri, p.version, p.text);
            state.send(Response::ok(id, json!({})).to_line());
        }
        "documentClose" => {
            let p: DocumentCloseParams = match parse(&req.params) {
                Ok(p) => p,
                Err(e) => return state.send(Response::err(id, ERR_INVALID_PARAMS, e).to_line()),
            };
            state.documents.lock().await.close(&p.uri);
            state.send(Response::ok(id, json!({})).to_line());
        }
        "cancel" => {
            let p: CancelParams = match parse(&req.params) {
                Ok(p) => p,
                Err(e) => return state.send(Response::err(id, ERR_INVALID_PARAMS, e).to_line()),
            };
            if let Some(t) = state.cancellations.lock().await.get(&p.id) {
                t.cancel();
            }
            state.send(Response::ok(id, json!({})).to_line());
        }
        "checkStatus" | "signInInitiate" | "signInConfirm" | "signOut" | "getCompletions" => {
            let st = state.clone();
            let method = req.method.clone();
            let params = req.params.clone();
            tokio::spawn(async move {
                let cancel = st.register_cancel(id).await;
                let result = handle_async(st.clone(), &method, params, &cancel).await;
                st.unregister_cancel(id).await;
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
        }
        other => {
            state.send(
                Response::err(
                    id,
                    ERR_METHOD_NOT_FOUND,
                    format!("method not found: {}", other),
                )
                .to_line(),
            );
        }
    }
}

type AsyncResult = Result<Value, (i32, String)>;

async fn handle_async(
    state: Arc<AppState>,
    method: &str,
    params: Value,
    cancel_token: &CancellationToken,
) -> AsyncResult {
    match method {
        "checkStatus" => {
            let p: CheckStatusParams = parse(&params).map_err(|e| (ERR_INVALID_PARAMS, e))?;
            let stored = state.store.load();
            let Some(stored) = stored else {
                return Ok(serde_json::to_value(StatusResult {
                    status: "NotSignedIn".into(),
                    user: String::new(),
                })
                .unwrap());
            };
            if p.local_checks_only {
                return Ok(serde_json::to_value(StatusResult {
                    status: "OK".into(),
                    user: stored.user.clone(),
                })
                .unwrap());
            }
            let (client, cfg) = {
                (
                    state.client.read().await.clone(),
                    state.config.lock().await.clone(),
                )
            };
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
                    Ok(serde_json::to_value(StatusResult {
                        status: "OK".into(),
                        user,
                    })
                    .unwrap())
                }
                Err(auth::ExchangeError::Unauthorized(_)) => {
                    Ok(serde_json::to_value(StatusResult {
                        status: "NotSignedIn".into(),
                        user: String::new(),
                    })
                    .unwrap())
                }
                Err(auth::ExchangeError::Forbidden(_)) => Ok(serde_json::to_value(StatusResult {
                    status: "NotAuthorized".into(),
                    user: stored.user.clone(),
                })
                .unwrap()),
                Err(e) => Err((ERR_INTERNAL, e.to_string())),
            }
        }
        "signInInitiate" => {
            let (client, cfg) = {
                (
                    state.client.read().await.clone(),
                    state.config.lock().await.clone(),
                )
            };
            let base = cfg.github_base_url();
            let pending = auth::initiate_device_flow(&client, &base)
                .await
                .map_err(|e| (ERR_INTERNAL, e))?;
            let result = SignInInitiateResult {
                verification_uri: pending.verification_uri.clone(),
                user_code: pending.user_code.clone(),
            };
            state
                .pending
                .lock()
                .await
                .insert(pending.user_code.clone(), pending);
            Ok(serde_json::to_value(result).unwrap())
        }
        "signInConfirm" => {
            let p: SignInConfirmParams = parse(&params).map_err(|e| (ERR_INVALID_PARAMS, e))?;
            let pending = {
                let map = state.pending.lock().await;
                map.get(&p.user_code).cloned()
            };
            let Some(pending) = pending else {
                return Err((
                    ERR_INTERNAL,
                    format!("no pending sign-in for user code {}", p.user_code),
                ));
            };
            let (client, cfg) = {
                (
                    state.client.read().await.clone(),
                    state.config.lock().await.clone(),
                )
            };
            let base = cfg.github_base_url();
            let oauth = auth::poll_device_flow(&client, &base, &pending, cancel_token)
                .await
                .map_err(|e| {
                    if e == "cancelled" {
                        (ERR_CANCELLED, "cancelled".to_string())
                    } else {
                        (ERR_INTERNAL, e)
                    }
                })?;
            state.pending.lock().await.remove(&p.user_code);
            let api = cfg.api_base_url();
            let user = auth::fetch_github_user(&client, &api, &oauth)
                .await
                .unwrap_or_default();
            state
                .store
                .save(&oauth, &user)
                .map_err(|e| (ERR_INTERNAL, e))?;
            // Prime session cache.
            if let Ok(sess) = auth::exchange_copilot_token(&client, &cfg, &oauth).await {
                *state.session.lock().await = Some(sess);
            }
            Ok(serde_json::to_value(StatusResult {
                status: "OK".into(),
                user,
            })
            .unwrap())
        }
        "signOut" => {
            state.store.clear();
            *state.session.lock().await = None;
            state.pending.lock().await.clear();
            Ok(serde_json::to_value(StatusResult {
                status: "NotSignedIn".into(),
                user: String::new(),
            })
            .unwrap())
        }
        "getCompletions" => {
            let p: GetCompletionsParams = parse(&params).map_err(|e| (ERR_INVALID_PARAMS, e))?;
            let (prompt, stored_version) = {
                let docs = state.documents.lock().await;
                (
                    docs.get_prompt_and_suffix(&p.uri, p.position),
                    docs.version(&p.uri),
                )
            };
            // Fall back to the text sent with the request if document sync
            // missed this URI (e.g. opened before the agent finished starting),
            // or if the stored copy is not at the version the client is
            // currently editing (a documentChange may have been lost).
            let stale = stored_version != Some(p.version);
            let prompt = match prompt {
                Some(pr) if !stale => Some(pr),
                _ if !p.text.is_empty() => {
                    documents::prompt_and_suffix_for_text(&p.text, p.position, &p.language_id)
                }
                other => {
                    if other.is_none() {
                        state.log(
                            "warn",
                            &format!(
                                "getCompletions for unknown document {} and no fallback text",
                                p.uri
                            ),
                        );
                    }
                    other
                }
            };
            let Some((prefix, suffix, lang)) = prompt else {
                return Ok(serde_json::to_value(CompletionsResult {
                    completions: vec![],
                })
                .unwrap());
            };
            let mut p = p;
            if p.language_id.is_empty() {
                p.language_id = lang;
            }
            let session = state
                .ensure_session()
                .await
                .map_err(|e| (ERR_INTERNAL, e))?;
            let (client, cfg) = {
                (
                    state.client.read().await.clone(),
                    state.config.lock().await.clone(),
                )
            };
            match completion::request_completions(
                &client,
                &cfg,
                &session,
                &p,
                &prefix,
                &suffix,
                cancel_token,
            )
            .await
            {
                Ok(items) => {
                    Ok(serde_json::to_value(CompletionsResult { completions: items }).unwrap())
                }
                Err(completion::CompletionError::Cancelled) => {
                    Err((ERR_CANCELLED, "cancelled".to_string()))
                }
                Err(e) => Err((ERR_INTERNAL, e.to_string())),
            }
        }
        _ => Err((
            ERR_METHOD_NOT_FOUND,
            format!("method not found: {}", method),
        )),
    }
}
