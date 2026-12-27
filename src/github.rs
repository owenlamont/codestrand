//! The opt-in GitHub client behind `--fetch github`, with the cache its answers share.

use std::{
    collections::HashSet,
    io::Read,
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use serde::{Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use ureq::http::HeaderValue;

pub(super) const TTL: u64 = 7 * 24 * 60 * 60;
pub(super) const MAX_BYTES: u64 = 4 * 1024 * 1024;
const FETCH_BUDGET: Duration = Duration::from_secs(30);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
const GRAPHQL_URL: &str = "https://api.github.com/graphql";

pub(super) enum Response {
    Found(Vec<u8>),
    Missing,
    Unavailable,
    RateLimited,
}

pub(super) trait Network {
    fn get(&mut self, url: &str, github_api: bool) -> Response;

    /// Sends a query to GitHub's GraphQL API, which refuses requests without a token.
    fn graphql(&mut self, query: &str) -> Response;

    fn authenticated(&self) -> bool;

    /// Time left in the fetch budget.
    fn remaining(&self) -> Duration;

    /// Prints `text` with the failures counted since the last summary.
    fn summary(&mut self, text: &str);
}

/// Requests that got no answer.
#[derive(Default)]
struct Lost {
    failures: usize,
    limited: usize,
    skipped: usize,
}

pub(super) struct Http {
    #[expect(clippy::disallowed_types, reason = "opt-in GitHub HTTP client")]
    client: ureq::Agent,
    authorization: Option<HeaderValue>,
    deadline: Instant,
    /// Hosts, or the GraphQL URL, that failed once and are not asked again.
    dead: HashSet<String>,
    lost: Lost,
}

impl Http {
    #[expect(
        clippy::disallowed_types,
        clippy::disallowed_methods,
        reason = "construct the opt-in GitHub HTTP client"
    )]
    pub(super) fn new() -> Self {
        Self {
            client: ureq::Agent::config_builder()
                .https_only(true)
                .tls_config(
                    ureq::tls::TlsConfig::builder()
                        .provider(ureq::tls::TlsProvider::Rustls)
                        .root_certs(ureq::tls::RootCerts::PlatformVerifier)
                        .build(),
                )
                .http_status_as_error(false)
                .timeout_connect(Some(Duration::from_secs(2)))
                .timeout_resolve(Some(Duration::from_secs(2)))
                .timeout_global(Some(REQUEST_TIMEOUT))
                .user_agent(concat!(
                    "codestrand/",
                    env!("CARGO_PKG_VERSION"),
                    " github-fetch"
                ))
                .build()
                .into(),
            authorization: std::env::var("GH_TOKEN")
                .or_else(|_| std::env::var("GITHUB_TOKEN"))
                .ok()
                .filter(|value| !value.is_empty())
                .and_then(|token| bearer(&token)),
            deadline: Instant::now() + FETCH_BUDGET,
            dead: HashSet::new(),
            lost: Lost::default(),
        }
    }

    fn post(&mut self, url: &str, query: &str) -> Response {
        let body = serde_json::json!({ "query": query }).to_string();
        self.send(url, ureq::http::Request::post(url), body, true)
    }

    /// Sends one request unless `target` has failed before or the budget is spent.
    fn send(
        &mut self,
        target: &str,
        mut request: ureq::http::request::Builder,
        body: impl ureq::AsSendBody,
        github_api: bool,
    ) -> Response {
        let remaining = self.remaining();
        if self.dead.contains(target) || remaining.is_zero() {
            self.lost.skipped += 1;
            return Response::Unavailable;
        }
        if github_api {
            request = request
                .header("Accept", "application/vnd.github+json")
                .header("X-GitHub-Api-Version", "2022-11-28");
            if let Some(authorization) = &self.authorization {
                request = request.header("Authorization", authorization);
            }
        }
        let result = request
            .body(body)
            .map_err(ureq::Error::from)
            .and_then(|request| {
                self.client.run(
                    self.client
                        .configure_request(request)
                        .timeout_global(Some(remaining.min(REQUEST_TIMEOUT)))
                        .build(),
                )
            })
            .map_or(Response::Unavailable, |mut response| {
                response_body(
                    response.status().as_u16(),
                    response.body_mut().as_reader(),
                )
            });
        match &result {
            Response::RateLimited => self.lost.limited += 1,
            Response::Unavailable => self.lost.failures += 1,
            Response::Found(_) | Response::Missing => return result,
        }
        self.dead.insert(target.to_owned());
        result
    }
}

impl Network for Http {
    fn get(&mut self, url: &str, github_api: bool) -> Response {
        let host = url
            .split('/')
            .nth(2)
            .unwrap_or_default()
            .to_ascii_lowercase();
        self.send(&host, ureq::http::Request::get(url), (), github_api)
    }

    fn graphql(&mut self, query: &str) -> Response {
        self.post(GRAPHQL_URL, query)
    }

    fn authenticated(&self) -> bool {
        self.authorization.is_some()
    }

    fn remaining(&self) -> Duration {
        self.deadline.saturating_duration_since(Instant::now())
    }

    fn summary(&mut self, text: &str) {
        let Lost {
            failures,
            limited,
            skipped,
        } = std::mem::take(&mut self.lost);
        eprintln!("{text} failures={failures} limited={limited} skipped={skipped}");
    }
}

impl Network for Option<Http> {
    fn get(&mut self, url: &str, github_api: bool) -> Response {
        self.as_mut()
            .map_or(Response::Unavailable, |http| http.get(url, github_api))
    }

    fn graphql(&mut self, query: &str) -> Response {
        self.as_mut()
            .map_or(Response::Unavailable, |http| http.graphql(query))
    }

    fn authenticated(&self) -> bool {
        self.as_ref().is_some_and(Network::authenticated)
    }

    fn remaining(&self) -> Duration {
        self.as_ref().map_or(Duration::ZERO, Network::remaining)
    }

    fn summary(&mut self, text: &str) {
        if let Some(http) = self {
            http.summary(text);
        }
    }
}

/// The `Authorization` value, which `Debug` prints as `Sensitive`, or `None` for a token
/// no header can hold.
fn bearer(token: &str) -> Option<HeaderValue> {
    let mut value = HeaderValue::try_from(format!("Bearer {token}")).ok()?;
    value.set_sensitive(true);
    Some(value)
}

fn response_body(status: u16, body: impl Read) -> Response {
    match status {
        401 | 403 | 429 => Response::RateLimited,
        404 | 422 => Response::Missing,
        200 => {
            let mut bytes = Vec::new();
            if body.take(MAX_BYTES + 1).read_to_end(&mut bytes).is_err()
                || u64::try_from(bytes.len()).expect("length fits u64") > MAX_BYTES
            {
                Response::Unavailable
            } else {
                Response::Found(bytes)
            }
        }
        _ => Response::Unavailable,
    }
}

/// Names a cache file; never sent anywhere.
pub(super) fn hash(value: impl AsRef<[u8]>) -> String {
    use std::fmt::Write as _;

    Sha256::digest(value)
        .iter()
        .fold(String::with_capacity(64), |mut hex, byte| {
            write!(hex, "{byte:02x}").expect("writing to a String cannot fail");
            hex
        })
}

/// Small JSON answers in one folder under the cache root; no root caches nothing.
pub(super) struct Cache {
    pub root: Option<PathBuf>,
    pub folder: &'static str,
}

impl Cache {
    pub(super) fn read<T: DeserializeOwned>(&self, key: &str) -> Option<T> {
        let file = crate::cache::ConfinedFile::at(&self.path(key)?, false)
            .ok()?
            .open()
            .ok()?;
        serde_json::from_reader(file.take(4096)).ok()
    }

    pub(super) fn path(&self, key: &str) -> Option<PathBuf> {
        Some(
            self.root
                .as_ref()?
                .join(self.folder)
                .join(format!("{}.json", hash(key))),
        )
    }

    pub(super) fn store(&self, key: &str, record: &impl Serialize) -> Option<()> {
        crate::cache::ConfinedFile::at(&self.path(key)?, true)
            .ok()?
            .write(|file| Ok(serde_json::to_writer(file, record)?))
            .ok()
    }
}

pub(super) fn github_remote(url: &str) -> Option<String> {
    let (host, path) = if let Some(rest) = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("ssh://"))
    {
        rest.split_once('/')?
    } else {
        url.split_once(':')?
    };
    if !host.rsplit('@').next()?.eq_ignore_ascii_case("github.com") {
        return None;
    }
    let path = path.trim_end_matches('/').trim_suffix(".git");
    let (owner, repo) = path.split_once('/')?;
    if [owner, repo].iter().any(|part| {
        part.is_empty()
            || part.len() > 100
            || [".", ".."].contains(part)
            || !part
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
    }) {
        return None;
    }
    Some(format!("{owner}/{repo}"))
}

pub(super) fn repository(path: &Path) -> Option<String> {
    let repo = gix::open(path).ok()?;
    let config = repo.config_snapshot();
    if let Some(url) = config.string("remote.origin.url")
        && let Some(remote) = github_remote(&url.to_string())
    {
        return Some(remote);
    }
    repo.remote_names().into_iter().find_map(|name| {
        let key = format!("remote.{name}.url");
        config
            .string(key.as_str())
            .and_then(|url| github_remote(&url.to_string()))
    })
}

pub(super) fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[cfg(test)]
pub(crate) mod tests {
    use std::{
        collections::VecDeque,
        io::{Cursor, Write},
    };

    use super::*;

    #[test]
    fn hash_is_lowercase_sha256_hex() {
        assert_eq!(
            hash("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    /// Answers each request from a script and records its URL, or the GraphQL query,
    /// with whether it went to the API.
    pub(crate) struct Fake {
        pub replies: VecDeque<Response>,
        pub calls: Vec<(String, bool)>,
        pub remaining: Duration,
        pub authenticated: bool,
    }

    impl Fake {
        pub(crate) fn new(replies: Vec<Response>) -> Self {
            Self {
                replies: replies.into(),
                calls: Vec::new(),
                remaining: Duration::MAX,
                authenticated: false,
            }
        }
    }

    impl Network for Fake {
        fn get(&mut self, url: &str, api: bool) -> Response {
            self.calls.push((url.to_owned(), api));
            self.replies
                .pop_front()
                .expect("each network call has a scripted response")
        }

        fn graphql(&mut self, query: &str) -> Response {
            self.get(query, true)
        }

        fn authenticated(&self) -> bool {
            self.authenticated
        }

        fn remaining(&self) -> Duration {
            self.remaining
        }

        fn summary(&mut self, _: &str) {}
    }

    /// Sends every request to a local server at `base` in place of its host.
    pub(crate) struct Local {
        http: Http,
        base: String,
    }

    impl Local {
        #[expect(
            clippy::disallowed_types,
            clippy::disallowed_methods,
            reason = "exercise the GitHub HTTP client against a local test server"
        )]
        pub(crate) fn new(base: String, token: &str) -> Self {
            let mut http = Http::new();
            http.authorization = bearer(token);
            http.client = ureq::Agent::config_builder()
                .http_status_as_error(false)
                .proxy(None)
                .timeout_global(Some(Duration::from_secs(2)))
                .build()
                .into();
            Self { http, base }
        }

        fn url(&self, url: &str) -> String {
            let uri: ureq::http::Uri = url.parse().unwrap();
            format!("{}{}", self.base, uri.path_and_query().unwrap())
        }
    }

    impl Network for Local {
        fn get(&mut self, url: &str, github_api: bool) -> Response {
            self.http.get(&self.url(url), github_api)
        }

        fn graphql(&mut self, query: &str) -> Response {
            self.http.post(&self.url(GRAPHQL_URL), query)
        }

        fn authenticated(&self) -> bool {
            self.http.authenticated()
        }

        fn remaining(&self) -> Duration {
            self.http.remaining()
        }

        fn summary(&mut self, _: &str) {}
    }

    struct Broken;

    impl Read for Broken {
        fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
            Err(std::io::Error::other("transport failed"))
        }
    }

    #[expect(clippy::disallowed_types, reason = "local HTTP test server")]
    fn serve_once(listener: &std::net::TcpListener, status: u16) {
        let _ = serve_body(listener, status, b"ok");
    }

    #[expect(clippy::disallowed_types, reason = "local HTTP test server")]
    pub(crate) fn serve_body(
        listener: &std::net::TcpListener,
        status: u16,
        body: &[u8],
    ) -> String {
        serve(listener, status, "", body)
    }

    /// Answers one request with `headers`, each ending in CRLF, and returns its head.
    #[expect(clippy::disallowed_types, reason = "local HTTP test server")]
    fn serve(
        listener: &std::net::TcpListener,
        status: u16,
        headers: &str,
        body: &[u8],
    ) -> String {
        let deadline = Instant::now() + Duration::from_secs(5);
        let (mut socket, _) = loop {
            match listener.accept() {
                Ok(connection) => break connection,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(
                        Instant::now() < deadline,
                        "local request arrived within five seconds"
                    );
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(error) => panic!("local listener failed: {error}"),
            }
        };
        socket.set_nonblocking(false).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        socket
            .set_write_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut request = Vec::new();
        while !request.ends_with(b"\r\n\r\n") {
            assert!(request.len() < 8192, "local headers fit eight KiB");
            let mut byte = [0];
            socket.read_exact(&mut byte).unwrap();
            request.push(byte[0]);
        }
        let head = String::from_utf8(request).unwrap();
        let sent = head
            .lines()
            .find_map(|line| line.strip_prefix("content-length: "))
            .map_or(0, |length| length.parse().unwrap());
        socket.read_exact(&mut vec![0; sent]).unwrap();
        // ureq follows a redirect before its head is complete, so send the head whole.
        let reply = format!(
            "HTTP/1.1 {status} Test\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        socket.write_all(reply.as_bytes()).unwrap();
        socket.write_all(body).unwrap();
        head
    }

    #[test]
    fn github_remote_requires_exact_host_and_repository() {
        for url in [
            "https://github.com/owner/repo.git",
            "git@github.com:owner/repo.git",
            "ssh://git@github.com/owner/repo",
            "https://user:secret@GITHUB.COM/owner/repo.git",
            "git@GITHUB.COM:owner/repo.git",
        ] {
            assert_eq!(github_remote(url).as_deref(), Some("owner/repo"));
        }
        for url in [
            "https://github.com.evil/owner/repo",
            "https://github.com/owner/repo/extra",
            "https://gitlab.com/owner/repo",
            "https://github.com/owner/repo?x=1",
            "https://github.com/../user",
            "https://github.com/owner/..",
        ] {
            assert!(github_remote(url).is_none());
        }
        for (length, accepted) in [(100, true), (101, false)] {
            let url = format!("https://github.com/owner/{}", "x".repeat(length));
            assert_eq!(github_remote(&url).is_some(), accepted);
        }
    }

    #[test]
    fn http_maps_statuses_and_caps_response_bodies() {
        for status in [401, 403, 429] {
            assert!(matches!(
                response_body(status, Cursor::new([])),
                Response::RateLimited
            ));
        }
        for status in [404, 422] {
            assert!(matches!(
                response_body(status, Cursor::new([])),
                Response::Missing
            ));
        }
        assert!(matches!(
            response_body(500, Cursor::new([])),
            Response::Unavailable
        ));
        assert!(
            matches!(response_body(200, Cursor::new(b"ok")), Response::Found(bytes) if bytes == b"ok")
        );
        let bytes = vec![0; usize::try_from(MAX_BYTES).unwrap()];
        assert!(matches!(
            response_body(200, Cursor::new(&bytes)),
            Response::Found(_)
        ));
        assert!(matches!(
            response_body(200, Cursor::new(vec![0; bytes.len() + 1])),
            Response::Unavailable
        ));
        assert!(matches!(response_body(200, Broken), Response::Unavailable));
    }

    #[test]
    #[expect(
        clippy::disallowed_types,
        clippy::disallowed_methods,
        reason = "exercise the GitHub HTTP client against a local test server"
    )]
    fn http_get_uses_status_mapping_with_local_server() {
        use std::{net::TcpListener, thread};

        for status in [200, 401, 403, 404, 422, 429, 500] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let address = listener.local_addr().unwrap();
            let server = thread::spawn(move || serve_once(&listener, status));
            let mut http = Local::new(String::new(), "token").http;
            let response = http.get(&format!("http://{address}/"), true);
            server.join().unwrap();
            assert!(match status {
                200 => matches!(response, Response::Found(bytes) if bytes == b"ok"),
                401 | 403 | 429 => matches!(response, Response::RateLimited),
                404 | 422 => matches!(response, Response::Missing),
                _ => matches!(response, Response::Unavailable),
            });
        }
    }

    #[test]
    #[expect(
        clippy::disallowed_types,
        clippy::disallowed_methods,
        reason = "local HTTP test server"
    )]
    fn a_redirected_graphql_query_leaves_the_token_behind() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let location = format!("Location: {base}/elsewhere\r\n");
        let server = std::thread::spawn(move || {
            let first = serve(&listener, 302, &location, b"");
            assert!(first.starts_with("POST /graphql "));
            assert!(first.contains("secret-token"));
            let second = serve_body(&listener, 200, b"{}");
            assert!(second.starts_with("GET /elsewhere "));
            assert!(!second.contains("secret-token"));
        });
        let _ = Local::new(base, "secret-token").graphql("{}");
        server.join().unwrap();
    }

    #[test]
    #[expect(
        clippy::disallowed_types,
        clippy::disallowed_methods,
        reason = "local HTTP test server"
    )]
    fn full_logging_never_prints_the_token() {
        struct Capture(std::sync::Mutex<String>);
        impl log::Log for Capture {
            fn enabled(&self, _: &log::Metadata) -> bool {
                true
            }
            fn log(&self, record: &log::Record) {
                self.0.lock().unwrap().push_str(&record.args().to_string());
            }
            fn flush(&self) {}
        }
        static CAPTURE: Capture = Capture(std::sync::Mutex::new(String::new()));
        log::set_logger(&CAPTURE).unwrap();
        log::set_max_level(log::LevelFilter::Trace);
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || serve_body(&listener, 200, b"{}"));
        // Raw bytes are logged 16 to a row, so a long token fills at least one.
        let token = "Z".repeat(64);
        let _ = Local::new(base, &token).graphql("{}");
        assert!(server.join().unwrap().contains(&token));
        let logged = CAPTURE.0.lock().unwrap();
        assert!(logged.contains("REDACTED"), "{logged}");
        assert!(!logged.contains(&token[..16]), "{logged}");
    }

    #[test]
    fn a_token_is_hidden_from_debug_and_dropped_when_no_header_can_hold_it() {
        let value = bearer("secret-token").unwrap();
        assert_eq!(value, "Bearer secret-token");
        assert_eq!(format!("{value:?}"), "Sensitive");
        assert_eq!(bearer("secret\ntoken"), None);
    }

    #[test]
    fn a_graphql_failure_leaves_the_rest_api_reachable() {
        let mut http = Http::new();
        http.authorization = None;
        let _ = http.post("http://127.0.0.1/graphql", "{}");
        let _ = http.post("http://127.0.0.1/graphql", "{}");
        assert_eq!((http.lost.failures, http.lost.skipped), (1, 1));
        let _ = http.get("http://127.0.0.1/", true);
        assert_eq!((http.lost.failures, http.lost.skipped), (2, 1));
    }

    #[test]
    fn http_disables_failed_hosts_and_obeys_overall_deadline() {
        let mut http = Http::new();
        assert!(matches!(
            http.get("http://127.0.0.1/", false),
            Response::Unavailable
        ));
        assert_eq!(http.lost.failures, 1);
        assert!(matches!(
            http.get("http://127.0.0.1/", false),
            Response::Unavailable
        ));
        assert_eq!(http.lost.skipped, 1);
        http.deadline = Instant::now();
        assert!(matches!(
            http.get("https://example.invalid/", false),
            Response::Unavailable
        ));
        assert_eq!(http.lost.skipped, 2);
        assert_eq!(http.lost.failures, 1);
    }
}
