//! The GitHub API, for token checks and AppHub submissions.

use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};

use gio::prelude::*;
use serde_json::Value;
use soup::prelude::*;

use crate::app_constants::APPLICATION_ID;
use crate::error::{Error, Kind, Result, check_cancelled};
use crate::http;
use crate::i18n::{gettext, i18n_f};
use crate::json::{self, Object};
use crate::signal::Signal;
use crate::tls_session;
use crate::token_store;
use crate::util;

/// Required JSON fields must fail as errors, not read as empty matches.
pub mod submission_json {
    use super::*;

    fn data_error(message: String) -> Error {
        Error::new(Kind::Io(gio::IOErrorEnum::InvalidData), message)
    }

    fn invalid(key: &str) -> Error {
        data_error(i18n_f("Invalid submission field: %s", &[key]))
    }

    pub fn object(node: &Value) -> Result<&Object> {
        node.as_object()
            .ok_or_else(|| data_error(gettext("Expected a JSON object in submission data.")))
    }

    pub fn member<'a>(object: &'a Object, key: &str) -> Result<&'a Value> {
        object
            .get(key)
            .ok_or_else(|| data_error(i18n_f("Missing submission field: %s", &[key])))
    }

    pub fn child<'a>(parent: &'a Object, key: &str) -> Result<&'a Object> {
        object(member(parent, key)?)
    }

    pub fn array(node: &Value) -> Result<&Vec<Value>> {
        node.as_array()
            .ok_or_else(|| data_error(gettext("Expected a JSON array in submission data.")))
    }

    pub fn text<'a>(object: &'a Object, key: &str) -> Result<&'a str> {
        member(object, key)?
            .as_str()
            .filter(|text| !text.is_empty())
            .ok_or_else(|| invalid(key))
    }

    pub fn boolean(object: &Object, key: &str, fallback: bool) -> Result<bool> {
        match object.get(key) {
            None => Ok(fallback),
            Some(value) => value.as_bool().ok_or_else(|| invalid(key)),
        }
    }

    pub fn integer(object: &Object, key: &str) -> Result<i64> {
        member(object, key)?.as_i64().ok_or_else(|| invalid(key))
    }
}

#[derive(Debug, Clone)]
pub struct GitHubReply {
    pub status: u32,
    pub body: Value,
    pub scopes: String,
    pub requests_remaining: Option<i64>,
    pub requests_limit: Option<i64>,
}

impl GitHubReply {
    pub fn new(status: u32, body: Value) -> Self {
        GitHubReply {
            status,
            body,
            scopes: String::new(),
            requests_remaining: None,
            requests_limit: None,
        }
    }

    pub fn read_rate_limit(&mut self, headers: &soup::MessageHeaders) {
        let number = |key| {
            headers
                .one(key)?
                .parse()
                .ok()
                .filter(|value: &i64| *value >= 0)
        };
        self.requests_remaining = number("X-RateLimit-Remaining");
        self.requests_limit = number("X-RateLimit-Limit");
    }

    pub fn usage_summary(&self) -> Option<String> {
        let (remaining, limit) = (self.requests_remaining?, self.requests_limit?);
        Some(i18n_f(
            "Token is valid — %s / %s requests remaining",
            &[&remaining.to_string(), &limit.to_string()],
        ))
    }
}

/// Injectable transport keeps workflow tests off the network and away from real accounts.
pub type Transport = Box<
    dyn Fn(&str, &str, Option<&str>, Option<&gio::Cancellable>) -> Result<GitHubReply>
        + Send
        + Sync,
>;

pub struct GitHubClient {
    token: String,
    transport: Option<Transport>,
    /// Requests stop once this setting is off.
    enabled_key: Option<&'static str>,
}

impl GitHubClient {
    pub fn new(token: &str, enabled_key: Option<&'static str>) -> Self {
        GitHubClient {
            token: token.to_owned(),
            transport: None,
            enabled_key,
        }
    }

    pub fn with_transport(token: &str, transport: Transport) -> Self {
        GitHubClient {
            token: token.to_owned(),
            transport: Some(transport),
            enabled_key: None,
        }
    }

    pub fn request(
        &self,
        method: &str,
        path: &str,
        body: Option<&Value>,
        cancellable: Option<&gio::Cancellable>,
    ) -> Result<GitHubReply> {
        if !path.starts_with('/') || path.starts_with("//") || path.contains("://") {
            return Err(Error::failed("Invalid GitHub API path"));
        }
        check_cancelled(cancellable)?;
        if let Some(key) = self.enabled_key
            && !gio::Settings::new(APPLICATION_ID).boolean(key)
        {
            return Err(Error::new(
                Kind::Io(gio::IOErrorEnum::Cancelled),
                gettext("GitHub token use is disabled in Preferences."),
            ));
        }
        let body = body.map(json::compact);
        if let Some(transport) = &self.transport {
            return transport(method, path, body.as_deref(), cancellable);
        }
        let session = http::session(30);
        let message = http::message(method, &format!("https://api.github.com{path}"))?;
        // Never forward the token to a redirect destination.
        message.set_flags(soup::MessageFlags::NO_REDIRECT);
        if let Some(headers) = message.request_headers() {
            headers.replace("Authorization", &format!("Bearer {}", self.token));
            headers.replace("Accept", "application/vnd.github+json");
            headers.replace("X-GitHub-Api-Version", "2022-11-28");
        }
        if let Some(body) = body {
            let bytes = glib::Bytes::from_owned(body.into_bytes());
            message.set_request_body_from_bytes(Some("application/json"), Some(&bytes));
        }
        let data = tls_session::with_session(|| {
            let input = session.send(&message, cancellable)?;
            http::read_all(&input, 8 * 1024 * 1024, cancellable)?
                .ok_or_else(|| Error::failed(gettext("GitHub response is too large.")))
        })?;
        let mut reply = GitHubReply::new(
            http::status(&message),
            json::parse(&data)?.unwrap_or_default(),
        );
        if let Some(headers) = message.response_headers() {
            reply.scopes = headers
                .one("X-OAuth-Scopes")
                .unwrap_or_default()
                .to_string();
            reply.read_rate_limit(&headers);
        }
        Ok(reply)
    }

    /// The body of a successful reply.
    pub fn require(
        &self,
        method: &str,
        path: &str,
        body: Option<&Value>,
        cancellable: Option<&gio::Cancellable>,
    ) -> Result<Value> {
        let reply = self.request(method, path, body, cancellable)?;
        if !(200..300).contains(&reply.status) {
            return Err(status_error(reply.status));
        }
        Ok(reply.body)
    }
}

pub fn status_error(status: u32) -> Error {
    let denied = |message| Error::new(Kind::Io(gio::IOErrorEnum::PermissionDenied), message);
    match status {
        401 => denied(gettext(
            "GitHub token is invalid or expired. Test the corresponding token again in Preferences.",
        )),
        403 | 429 => denied(gettext(
            "GitHub denied access or its rate limit was reached. Check token permissions and try again later.",
        )),
        _ => Error::failed(i18n_f(
            "GitHub request failed (HTTP %u). Please retry.",
            &[&status.to_string()],
        )),
    }
}

/// The login of a "/user" reply.
pub fn authenticate(reply: &GitHubReply, submission: bool) -> Result<String> {
    if reply.status != 200 {
        return Err(status_error(reply.status));
    }
    let login = submission_json::text(submission_json::object(&reply.body)?, "login")?;
    if !util::regex_match_simple("^[A-Za-z0-9][A-Za-z0-9-]*$", login) {
        return Err(Error::new(
            Kind::Io(gio::IOErrorEnum::InvalidData),
            gettext("GitHub did not return a valid account."),
        ));
    }
    if submission && !submission_scope(&reply.scopes) {
        return Err(Error::new(
            Kind::Io(gio::IOErrorEnum::PermissionDenied),
            gettext(
                "AppHub submissions require a classic GitHub token with public_repo scope (or repo scope).",
            ),
        ));
    }
    Ok(login.to_owned())
}

pub fn submission_scope(scopes: &str) -> bool {
    scopes
        .split(',')
        .any(|scope| matches!(util::strip(scope), "public_repo" | "repo"))
}

// AppHub CI runs Prettier with this width; submitted manifests must match.
const APPHUB_JSON_WIDTH: usize = 100;

/// Human-readable JSON as Prettier writes it: two-space indentation, objects expanded, and arrays
/// of scalars on one line when they fit AppHub's print width.
pub fn pretty_json(node: &Value) -> String {
    let mut text = String::new();
    pretty_write(&mut text, node, 0, 0, 0);
    text
}

/// `column` is the number of characters already written on the current line. `trailing` counts what
/// follows on it (a comma); Prettier includes it in its fit check.
fn pretty_write(text: &mut String, node: &Value, depth: usize, column: usize, trailing: usize) {
    let indent = |text: &mut String, depth: usize| text.push_str(&"  ".repeat(depth));
    let inner = (depth + 1) * 2;
    let end_line = |text: &mut String, last: bool| text.push_str(if last { "\n" } else { ",\n" });
    match node {
        Value::Object(object) if !object.is_empty() => {
            text.push_str("{\n");
            for (i, (key, value)) in object.iter().enumerate() {
                let last = i + 1 == object.len();
                let key = json::compact(&key.as_str().into());
                indent(text, depth + 1);
                text.push_str(&key);
                text.push_str(": ");
                let column = inner + key.chars().count() + 2;
                pretty_write(text, value, depth + 1, column, usize::from(!last));
                end_line(text, last);
            }
            indent(text, depth);
            text.push('}');
        }
        Value::Array(array) if !array.is_empty() => {
            if !array
                .iter()
                .any(|value| value.is_object() || value.is_array())
            {
                let values: Vec<_> = array.iter().map(json::compact).collect();
                let flat = format!("[{}]", values.join(", "));
                if column + flat.chars().count() + trailing <= APPHUB_JSON_WIDTH {
                    text.push_str(&flat);
                    return;
                }
            }
            text.push_str("[\n");
            for (i, value) in array.iter().enumerate() {
                let last = i + 1 == array.len();
                indent(text, depth + 1);
                pretty_write(text, value, depth + 1, inner, usize::from(!last));
                end_line(text, last);
            }
            indent(text, depth);
            text.push(']');
        }
        _ => text.push_str(&json::compact(node)),
    }
}

/// Independent, session-only verification for updates and AppHub submissions.
pub struct GitHubAuth {
    submissions: bool,
    enabled_key: &'static str,
    state: Mutex<AuthState>,
    pub changed: Signal<()>,
}

#[derive(Default)]
struct AuthState {
    cancellable: Option<gio::Cancellable>,
    generation: u32,
    ready: bool,
    checking: bool,
    status: String,
}

static UPDATES: LazyLock<GitHubAuth> = LazyLock::new(|| GitHubAuth::new(false));
static APPHUB: LazyLock<GitHubAuth> = LazyLock::new(|| GitHubAuth::new(true));

impl GitHubAuth {
    fn new(submissions: bool) -> Self {
        let enabled_key = if submissions {
            "apphub-token-enabled"
        } else {
            "github-token-enabled"
        };
        // Lives as long as the process, like what it reports to.
        let settings = std::mem::ManuallyDrop::new(gio::Settings::new(APPLICATION_ID));
        settings.connect_changed(Some(enabled_key), move |_, _| {
            let auth = if submissions {
                GitHubAuth::apphub()
            } else {
                GitHubAuth::updates()
            };
            auth.invalidate();
        });
        // GSettings reports a key only after it was read.
        settings.boolean(enabled_key);
        GitHubAuth {
            submissions,
            enabled_key,
            state: Mutex::default(),
            changed: Signal::default(),
        }
    }

    pub fn updates() -> &'static GitHubAuth {
        &UPDATES
    }

    pub fn apphub() -> &'static GitHubAuth {
        &APPHUB
    }

    fn state(&self) -> MutexGuard<'_, AuthState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn enabled(&self) -> bool {
        gio::Settings::new(APPLICATION_ID).boolean(self.enabled_key)
    }

    pub fn ready(&self) -> bool {
        self.state().ready
    }

    pub fn checking(&self) -> bool {
        self.state().checking
    }

    pub fn status(&self) -> String {
        self.state().status.clone()
    }

    fn idle_status(&self) -> String {
        if !self.enabled() {
            gettext("Token use is disabled.")
        } else if self.submissions {
            gettext("Save and test the dedicated AppHub token to enable submissions.")
        } else {
            gettext("Save and test a GitHub token for updates.")
        }
    }

    // Ends a running check and starts a new generation, which its result no longer matches.
    fn restart(
        &self,
        checking: bool,
        status: String,
        cancellable: Option<gio::Cancellable>,
    ) -> u32 {
        let mut state = self.state();
        if let Some(old) = state.cancellable.take() {
            old.cancel();
        }
        *state = AuthState {
            cancellable,
            generation: state.generation.wrapping_add(1),
            ready: false,
            checking,
            status,
        };
        state.generation
    }

    pub fn invalidate(&self) {
        self.restart(false, self.idle_status(), None);
        self.changed.emit(());
    }

    pub async fn verify(&self) {
        let token = match (self.enabled(), self.submissions) {
            (false, _) => None,
            (true, true) => token_store::get_apphub_request_token(),
            (true, false) => token_store::get_token(),
        };
        let client = GitHubClient::new(token.as_deref().unwrap_or(""), Some(self.enabled_key));
        self.verify_client(client, token.is_some_and(|token| !token.is_empty()))
            .await;
    }

    pub async fn verify_client(&self, client: GitHubClient, has_token: bool) {
        let checking = self.enabled() && has_token;
        let status = if checking {
            gettext("Testing GitHub authentication…")
        } else {
            self.idle_status()
        };
        let cancellable = gio::Cancellable::new();
        let attempt = self.restart(checking, status, Some(cancellable.clone()));
        self.changed.emit(());
        if !checking {
            return;
        }
        let (submissions, cancel) = (self.submissions, cancellable.clone());
        let result = gio::spawn_blocking(move || check_token(&client, submissions, &cancel)).await;
        let (allowed, status) = match result {
            Ok(Ok(result)) => result,
            Ok(Err(e)) => (false, e.message),
            Err(_) => (false, String::new()),
        };
        {
            let mut state = self.state();
            if attempt != state.generation || cancellable.is_cancelled() || !self.enabled() {
                return;
            }
            state.checking = false;
            state.ready = allowed;
            state.status = status;
        }
        self.changed.emit(());
    }
}

// Whether the token may be used, and what to say about it.
fn check_token(
    client: &GitHubClient,
    submissions: bool,
    cancellable: &gio::Cancellable,
) -> Result<(bool, String)> {
    let reply = client.request("GET", "/user", None, Some(cancellable))?;
    let login = authenticate(&reply, false)?;
    if !submissions {
        return Ok((
            true,
            reply
                .usage_summary()
                .unwrap_or_else(|| gettext("Token is valid")),
        ));
    }
    let allowed = submission_scope(&reply.scopes);
    let status = if allowed {
        i18n_f(
            "Authenticated as %s — AppHub submissions available.",
            &[&login],
        )
    } else {
        i18n_f(
            "Authenticated as %s. AppHub requires a classic token with public_repo scope.",
            &[&login],
        )
    };
    Ok((allowed, status))
}
