//! GitHub content exclusion. Whatever cannot be decided counts as unknown, and
//! callers must treat unknown files like excluded ones.

use crate::http::{editor_plugin_header, editor_version_header, HttpConfig};
use globset::{GlobBuilder, GlobMatcher};
use regex::Regex;
use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::watch;

const NON_GIT_KEY: &str = "non-git-file";
const REPOS_PER_REQUEST: usize = 10;
const RULE_TTL: Duration = Duration::from_secs(30 * 60);
const REPO_TTL: Duration = Duration::from_secs(5 * 60);
const FIRST_BACKOFF: Duration = Duration::from_secs(60);
/// How long a check waits for rules; the fetch continues beyond that.
const WAIT: Duration = Duration::from_secs(3);
/// Regex rules look at the start of a file only.
const REGEX_BYTES: usize = 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Allowed,
    Unknown,
    Excluded,
}

pub struct Account {
    pub client: reqwest::Client,
    pub cfg: HttpConfig,
    pub oauth_token: String,
}

pub struct FileRef {
    pub uri: String,
    pub content: Arc<str>,
}

#[derive(Default, Deserialize)]
struct RepoRules {
    #[serde(default)]
    rules: Vec<Rule>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Rule {
    #[serde(default)]
    paths: Option<Vec<String>>,
    #[serde(default)]
    if_any_match: Option<Vec<String>>,
    #[serde(default)]
    if_none_match: Option<Vec<String>>,
}

struct PathRule {
    matcher: GlobMatcher,
    pattern: String,
}

#[derive(Default)]
struct CompiledRules {
    paths: Vec<PathRule>,
    any: Vec<Regex>,
    none: Vec<Regex>,
    /// A rule could not be understood.
    broken: bool,
}

fn compile_glob(pattern: &str) -> Option<PathRule> {
    // Syntax which the server's matcher has and this one would take literally.
    let unsupported = ["@(", "!(", "+(", "?(", "*(", "[[:"];
    if unsupported.iter().any(|s| pattern.contains(s))
        || (pattern.contains('{') && pattern.contains(".."))
    {
        return None;
    }
    let matcher = GlobBuilder::new(pattern)
        .case_insensitive(true)
        .literal_separator(true)
        .backslash_escape(true)
        .empty_alternates(true)
        .build()
        .ok()?
        .compile_matcher();
    Some(PathRule {
        matcher,
        pattern: pattern.to_string(),
    })
}

/// Accepts `pattern` as well as `/pattern/flags`.
fn compile_regex(source: &str) -> Option<Regex> {
    if !source.starts_with('/') && !source.ends_with('/') {
        return Regex::new(source).ok();
    }
    let end = source.rfind('/')?;
    let pattern = source.get(1..end)?;
    let mut inline = String::new();
    for flag in source[end + 1..].chars() {
        match flag {
            'i' | 'm' | 's' => inline.push(flag),
            'g' | 'u' | 'd' => {}
            _ => return None,
        }
    }
    if inline.is_empty() {
        Regex::new(pattern).ok()
    } else {
        Regex::new(&format!("(?{inline}){pattern}")).ok()
    }
}

impl CompiledRules {
    fn new(rules: Vec<Rule>) -> Self {
        let mut out = Self::default();
        for rule in rules {
            for pattern in rule.paths.unwrap_or_default() {
                match compile_glob(&pattern) {
                    Some(glob) => out.paths.push(glob),
                    None => out.broken = true,
                }
            }
            for (sources, target) in [
                (rule.if_any_match, &mut out.any),
                (rule.if_none_match, &mut out.none),
            ] {
                for source in sources.unwrap_or_default() {
                    match compile_regex(&source) {
                        Some(regex) => target.push(regex),
                        None => out.broken = true,
                    }
                }
            }
        }
        out
    }

    /// `relative` starts with a slash and is relative to the repository.
    fn excludes(&self, path: &str, relative: &str, content: &str) -> bool {
        let name = path.rsplit('/').next().unwrap_or(path);
        let by_path = self.paths.iter().any(|rule| {
            let glob = &rule.matcher;
            if !rule.pattern.contains('/') {
                return glob.is_match(name);
            }
            glob.is_match(relative)
                || glob.is_match(path)
                || (!rule.pattern.starts_with('/')
                    && glob.is_match(relative.trim_start_matches('/')))
        });
        if by_path {
            return true;
        }
        let head = crate::context::truncate(content, REGEX_BYTES);
        self.any.iter().any(|r| r.is_match(head))
            || (!self.none.is_empty() && !self.none.iter().any(|r| r.is_match(head)))
    }
}

/// The form of a remote's URL which the service knows repositories by. Remotes
/// without a host name are local and cannot have rules.
pub fn normalize_fetch_url(url: &str) -> Option<String> {
    if !url.contains("://") {
        // scp-like syntax, [user@]host:path
        let (host, path) = url.split_once(':')?;
        let host = host.rsplit('@').next()?;
        let valid = host.len() > 1
            && host
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c));
        return valid.then(|| format!("https://{host}/{}", path.trim_start_matches('/')));
    }
    let parsed = reqwest::Url::parse(url).ok()?;
    if parsed.scheme() == "file" {
        return None;
    }
    let host = parsed.host_str()?;
    let mut path = parsed.path().to_string();
    if !path.starts_with("/scm/scm.git") && path.len() > 5 && path.starts_with("/scm/") {
        path.replace_range(..4, "");
    }
    Some(format!("https://{host}{path}"))
}

#[derive(Clone)]
struct Repo {
    /// Empty outside of a repository.
    root: PathBuf,
    urls: Vec<String>,
}

fn read_remotes(root: &Path) -> Option<Vec<String>> {
    let mut command = std::process::Command::new("git");
    command.arg("-C").arg(root).args(["remote", "-v"]);
    for variable in ["GIT_DIR", "GIT_WORK_TREE", "GIT_COMMON_DIR"] {
        command.env_remove(variable);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let output = command.stdin(std::process::Stdio::null()).output().ok()?;
    if !output.status.success() {
        return None;
    }
    let mut urls: Vec<String> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            let rest = line.split_once('\t')?.1.strip_suffix(" (fetch)")?;
            normalize_fetch_url(rest)
        })
        .collect();
    urls.sort();
    urls.dedup();
    Some(urls)
}

/// None if the repository of `path` cannot be determined.
fn find_repo(path: &Path) -> Option<Repo> {
    for dir in path.ancestors().skip(1) {
        if dir.join(".git").try_exists().ok()? {
            return Some(Repo {
                root: dir.to_path_buf(),
                urls: read_remotes(dir)?,
            });
        }
    }
    Some(Repo {
        root: PathBuf::new(),
        urls: Vec::new(),
    })
}

/// The local path of a file URI.
pub fn local_path(uri: &str) -> Option<PathBuf> {
    let url = reqwest::Url::parse(uri).ok()?;
    (url.scheme() == "file").then(|| url.to_file_path().ok())?
}

fn slashed(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

struct Failure {
    count: u32,
    retry_at: Instant,
}

#[derive(Default)]
struct State {
    generation: u64,
    rules: HashMap<String, (Arc<CompiledRules>, Instant)>,
    failures: HashMap<String, Failure>,
    /// Closed once the fetch has ended.
    pending: HashMap<String, watch::Receiver<()>>,
    /// Keyed by directory.
    repos: HashMap<PathBuf, (Repo, Instant)>,
}

pub type Clock = Arc<dyn Fn() -> Instant + Send + Sync>;

pub struct Exclusion {
    state: Arc<Mutex<State>>,
    pub clock: Clock,
    pub wait: Duration,
}

impl Default for Exclusion {
    fn default() -> Self {
        Self {
            state: Arc::default(),
            clock: Arc::new(Instant::now),
            wait: WAIT,
        }
    }
}

impl Exclusion {
    /// Forgets everything, as rules belong to an account.
    pub fn clear(&self) {
        let mut state = self.state.lock().unwrap();
        *state = State {
            generation: state.generation + 1,
            ..Default::default()
        };
    }

    async fn repos(&self, paths: Vec<PathBuf>) -> HashMap<PathBuf, Option<Repo>> {
        let now = (self.clock)();
        let mut found = HashMap::new();
        let mut missing = Vec::new();
        {
            let state = self.state.lock().unwrap();
            for path in paths {
                let dir = path.parent().unwrap_or(&path);
                match state.repos.get(dir) {
                    Some((repo, at)) if now.duration_since(*at) < REPO_TTL => {
                        found.insert(path, Some(repo.clone()));
                    }
                    _ => missing.push(path),
                }
            }
        }
        if missing.is_empty() {
            return found;
        }
        let resolved = tokio::task::spawn_blocking(move || {
            missing
                .into_iter()
                .map(|path| {
                    let repo = find_repo(&path);
                    (path, repo)
                })
                .collect::<Vec<_>>()
        })
        .await
        .unwrap_or_default();
        let mut state = self.state.lock().unwrap();
        for (path, repo) in resolved {
            if let (Some(repo), Some(dir)) = (&repo, path.parent()) {
                state.repos.insert(dir.to_path_buf(), (repo.clone(), now));
            }
            found.insert(path, repo);
        }
        found
    }

    /// Fetches what is missing of the rules for `urls` and waits a while.
    async fn load(&self, account: &Account, urls: HashSet<String>) {
        let now = (self.clock)();
        let mut waits = Vec::new();
        {
            let mut state = self.state.lock().unwrap();
            let mut wanted = Vec::new();
            for url in urls {
                let fresh = state
                    .rules
                    .get(&url)
                    .is_some_and(|(_, at)| now.duration_since(*at) < RULE_TTL);
                if fresh {
                    continue;
                }
                if let Some(rx) = state.pending.get(&url) {
                    waits.push(rx.clone());
                } else if state.failures.get(&url).is_none_or(|f| now >= f.retry_at) {
                    wanted.push(url);
                }
            }
            wanted.sort();
            for batch in wanted.chunks(REPOS_PER_REQUEST) {
                let (tx, rx) = watch::channel(());
                for url in batch {
                    state.pending.insert(url.clone(), rx.clone());
                }
                waits.push(rx);
                self.spawn_fetch(account, batch.to_vec(), state.generation, tx);
            }
        }
        if waits.is_empty() {
            return;
        }
        let all = async {
            for mut rx in waits {
                while rx.changed().await.is_ok() {}
            }
        };
        let _ = tokio::time::timeout(self.wait, all).await;
    }

    fn spawn_fetch(
        &self,
        account: &Account,
        urls: Vec<String>,
        generation: u64,
        done: watch::Sender<()>,
    ) {
        let state = self.state.clone();
        let clock = self.clock.clone();
        let account = Account {
            client: account.client.clone(),
            cfg: account.cfg.clone(),
            oauth_token: account.oauth_token.clone(),
        };
        tokio::spawn(async move {
            let result = fetch_rules(&account, &urls).await;
            let now = clock();
            let mut state = state.lock().unwrap();
            if state.generation == generation {
                for url in &urls {
                    state.pending.remove(url);
                }
                match result {
                    Some(rules) => {
                        for (url, rules) in urls.into_iter().zip(rules) {
                            state.failures.remove(&url);
                            let compiled = Arc::new(CompiledRules::new(rules.rules));
                            state.rules.insert(url, (compiled, now));
                        }
                    }
                    None => {
                        for url in urls {
                            let count = state.failures.get(&url).map_or(0, |f| f.count) + 1;
                            let delay = FIRST_BACKOFF * 2u32.pow((count - 1).min(5));
                            let retry_at = now + delay.min(RULE_TTL);
                            state.failures.insert(url, Failure { count, retry_at });
                        }
                    }
                }
            }
            drop(state);
            drop(done);
        });
    }

    fn evaluate(&self, repo: &Repo, path: &Path, content: &str) -> Verdict {
        let full = slashed(path);
        let relative = path
            .strip_prefix(&repo.root)
            .ok()
            .filter(|_| !repo.root.as_os_str().is_empty())
            .map_or_else(|| full.clone(), |p| format!("/{}", slashed(p)));
        let now = (self.clock)();
        let state = self.state.lock().unwrap();
        let mut verdict = Verdict::Allowed;
        for url in repo.urls.iter().map(String::as_str).chain([NON_GIT_KEY]) {
            match state.rules.get(url) {
                Some((rules, at)) if now.duration_since(*at) < RULE_TTL => {
                    if rules.excludes(&full, &relative, content) {
                        return Verdict::Excluded;
                    }
                    if rules.broken {
                        verdict = Verdict::Unknown;
                    }
                }
                _ => verdict = Verdict::Unknown,
            }
        }
        verdict
    }

    /// One verdict per file, in order.
    pub async fn check(&self, account: &Account, files: &[FileRef]) -> Vec<Verdict> {
        // A symbolic link must not get a file past the rules of its target.
        let uris: Vec<String> = files.iter().map(|f| f.uri.clone()).collect();
        let paths: Vec<Vec<PathBuf>> = tokio::task::spawn_blocking(move || {
            uris.iter()
                .map(|uri| {
                    let Some(path) = local_path(uri) else {
                        return Vec::new();
                    };
                    match std::fs::canonicalize(&path) {
                        Ok(real) if real != path && !cfg!(windows) => vec![path, real],
                        _ => vec![path],
                    }
                })
                .collect()
        })
        .await
        .unwrap_or_else(|_| files.iter().map(|_| Vec::new()).collect());

        let repos = self.repos(paths.iter().flatten().cloned().collect()).await;
        let mut urls = HashSet::new();
        for repo in repos.values().flatten() {
            urls.extend(repo.urls.iter().cloned());
        }
        urls.insert(NON_GIT_KEY.to_string());
        self.load(account, urls).await;

        files
            .iter()
            .zip(&paths)
            .map(|(file, paths)| {
                paths
                    .iter()
                    .map(|path| match repos.get(path).and_then(Option::as_ref) {
                        Some(repo) => self.evaluate(repo, path, &file.content),
                        None => Verdict::Unknown,
                    })
                    .max_by_key(|v| *v as u8)
                    .unwrap_or(Verdict::Unknown)
            })
            .collect()
    }
}

async fn fetch_rules(account: &Account, urls: &[String]) -> Option<Vec<RepoRules>> {
    let url = format!(
        "{}/copilot_internal/content_exclusion",
        account.cfg.api_base_url()
    );
    let repos = urls.join(",");
    let mut url = reqwest::Url::parse(&url).ok()?;
    url.query_pairs_mut()
        .append_pair("repos", &repos)
        .append_pair("scope", "repo");
    let mut req = account
        .client
        .get(url)
        .header("Authorization", format!("token {}", account.oauth_token))
        .header("Accept", "application/json");
    let ev = editor_version_header(&account.cfg);
    if !ev.is_empty() {
        req = req.header("Editor-Version", ev);
    }
    let ep = editor_plugin_header(&account.cfg);
    if !ep.is_empty() {
        req = req.header("Editor-Plugin-Version", ep);
    }
    let response = req.send().await.ok()?;
    if !response.status().is_success() {
        return None;
    }
    let mut rules: Vec<RepoRules> = response.json().await.ok()?;
    if rules.len() > urls.len() {
        return None;
    }
    // The service leaves out trailing repositories without rules.
    rules.resize_with(urls.len(), RepoRules::default);
    Some(rules)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{MockServer, TempDir};
    use serde_json::{json, Value};
    use std::sync::atomic::{AtomicU64, Ordering};

    fn account(server: &MockServer) -> Account {
        let cfg = HttpConfig {
            github_enterprise_url: server.url.clone(),
            ..Default::default()
        };
        Account {
            client: crate::http::build_client(&cfg).unwrap(),
            cfg,
            oauth_token: "oauth".into(),
        }
    }

    fn file(dir: &TempDir, name: &str, content: &str) -> FileRef {
        let path = dir.path().join(name);
        FileRef {
            uri: reqwest::Url::from_file_path(path).unwrap().to_string(),
            content: content.into(),
        }
    }

    fn rules(paths: &[&str]) -> Value {
        json!({"rules": [{"paths": paths, "source": {"name": "x", "type": "Repository"}}]})
    }

    fn repo(url: &str) -> TempDir {
        let dir = TempDir::new();
        dir.git(&["init", "-q"]);
        dir.git(&["remote", "add", "origin", url]);
        dir
    }

    #[test]
    fn normalizes_remotes() {
        let n = |u| normalize_fetch_url(u);
        let expected = Some("https://github.com/o/r.git".to_string());
        assert_eq!(n("git@github.com:o/r.git"), expected);
        assert_eq!(n("github.com:o/r.git"), expected);
        assert_eq!(n("ssh://git@github.com:22/o/r.git"), expected);
        assert_eq!(n("https://user:secret@github.com/o/r.git"), expected);
        assert_eq!(n("https://github.com/scm/o/r.git"), expected);
        assert_eq!(n("/home/me/repo"), None);
        assert_eq!(n("file:///home/me/repo"), None);
        assert_eq!(n("C:\\repo"), None);
    }

    #[test]
    fn rule_matching() {
        let compiled = |paths: &[&str]| {
            CompiledRules::new(vec![
                serde_json::from_value(json!({"paths": paths})).unwrap()
            ])
        };
        let excludes = |pattern: &str| {
            compiled(&[pattern]).excludes("/w/repo/sub/Secret.env", "/sub/Secret.env", "")
        };
        for pattern in [
            "*.env",
            "secret.*",
            "/sub/*.env",
            "sub/**",
            "/sub/**",
            "**/sub/*",
            "**/*.ENV",
            "/w/repo/**",
            "{*.key,*.env}",
        ] {
            assert!(excludes(pattern), "{pattern}");
        }
        for pattern in ["*.key", "/other/**", "/*.env", "sub"] {
            assert!(!excludes(pattern), "{pattern}");
        }
        assert!(compiled(&["!(a)"]).broken);
        assert!(!compiled(&["!a"]).broken);

        let regexes: Rule = serde_json::from_value(
            json!({"ifAnyMatch": ["/SECRET/i"], "ifNoneMatch": ["^// public"]}),
        )
        .unwrap();
        let compiled = CompiledRules::new(vec![regexes]);
        assert!(!compiled.excludes("/a", "/a", "// public"));
        assert!(compiled.excludes("/a", "/a", "// public secret"));
        assert!(compiled.excludes("/a", "/a", "int x;"));
        let bad: Rule = serde_json::from_value(json!({"ifAnyMatch": ["(?=x)"]})).unwrap();
        assert!(CompiledRules::new(vec![bad]).broken);
    }

    #[tokio::test]
    async fn applies_repository_and_organization_rules() {
        let mut server = MockServer::start().await;
        let account = account(&server);
        let dir = repo("git@github.com:o/r.git");
        let outside = TempDir::new();
        let exclusion = Exclusion::default();
        let files = [
            file(&dir, "secret.txt", ""),
            file(&dir, "main.cpp", ""),
            file(&outside, "a.pem", ""),
            FileRef {
                uri: "untitled:1".into(),
                content: "".into(),
            },
        ];
        let (verdicts, ()) = tokio::join!(exclusion.check(&account, &files), async {
            let conn = server.next().await;
            assert_eq!(conn.method, "GET");
            assert_eq!(
                conn.path,
                "/api/v3/copilot_internal/content_exclusion\
                 ?repos=https%3A%2F%2Fgithub.com%2Fo%2Fr.git%2Cnon-git-file&scope=repo"
            );
            assert_eq!(conn.header("authorization"), Some("token oauth"));
            conn.ok(json!([rules(&["secret.txt"]), rules(&["*.pem"])]))
                .await;
        });
        use Verdict::*;
        assert_eq!(verdicts, [Excluded, Allowed, Excluded, Unknown]);
        // Cached: no further request is answered.
        assert_eq!(
            exclusion.check(&account, &files[..2]).await,
            [Excluded, Allowed]
        );
    }

    #[tokio::test]
    async fn missing_entries_mean_no_rules() {
        let mut server = MockServer::start().await;
        let account = account(&server);
        let dir = repo("git@github.com:o/r.git");
        let files = [file(&dir, "secret.txt", ""), file(&dir, "main.cpp", "")];
        let exclusion = Exclusion::default();
        let (verdicts, ()) = tokio::join!(exclusion.check(&account, &files), async {
            server
                .next()
                .await
                .ok(json!([rules(&["secret.txt"])]))
                .await;
        });
        assert_eq!(verdicts, [Verdict::Excluded, Verdict::Allowed]);

        let exclusion = Exclusion::default();
        let (verdicts, ()) = tokio::join!(exclusion.check(&account, &files), async {
            server
                .next()
                .await
                .ok(json!([rules(&[]), rules(&[]), rules(&[])]))
                .await;
        });
        assert_eq!(verdicts, [Verdict::Unknown, Verdict::Unknown]);
    }

    #[tokio::test]
    async fn worktree_uses_the_repository_remotes() {
        let mut server = MockServer::start().await;
        let account = account(&server);
        let dir = repo("https://github.com/o/r");
        dir.git(&["commit", "-q", "--allow-empty", "-m", "x"]);
        let other = TempDir::new();
        let tree = other.path().join("tree");
        dir.git(&["worktree", "add", "-q", tree.to_str().unwrap()]);
        let exclusion = Exclusion::default();
        let files = [file(&other, "tree/a.txt", "")];
        let (verdicts, ()) = tokio::join!(exclusion.check(&account, &files), async {
            let conn = server.next().await;
            assert!(conn.path.contains("github.com%2Fo%2Fr"), "{}", conn.path);
            conn.ok(json!([rules(&["a.txt"]), rules(&[])])).await;
        });
        assert_eq!(verdicts, [Verdict::Excluded]);
    }

    #[tokio::test]
    async fn fails_closed_backs_off_and_expires() {
        let mut server = MockServer::start().await;
        let account = account(&server);
        let dir = TempDir::new();
        let files = [file(&dir, "a.txt", "")];
        let offset = Arc::new(AtomicU64::new(0));
        let start = Instant::now();
        let clock = offset.clone();
        let exclusion = Exclusion {
            clock: Arc::new(move || start + Duration::from_secs(clock.load(Ordering::SeqCst))),
            ..Default::default()
        };

        let (verdicts, ()) = tokio::join!(exclusion.check(&account, &files), async {
            server.next().await.reply("500 Oops", "[]").await;
        });
        assert_eq!(verdicts, [Verdict::Unknown]);
        // Within the back-off nothing is asked.
        assert_eq!(exclusion.check(&account, &files).await, [Verdict::Unknown]);

        offset.store(61, Ordering::SeqCst);
        let (verdicts, ()) = tokio::join!(exclusion.check(&account, &files), async {
            server.next().await.ok(json!([rules(&[])])).await;
        });
        assert_eq!(verdicts, [Verdict::Allowed]);

        // Expired rules are not trusted when they cannot be refreshed.
        offset.store(61 + RULE_TTL.as_secs(), Ordering::SeqCst);
        let (verdicts, ()) = tokio::join!(exclusion.check(&account, &files), async {
            server.next().await.ok(json!({"message": "nope"})).await;
        });
        assert_eq!(verdicts, [Verdict::Unknown]);
    }

    #[tokio::test]
    async fn slow_rules_do_not_block_and_arrive_later() {
        let mut server = MockServer::start().await;
        let account = account(&server);
        let dir = TempDir::new();
        let files = [file(&dir, "a.txt", "")];
        let mut exclusion = Exclusion {
            wait: Duration::ZERO,
            ..Default::default()
        };
        assert_eq!(exclusion.check(&account, &files).await, [Verdict::Unknown]);
        let conn = server.next().await;
        exclusion.wait = Duration::from_secs(30);
        let (verdicts, ()) = tokio::join!(
            exclusion.check(&account, &files),
            conn.ok(json!([rules(&[])]))
        );
        assert_eq!(verdicts, [Verdict::Allowed]);
    }
}
