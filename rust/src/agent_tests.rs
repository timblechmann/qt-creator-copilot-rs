use super::*;
use crate::testutil::{MockServer, TempDir};

struct Harness {
    state: Arc<AppState>,
    out: mpsc::UnboundedReceiver<String>,
    server: MockServer,
    dir: TempDir,
    logs: Vec<(String, String)>,
    next_id: i64,
}

const MODEL: &str = "m1";

impl Harness {
    async fn new() -> Self {
        Self::with(json!({}), json!({})).await
    }

    /// `account` extends the token response, `configuration` the configure call.
    async fn with(account: Value, configuration: Value) -> Self {
        let mut server = MockServer::start().await;
        let dir = TempDir::new();
        let store = token::TokenStore::new_with_path(dir.path().join("token.json"));
        store.save("oauth", "user").unwrap();
        let (tx, out) = mpsc::unbounded_channel();
        let state = AppState::new(tx, store);
        let mut params = json!({"githubEnterpriseUrl": server.url});
        for (key, value) in configuration.as_object().unwrap() {
            params[key] = value.clone();
        }
        let mut token = json!({"token": "session", "expires_at": 9999999999u64,
                               "endpoints": {"api": server.url, "proxy": server.url}});
        for (key, value) in account.as_object().unwrap() {
            token[key] = value.clone();
        }
        dispatch_json(&state, 1, "configure", params).await;
        // Establish the session and the model list up front.
        dispatch_json(&state, 2, "listModels", json!({})).await;
        let conn = server.next().await;
        assert_eq!(conn.path, "/api/v3/copilot_internal/v2/token");
        conn.ok(token).await;
        let conn = server.next().await;
        assert_eq!(conn.path, "/models");
        conn.ok(json!({"data": [
            {"id": MODEL, "capabilities": {"type": "completion"}},
            {"id": "m2", "capabilities": {"type": "completion"}},
        ]}))
        .await;
        let mut harness = Self {
            state,
            out,
            server,
            dir,
            logs: Vec::new(),
            next_id: 100,
        };
        harness.response(2).await;
        harness
    }

    async fn send(&mut self, method: &str, params: Value) -> i64 {
        self.next_id += 1;
        dispatch_json(&self.state, self.next_id, method, params).await;
        self.next_id
    }

    async fn line(&mut self) -> Value {
        let line = self.out.recv().await.unwrap();
        let value: Value = serde_json::from_str(&line).unwrap();
        if value["method"] == "log" {
            self.logs.push((
                value["params"]["level"].as_str().unwrap().to_string(),
                value["params"]["message"].as_str().unwrap().to_string(),
            ));
        }
        value
    }

    async fn response(&mut self, id: i64) -> Value {
        loop {
            let value = self.line().await;
            if value.get("method").is_none() && value["id"] == id {
                return value;
            }
        }
    }

    /// The response to `id`, which must not need the server.
    async fn local_response(&mut self, id: i64) -> Value {
        let mut server = std::mem::replace(&mut self.server, MockServer::start().await);
        let response = tokio::select! {
            response = self.response(id) => response,
            conn = server.next() => panic!("unexpected request: {}", conn.path),
        };
        self.server = server;
        response
    }

    fn uri(&self, name: &str) -> String {
        reqwest::Url::from_file_path(self.dir.path().join(name))
            .unwrap()
            .to_string()
    }

    async fn open(&mut self, name: &str, text: &str) {
        let uri = self.uri(name);
        self.send(
            "documentOpen",
            json!({"uri": uri, "languageId": "cpp", "version": 1,
                   "text": text}),
        )
        .await;
    }

    async fn complete_at(&mut self, name: &str, version: i64, line: u32, character: u32) -> i64 {
        let uri = self.uri(name);
        self.send(
            "getCompletions",
            json!({"uri": uri, "version": version,
                   "position": {"line": line, "character": character}}),
        )
        .await
    }
}

async fn dispatch_json(state: &Arc<AppState>, id: i64, method: &str, params: Value) {
    let line = json!({"id": id, "method": method, "params": params}).to_string();
    handle_line(state, &line).await;
}

fn texts(response: &Value) -> Vec<&str> {
    response["result"]["completions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["text"].as_str().unwrap())
        .collect()
}

#[tokio::test]
async fn request_parameters() {
    let mut h = Harness::with(json!({}), json!({"model": "m2"})).await;
    let uri = h.uri("a.cpp");
    h.open("a.cpp", "void f() {\n\n    g();\n}\n").await;
    for (explicit, n, temperature) in [(false, 1, 0.0), (true, 3, 0.2)] {
        let id = h
            .send(
                "getCompletions",
                json!({"uri": uri, "version": 1, "explicit": explicit,
                       "position": {"line": 1, "character": 0}}),
            )
            .await;
        let conn = h.server.next().await;
        assert_eq!(conn.path, "/v1/engines/m2/completions");
        let body = conn.json();
        assert_eq!(body["n"], n);
        assert_eq!(body["temperature"], temperature);
        assert_eq!(body["prompt"], "void f() {\n");
        assert_eq!(body["extra"]["next_indent"], 4);
        conn.complete(&["    x();\n"]).await;
        assert_eq!(texts(&h.response(id).await), ["    x();"]);
    }
}

#[tokio::test]
async fn cancel_right_after_the_request() {
    let mut h = Harness::new().await;
    h.open("a.cpp", "int ").await;
    let id = h.complete_at("a.cpp", 1, 0, 4).await;
    h.send("cancel", json!({"id": id})).await;
    let response = h.local_response(id).await;
    assert_eq!(response["error"]["code"], ERR_CANCELLED);
    assert!(h.logs.iter().all(|(level, _)| level == "debug"));
}

#[tokio::test]
async fn cancel_aborts_the_http_request() {
    let mut h = Harness::new().await;
    h.open("a.cpp", "int ").await;
    let id = h.complete_at("a.cpp", 1, 0, 4).await;
    let mut conn = h.server.next().await;
    conn.start_stream().await;
    h.send("cancel", json!({"id": id})).await;
    assert_eq!(h.response(id).await["error"]["code"], ERR_CANCELLED);
    conn.closed().await;
}
