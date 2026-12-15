mod comments;
mod issues;
mod pages;
mod search;

use crate::infra::{
    config_file::runtime,
    http_client::{CONNECT_TIMEOUT, REQUEST_TIMEOUT, ScanBudget},
};
use crate::policy::{Capability, Role};
use crate::providers::{ProviderCapabilities, api::PhasegentError};
use reqwest::{
    blocking::Client,
    header::{AUTHORIZATION, HeaderValue},
};
use serde_json::{Value, json};

pub const API: &str = "https://api.linear.app/graphql";

pub fn uuid(value: &str) -> bool {
    value.len() == 36
        && value.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_digit() || (b'a'..=b'f').contains(&b),
        })
}

pub fn validate_options(
    base: Option<&str>,
    repository: Option<&str>,
    project: Option<&str>,
    close: Option<&str>,
) -> Result<(), PhasegentError> {
    if base.is_some_and(|v| v != API)
        || repository.is_some()
        || project.is_some()
        || close.is_some()
    {
        return Err(PhasegentError::config(
            "Linear uses only https://api.linear.app/graphql and linearTeamId; --repository, --project-id and --close-status-id are unsupported",
        ));
    }
    Ok(())
}

pub struct LinearConfig(String);
impl LinearConfig {
    pub fn resolve(role: Role) -> Result<Self, PhasegentError> {
        runtime::linear_team_id(role)
            .map_err(|_| PhasegentError::config("cannot read Linear role configuration"))?
            .filter(|v| uuid(v))
            .map(Self)
            .ok_or_else(|| {
                PhasegentError::config(
                    "Linear requires a canonical lowercase UUID in the role's linearTeamId",
                )
            })
    }
    pub fn pinned(role: Role, instance: &str, project: &str) -> Result<Self, PhasegentError> {
        let config = Self::resolve(role)?;
        if instance != API || config.0 != project {
            return Err(PhasegentError::config(
                "Linear binding does not match the configured team or endpoint",
            ));
        }
        Ok(config)
    }
    pub fn team_id(&self) -> &str {
        &self.0
    }
}

pub struct LinearProvider {
    config: LinearConfig,
    client: Client,
}
impl LinearProvider {
    pub const CAPABILITIES: ProviderCapabilities = ProviderCapabilities {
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
    pub fn team_id(&self) -> &str {
        self.config.team_id()
    }
    pub fn api_base(&self) -> &str {
        API
    }
    pub fn for_role(config: LinearConfig, role: Role) -> Result<Self, PhasegentError> {
        let key = runtime::linear_key(role, config.team_id())
            .map_err(|_| PhasegentError::auth("cannot read Linear role credential"))?
            .filter(|s| !s.is_empty() && !s.contains(char::is_whitespace))
            .ok_or_else(|| {
                PhasegentError::auth("Linear personal API key required for this role")
            })?;
        let mut auth = HeaderValue::from_str(&key)
            .map_err(|_| PhasegentError::auth("invalid Linear credential"))?;
        auth.set_sensitive(true);
        let client = Client::builder()
            .default_headers([(AUTHORIZATION, auth)].into_iter().collect())
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(REQUEST_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .build()
            .map_err(|_| PhasegentError::config("cannot construct Linear client"))?;
        Ok(Self { config, client })
    }
    fn query(&self, query: &'static str, variables: Value) -> Result<Value, PhasegentError> {
        self.query_with_budget(query, variables, ScanBudget::default())
    }
    fn query_with_budget(
        &self,
        query: &'static str,
        variables: Value,
        budget: ScanBudget,
    ) -> Result<Value, PhasegentError> {
        let response = self
            .client
            .post(API)
            .json(&json!({"query":query,"variables":variables}))
            .timeout(budget.remaining("Linear GraphQL")?)
            .send();
        budget.remaining("Linear GraphQL")?;
        let response = response.map_err(|_| failure("Linear request failed"))?;
        let status = response.status().as_u16();
        if status != 200 {
            return Err(PhasegentError::Http {
                operation: "Linear GraphQL".into(),
                status,
                message: if status == 429 {
                    "Linear rate limit exceeded"
                } else {
                    "Linear HTTP request failed"
                }
                .into(),
            });
        }
        let data = response.json();
        budget.remaining("Linear GraphQL")?;
        envelope(data.map_err(|_| invalid())?)
    }
}
fn failure(message: &str) -> PhasegentError {
    PhasegentError::Request {
        operation: "Linear GraphQL".into(),
        message: message.into(),
    }
}
fn invalid() -> PhasegentError {
    PhasegentError::Decode {
        operation: "Linear GraphQL".into(),
        message: "invalid Linear response".into(),
    }
}
fn envelope(mut value: Value) -> Result<Value, PhasegentError> {
    if let Some(errors) = value.get("errors") {
        let errors = errors.as_array().ok_or_else(invalid)?;
        if errors.iter().any(|e| {
            matches!(
                e["extensions"]["code"].as_str(),
                Some("RATELIMITED" | "RATE_LIMITED")
            )
        }) {
            return Err(failure("Linear rate limit exceeded"));
        }
        if !errors.is_empty() {
            return Err(failure("Linear GraphQL operation failed"));
        }
    }
    if !value["data"].is_object() {
        return Err(invalid());
    }
    Ok(value["data"].take())
}
