//! The list of completion models offered to the signed-in account.

use crate::http::{editor_plugin_header, editor_version_header, HttpConfig};
use crate::token::SessionToken;
use serde::{Deserialize, Serialize};
use std::future::Future;
use std::sync::{Arc, Mutex};
use tokio::sync::watch;

pub const FALLBACK_MODEL: &str = "gpt-41-copilot";

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Model {
    pub id: String,
    pub name: String,
    pub preview: bool,
}

#[derive(Deserialize)]
struct ModelsResponse {
    data: Vec<ModelData>,
}

#[derive(Deserialize)]
struct ModelData {
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    preview: bool,
    #[serde(default)]
    capabilities: Capabilities,
}

#[derive(Default, Deserialize)]
struct Capabilities {
    #[serde(default, rename = "type")]
    kind: String,
}

/// A kind of model the service lists.
pub trait Listed: Clone + Send + Sync + 'static {
    const WHAT: &'static str;
    fn id(&self) -> &str;
    /// How the log lists it.
    fn describe(&self) -> String {
        self.id().to_string()
    }
    fn fetch(
        client: &reqwest::Client,
        cfg: &HttpConfig,
        session: &SessionToken,
    ) -> impl Future<Output = Result<Vec<Self>, String>> + Send;
}

impl Listed for Model {
    const WHAT: &'static str = "completion models";

    fn id(&self) -> &str {
        &self.id
    }

    async fn fetch(
        client: &reqwest::Client,
        cfg: &HttpConfig,
        session: &SessionToken,
    ) -> Result<Vec<Self>, String> {
        fetch_models(client, cfg, session).await
    }
}

struct Entry<M> {
    token: String,
    /// None while the fetch is running, and empty if it failed.
    models: watch::Receiver<Option<Vec<M>>>,
}

/// Fetches the model list once per session token, in the background.
pub struct ModelCatalog<M = Model> {
    entry: Mutex<Option<Entry<M>>>,
    /// The last list received, used while the next one is being fetched.
    known: Arc<Mutex<Vec<M>>>,
}

impl<M> Default for ModelCatalog<M> {
    fn default() -> Self {
        Self {
            entry: Mutex::new(None),
            known: Arc::default(),
        }
    }
}

pub type Log = Arc<dyn Fn(&str, &str) + Send + Sync>;

impl<M: Listed> ModelCatalog<M> {
    pub fn clear(&self) {
        let mut entry = self.entry.lock().unwrap();
        *entry = None;
        self.known.lock().unwrap().clear();
    }

    fn subscribe(
        &self,
        client: &reqwest::Client,
        cfg: &HttpConfig,
        session: &SessionToken,
        log: &Log,
    ) -> watch::Receiver<Option<Vec<M>>> {
        let mut entry = self.entry.lock().unwrap();
        if let Some(entry) = entry.as_ref() {
            if entry.token == session.token {
                return entry.models.clone();
            }
        }
        let (tx, rx) = watch::channel(None);
        *entry = Some(Entry {
            token: session.token.clone(),
            models: rx.clone(),
        });
        let (client, cfg, session) = (client.clone(), cfg.clone(), session.clone());
        let log = log.clone();
        let known = self.known.clone();
        tokio::spawn(async move {
            let models = match M::fetch(&client, &cfg, &session).await {
                Ok(models) => {
                    let ids: Vec<String> = models.iter().map(M::describe).collect();
                    log("debug", &format!("{}: {}", M::WHAT, ids.join(", ")));
                    models
                }
                Err(e) => {
                    log("debug", &format!("failed to fetch {}: {}", M::WHAT, e));
                    Vec::new()
                }
            };
            // A list for another account must not outlive it.
            if !models.is_empty() && !tx.is_closed() {
                known.lock().unwrap().clone_from(&models);
            }
            let _ = tx.send(Some(models));
        });
        rx
    }

    /// Waits for the list.
    pub async fn list(
        &self,
        client: &reqwest::Client,
        cfg: &HttpConfig,
        session: &SessionToken,
        log: &Log,
    ) -> Vec<M> {
        let mut rx = self.subscribe(client, cfg, session, log);
        let models = rx
            .wait_for(Option::is_some)
            .await
            .ok()
            .and_then(|models| models.clone());
        models.unwrap_or_default()
    }
}

impl ModelCatalog {
    /// Returns the model to use without waiting for the network.
    pub fn select(
        &self,
        client: &reqwest::Client,
        cfg: &HttpConfig,
        session: &SessionToken,
        preferred: &str,
        log: &Log,
    ) -> String {
        let rx = self.subscribe(client, cfg, session, log);
        let current = rx.borrow();
        match current.as_deref() {
            Some(models) if !models.is_empty() => pick(models, preferred),
            _ => pick(&self.known.lock().unwrap(), preferred),
        }
    }
}

pub fn pick(models: &[Model], preferred: &str) -> String {
    models
        .iter()
        .find(|m| m.id == preferred)
        .or_else(|| models.first())
        .map_or_else(|| FALLBACK_MODEL.to_string(), |m| m.id.clone())
}

async fn fetch_models(
    client: &reqwest::Client,
    cfg: &HttpConfig,
    session: &SessionToken,
) -> Result<Vec<Model>, String> {
    let url = format!("{}/models", session.api_endpoint.trim_end_matches('/'));
    let mut req = client
        .get(url)
        .header("Authorization", format!("Bearer {}", session.token))
        .header("Copilot-Integration-Id", "vscode-chat");
    let ev = editor_version_header(cfg);
    if !ev.is_empty() {
        req = req.header("Editor-Version", ev);
    }
    let ep = editor_plugin_header(cfg);
    if !ep.is_empty() {
        req = req.header("Editor-Plugin-Version", ep);
    }
    let response = req.send().await.map_err(|e| e.to_string())?;
    if !response.status().is_success() {
        return Err(format!("HTTP {}", response.status()));
    }
    let body: ModelsResponse = response.json().await.map_err(|e| e.to_string())?;
    Ok(body
        .data
        .into_iter()
        .filter(|m| m.capabilities.kind == "completion")
        .map(|m| Model {
            id: m.id,
            name: m.name,
            preview: m.preview,
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::MockServer;
    use serde_json::json;

    fn log() -> Log {
        Arc::new(|_, _| {})
    }

    #[tokio::test]
    async fn selects_and_falls_back() {
        let mut server = MockServer::start().await;
        let cfg = HttpConfig::default();
        let client = crate::http::build_client(&cfg).unwrap();
        let session = SessionToken {
            api_endpoint: server.url.clone(),
            ..SessionToken::for_test("s1")
        };
        let catalog = ModelCatalog::<Model>::default();
        // Nothing is known yet, and the server has not answered.
        assert_eq!(
            catalog.select(&client, &cfg, &session, "b", &log()),
            FALLBACK_MODEL
        );
        let conn = server.next().await;
        assert_eq!(conn.path, "/models");
        assert_eq!(conn.header("authorization"), Some("Bearer s1"));
        conn.ok(json!({"data": [
            {"id": "chat", "capabilities": {"type": "chat"}},
            {"id": "a", "capabilities": {"type": "completion"}},
            {"id": "b", "capabilities": {"type": "completion"}},
        ]}))
        .await;
        let models = catalog.list(&client, &cfg, &session, &log()).await;
        assert_eq!(models.len(), 2);
        assert_eq!(catalog.select(&client, &cfg, &session, "", &log()), "a");
        assert_eq!(catalog.select(&client, &cfg, &session, "b", &log()), "b");
        assert_eq!(catalog.select(&client, &cfg, &session, "zzz", &log()), "a");

        // A new session token refetches; the old list is used meanwhile, also
        // if fetching fails.
        let next = SessionToken {
            token: "s2".into(),
            ..session.clone()
        };
        assert_eq!(catalog.select(&client, &cfg, &next, "b", &log()), "b");
        server.next().await.reply("500 Oops", "").await;
        assert!(catalog.list(&client, &cfg, &next, &log()).await.is_empty());
        assert_eq!(catalog.select(&client, &cfg, &next, "b", &log()), "b");
        // Signing out forgets it.
        catalog.clear();
        assert_eq!(
            catalog.select(&client, &cfg, &next, "b", &log()),
            FALLBACK_MODEL
        );
    }
}
