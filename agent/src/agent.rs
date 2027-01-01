//! Request handling.

use crate::cache::{CacheKey, CompletionCache};
use crate::completion::{self, CompletionRequest};
use crate::documents::{self, DocumentStore};
use crate::exclusion::{Account, Exclusion, FileRef, Verdict};
use crate::models::{self, ModelCatalog};
use crate::protocol::*;
use crate::similar::{self, Candidate, TokenCache};
use crate::{auth, context, http, token};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as SyncMutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::{mpsc, watch, Mutex, RwLock};
use tokio_util::sync::CancellationToken;

mod nes;

type Tx = mpsc::UnboundedSender<String>;

const MAX_SOURCES: usize = 32;
const MAX_SNIPPETS: usize = 4;
const MAX_COUNTERPART_BYTES: usize = 6000;

#[derive(Debug, Clone, Default)]
struct Preferences {
    model: String,
    use_open_file_context: bool,
}

/// Everything needed to request completions at one place.
#[derive(Clone)]
struct Job {
    uri: String,
    language: String,
    path: String,
    text: Arc<str>,
    /// Byte offset of the cursor.
    offset: usize,
    position: TextPos,
    explicit: bool,
    speculative: bool,
    diagnostics: Vec<context::Diagnostic>,
    counterpart: Option<Counterpart>,
}

impl Job {
    fn prefix(&self) -> &str {
        &self.text[..self.offset]
    }
    fn suffix(&self) -> &str {
        &self.text[self.offset..]
    }
    fn key(&self, model: &str) -> CacheKey {
        CacheKey {
            uri: self.uri.clone(),
            language: self.language.clone(),
            model: model.to_string(),
            prefix_len: self.offset,
            prefix: documents::prompt_window(self.prefix()).to_string(),
            suffix: documents::suffix_window(self.suffix()).to_string(),
        }
    }
    /// The place the cursor ends up at when `completion` is accepted.
    fn accepted(&self, completion: &str) -> Job {
        // The editor leaves the cursor behind the rest of the line.
        let rest = self.suffix().split('\n').next().unwrap_or_default();
        let text = format!("{}{}{}", self.prefix(), completion, self.suffix());
        Job {
            offset: self.offset + completion.len() + rest.len(),
            text: text.into(),
            explicit: false,
            speculative: true,
            ..self.clone()
        }
    }
}

/// A suggestion handed out, remembered in case it gets displayed.
struct Source {
    uuid: String,
    job: Arc<Job>,
    model: String,
    text: String,
}

struct Prefetch {
    key: CacheKey,
    cancel: CancellationToken,
    /// Closed once the request has ended.
    done: watch::Receiver<()>,
    /// The suggestion whose acceptance is anticipated.
    from: Arc<Job>,
    suggestion: String,
}

impl Prefetch {
    /// Whether `text` can still lead to the anticipated place.
    fn matches(&self, text: &str) -> bool {
        let (before, after) = (self.from.prefix(), self.from.suffix());
        text.len() >= before.len() + after.len()
            && text.starts_with(before)
            && text.ends_with(after)
            && text
                .get(before.len()..text.len() - after.len())
                .is_some_and(|typed| self.suggestion.starts_with(typed))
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
    cache: SyncMutex<CompletionCache>,
    models: ModelCatalog,
    next_edits: nes::NextEdits,
    exclusion: Exclusion,
    exclusion_warned: AtomicBool,
    tokens: Arc<SyncMutex<TokenCache>>,
    sources: SyncMutex<VecDeque<Source>>,
    prefetch: SyncMutex<Option<Prefetch>>,
    store: token::TokenStore,
    out: Tx,
}

/// Takes the value, as it may hold whole documents.
fn parse<T: serde::de::DeserializeOwned>(v: Value) -> Result<T, String> {
    serde_json::from_value(v).map_err(|e| format!("invalid params: {}", e))
}

fn file_name(uri: &str) -> &str {
    uri.rsplit('/').next().unwrap_or(uri)
}

fn display_path(relative: &str, uri: &str) -> String {
    if relative.is_empty() {
        file_name(uri).to_string()
    } else {
        relative.to_string()
    }
}

/// Whether a document with this language may be quoted elsewhere.
fn is_code(language: &str) -> bool {
    !language.is_empty() && language != "plaintext"
}

fn item(job: &Job, uuid: String, text: String) -> CompletionItem {
    CompletionItem {
        display_text: text.clone(),
        text,
        uuid,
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
            preferences: SyncMutex::new(Preferences {
                model: String::new(),
                use_open_file_context: true,
            }),
            documents: Mutex::default(),
            session: Mutex::new(None),
            pending: Mutex::default(),
            cancellations: Mutex::default(),
            cache: SyncMutex::default(),
            models: ModelCatalog::default(),
            next_edits: nes::NextEdits::default(),
            exclusion: Exclusion::default(),
            exclusion_warned: AtomicBool::new(false),
            tokens: Arc::default(),
            sources: SyncMutex::default(),
            prefetch: SyncMutex::default(),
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

    fn cancel_prefetch(&self) {
        if let Some(prefetch) = self.prefetch.lock().unwrap().take() {
            prefetch.cancel.cancel();
        }
    }

    pub async fn cancel_all(&self) {
        for token in self.cancellations.lock().await.values() {
            token.cancel();
        }
        self.cancel_prefetch();
    }

    /// Drops everything which was obtained for the current account or settings.
    async fn forget_account(&self) {
        *self.session.lock().await = None;
        self.cancel_prefetch();
        self.cache.lock().unwrap().clear();
        self.sources.lock().unwrap().clear();
        self.models.clear();
        self.next_edits.clear();
        self.exclusion.clear();
        self.exclusion_warned.store(false, Ordering::Relaxed);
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

    /// One verdict per file; everything is allowed if the account has no rules.
    async fn verdicts(&self, session: &token::SessionToken, files: &[FileRef]) -> Vec<Verdict> {
        if !session.copilotignore_enabled || files.is_empty() {
            return vec![Verdict::Allowed; files.len()];
        }
        let Some(stored) = self.store.load() else {
            return vec![Verdict::Unknown; files.len()];
        };
        let (client, cfg) = self.connection().await;
        let account = Account {
            client,
            cfg,
            oauth_token: stored.oauth_token,
        };
        self.exclusion.check(&account, files).await
    }

    /// Whether content exclusion lets this file be worked on.
    async fn may_send(
        &self,
        session: &token::SessionToken,
        uri: &str,
        path: &str,
        text: &Arc<str>,
    ) -> Verdict {
        let file = FileRef {
            uri: uri.to_string(),
            content: text.clone(),
        };
        let verdict = self.verdicts(session, &[file]).await.first().copied();
        match verdict {
            Some(Verdict::Allowed) => {
                self.exclusion_warned.store(false, Ordering::Relaxed);
                Verdict::Allowed
            }
            Some(Verdict::Excluded) => {
                self.log("debug", &format!("{path} is excluded by content exclusion"));
                Verdict::Excluded
            }
            _ => {
                if !self.exclusion_warned.swap(true, Ordering::Relaxed) {
                    self.log(
                        "warn",
                        &format!(
                            "no completions: the content exclusion rules for {} could not be \
                             determined",
                            path
                        ),
                    );
                }
                Verdict::Unknown
            }
        }
    }

    async fn job(&self, p: GetCompletionsParams) -> Option<Job> {
        let (mut text, mut language, mut path) = (None, p.language_id, p.relative_path);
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
                if path.is_empty() {
                    path = doc.relative_path.clone();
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
            path: display_path(&path, &p.uri),
            uri: p.uri,
            language,
            text,
            offset,
            position: p.position,
            explicit: p.explicit,
            speculative: false,
            diagnostics: p.diagnostics,
            counterpart: p.counterpart,
        })
    }

    async fn build_context(&self, session: &token::SessionToken, job: &Job) -> Vec<String> {
        let use_open_files = self.preferences.lock().unwrap().use_open_file_context;
        let family = similar::language_family(&job.language);
        let counterpart_uri = job.counterpart.as_ref().map(|c| c.uri.clone());

        // Only take snapshots while the documents are locked.
        let mut candidates = Vec::new();
        let mut edits = Vec::new();
        let mut counterpart = None;
        let mut open = HashMap::new();
        {
            let documents = self.documents.lock().await;
            for (uri, summary) in documents
                .edits
                .summaries(&job.uri, job.position.line as usize)
            {
                if uri != job.uri && !use_open_files {
                    continue;
                }
                let Some(doc) = documents.get(&uri) else {
                    continue;
                };
                if !is_code(&doc.language_id) {
                    continue;
                }
                let path = display_path(&doc.relative_path, &uri);
                open.insert(uri.clone(), doc.text.clone());
                edits.push((uri, path, summary));
            }
            if use_open_files {
                if let Some(c) = &job.counterpart {
                    let text: Arc<str> = match documents.get(&c.uri) {
                        Some(doc) => doc.text.clone(),
                        None => c.text.as_str().into(),
                    };
                    if !text.is_empty() {
                        counterpart = Some((display_path(&c.relative_path, &c.uri), text));
                    }
                }
                let mut others: Vec<_> = documents
                    .iter()
                    .filter(|(uri, doc)| {
                        **uri != job.uri
                            && is_code(&doc.language_id)
                            && Some(*uri) != counterpart_uri.as_ref()
                            && similar::language_family(&doc.language_id) == family
                            && doc.text.len() <= similar::MAX_DOCUMENT_BYTES
                    })
                    .collect();
                others.sort_by_key(|(_, doc)| std::cmp::Reverse(doc.used));
                others.truncate(similar::MAX_DOCUMENTS);
                for (uri, doc) in others {
                    open.insert(uri.clone(), doc.text.clone());
                    candidates.push((
                        Candidate {
                            uri: uri.clone(),
                            version: doc.version,
                            text: doc.text.clone(),
                        },
                        display_path(&doc.relative_path, uri),
                    ));
                }
            }
        }

        let paths: HashMap<String, String> = candidates
            .iter()
            .map(|(c, path)| (c.uri.clone(), path.clone()))
            .collect();
        let candidates: Vec<Candidate> = candidates.into_iter().map(|(c, _)| c).collect();
        let tokens = self.tokens.clone();
        let prefix = documents::prompt_window(job.prefix()).to_string();
        let counterpart_text = counterpart.as_ref().map(|(_, text)| text.clone());
        let (snippets, counterpart_part) = tokio::task::spawn_blocking(move || {
            let part = counterpart_text
                .map(|text| similar::relevant_part(&prefix, &text, MAX_COUNTERPART_BYTES));
            // Ask for spares, as some may turn out to be excluded.
            let snippets =
                similar::similar_snippets(&tokens, &prefix, &candidates, MAX_SNIPPETS * 2);
            (snippets, part)
        })
        .await
        .unwrap_or_default();

        // Every file whose content is about to be sent.
        let mut uris: HashSet<String> = snippets.iter().map(|s| s.uri.clone()).collect();
        uris.extend(edits.iter().map(|(uri, ..)| uri.clone()));
        uris.remove(&job.uri);
        let mut files: Vec<FileRef> = uris
            .into_iter()
            .filter_map(|uri| {
                let content = open.get(&uri)?.clone();
                Some(FileRef { uri, content })
            })
            .collect();
        if let (Some(uri), Some((_, content))) = (&counterpart_uri, &counterpart) {
            files.push(FileRef {
                uri: uri.clone(),
                content: content.clone(),
            });
        }
        let verdicts = self.verdicts(session, &files).await;
        let mut allowed: HashSet<&str> = files
            .iter()
            .zip(verdicts)
            .filter(|(_, verdict)| *verdict == Verdict::Allowed)
            .map(|(file, _)| file.uri.as_str())
            .collect();
        allowed.insert(&job.uri);

        let mut items = vec![context::Item {
            priority: 0,
            text: format!("Path: {}\n", job.path),
        }];
        if let Some(text) = context::diagnostics_block(
            &job.language,
            &job.path,
            &job.diagnostics,
            job.position.line,
        ) {
            items.push(context::Item { priority: 1, text });
        }
        if let (Some(uri), Some((path, _)), Some(part)) =
            (&counterpart_uri, &counterpart, &counterpart_part)
        {
            if allowed.contains(uri.as_str()) {
                items.push(context::Item {
                    priority: 2,
                    text: context::snippet_block(path, part),
                });
            }
        }
        for snippet in snippets
            .iter()
            .filter(|s| allowed.contains(s.uri.as_str()))
            .take(MAX_SNIPPETS)
        {
            items.push(context::Item {
                priority: 4,
                text: context::snippet_block(&paths[&snippet.uri], &snippet.text),
            });
        }
        let edits: Vec<(String, String)> = edits
            .into_iter()
            .filter(|(uri, ..)| allowed.contains(uri.as_str()))
            .map(|(_, path, summary)| (path, summary))
            .collect();
        if let Some(text) = context::recent_edits_block(&edits) {
            items.push(context::Item { priority: 3, text });
        }
        let budget = context::context_budget(
            documents::prompt_window(job.prefix()),
            documents::suffix_window(job.suffix()),
        );
        context::fit(items, budget)
    }

    /// Requests completions from the service and caches them.
    async fn fetch(
        &self,
        session: &token::SessionToken,
        job: &Job,
        model: &str,
        mut on_choice: impl FnMut(&str),
    ) -> Result<Vec<String>, String> {
        let context = self.build_context(session, job).await;
        let key = job.key(model);
        let request = CompletionRequest {
            model,
            prompt: &key.prefix,
            suffix: &key.suffix,
            language: &job.language,
            context: &context,
            explicit: job.explicit,
            speculative: job.speculative,
        };
        let (client, cfg) = self.connection().await;
        let generation = self.cache.lock().unwrap().generation();
        let streamed =
            completion::request_completions(&client, &cfg, session, &request, |_, text| {
                let text = text.trim_end();
                if !text.is_empty() {
                    on_choice(text);
                }
            })
            .await
            .map_err(|e| e.to_string())?;
        let mut seen = HashSet::new();
        let texts: Vec<String> = streamed
            .choices
            .iter()
            .map(|(_, text)| text.trim_end())
            .filter(|text| !text.is_empty() && seen.insert(text.trim()))
            .map(str::to_string)
            .collect();
        if streamed.complete {
            let mut cache = self.cache.lock().unwrap();
            if cache.generation() == generation {
                cache.insert(key.clone(), request.choices(), texts.clone());
            }
        }
        Ok(texts)
    }

    /// Hands out `texts`, reusing the ids of those already announced.
    fn items(
        &self,
        job: &Arc<Job>,
        model: &str,
        texts: Vec<String>,
        announced: &HashMap<String, String>,
    ) -> Vec<CompletionItem> {
        let mut sources = self.sources.lock().unwrap();
        // Suggestions for an earlier version cannot get displayed anymore, and
        // each version kept is a copy of the whole document.
        sources.retain(|s| s.job.uri != job.uri || Arc::ptr_eq(&s.job.text, &job.text));
        texts
            .into_iter()
            .map(|text| {
                let uuid = match announced.get(&text) {
                    Some(uuid) => uuid.clone(),
                    None => {
                        let uuid = uuid::Uuid::new_v4().to_string();
                        if sources.len() >= MAX_SOURCES {
                            sources.pop_front();
                        }
                        sources.push_back(Source {
                            uuid: uuid.clone(),
                            job: job.clone(),
                            model: model.to_string(),
                            text: text.clone(),
                        });
                        uuid
                    }
                };
                item(job, uuid, text)
            })
            .collect()
    }

    async fn completions(
        &self,
        id: i64,
        p: GetCompletionsParams,
    ) -> Result<Vec<CompletionItem>, String> {
        let Some(job) = self.job(p).await else {
            return Ok(Vec::new());
        };
        let job = Arc::new(job);
        let session = self.ensure_session().await?;
        if self
            .may_send(&session, &job.uri, &job.path, &job.text)
            .await
            != Verdict::Allowed
        {
            return Ok(Vec::new());
        }
        let (client, cfg) = self.connection().await;
        let preferred = self.preferences.lock().unwrap().model.clone();
        let model = self
            .models
            .select(&client, &cfg, &session, &preferred, &self.logger());
        let key = job.key(&model);
        let wanted = completion::choices_for(job.explicit);
        let mut cached = self.cache.lock().unwrap().lookup(&key, wanted);
        if cached.is_none() {
            let running = self
                .prefetch
                .lock()
                .unwrap()
                .as_ref()
                .filter(|p| p.key == key && wanted == 1)
                .map(|p| p.done.clone());
            if let Some(mut done) = running {
                while done.changed().await.is_ok() {}
                cached = self.cache.lock().unwrap().lookup(&key, wanted);
            }
        }
        if let Some(texts) = cached {
            return Ok(self.items(&job, &model, texts, &HashMap::new()));
        }

        let mut announced = HashMap::new();
        let texts = self
            .fetch(&session, &job, &model, |text| {
                if announced.is_empty() && wanted > 1 {
                    let items = self.items(&job, &model, vec![text.to_string()], &announced);
                    announced.insert(text.to_string(), items[0].uuid.clone());
                    self.send(
                        json!({"method": "partialCompletions",
                               "params": {"id": id, "completions": items}})
                        .to_string(),
                    );
                }
            })
            .await?;
        Ok(self.items(&job, &model, texts, &announced))
    }

    /// Anticipates that the displayed suggestion gets accepted.
    async fn suggestion_shown(self: &Arc<Self>, uuid: &str) {
        let Some(session) = self.session.lock().await.clone() else {
            return;
        };
        // Do not use up a quota on requests which may never be needed.
        if session.limited_quota {
            return;
        }
        let Some((from, model, suggestion)) = self
            .sources
            .lock()
            .unwrap()
            .iter()
            .find(|s| s.uuid == uuid)
            .map(|s| (s.job.clone(), s.model.clone(), s.text.clone()))
        else {
            return;
        };
        let job = from.accepted(&suggestion);
        let key = job.key(&model);
        if self.cache.lock().unwrap().lookup(&key, 1).is_some() {
            return;
        }
        let cancel = CancellationToken::new();
        let (done_tx, done) = watch::channel(());
        {
            let mut slot = self.prefetch.lock().unwrap();
            if slot.as_ref().is_some_and(|p| p.key == key) {
                return;
            }
            if let Some(previous) = slot.replace(Prefetch {
                key,
                cancel: cancel.clone(),
                done,
                from,
                suggestion,
            }) {
                previous.cancel.cancel();
            }
        }
        let state = self.clone();
        tokio::spawn(async move {
            let work = async {
                if state
                    .may_send(&session, &job.uri, &job.path, &job.text)
                    .await
                    == Verdict::Allowed
                {
                    if let Err(e) = state.fetch(&session, &job, &model, |_| {}).await {
                        state.log("debug", &format!("prefetch failed: {}", e));
                    }
                }
            };
            tokio::select! {
                _ = cancel.cancelled() => {}
                _ = work => {}
            }
            drop(done_tx);
        });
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
            match parse(req.params) {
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
                        use_open_file_context: params.use_open_file_context,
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
            state.documents.lock().await.open(
                p.uri,
                p.language_id,
                p.relative_path,
                p.version,
                p.text,
            );
        }
        "documentChange" => {
            let p: DocumentChangeParams = params!();
            let text =
                state
                    .documents
                    .lock()
                    .await
                    .change(&p.uri, p.version, p.text, Instant::now());
            if let Some(text) = text {
                let mut slot = state.prefetch.lock().unwrap();
                if slot
                    .as_ref()
                    .is_some_and(|f| f.from.uri == p.uri && !f.matches(&text))
                {
                    if let Some(prefetch) = slot.take() {
                        prefetch.cancel.cancel();
                    }
                }
            }
        }
        "documentClose" => {
            let p: DocumentCloseParams = params!();
            state.documents.lock().await.close(&p.uri);
            state.sources.lock().unwrap().retain(|s| s.job.uri != p.uri);
            state.tokens.lock().unwrap().remove(&p.uri);
            state.next_edits.close(&p.uri);
        }
        "cancel" => {
            let p: CancelParams = params!();
            if let Some(t) = state.cancellations.lock().await.get(&p.id) {
                t.cancel();
            }
        }
        "suggestionShown" => {
            let p: SuggestionShownParams = params!();
            state.suggestion_shown(&p.uuid).await;
        }
        "nextEditDismissed" => {
            let p: NextEditDismissedParams = params!();
            state.next_edits.dismiss(&p.id);
        }
        "checkStatus" | "signInInitiate" | "signInConfirm" | "signOut" | "getCompletions"
        | "getNextEdit" | "listModels" => {
            let st = state.clone();
            let method = req.method.clone();
            let params = req.params;
            // Registered here so that a cancel request which follows at once
            // cannot get lost.
            let cancel = CancellationToken::new();
            state.cancellations.lock().await.insert(id, cancel.clone());
            if method == "getNextEdit" {
                if let Some(uri) = params.get("uri").and_then(Value::as_str) {
                    state.next_edits.supersede(uri, cancel.clone());
                }
            }
            tokio::spawn(async move {
                let abortable = ["getCompletions", "getNextEdit", "listModels"];
                let result = if abortable.contains(&method.as_str()) {
                    tokio::select! {
                        biased;
                        _ = cancel.cancelled() => Err((ERR_CANCELLED, "cancelled".to_string())),
                        r = handle_async(&st, id, &method, params, &cancel) => r,
                    }
                } else {
                    handle_async(&st, id, &method, params, &cancel).await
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
    id: i64,
    method: &str,
    params: Value,
    cancel_token: &CancellationToken,
) -> AsyncResult {
    let internal = |e| (ERR_INTERNAL, e);
    match method {
        "checkStatus" => {
            let p: CheckStatusParams = parse(params).map_err(|e| (ERR_INVALID_PARAMS, e))?;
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
            let p: SignInConfirmParams = parse(params).map_err(|e| (ERR_INVALID_PARAMS, e))?;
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
            let p: GetCompletionsParams = parse(params).map_err(|e| (ERR_INVALID_PARAMS, e))?;
            let completions = state.completions(id, p).await.map_err(internal)?;
            Ok(json!(CompletionsResult { completions }))
        }
        "getNextEdit" => {
            let p: GetNextEditParams = parse(params).map_err(|e| (ERR_INVALID_PARAMS, e))?;
            let edit = state.next_edit(p).await.map_err(internal)?;
            Ok(json!(NextEditResult { edit }))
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
