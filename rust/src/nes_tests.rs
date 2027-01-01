use super::*;
use crate::nes_prompt::SYSTEM_PROMPT;

const NES_MODEL: &str = "nes-1";

fn models(strategies: &[(&str, &str, &str)]) -> Value {
    let models: Vec<Value> = strategies
        .iter()
        .map(|(service, name, strategy)| {
            json!({"serviceType": service, "name": name, "provider": "p",
                   "capabilities": {"promptStrategy": strategy}})
        })
        .collect();
    json!({ "models": models })
}

/// A harness whose proxy is told apart from the API.
async fn harness(account: Value, configuration: Value) -> Harness {
    let mut server = MockServer::start().await;
    let proxy = format!("{}/proxy", server.url);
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
                           "endpoints": {"api": server.url, "proxy": proxy}});
    for (key, value) in account.as_object().unwrap() {
        token[key] = value.clone();
    }
    dispatch_json(&state, 1, "configure", params).await;
    dispatch_json(&state, 2, "checkStatus", json!({})).await;
    server.next().await.ok(token).await;
    let mut harness = Harness {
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

async fn ready() -> Harness {
    harness(json!({}), json!({})).await
}

async fn request(h: &mut Harness, name: &str, version: i64, line: u32, character: u32) -> i64 {
    let uri = h.uri(name);
    h.send(
        "getNextEdit",
        json!({"uri": uri, "version": version,
               "position": {"line": line, "character": character}}),
    )
    .await
}

async fn serve_models(h: &mut Harness) {
    let conn = h.server.next().await;
    assert_eq!(conn.path, "/proxy/models");
    assert_eq!(conn.header("authorization"), Some("Bearer session"));
    conn.ok(models(&[
        ("Other", "not-nes", "xtab275"),
        ("NESChat", "unknown", "patchBased02"),
        ("NESChat", NES_MODEL, "xtab275"),
    ]))
    .await;
}

fn chunk(content: &str, reason: Option<&str>) -> String {
    let value = json!({"choices": [{"index": 0, "delta": {"content": content},
                                    "finish_reason": reason}]});
    format!("data: {value}\n\n")
}

/// Streams `reply` in small pieces, which split lines and events.
async fn stream(mut conn: Conn, reply: &str, reason: Option<&str>) {
    conn.start_stream().await;
    let chars: Vec<char> = reply.chars().collect();
    let mut events = String::new();
    for piece in chars.chunks(3) {
        events += &chunk(&piece.iter().collect::<String>(), None);
    }
    events += &chunk("", reason);
    events += "data: [DONE]\n\n";
    for bytes in events.as_bytes().chunks(17) {
        conn.chunk(bytes).await;
    }
    conn.end_stream().await;
}

async fn chat(h: &mut Harness) -> Conn {
    let conn = h.server.next().await;
    assert_eq!(conn.path, "/proxy/chat/completions");
    conn
}

fn prompt_of(conn: &Conn) -> String {
    conn.json()["messages"][1]["content"]
        .as_str()
        .unwrap()
        .to_string()
}

fn edit_of(response: &Value) -> Option<(u64, u64, String)> {
    assert!(response.get("error").is_none(), "{response}");
    let edit = &response["result"]["edit"];
    if edit.is_null() {
        return None;
    }
    Some((
        edit["startLine"].as_u64().unwrap(),
        edit["endLine"].as_u64().unwrap(),
        edit["text"].as_str().unwrap().to_string(),
    ))
}

const OLD: &str = "int a;\nint b;\nint c;\n";

/// `main.cpp` after the user has renamed `a`, with the models known.
async fn renamed(h: &mut Harness) {
    h.open("main.cpp", OLD).await;
    h.change("main.cpp", 2, "int x;\nint b;\nint c;\n").await;
}

/// Requests for the renamed document and lets the model answer `reply`.
async fn answer(reply: &str, reason: Option<&str>) -> Option<(u64, u64, String)> {
    let mut h = ready().await;
    renamed(&mut h).await;
    let id = request(&mut h, "main.cpp", 2, 0, 5).await;
    serve_models(&mut h).await;
    stream(chat(&mut h).await, reply, reason).await;
    edit_of(&h.response(id).await)
}

#[tokio::test]
async fn prompt_and_request() {
    let mut h = ready().await;
    h.open("other.cpp", "void other();\n").await;
    h.change("other.cpp", 2, "void renamed();\n").await;
    renamed(&mut h).await;
    let id = request(&mut h, "main.cpp", 2, 0, 5).await;
    serve_models(&mut h).await;
    let conn = chat(&mut h).await;
    assert_eq!(conn.header("authorization"), Some("Bearer session"));
    assert_eq!(conn.header("openai-intent"), Some("conversation-other"));
    assert!(conn.header("x-request-id").is_some());
    let body = conn.json();
    assert_eq!(body["model"], NES_MODEL);
    assert_eq!(body["stream"], true);
    assert_eq!(body["temperature"], 0);
    assert!(body.get("max_tokens").is_none());
    assert_eq!(body["prediction"]["content"], "int x;\nint b;\nint c;\n");
    assert_eq!(body["messages"][0]["content"], SYSTEM_PROMPT);
    let prompt = prompt_of(&conn);
    let expected = "```\n<|recently_viewed_code_snippets|>\n\
        <|recently_viewed_code_snippet|>\ncode_snippet_file_path: other.cpp\nvoid renamed();\n\n\
        <|/recently_viewed_code_snippet|>\n<|/recently_viewed_code_snippets|>\n\n\
        <|current_file_content|>\ncurrent_file_path: main.cpp\nint x;\nint b;\nint c;\n\n\
        <|/current_file_content|>\n\n<|edit_diff_history|>\n\
        --- other.cpp\n+++ other.cpp\n@@ -0,1 +0,1 @@\n-void other();\n+void renamed();\n\n\
        --- main.cpp\n+++ main.cpp\n@@ -0,1 +0,1 @@\n-int a;\n+int x;\n\n<|/edit_diff_history|>\n\n\
        <|area_around_code_to_edit|>\n<|code_to_edit|>\nint x<|cursor|>;\nint b;\nint c;\n\n\
        <|/code_to_edit|>\n<|/area_around_code_to_edit|>\n```\n\n\
        The developer was working on a section of code within the tags `code_to_edit` in the file \
        located at `main.cpp`.";
    assert!(prompt.starts_with(expected), "{prompt}");
    assert!(prompt.ends_with("Do not be lazy."), "{prompt}");
    stream(conn, "int x;\nint y;\nint c;\n", Some("stop")).await;
    assert_eq!(
        edit_of(&h.response(id).await),
        Some((1, 2, "int y;\n".to_string()))
    );
}

#[tokio::test]
async fn edits_are_lines_of_the_document() {
    let lines: Vec<String> = (0..20).map(|i| format!("line {i};")).collect();
    let mut h = ready().await;
    h.open("main.cpp", &lines.join("\n")).await;
    let id = request(&mut h, "main.cpp", 1, 10, 0).await;
    serve_models(&mut h).await;
    let conn = chat(&mut h).await;
    let window = &lines[8..16];
    assert_eq!(conn.json()["prediction"]["content"], window.join("\n"));
    let mut reply = window.to_vec();
    reply.remove(3);
    stream(conn, &reply.join("\n"), Some("stop")).await;
    assert_eq!(
        edit_of(&h.response(id).await),
        Some((11, 12, String::new()))
    );
}

#[tokio::test]
async fn rejected_replies() {
    let unchanged = "int x;\nint b;\nint c;\n";
    for (reply, reason) in [
        (unchanged, Some("stop")),
        ("int x;\n  int  b;\nint c;\n", Some("stop")),
        ("int x;\nint y;\nint c;\n", Some("length")),
        ("int x;\nint y;\nint c;\n", Some("content_filter")),
        ("int x;\nint y;\nint c;\n", None),
        ("", Some("stop")),
        ("<|code_to_edit|>\nint x;\n<|/code_to_edit|>", Some("stop")),
        // Takes back what the user has just done.
        (OLD, Some("stop")),
    ] {
        assert_eq!(answer(reply, reason).await, None, "{reply:?} {reason:?}");
    }
    // While another change is wanted, only the taking back is left out.
    assert_eq!(
        answer("int a;\nint b;\nint z;\n", Some("stop")).await,
        Some((2, 3, "int z;\n".to_string()))
    );
}

#[tokio::test]
async fn a_broken_stream_gives_nothing() {
    let mut h = ready().await;
    renamed(&mut h).await;
    let id = request(&mut h, "main.cpp", 2, 0, 5).await;
    serve_models(&mut h).await;
    let mut conn = chat(&mut h).await;
    conn.start_stream().await;
    conn.chunk(chunk("int x;\nint y;", None).as_bytes()).await;
    conn.end_stream().await;
    assert_eq!(edit_of(&h.response(id).await), None);
}

#[tokio::test]
async fn off_without_a_supported_model() {
    let mut h = ready().await;
    renamed(&mut h).await;
    let id = request(&mut h, "main.cpp", 2, 0, 5).await;
    let conn = h.server.next().await;
    assert_eq!(conn.path, "/proxy/models");
    conn.ok(models(&[("NESChat", "n", "patchBased02")])).await;
    assert_eq!(edit_of(&h.response(id).await), None);
    let id = request(&mut h, "main.cpp", 2, 1, 0).await;
    assert_eq!(edit_of(&h.local_response(id).await), None);
    let logged: Vec<_> = h
        .logs
        .iter()
        .filter(|(_, m)| m.contains("no model"))
        .collect();
    assert_eq!(logged.len(), 1);
    assert_eq!(logged[0].0, "debug");
}

#[tokio::test]
async fn nothing_on_a_limited_quota() {
    let mut h = harness(
        json!({"limited_user_quotas": {"completions": 100}}),
        json!({}),
    )
    .await;
    renamed(&mut h).await;
    let id = request(&mut h, "main.cpp", 2, 0, 5).await;
    assert_eq!(edit_of(&h.local_response(id).await), None);
}

#[tokio::test]
async fn cancel_and_supersede_abort_the_request() {
    let mut h = ready().await;
    renamed(&mut h).await;
    let first = request(&mut h, "main.cpp", 2, 0, 5).await;
    serve_models(&mut h).await;
    let mut conn = chat(&mut h).await;
    conn.start_stream().await;
    let second = request(&mut h, "main.cpp", 2, 1, 0).await;
    assert_eq!(h.response(first).await["error"]["code"], ERR_CANCELLED);
    conn.closed().await;
    let mut conn = chat(&mut h).await;
    conn.start_stream().await;
    h.send("cancel", json!({"id": second})).await;
    assert_eq!(h.response(second).await["error"]["code"], ERR_CANCELLED);
    conn.closed().await;
}

#[tokio::test]
async fn cached_and_dismissed_answers() {
    let mut h = ready().await;
    renamed(&mut h).await;
    let id = request(&mut h, "main.cpp", 2, 0, 5).await;
    serve_models(&mut h).await;
    let reply = "int x;\nint y;\nint c;\n";
    stream(chat(&mut h).await, reply, Some("stop")).await;
    let response = h.response(id).await;
    let expected = Some((1, 2, "int y;\n".to_string()));
    assert_eq!(edit_of(&response), expected);
    // The same text again, as after undoing, needs no request.
    let id = request(&mut h, "main.cpp", 2, 0, 3).await;
    assert_eq!(edit_of(&h.local_response(id).await), expected);
    let dismissed = response["result"]["edit"]["id"].clone();
    h.send("nextEditDismissed", json!({"id": dismissed})).await;
    let id = request(&mut h, "main.cpp", 2, 0, 5).await;
    assert_eq!(edit_of(&h.local_response(id).await), None);
    // Nor is it offered when the model comes up with it again.
    h.change("main.cpp", 3, "int xx;\nint b;\nint c;\n").await;
    let id = request(&mut h, "main.cpp", 3, 0, 6).await;
    stream(
        chat(&mut h).await,
        "int xx;\nint y;\nint c;\n",
        Some("stop"),
    )
    .await;
    assert_eq!(edit_of(&h.response(id).await), None);
}

#[tokio::test]
async fn context_from_open_files_can_be_turned_off_for_next_edits() {
    let mut h = harness(json!({}), json!({"useOpenFileContext": false})).await;
    h.open("other.cpp", "void other();\n").await;
    h.change("other.cpp", 2, "void SECRET();\n").await;
    renamed(&mut h).await;
    let id = request(&mut h, "main.cpp", 2, 0, 5).await;
    serve_models(&mut h).await;
    let conn = chat(&mut h).await;
    assert!(!conn.body.contains("SECRET"), "{}", conn.body);
    assert!(!conn.body.contains("other.cpp"), "{}", conn.body);
    assert!(conn.body.contains("+int x;"), "{}", conn.body);
    stream(conn, "", Some("stop")).await;
    h.response(id).await;
}

#[tokio::test]
async fn plaintext_and_sensitive_files_are_not_context() {
    let mut h = ready().await;
    for (name, language) in [("notes.txt", "plaintext"), (".env", "shellscript")] {
        let params = json!({"uri": h.uri(name), "languageId": language, "relativePath": name,
                            "version": 1, "text": "SECRET=1\n"});
        let id = h.send("documentOpen", params).await;
        h.response(id).await;
        h.change(name, 2, "SECRET=2\n").await;
    }
    renamed(&mut h).await;
    let id = request(&mut h, "main.cpp", 2, 0, 5).await;
    serve_models(&mut h).await;
    let conn = chat(&mut h).await;
    for part in ["SECRET", "notes.txt", ".env"] {
        assert!(!conn.body.contains(part), "{part}: {}", conn.body);
    }
    stream(conn, "", Some("stop")).await;
    h.response(id).await;
}

async fn excluding() -> Harness {
    harness(json!({"copilotignore_enabled": true}), json!({})).await
}

#[tokio::test]
async fn excluded_files_are_never_sent_for_next_edits() {
    let mut h = excluding().await;
    h.open("secret.cpp", "void f(SECRET);\n").await;
    h.change("secret.cpp", 2, "void f(SECRET2);\n").await;
    renamed(&mut h).await;
    let id = request(&mut h, "main.cpp", 2, 0, 5).await;
    let conn = h.server.next().await;
    assert!(conn.path.contains("content_exclusion"), "{}", conn.path);
    conn.ok(exclusion_rules(&["secret.*"])).await;
    serve_models(&mut h).await;
    let conn = chat(&mut h).await;
    assert!(!conn.body.contains("SECRET"), "{}", conn.body);
    assert!(!conn.body.contains("secret.cpp"), "{}", conn.body);
    stream(conn, "", Some("stop")).await;
    h.response(id).await;
    // The excluded file itself gets nothing.
    let id = request(&mut h, "secret.cpp", 2, 0, 0).await;
    assert_eq!(edit_of(&h.local_response(id).await), None);
}

#[tokio::test]
async fn unknown_rules_send_nothing() {
    let mut h = excluding().await;
    renamed(&mut h).await;
    let id = request(&mut h, "main.cpp", 2, 0, 5).await;
    h.server.next().await.reply("500 Oops", "").await;
    assert_eq!(edit_of(&h.local_response(id).await), None);
}

#[tokio::test]
async fn another_version_of_the_document_gets_nothing() {
    let mut h = ready().await;
    renamed(&mut h).await;
    let id = request(&mut h, "main.cpp", 1, 0, 5).await;
    assert_eq!(edit_of(&h.local_response(id).await), None);
}
