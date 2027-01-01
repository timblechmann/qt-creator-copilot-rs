use super::*;
use crate::nes_prompt::{JUMP_SYSTEM_PROMPT, SYSTEM_PROMPT};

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
    // Later outcomes tell why there is nothing, too.
    let why = "no next edit suggestions: no model for xtab275 offered";
    assert_eq!(
        outcomes(&h),
        [1, 2].map(|line| format!("next edit for main.cpp at line {line}: {why}"))
    );
    assert!(h.logs.iter().all(|(level, _)| level == "debug"));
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
    let line = outcomes(&h).pop().unwrap();
    assert!(
        line.contains("line 1: answer ignored (dismissed)"),
        "{line}"
    );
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

const JUMP_MODEL: &str = "jump-1";

/// `count` indented lines, `line {i};`.
fn numbered(count: usize) -> Vec<String> {
    (0..count).map(|i| format!("    line {i};")).collect()
}

async fn serve_both_models(h: &mut Harness) {
    let conn = h.server.next().await;
    assert_eq!(conn.path, "/proxy/models");
    conn.ok(models(&[
        ("CursorJumpChat", JUMP_MODEL, ""),
        ("NESChat", NES_MODEL, "xtab275"),
        ("CursorJumpChat", "jump-2", ""),
    ]))
    .await;
}

/// Answers the request for a rewrite with the lines unchanged.
async fn nothing_to_edit(h: &mut Harness) {
    let conn = chat(h).await;
    let window = conn.json()["prediction"]["content"]
        .as_str()
        .unwrap()
        .to_string();
    stream(conn, &window, Some("stop")).await;
}

async fn jump_chat(h: &mut Harness) -> Conn {
    let conn = chat(h).await;
    assert_eq!(conn.json()["model"], JUMP_MODEL);
    conn
}

/// Answers the request for a rewrite with `from` replaced by `to`.
async fn edit_window_of(h: &mut Harness, from: &str, to: &str) {
    let conn = chat(h).await;
    assert_eq!(conn.json()["model"], NES_MODEL);
    let window = conn.json()["prediction"]["content"]
        .as_str()
        .unwrap()
        .replace(from, to);
    stream(conn, &window, Some("stop")).await;
}

/// `main.cpp` with 100 lines and the request at its start, up to the question
/// for the next line.
async fn asked_where(h: &mut Harness) -> (i64, Conn) {
    h.open("main.cpp", &numbered(100).join("\n")).await;
    let id = request(h, "main.cpp", 1, 0, 0).await;
    serve_both_models(h).await;
    nothing_to_edit(h).await;
    (id, jump_chat(h).await)
}

fn edited_line_62() -> Option<(u64, u64, String)> {
    Some((62, 63, "    row 62;\n".to_string()))
}

#[tokio::test]
async fn the_next_edit_away_from_the_cursor() {
    let lines = numbered(100);
    let mut h = ready().await;
    let (id, conn) = asked_where(&mut h).await;
    assert_eq!(conn.header("authorization"), Some("Bearer session"));
    let body = conn.json();
    assert_eq!(body["max_tokens"], 40);
    assert_eq!(body["stream"], true);
    assert!(body.get("prediction").is_none());
    assert_eq!(body["messages"][0]["content"], JUMP_SYSTEM_PROMPT);
    let prompt = prompt_of(&conn);
    // The file is numbered from 0, the area around the cursor is not.
    let current = "<|current_file_content|>\ncurrent_file_path: main.cpp\n0|     line 0;\n\
                   1|     line 1;\n";
    assert!(prompt.contains(current), "{prompt}");
    assert!(
        prompt.contains("99|     line 99;\n<|/current_file_content|>"),
        "{prompt}"
    );
    assert!(
        prompt.contains("<|code_to_edit|>\n<|cursor|>    line 0;\n    line 1;\n"),
        "{prompt}"
    );
    assert!(
        prompt.ends_with("<|/area_around_code_to_edit|>\n```"),
        "{prompt}"
    );
    stream(conn, "<think>hm</think>\n60", Some("stop")).await;

    let conn = chat(&mut h).await;
    let body = conn.json();
    assert_eq!(body["model"], NES_MODEL);
    assert_eq!(body["messages"][0]["content"], SYSTEM_PROMPT);
    assert_eq!(body["prediction"]["content"], lines[58..66].join("\n"));
    let prompt = prompt_of(&conn);
    assert!(prompt.contains("\n    <|cursor|>line 60;\n"), "{prompt}");
    let reply = lines[58..66].join("\n").replace("line 62", "row 62");
    stream(conn, &reply, Some("stop")).await;
    let response = h.response(id).await;
    assert_eq!(edit_of(&response), edited_line_62());

    // Neither question is asked again for the same text and window.
    let id = request(&mut h, "main.cpp", 1, 0, 3).await;
    assert_eq!(edit_of(&h.local_response(id).await), edited_line_62());
    let dismissed = response["result"]["edit"]["id"].clone();
    h.send("nextEditDismissed", json!({"id": dismissed})).await;
    let id = request(&mut h, "main.cpp", 1, 0, 0).await;
    assert_eq!(edit_of(&h.local_response(id).await), None);
    // Nor is the dismissed edit offered again.
    let id = request(&mut h, "main.cpp", 1, 20, 0).await;
    nothing_to_edit(&mut h).await;
    stream(jump_chat(&mut h).await, "60", Some("stop")).await;
    edit_window_of(&mut h, "line 62", "row 62").await;
    assert_eq!(edit_of(&h.local_response(id).await), None);
}

#[tokio::test]
async fn one_jump_per_request() {
    let mut h = ready().await;
    let (id, conn) = asked_where(&mut h).await;
    stream(conn, "60", Some("stop")).await;
    nothing_to_edit(&mut h).await;
    assert_eq!(edit_of(&h.local_response(id).await), None);
    // The outcome is kept, too.
    let id = request(&mut h, "main.cpp", 1, 0, 2).await;
    assert_eq!(edit_of(&h.local_response(id).await), None);
}

#[tokio::test]
async fn no_jump_without_an_answer_for_the_cursor() {
    for (reply, reason) in [("x", Some("length")), ("x", None)] {
        let mut h = ready().await;
        h.open("main.cpp", &numbered(100).join("\n")).await;
        let id = request(&mut h, "main.cpp", 1, 0, 0).await;
        serve_both_models(&mut h).await;
        stream(chat(&mut h).await, reply, reason).await;
        assert_eq!(edit_of(&h.local_response(id).await), None);
    }
    let mut h = ready().await;
    h.open("main.cpp", &numbered(100).join("\n")).await;
    let id = request(&mut h, "main.cpp", 1, 0, 0).await;
    serve_both_models(&mut h).await;
    chat(&mut h).await.reply("500 Oops", "").await;
    assert!(h.local_response(id).await.get("error").is_some());
}

#[tokio::test]
async fn jumps_to_nowhere() {
    // Line 3 was just asked about, and there is no line 100.
    for answer in [
        "somewhere",
        "",
        "100",
        "3",
        "0",
        "other.cpp:60",
        "<think>60",
        "<think>60</think>",
    ] {
        let mut h = ready().await;
        let (id, conn) = asked_where(&mut h).await;
        stream(conn, answer, Some("stop")).await;
        assert_eq!(edit_of(&h.local_response(id).await), None, "{answer:?}");
    }
    // Lines of the file which the model has not been shown.
    let mut h = ready().await;
    h.open("main.cpp", &numbered(2000).join("\n")).await;
    let id = request(&mut h, "main.cpp", 1, 0, 0).await;
    serve_both_models(&mut h).await;
    nothing_to_edit(&mut h).await;
    let conn = jump_chat(&mut h).await;
    assert!(!prompt_of(&conn).contains("line 1500;"));
    stream(conn, "1500", Some("stop")).await;
    assert_eq!(edit_of(&h.local_response(id).await), None);
}

#[tokio::test]
async fn an_edit_taking_back_the_last_one_is_no_jump_target() {
    let mut lines = numbered(100);
    let mut h = ready().await;
    h.open("main.cpp", &lines.join("\n")).await;
    lines[60] = "    changed;".into();
    h.change("main.cpp", 2, &lines.join("\n")).await;
    let id = request(&mut h, "main.cpp", 2, 0, 0).await;
    serve_both_models(&mut h).await;
    nothing_to_edit(&mut h).await;
    stream(jump_chat(&mut h).await, "60", Some("stop")).await;
    edit_window_of(&mut h, "changed;", "line 60;").await;
    assert_eq!(edit_of(&h.local_response(id).await), None);
}

#[tokio::test]
async fn no_jump_without_a_model_for_it() {
    let mut h = ready().await;
    renamed(&mut h).await;
    let id = request(&mut h, "main.cpp", 2, 0, 5).await;
    serve_models(&mut h).await;
    nothing_to_edit(&mut h).await;
    assert_eq!(edit_of(&h.local_response(id).await), None);
    let id = request(&mut h, "main.cpp", 2, 2, 0).await;
    // The window is the same.
    assert_eq!(edit_of(&h.local_response(id).await), None);
    h.change("main.cpp", 3, "int y;\nint b;\nint c;\n").await;
    let id = request(&mut h, "main.cpp", 3, 0, 5).await;
    nothing_to_edit(&mut h).await;
    assert_eq!(edit_of(&h.local_response(id).await), None);
    let why = "nothing to change; no model predicting the next place offered";
    assert_eq!(
        outcomes(&h),
        [
            format!("next edit for main.cpp at line 1: {why}"),
            "next edit for main.cpp at line 3: from cache: nothing to change".to_string(),
            format!("next edit for main.cpp at line 1: {why}"),
        ]
    );
}

#[tokio::test]
async fn an_unknown_endpoint_turns_jumps_off() {
    let mut h = ready().await;
    let (id, conn) = asked_where(&mut h).await;
    conn.reply("404 Not Found", "").await;
    assert_eq!(edit_of(&h.local_response(id).await), None);
    let id = request(&mut h, "main.cpp", 1, 20, 0).await;
    nothing_to_edit(&mut h).await;
    assert_eq!(edit_of(&h.local_response(id).await), None);
    // Until the account or the settings change.
    h.state.next_edits.clear();
    let id = request(&mut h, "main.cpp", 1, 20, 0).await;
    serve_both_models(&mut h).await;
    nothing_to_edit(&mut h).await;
    stream(jump_chat(&mut h).await, "60", Some("stop")).await;
    nothing_to_edit(&mut h).await;
    assert_eq!(edit_of(&h.local_response(id).await), None);
}

#[tokio::test]
async fn a_failed_jump_is_asked_for_again() {
    let mut h = ready().await;
    let (id, conn) = asked_where(&mut h).await;
    conn.reply("500 Oops", "").await;
    let response = h.local_response(id).await;
    assert_eq!(edit_of(&response), None);
    let id = request(&mut h, "main.cpp", 1, 0, 0).await;
    nothing_to_edit(&mut h).await;
    stream(jump_chat(&mut h).await, "60", Some("stop")).await;
    chat(&mut h).await.reply("500 Oops", "").await;
    assert_eq!(edit_of(&h.local_response(id).await), None);
    let id = request(&mut h, "main.cpp", 1, 0, 0).await;
    nothing_to_edit(&mut h).await;
    stream(jump_chat(&mut h).await, "60", Some("stop")).await;
    edit_window_of(&mut h, "line 62", "row 62").await;
    assert_eq!(edit_of(&h.response(id).await), edited_line_62());
}

#[tokio::test]
async fn cancel_aborts_either_request_of_a_jump() {
    let mut h = ready().await;
    let (id, mut conn) = asked_where(&mut h).await;
    conn.start_stream().await;
    h.send("cancel", json!({"id": id})).await;
    assert_eq!(h.response(id).await["error"]["code"], ERR_CANCELLED);
    conn.closed().await;

    let id = request(&mut h, "main.cpp", 1, 0, 0).await;
    nothing_to_edit(&mut h).await;
    stream(jump_chat(&mut h).await, "60", Some("stop")).await;
    let mut conn = chat(&mut h).await;
    conn.start_stream().await;
    // Superseding does the same.
    let second = request(&mut h, "main.cpp", 1, 20, 0).await;
    assert_eq!(h.response(id).await["error"]["code"], ERR_CANCELLED);
    conn.closed().await;
    let mut conn = chat(&mut h).await;
    conn.start_stream().await;
    h.send("cancel", json!({"id": second})).await;
    assert_eq!(h.response(second).await["error"]["code"], ERR_CANCELLED);
    conn.closed().await;
}

/// Requests in `main.cpp` of `h` and returns the bodies of both requests
/// following the one for the cursor.
async fn sent_by_a_jump(h: &mut Harness) -> [String; 2] {
    let mut lines = numbered(100);
    h.open("main.cpp", &lines.join("\n")).await;
    lines[0] = "    int x;".into();
    h.change("main.cpp", 2, &lines.join("\n")).await;
    let id = request(h, "main.cpp", 2, 0, 5).await;
    serve_both_models(h).await;
    nothing_to_edit(h).await;
    let conn = jump_chat(h).await;
    let first = conn.body.clone();
    stream(conn, "60", Some("stop")).await;
    let conn = chat(h).await;
    let second = conn.body.clone();
    stream(conn, "", Some("stop")).await;
    h.response(id).await;
    [first, second]
}

#[tokio::test]
async fn a_jump_sends_only_what_may_be_sent() {
    let mut h = ready().await;
    for (name, language) in [("notes.txt", "plaintext"), (".env", "shellscript")] {
        let params = json!({"uri": h.uri(name), "languageId": language, "relativePath": name,
                            "version": 1, "text": "SECRET=1\n"});
        let id = h.send("documentOpen", params).await;
        h.response(id).await;
        h.change(name, 2, "SECRET=2\n").await;
    }
    h.open("other.cpp", "void other();\n").await;
    h.change("other.cpp", 2, "void VISIBLE();\n").await;
    for body in sent_by_a_jump(&mut h).await {
        assert!(body.contains("VISIBLE"), "{body}");
        for part in ["SECRET", "notes.txt", ".env"] {
            assert!(!body.contains(part), "{part}: {body}");
        }
    }

    let mut h = harness(json!({}), json!({"useOpenFileContext": false})).await;
    h.open("other.cpp", "void other();\n").await;
    h.change("other.cpp", 2, "void SECRET();\n").await;
    for body in sent_by_a_jump(&mut h).await {
        assert!(!body.contains("SECRET"), "{body}");
        assert!(!body.contains("other.cpp"), "{body}");
    }
}

#[tokio::test]
async fn a_jump_respects_content_exclusion() {
    let mut h = excluding().await;
    h.open("secret.cpp", "void f(SECRET);\n").await;
    h.change("secret.cpp", 2, "void f(SECRET2);\n").await;
    let mut lines = numbered(100);
    h.open("main.cpp", &lines.join("\n")).await;
    lines[0] = "    int x;".into();
    h.change("main.cpp", 2, &lines.join("\n")).await;
    let id = request(&mut h, "main.cpp", 2, 0, 5).await;
    let conn = h.server.next().await;
    assert!(conn.path.contains("content_exclusion"), "{}", conn.path);
    conn.ok(exclusion_rules(&["secret.*"])).await;
    serve_both_models(&mut h).await;
    nothing_to_edit(&mut h).await;
    let conn = jump_chat(&mut h).await;
    assert!(!conn.body.contains("SECRET"), "{}", conn.body);
    assert!(!conn.body.contains("secret.cpp"), "{}", conn.body);
    stream(conn, "60", Some("stop")).await;
    let conn = chat(&mut h).await;
    assert!(!conn.body.contains("SECRET"), "{}", conn.body);
    stream(conn, "", Some("stop")).await;
    h.response(id).await;
    // The excluded file itself gets nothing.
    let id = request(&mut h, "secret.cpp", 2, 0, 0).await;
    assert_eq!(edit_of(&h.local_response(id).await), None);
}

/// What the log says became of each request.
fn outcomes(h: &Harness) -> Vec<String> {
    h.logs
        .iter()
        .filter(|(_, m)| m.starts_with("next edit for "))
        .map(|(level, m)| {
            assert_eq!(level, "debug");
            m.clone()
        })
        .collect()
}

/// What the log says after the place of the latest request.
fn outcome(h: &Harness) -> String {
    let line = outcomes(h).pop().expect("no outcome logged");
    let (_, rest) = line.split_once(" at line ").unwrap();
    rest.split_once(": ").unwrap().1.to_string()
}

const COUNTER: &str = "pure_counter.hpp";

/// The header with the counter's member named `member`, used as `used`.
fn counter(used: &str, member: &str) -> String {
    format!(
        "#pragma once\n\nnamespace pure {{\n\nclass Counter {{\npublic:\n    \
         explicit Counter(int start);\n    int next(){{\n        return {used}++;\n    }}\n\n\
         private:\n    int {member};\n}};\n"
    )
}

/// Renames the member only and requests with the cursor behind its name.
async fn rename_member(h: &mut Harness, from: &str, to: &str) -> i64 {
    h.open(COUNTER, &counter(from, from)).await;
    h.change(COUNTER, 2, &counter(from, to)).await;
    request(h, COUNTER, 2, 12, 8 + to.len() as u32).await
}

fn used_in_line_9(name: &str) -> Option<(u64, u64, String)> {
    Some((8, 9, format!("        return {name}++;\n")))
}

#[tokio::test]
async fn a_rename_is_followed_to_a_use_out_of_reach() {
    for (from, to) in [
        ("valueCounter", "valueCounter2"),
        ("valueCounter2", "valueCounter"),
    ] {
        let mut h = ready().await;
        let id = rename_member(&mut h, from, to).await;
        serve_models(&mut h).await;
        let conn = chat(&mut h).await;
        // Around line 9 rather than the cursor.
        let text = counter(from, to);
        let lines: Vec<&str> = text.split('\n').collect();
        assert_eq!(
            conn.json()["prediction"]["content"],
            lines[6..14].join("\n")
        );
        let prompt = prompt_of(&conn);
        assert!(
            prompt.contains(&format!("return {from}<|cursor|>++;")),
            "{prompt}"
        );
        let reply = lines[6..14]
            .join("\n")
            .replace(&format!("{from}++"), &format!("{to}++"));
        stream(conn, &reply, Some("stop")).await;
        assert_eq!(edit_of(&h.response(id).await), used_in_line_9(to));
        assert_eq!(
            outcomes(&h),
            [format!(
                "next edit for pure_counter.hpp at line 13: renamed {from} to {to}, \
                 asking for line 9; edit of lines 9-9"
            )]
        );
        // Neither the same cursor position nor another one asks again.
        for line in [12, 13, 11] {
            let id = request(&mut h, COUNTER, 2, line, 0).await;
            assert_eq!(edit_of(&h.local_response(id).await), used_in_line_9(to));
        }
        assert_eq!(
            outcome(&h),
            format!("renamed {from} to {to}, line 9 from cache: edit of lines 9-9")
        );
    }
}

#[tokio::test]
async fn without_a_wanted_edit_of_the_use_the_cursor_is_asked_about() {
    let mut h = ready().await;
    let id = rename_member(&mut h, "valueCounter", "valueCounter2").await;
    serve_both_models(&mut h).await;
    nothing_to_edit(&mut h).await;
    nothing_to_edit(&mut h).await;
    // Two requests, and none for the place of the next edit.
    assert_eq!(edit_of(&h.local_response(id).await), None);
    assert_eq!(
        outcome(&h),
        "renamed valueCounter to valueCounter2, asking for line 9; nothing to change; \
         asking for the cursor's lines; nothing to change"
    );
    let id = request(&mut h, COUNTER, 2, 12, 0).await;
    assert_eq!(edit_of(&h.local_response(id).await), None);
    assert_eq!(outcome(&h), "from cache: nothing to change");
    // Elsewhere only the cursor is asked about.
    let id = request(&mut h, COUNTER, 2, 13, 0).await;
    nothing_to_edit(&mut h).await;
    assert_eq!(edit_of(&h.local_response(id).await), None);
    assert_eq!(
        outcome(&h),
        "renamed valueCounter to valueCounter2, line 9 from cache: nothing to change; \
         asking for the cursor's lines; nothing to change"
    );
}

#[tokio::test]
async fn a_dismissed_use_is_not_asked_about_again() {
    let mut h = ready().await;
    let id = rename_member(&mut h, "valueCounter", "valueCounter2").await;
    serve_both_models(&mut h).await;
    edit_window_of(&mut h, "valueCounter++", "valueCounter2++").await;
    let response = h.response(id).await;
    let dismissed = response["result"]["edit"]["id"].clone();
    h.send("nextEditDismissed", json!({"id": dismissed})).await;
    let id = request(&mut h, COUNTER, 2, 13, 0).await;
    nothing_to_edit(&mut h).await;
    assert_eq!(edit_of(&h.local_response(id).await), None);
    assert_eq!(
        outcome(&h),
        "renamed valueCounter to valueCounter2, line 9 from cache: \
         answer ignored (dismissed); asking for the cursor's lines; nothing to change"
    );
    let id = request(&mut h, COUNTER, 2, 13, 1).await;
    assert_eq!(edit_of(&h.local_response(id).await), None);
    assert_eq!(outcome(&h), "from cache: nothing to change");
    // With the cursor at the use itself it is the same place.
    let id = request(&mut h, COUNTER, 2, 8, 0).await;
    assert_eq!(edit_of(&h.local_response(id).await), None);
    assert_eq!(outcome(&h), "from cache: answer ignored (dismissed)");
}

#[tokio::test]
async fn a_rename_is_followed_from_use_to_use() {
    let text = |names: [&str; 4]| {
        let mut lines = numbered(100);
        for (i, name) in names.iter().enumerate() {
            lines[i * 30] = format!("    f({name});");
        }
        lines.join("\n")
    };
    let (a, b) = ("old", "fresh");
    let mut h = ready().await;
    h.open("main.cpp", &text([a, a, a, a])).await;
    let mut names = [b, a, a, a];
    h.change("main.cpp", 2, &text(names)).await;
    let (mut version, mut line) = (2, 0);
    for next in 1..4 {
        let id = request(&mut h, "main.cpp", version, line, 0).await;
        if next == 1 {
            serve_both_models(&mut h).await;
        }
        edit_window_of(&mut h, "f(old)", "f(fresh)").await;
        line = next as u32 * 30;
        assert_eq!(
            edit_of(&h.response(id).await),
            Some((line as u64, line as u64 + 1, "    f(fresh);\n".to_string()))
        );
        // Applying it.
        names[next] = b;
        version += 1;
        h.change("main.cpp", version, &text(names)).await;
    }
    // Nothing has the old name any more.
    let id = request(&mut h, "main.cpp", version, line, 0).await;
    nothing_to_edit(&mut h).await;
    stream(jump_chat(&mut h).await, "nowhere", Some("stop")).await;
    assert_eq!(edit_of(&h.local_response(id).await), None);
    assert_eq!(
        outcome(&h),
        "nothing to change; prediction ignored (not a number)"
    );
}

#[tokio::test]
async fn a_use_in_reach_needs_no_other_request() {
    let mut h = ready().await;
    let mut lines = numbered(100);
    lines[3] = "    f(old);".into();
    lines[60] = "    f(old);".into();
    lines[0] = "    int old;".into();
    h.open("main.cpp", &lines.join("\n")).await;
    lines[0] = "    int fresh;".into();
    h.change("main.cpp", 2, &lines.join("\n")).await;
    let id = request(&mut h, "main.cpp", 2, 0, 0).await;
    serve_both_models(&mut h).await;
    let conn = chat(&mut h).await;
    assert!(prompt_of(&conn).contains("<|cursor|>    int fresh;"));
    let window = conn.json()["prediction"]["content"]
        .as_str()
        .unwrap()
        .to_string();
    stream(conn, &window, Some("stop")).await;
    // The model predicting places is used as usual.
    stream(jump_chat(&mut h).await, "60", Some("stop")).await;
    edit_window_of(&mut h, "f(old)", "f(fresh)").await;
    assert_eq!(
        edit_of(&h.response(id).await),
        Some((60, 61, "    f(fresh);\n".to_string()))
    );
    assert_eq!(
        outcome(&h),
        "nothing to change; predicted line 61; edit of lines 61-61"
    );
}

#[tokio::test]
async fn a_rename_sends_only_what_may_be_sent() {
    let mut h = harness(json!({}), json!({"useOpenFileContext": false})).await;
    h.open("other.cpp", "void other();\n").await;
    h.change("other.cpp", 2, "void SECRET();\n").await;
    let id = rename_member(&mut h, "valueCounter", "valueCounter2").await;
    serve_models(&mut h).await;
    let conn = chat(&mut h).await;
    assert!(!conn.body.contains("SECRET"), "{}", conn.body);
    assert!(!conn.body.contains("other.cpp"), "{}", conn.body);
    stream(conn, "", Some("stop")).await;
    nothing_to_edit(&mut h).await;
    h.response(id).await;

    // An excluded file is not even looked at.
    let mut h = excluding().await;
    let id = rename_member(&mut h, "valueCounter", "valueCounter2").await;
    let conn = h.server.next().await;
    assert!(conn.path.contains("content_exclusion"), "{}", conn.path);
    conn.ok(exclusion_rules(&["*.hpp"])).await;
    assert_eq!(edit_of(&h.local_response(id).await), None);
    assert_eq!(outcome(&h), "excluded");

    let mut h = harness(
        json!({"limited_user_quotas": {"completions": 100}}),
        json!({}),
    )
    .await;
    for line in [13, 9] {
        let id = rename_member(&mut h, "valueCounter", "valueCounter2").await;
        assert_eq!(edit_of(&h.local_response(id).await), None);
        let why = "no next edit suggestions on a plan with a limited quota";
        assert_eq!(outcome(&h), why);
        let id = request(&mut h, COUNTER, 2, line - 1, 0).await;
        assert_eq!(edit_of(&h.local_response(id).await), None);
        assert_eq!(outcome(&h), why);
    }
}

#[tokio::test]
async fn no_renames_in_prose_or_files_holding_secrets() {
    for (name, language) in [("notes.txt", "plaintext"), (".env", "shellscript")] {
        let mut h = ready().await;
        let text = |value: &str| format!("KEY={value}\n\n\n\n\n\n\n\n\n\nuse hunter\n");
        let params = json!({"uri": h.uri(name), "languageId": language, "relativePath": name,
                            "version": 1, "text": text("hunter")});
        let id = h.send("documentOpen", params).await;
        h.response(id).await;
        h.change(name, 2, &text("swordfish")).await;
        let id = request(&mut h, name, 2, 0, 0).await;
        serve_models(&mut h).await;
        let conn = chat(&mut h).await;
        assert!(prompt_of(&conn).contains("<|cursor|>KEY=swordfish"));
        stream(conn, "", Some("stop")).await;
        h.response(id).await;
        for (_, message) in &h.logs {
            for word in ["hunter", "swordfish"] {
                assert!(!message.contains(word), "{message}");
            }
        }
    }
}

#[tokio::test]
async fn the_models_offered_are_logged() {
    let mut h = ready().await;
    renamed(&mut h).await;
    let id = request(&mut h, "main.cpp", 2, 0, 5).await;
    serve_models(&mut h).await;
    nothing_to_edit(&mut h).await;
    h.response(id).await;
    let listed = "next edit models: not-nes (Other, xtab275), unknown (NESChat, patchBased02), \
                  nes-1 (NESChat, xtab275)";
    assert!(h.logs.iter().any(|(_, m)| m == listed), "{:?}", h.logs);
}

#[tokio::test]
async fn every_outcome_is_logged() {
    for (reply, reason, logged) in [
        ("int x;\nint b;\nint c;\n", "stop", "nothing to change"),
        (
            "int x;\n  int  b;\nint c;\n",
            "stop",
            "answer ignored (only whitespace)",
        ),
        (
            "int x;\nint y;\nint c;\n",
            "length",
            "answer ignored (truncated)",
        ),
        (
            "<|code_to_edit|>\nint x;",
            "stop",
            "answer ignored (malformed)",
        ),
        (OLD, "stop", "answer ignored (takes back the last edit)"),
        ("int x;\nint y;\nint c;\n", "stop", "edit of lines 2-2"),
        (
            "int x;\nint b;\nint n;\nint c;\n",
            "stop",
            "insertion before line 3",
        ),
    ] {
        let mut h = ready().await;
        renamed(&mut h).await;
        let id = request(&mut h, "main.cpp", 2, 0, 5).await;
        serve_models(&mut h).await;
        stream(chat(&mut h).await, reply, Some(reason)).await;
        h.response(id).await;
        let expected = format!("next edit for main.cpp at line 1: {logged}");
        let line = &outcomes(&h)[0];
        assert!(line.starts_with(&expected), "{line}");
    }

    let mut h = ready().await;
    renamed(&mut h).await;
    let id = request(&mut h, "main.cpp", 1, 0, 5).await;
    h.local_response(id).await;
    assert_eq!(outcome(&h), "stale document version");
    let id = request(&mut h, "unknown.cpp", 1, 0, 5).await;
    h.local_response(id).await;
    assert_eq!(outcome(&h), "document not open");
    let id = request(&mut h, "main.cpp", 2, 40, 0).await;
    h.local_response(id).await;
    assert_eq!(outcome(&h), "position outside of the document");
    let id = request(&mut h, "main.cpp", 2, 0, 5).await;
    serve_models(&mut h).await;
    let mut conn = chat(&mut h).await;
    conn.start_stream().await;
    h.send("cancel", json!({"id": id})).await;
    h.response(id).await;
    assert_eq!(outcome(&h), "cancelled");
    let id = request(&mut h, "main.cpp", 2, 0, 5).await;
    chat(&mut h).await.reply("500 Oops", "").await;
    h.response(id).await;
    assert_eq!(
        outcome(&h),
        "failed: next edit request failed with HTTP 500 Internal Server Error"
    );
}

#[tokio::test]
async fn unknown_rules_are_logged() {
    let mut h = excluding().await;
    renamed(&mut h).await;
    let id = request(&mut h, "main.cpp", 2, 0, 5).await;
    h.server.next().await.reply("500 Oops", "").await;
    h.local_response(id).await;
    assert_eq!(outcome(&h), "content exclusion rules unknown");
}

#[tokio::test]
async fn why_a_prediction_is_ignored_is_logged() {
    for (answer, reason, why) in [
        ("100", "stop", "prediction ignored (not shown)"),
        ("3", "stop", "prediction ignored (already asked)"),
        ("other.cpp:60", "stop", "prediction ignored (another file)"),
        ("there", "stop", "prediction ignored (not a number)"),
        ("60", "length", "prediction ignored (truncated)"),
    ] {
        let mut h = ready().await;
        let (id, conn) = asked_where(&mut h).await;
        stream(conn, answer, Some(reason)).await;
        h.local_response(id).await;
        assert_eq!(outcome(&h), format!("nothing to change; {why}"));
    }
    let mut h = ready().await;
    let (id, conn) = asked_where(&mut h).await;
    conn.reply("404 Not Found", "").await;
    h.local_response(id).await;
    assert_eq!(
        outcome(&h),
        "nothing to change; prediction failed: next edit request failed with HTTP 404 Not Found"
    );
    let id = request(&mut h, "main.cpp", 1, 20, 0).await;
    nothing_to_edit(&mut h).await;
    h.local_response(id).await;
    assert_eq!(
        outcome(&h),
        "nothing to change; the service cannot predict the next place"
    );
}
