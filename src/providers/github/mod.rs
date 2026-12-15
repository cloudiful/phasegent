mod comments;
mod config;
mod issues;
mod pages;
mod search;

use crate::infra::http_client::{CONNECT_TIMEOUT, REQUEST_TIMEOUT};
use crate::policy::{Capability, Role};
use crate::providers::{ProviderCapabilities, api::PhasegentError};
pub use config::{API, GithubConfig};
use reqwest::blocking::{Client, RequestBuilder};
use reqwest::header::{ACCEPT, AUTHORIZATION, HeaderMap, HeaderValue};
use serde_json::Value;

pub struct GithubProvider {
    config: GithubConfig,
    client: Client,
    scan_start: std::sync::OnceLock<std::time::Instant>,
    comment_parent: std::sync::OnceLock<(u64, u64)>,
}

impl GithubProvider {
    pub(crate) const CAPABILITIES: ProviderCapabilities = ProviderCapabilities {
        issue_lifecycle: true,
        comments: true,
        project_discovery: false,
        legacy_numeric_leases: false,
    };
    pub fn capabilities(&self) -> ProviderCapabilities {
        Self::CAPABILITIES
    }
    pub fn supports(&self, capability: Capability) -> bool {
        matches!(
            capability,
            Capability::IssueRead
                | Capability::IssueSearch
                | Capability::IssueCreate
                | Capability::IssueUpdateBody
                | Capability::IssueClose
                | Capability::CommentRead
                | Capability::CommentCreate
                | Capability::CommentFindMarker
        )
    }
    pub fn repository_scope(&self) -> &str {
        self.config.repository()
    }
    pub fn api_base(&self) -> &str {
        self.config.api_base()
    }

    pub fn for_role(config: GithubConfig, role: Role) -> Result<Self, PhasegentError> {
        let token = crate::infra::config_file::runtime::load_credential(role, "github")
            .map_err(|_| PhasegentError::auth("cannot read GitHub role credential"))?
            .filter(|v| !v.trim().is_empty())
            .ok_or_else(|| PhasegentError::auth("GitHub role credential is not configured"))?;
        let mut auth = HeaderValue::from_str(&format!("Bearer {token}"))
            .map_err(|_| PhasegentError::auth("invalid GitHub credential"))?;
        auth.set_sensitive(true);
        let mut headers = HeaderMap::new();
        headers.insert(AUTHORIZATION, auth);
        headers.insert(
            ACCEPT,
            HeaderValue::from_static("application/vnd.github+json"),
        );
        headers.insert(
            "x-github-api-version",
            HeaderValue::from_static("2026-03-10"),
        );
        let client = Client::builder()
            .default_headers(headers)
            .user_agent(concat!("phasegent/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(REQUEST_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .build()
            .map_err(|_| PhasegentError::config("cannot construct GitHub client"))?;
        Ok(Self {
            config,
            client,
            scan_start: Default::default(),
            comment_parent: Default::default(),
        })
    }

    fn remaining(&self, op: &str) -> Result<std::time::Duration, PhasegentError> {
        let elapsed = self
            .scan_start
            .get_or_init(std::time::Instant::now)
            .elapsed();
        REQUEST_TIMEOUT
            .checked_sub(elapsed)
            .filter(|time| !time.is_zero())
            .ok_or_else(|| PhasegentError::pagination(op, "GitHub scan deadline exceeded"))
    }

    fn scan_get(
        &self,
        request: RequestBuilder,
        op: &str,
    ) -> Result<(Value, HeaderMap), PhasegentError> {
        let result = send(request.timeout(self.remaining(op)?), op, 200);
        self.remaining(op)?;
        result
    }

    fn issues_url(&self) -> String {
        format!("{API}/repos/{}/issues", self.repository_scope())
    }
}

fn send(
    request: RequestBuilder,
    operation: &str,
    expected: u16,
) -> Result<(Value, HeaderMap), PhasegentError> {
    let response = request.send().map_err(|_| PhasegentError::Request {
        operation: operation.into(),
        message: "GitHub request failed".into(),
    })?;
    let status = response.status().as_u16();
    if status != expected {
        return Err(http_error(operation, status, response.headers()));
    }
    let headers = response.headers().clone();
    let row = response.json().map_err(|_| invalid(operation))?;
    Ok((row, headers))
}

fn http_error(operation: &str, status: u16, headers: &HeaderMap) -> PhasegentError {
    let message = match status {
        301 => "GitHub issue transferred or moved",
        401 => return PhasegentError::auth("GitHub authentication failed"),
        403 if headers
            .get("x-ratelimit-remaining")
            .is_some_and(|v| v == "0")
            || headers.contains_key("retry-after") =>
        {
            "GitHub rate limit exceeded"
        }
        403 => "GitHub permission denied or secondary rate limit exceeded",
        404 => {
            return PhasegentError::not_found(
                operation,
                "GitHub resource not found or inaccessible",
            );
        }
        410 => "GitHub issue gone or API version retired",
        429 => "GitHub rate limit exceeded",
        _ => "GitHub request refused",
    };
    PhasegentError::Http {
        operation: operation.into(),
        status,
        message: message.into(),
    }
}

fn invalid(operation: &str) -> PhasegentError {
    PhasegentError::Decode {
        operation: operation.into(),
        message: "invalid GitHub response or mismatched scope".into(),
    }
}

fn positive(row: &Value, key: &str, operation: &str) -> Result<u64, PhasegentError> {
    row[key]
        .as_u64()
        .filter(|v| *v > 0)
        .ok_or_else(|| invalid(operation))
}

fn matches_url(row: &Value, key: &str, url: &str) -> bool {
    row[key]
        .as_str()
        .is_some_and(|s| s.eq_ignore_ascii_case(url))
}
