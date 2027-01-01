use super::*;
use crate::testutil::{event, Conn, MockServer, TempDir};

struct Harness {
    state: Arc<AppState>,
    out: mpsc::UnboundedReceiver<String>,
    server: MockServer,
    dir: TempDir,
    logs: Vec<(String, String)>,
    notifications: Vec<Value>,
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
            notifications: Vec::new(),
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
        match value["method"].as_str() {
            Some("log") => self.logs.push((
                value["params"]["level"].as_str().unwrap().to_string(),
                value["params"]["message"].as_str().unwrap().to_string(),
            )),
            Some(_) => self.notifications.push(value.clone()),
            None => {}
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
            json!({"uri": uri, "languageId": "cpp", "relativePath": name, "version": 1,
                   "text": text}),
        )
        .await;
    }

    async fn change(&mut self, name: &str, version: i64, text: &str) {
        let uri = self.uri(name);
        self.send(
            "documentChange",
            json!({"uri": uri, "version": version, "text": text}),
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

    /// Requests at the end of a one line file and lets the server answer.
    async fn suggest(&mut self, name: &str, text: &str, answer: &str) -> (i64, Value) {
        self.open(name, text).await;
        let id = self.complete_at(name, 1, 0, text.len() as u32).await;
        self.server.next().await.complete(&[answer]).await;
        let response = self.response(id).await;
        (id, response)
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

fn context_of(conn: &Conn) -> String {
    conn.json()["extra"]["context"]
        .as_array()
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default()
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
        assert!(conn.header("x-copilot-speculative").is_none());
        let body = conn.json();
        assert_eq!(body["n"], n);
        assert_eq!(body["temperature"], temperature);
        assert_eq!(body["prompt"], "void f() {\n");
        assert_eq!(body["extra"]["next_indent"], 4);
        assert_eq!(body["extra"]["context"][0], "Path: a.cpp\n");
        conn.complete(&["    x();\n"]).await;
        assert_eq!(texts(&h.response(id).await), ["    x();"]);
    }
}

#[tokio::test]
async fn returns_early_and_announces_the_first_choice() {
    let mut h = Harness::new().await;
    h.open("a.cpp", "int ").await;
    let uri = h.uri("a.cpp");
    let id = h
        .send(
            "getCompletions",
            json!({"uri": uri, "version": 1, "explicit": true,
                   "position": {"line": 0, "character": 4}}),
        )
        .await;
    let mut conn = h.server.next().await;
    conn.start_stream().await;
    conn.chunk(event(1, "second", true).as_bytes()).await;
    while h.line().await["method"] != "partialCompletions" {}
    let partial = h.notifications.pop().unwrap();
    assert_eq!(partial["params"]["id"], id);
    assert_eq!(partial["params"]["completions"][0]["text"], "second");
    conn.chunk(event(0, "first", true).as_bytes()).await;
    conn.chunk(event(2, "third", true).as_bytes()).await;
    // Neither [DONE] nor the end of the response has been sent.
    let response = h.response(id).await;
    assert_eq!(texts(&response), ["first", "second", "third"]);
    assert_eq!(
        response["result"]["completions"][1]["uuid"],
        partial["params"]["completions"][0]["uuid"]
    );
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

#[tokio::test]
async fn typing_along_and_undo_are_served_from_the_cache() {
    let mut h = Harness::new().await;
    let (_, response) = h.suggest("a.cpp", "int ", "main()").await;
    assert_eq!(texts(&response), ["main()"]);
    h.change("a.cpp", 2, "int ma").await;
    let id = h.complete_at("a.cpp", 2, 0, 6).await;
    assert_eq!(texts(&h.local_response(id).await), ["in()"]);
    h.change("a.cpp", 3, "int ").await;
    let id = h.complete_at("a.cpp", 3, 0, 4).await;
    assert_eq!(texts(&h.local_response(id).await), ["main()"]);
    // Text which departs from the suggestion needs a new request.
    h.change("a.cpp", 4, "int x").await;
    let id = h.complete_at("a.cpp", 4, 0, 5).await;
    h.server.next().await.complete(&["y"]).await;
    assert_eq!(texts(&h.response(id).await), ["y"]);
    // So does the same text after signing in anew.
    let id = h.send("signOut", json!({})).await;
    h.response(id).await;
    assert!(h
        .state
        .cache
        .lock()
        .unwrap()
        .lookup(&cache_key(&h, "int "), 1)
        .is_none());
}

fn cache_key(h: &Harness, prefix: &str) -> CacheKey {
    CacheKey {
        uri: h.uri("a.cpp"),
        language: "cpp".into(),
        model: MODEL.into(),
        prefix_len: prefix.len(),
        prefix: prefix.into(),
        suffix: String::new(),
    }
}

#[tokio::test]
async fn suggestions_of_earlier_versions_are_forgotten() {
    let mut h = Harness::new().await;
    h.suggest("a.cpp", "int ", "main()").await;
    h.change("a.cpp", 2, "int m").await;
    let id = h.complete_at("a.cpp", 2, 0, 5).await;
    h.response(id).await;
    assert_eq!(h.state.sources.lock().unwrap().len(), 1);
    let uri = h.uri("a.cpp");
    h.send("documentClose", json!({"uri": uri})).await;
    assert!(h.state.sources.lock().unwrap().is_empty());
}

#[tokio::test]
async fn prefetches_what_follows_a_shown_suggestion() {
    let mut h = Harness::new().await;
    let (_, response) = h.suggest("a.cpp", "int ", "x = 1;").await;
    let uuid = response["result"]["completions"][0]["uuid"].clone();
    h.send("suggestionShown", json!({"uuid": uuid})).await;
    let conn = h.server.next().await;
    assert_eq!(conn.header("x-copilot-async"), Some("true"));
    assert_eq!(conn.header("x-copilot-speculative"), Some("true"));
    assert_eq!(conn.json()["prompt"], "int x = 1;");
    assert_eq!(conn.json()["n"], 1);
    // The suggestion is accepted before the answer is there.
    h.change("a.cpp", 2, "int x = 1;").await;
    let id = h.complete_at("a.cpp", 2, 0, 10).await;
    conn.complete(&[" // one"]).await;
    let response = h.local_response(id).await;
    assert_eq!(texts(&response), [" // one"]);
}

#[tokio::test]
async fn prefetch_is_cancelled_on_divergence() {
    let mut h = Harness::new().await;
    let (_, response) = h.suggest("a.cpp", "int ", "x = 1;").await;
    let uuid = response["result"]["completions"][0]["uuid"].clone();
    h.send("suggestionShown", json!({"uuid": uuid})).await;
    let conn = h.server.next().await;
    h.change("a.cpp", 2, "int x").await;
    assert!(h.state.prefetch.lock().unwrap().is_some());
    h.change("a.cpp", 3, "int y").await;
    assert!(h.state.prefetch.lock().unwrap().is_none());
    conn.closed().await;
}

#[tokio::test]
async fn no_prefetch_with_a_limited_quota() {
    let mut h = Harness::with(
        json!({"limited_user_quotas": {"completions": 5}}),
        json!({}),
    )
    .await;
    let (_, response) = h.suggest("a.cpp", "int ", "x = 1;").await;
    let uuid = response["result"]["completions"][0]["uuid"].clone();
    h.send("suggestionShown", json!({"uuid": uuid})).await;
    assert!(h.state.prefetch.lock().unwrap().is_none());
}

#[tokio::test]
async fn context_from_open_files() {
    let mut h = Harness::new().await;
    h.open("widget.cpp", "void paintWidget(QPainter *painter);\n")
        .await;
    h.open("widget.h", "class Widget;\n").await;
    h.open("edited.cpp", "int a;\n").await;
    h.change("edited.cpp", 2, "int abc;\n").await;
    h.open("main.cpp", "paintWidget(painter").await;
    let (uri, header) = (h.uri("main.cpp"), h.uri("widget.h"));
    let params = json!({"uri": uri, "version": 1, "position": {"line": 0, "character": 19},
        "counterpart": {"uri": header, "relativePath": "widget.h"},
        "diagnostics": [{"line": 1, "severity": "error", "message": "expected )"}]});
    let id = h.send("getCompletions", params).await;
    let conn = h.server.next().await;
    assert_eq!(conn.json()["prompt"], "paintWidget(painter");
    let context = context_of(&conn);
    let order = [
        "Path: main.cpp",
        "Consider the following cpp diagnostics from main.cpp:\n1:1 - error: expected )",
        "Compare this snippet from widget.h:\nclass Widget;",
        "Compare this snippet from widget.cpp:\nvoid paintWidget",
        "These are recently edited files.",
        "File: edited.cpp\n@@ -1,2 +1,2 @@\n+int abc;\n-int a;",
        "End of recent edits",
    ];
    let positions: Vec<usize> = order
        .iter()
        .map(|part| {
            context
                .find(part)
                .unwrap_or_else(|| panic!("{part} in {context}"))
        })
        .collect();
    assert!(positions.is_sorted(), "{context}");
    conn.complete(&[")"]).await;
    h.response(id).await;
}

#[tokio::test]
async fn a_long_counterpart_is_sent_in_part() {
    let mut h = Harness::new().await;
    h.open("main.cpp", "paintWidget(painter").await;
    let filler = "unrelated filler words\n".repeat(500);
    let header =
        format!("// Copyright (C) X\n\n{filler}void paintWidget(QPainter *painter);\n{filler}");
    let uri = h.uri("main.cpp");
    let params = json!({"uri": uri, "version": 1, "position": {"line": 0, "character": 19},
        "counterpart": {"uri": h.uri("main.h"), "relativePath": "main.h", "text": header}});
    let id = h.send("getCompletions", params).await;
    let conn = h.server.next().await;
    let context = context_of(&conn);
    assert!(context.contains("void paintWidget(QPainter"), "{context}");
    assert!(!context.contains("Copyright"), "{context}");
    conn.complete(&[")"]).await;
    h.response(id).await;
}

#[tokio::test]
async fn plaintext_files_are_never_context() {
    let mut h = Harness::new().await;
    for name in ["secrets.env", "notes.txt"] {
        let params = json!({"uri": h.uri(name), "languageId": "plaintext", "version": 1,
            "text": "paintWidget(painter"});
        let id = h.send("documentOpen", params).await;
        h.response(id).await;
    }
    let id = h.complete_at("notes.txt", 1, 0, 19).await;
    let conn = h.server.next().await;
    assert!(!context_of(&conn).contains("secrets.env"));
    conn.complete(&[")"]).await;
    h.response(id).await;
}

#[tokio::test]
async fn context_from_open_files_can_be_turned_off() {
    let mut h = Harness::with(json!({}), json!({"useOpenFileContext": false})).await;
    h.open("widget.cpp", "void paintWidget(QPainter *painter);\n")
        .await;
    h.open("edited.cpp", "int a;\n").await;
    h.change("edited.cpp", 2, "int abc;\n").await;
    h.open("main.cpp", "paintWidget(painter").await;
    let uri = h.uri("main.cpp");
    let params = json!({"uri": uri, "version": 1, "position": {"line": 0, "character": 19},
        "counterpart": {"uri": "file:///x.h", "text": "class Secret;"}});
    let id = h.send("getCompletions", params).await;
    let conn = h.server.next().await;
    assert_eq!(context_of(&conn), "Path: main.cpp\n");
    conn.complete(&[")"]).await;
    h.response(id).await;
}

fn exclusion_rules(paths: &[&str]) -> Value {
    json!([{"rules": [{"paths": paths}]}])
}

#[tokio::test]
async fn excluded_files_are_never_sent() {
    let mut h = Harness::with(json!({"copilotignore_enabled": true}), json!({})).await;
    h.open("secret.cpp", "void paintWidget(SECRET);\n").await;
    h.change("secret.cpp", 2, "void paintWidget(SECRET2);\n")
        .await;
    h.open("main.cpp", "paintWidget(painter").await;
    let id = h.complete_at("main.cpp", 1, 0, 19).await;
    let conn = h.server.next().await;
    assert!(conn.path.contains("content_exclusion"), "{}", conn.path);
    conn.ok(exclusion_rules(&["secret.*", "*.h"])).await;
    let conn = h.server.next().await;
    assert!(!conn.body.contains("SECRET"), "{}", conn.body);
    assert!(!conn.body.contains("secret.cpp"), "{}", conn.body);
    conn.complete(&[")"]).await;
    assert_eq!(texts(&h.response(id).await), [")"]);

    // The excluded file itself gets nothing, and nothing is asked for.
    let id = h.complete_at("secret.cpp", 2, 0, 5).await;
    assert!(texts(&h.local_response(id).await).is_empty());
    // Neither does a header passed along as counterpart get through.
    h.change("main.cpp", 2, "paintWidget(x").await;
    let uri = h.uri("main.cpp");
    let header = h.uri("main.h");
    let params = json!({"uri": uri, "version": 2, "position": {"line": 0, "character": 13},
        "counterpart": {"uri": header, "text": "class Hidden;"}});
    let id = h.send("getCompletions", params).await;
    let conn = h.server.next().await;
    assert!(!conn.body.contains("Hidden"), "{}", conn.body);
    conn.complete(&[")"]).await;
    h.response(id).await;
}

#[tokio::test]
async fn unknown_rules_fail_closed_and_warn_once() {
    let mut h = Harness::with(json!({"copilotignore_enabled": true}), json!({})).await;
    h.open("a.cpp", "int ").await;
    let id = h.complete_at("a.cpp", 1, 0, 4).await;
    h.server.next().await.reply("500 Oops", "").await;
    assert!(texts(&h.response(id).await).is_empty());
    let id = h.complete_at("a.cpp", 1, 0, 4).await;
    assert!(texts(&h.local_response(id).await).is_empty());
    let warnings = h.logs.iter().filter(|(level, _)| level == "warn").count();
    assert_eq!(warnings, 1, "{:?}", h.logs);
}

#[path = "nes_tests.rs"]
mod next_edit;
