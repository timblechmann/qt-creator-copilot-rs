use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub const ERR_INVALID_REQUEST: i32 = -32600;
pub const ERR_METHOD_NOT_FOUND: i32 = -32601;
pub const ERR_INVALID_PARAMS: i32 = -32602;
pub const ERR_INTERNAL: i32 = -32000;
pub const ERR_CANCELLED: i32 = -32800;

#[derive(Debug, Deserialize)]
pub struct Request {
    pub id: i64,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

#[derive(Debug, Serialize)]
pub struct RpcError {
    pub code: i32,
    pub message: String,
}

#[derive(Debug, Serialize)]
pub struct Response {
    pub id: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<RpcError>,
}

impl Response {
    pub fn ok(id: i64, result: Value) -> Self {
        Self {
            id,
            result: Some(result),
            error: None,
        }
    }
    pub fn err(id: i64, code: i32, message: impl Into<String>) -> Self {
        Self {
            id,
            result: None,
            error: Some(RpcError {
                code,
                message: message.into(),
            }),
        }
    }
    pub fn to_line(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| "{}".to_string())
    }
}

pub fn log_json(level: &str, message: &str) -> String {
    json!({"method": "log", "params": {"level": level, "message": message}}).to_string()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextPos {
    pub line: u32,
    pub character: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextRange {
    pub start: TextPos,
    pub end: TextPos,
}

fn default_true() -> bool {
    true
}
fn default_tab_size() -> u32 {
    4
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigureParams {
    #[serde(default)]
    pub github_enterprise_url: String,
    #[serde(default)]
    pub proxy: String,
    #[serde(default = "default_true")]
    pub proxy_reject_unauthorized: bool,
    #[serde(default)]
    pub editor_name: String,
    #[serde(default)]
    pub editor_version: String,
    #[serde(default)]
    pub plugin_version: String,
    /// Empty for the service's default.
    #[serde(default)]
    pub model: String,
    #[serde(default = "default_true")]
    pub use_open_file_context: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckStatusParams {
    #[serde(default)]
    pub local_checks_only: bool,
}

#[derive(Debug, Serialize)]
pub struct StatusResult {
    pub status: String,
    pub user: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SignInInitiateResult {
    pub verification_uri: String,
    pub user_code: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SignInConfirmParams {
    pub user_code: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DocumentOpenParams {
    pub uri: String,
    #[serde(default)]
    pub language_id: String,
    #[serde(default)]
    pub relative_path: String,
    pub version: i64,
    pub text: String,
}

#[derive(Debug, Deserialize)]
pub struct DocumentChangeParams {
    pub uri: String,
    pub version: i64,
    pub text: String,
}

#[derive(Debug, Deserialize)]
pub struct DocumentCloseParams {
    pub uri: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetCompletionsParams {
    pub uri: String,
    pub version: i64,
    pub position: TextPos,
    #[serde(default)]
    pub language_id: String,
    #[serde(rename = "tabSize", default = "default_tab_size")]
    pub _tab_size: u32,
    #[serde(rename = "insertSpaces", default = "default_true")]
    pub _insert_spaces: bool,
    /// Full document text, used as a fallback if the document is not in the store.
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub relative_path: String,
    /// Requested by the user rather than by typing.
    #[serde(default)]
    pub explicit: bool,
    #[serde(default)]
    pub diagnostics: Vec<crate::context::Diagnostic>,
    #[serde(default)]
    pub counterpart: Option<Counterpart>,
}

/// The header belonging to a source file, or the other way round.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Counterpart {
    pub uri: String,
    #[serde(default)]
    pub relative_path: String,
    /// Only sent if the file is not open.
    #[serde(default)]
    pub text: String,
}

#[derive(Debug, Deserialize)]
pub struct SuggestionShownParams {
    pub uuid: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CompletionItem {
    pub text: String,
    pub display_text: String,
    pub uuid: String,
    pub position: TextPos,
    pub range: TextRange,
}

#[derive(Debug, Serialize)]
pub struct CompletionsResult {
    pub completions: Vec<CompletionItem>,
}

#[derive(Debug, Deserialize)]
pub struct GetNextEditParams {
    pub uri: String,
    pub version: i64,
    pub position: TextPos,
}

/// Replaces the lines `start_line..end_line` with those of `text`.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NextEdit {
    pub id: String,
    pub start_line: usize,
    pub end_line: usize,
    pub text: String,
}

#[derive(Debug, Serialize)]
pub struct NextEditResult {
    pub edit: Option<NextEdit>,
}

#[derive(Debug, Deserialize)]
pub struct NextEditDismissedParams {
    pub id: String,
}

#[derive(Debug, Deserialize)]
pub struct CancelParams {
    pub id: i64,
}

#[cfg(test)]
mod tests {
    use super::*;
    fn _consts() {
        assert_eq!(ERR_INVALID_REQUEST, -32600);
        assert_eq!(ERR_METHOD_NOT_FOUND, -32601);
        assert_eq!(ERR_INVALID_PARAMS, -32602);
        assert_eq!(ERR_CANCELLED, -32800);
    }
    #[test]
    fn log_notification_shape() {
        let s = log_json("info", "hello");
        let v: Value = serde_json::from_str(&s).unwrap();
        assert_eq!(v["method"], "log");
        assert_eq!(v["params"]["level"], "info");
        assert_eq!(v["params"]["message"], "hello");
        assert!(!s.contains('\n'));
    }
    #[test]
    fn configure_defaults() {
        let p: ConfigureParams = serde_json::from_str("{}").unwrap();
        assert!(p.proxy_reject_unauthorized);
        let p2: ConfigureParams = serde_json::from_str(
            r#"{"githubEnterpriseUrl":"https://ghe.example/","proxyRejectUnauthorized":false}"#,
        )
        .unwrap();
        assert!(!p2.proxy_reject_unauthorized);
        assert_eq!(p2.github_enterprise_url, "https://ghe.example/");
    }
    #[test]
    fn response_shapes() {
        let ok = Response::ok(1, json!({"a": 1}));
        let v: Value = serde_json::from_str(&ok.to_line()).unwrap();
        assert_eq!(v, json!({"id": 1, "result": {"a": 1}}));
        let e = Response::err(2, ERR_INTERNAL, "boom");
        let v: Value = serde_json::from_str(&e.to_line()).unwrap();
        assert_eq!(v["error"]["code"], -32000);
        assert_eq!(v["error"]["message"], "boom");
    }
    #[test]
    fn request_parse() {
        let r: Request =
            serde_json::from_str(r#"{"id":7,"method":"cancel","params":{"id":42}}"#).unwrap();
        assert_eq!(r.id, 7);
        let c: CancelParams = serde_json::from_value(r.params).unwrap();
        assert_eq!(c.id, 42);
    }
}
