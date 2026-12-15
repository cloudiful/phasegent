mod adf;
mod comments;
mod issues;
mod pages;
mod search;

use crate::infra::{
    config_file::{RoleConfig, runtime},
    http_client::{CONNECT_TIMEOUT, REQUEST_TIMEOUT, ScanBudget},
};
use crate::policy::Role;
use crate::providers::{
    ProviderCapabilities,
    api::{IssueSummary, PhasegentError},
};
use reqwest::{Method, blocking::Client};
use serde_json::Value;

pub fn validate_options(
    base: Option<&str>,
    repository: Option<&str>,
    project: Option<&str>,
    close: Option<&str>,
) -> Result<(), PhasegentError> {
    if base.is_some() || repository.is_some() || project.is_some() || close.is_some() {
        return Err(PhasegentError::config(
            "Jira uses only role settings; --api-base, --repository, --project-id and --close-status-id are unsupported",
        ));
    }
    Ok(())
}

pub fn scope_root(scope: &str) -> Option<String> {
    let (host, tail) = scope.split_once('/')?;
    let tenant = host.strip_suffix(".atlassian.net")?;
    if !(1..=63).contains(&tenant.len())
        || tenant.starts_with('-')
        || tenant.ends_with('-')
        || !tenant
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return None;
    }
    let (root, key) = match tail.split_once('/') {
        Some((cloud, key)) if crate::providers::linear::uuid(cloud) => {
            (format!("https://api.atlassian.com/ex/jira/{cloud}"), key)
        }
        Some(_) => return None,
        None => (format!("https://{host}"), tail),
    };
    if !(2..=10).contains(&key.len())
        || !key.as_bytes()[0].is_ascii_uppercase()
        || !key
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
    {
        return None;
    }
    Some(root)
}

#[derive(PartialEq)]
pub struct JiraConfig {
    site: String,
    root: String,
    scope: String,
    key: String,
    email: String,
    issue_type: Option<u64>,
    done_status: Option<u64>,
}
fn settings(role: Role) -> Result<RoleConfig, PhasegentError> {
    runtime::jira_role(role)
        .map_err(|_| PhasegentError::config("cannot read Jira role configuration"))
}
impl JiraConfig {
    fn parse(entry: &RoleConfig) -> Result<Self, PhasegentError> {
        let bad = || {
            PhasegentError::config(
                "invalid Jira role settings: check jiraSite, jiraProjectKey, jiraEmail and optional jiraCloudId, jiraIssueTypeId, jiraDoneStatusId",
            )
        };
        let site = entry.jira_site.as_deref().ok_or_else(bad)?;
        let host = site.strip_prefix("https://").ok_or_else(bad)?;
        let key = entry.jira_project_key.as_deref().ok_or_else(bad)?;
        let email = entry.jira_email.as_deref().ok_or_else(bad)?;
        let (user, domain) = email.split_once('@').ok_or_else(bad)?;
        if host.contains('/')
            || key.contains('/')
            || user.is_empty()
            || domain.is_empty()
            || domain.contains('@')
            || email.contains(':')
            || !email.bytes().all(|b| b.is_ascii_graphic())
            || entry.jira_issue_type_id == Some(0)
            || entry.jira_done_status_id == Some(0)
        {
            return Err(bad());
        }
        let scope = match &entry.jira_cloud_id {
            Some(id) => format!("{host}/{id}/{key}"),
            None => format!("{host}/{key}"),
        };
        let root = scope_root(&scope).ok_or_else(bad)?;
        Ok(Self {
            site: site.into(),
            root,
            scope,
            key: key.into(),
            email: email.into(),
            issue_type: entry.jira_issue_type_id,
            done_status: entry.jira_done_status_id,
        })
    }
    pub fn resolve(role: Role) -> Result<Self, PhasegentError> {
        Self::parse(&settings(role)?)
    }
    pub fn pinned(role: Role, instance: &str, project: &str) -> Result<Self, PhasegentError> {
        let config = Self::resolve(role)?;
        if config.root != instance || config.scope != project {
            return Err(PhasegentError::config(
                "Jira binding does not match role scope",
            ));
        }
        Ok(config)
    }
    pub fn project_scope(&self) -> &str {
        &self.scope
    }
}

pub struct JiraProvider {
    config: JiraConfig,
    client: Client,
    token: String,
    attested: std::cell::Cell<Option<AttestedIssue>>,
}
#[derive(Clone, Copy)]
struct AttestedIssue {
    number: u64,
    project: u64,
    id: u64,
}
impl JiraProvider {
    pub const CAPABILITIES: ProviderCapabilities = ProviderCapabilities {
        issue_lifecycle: true,
        comments: true,
        project_discovery: false,
        legacy_numeric_leases: false,
    };
    pub fn api_base(&self) -> &str {
        &self.config.root
    }
    pub fn project_scope(&self) -> &str {
        self.config.project_scope()
    }
    pub fn for_role(config: JiraConfig, role: Role) -> Result<Self, PhasegentError> {
        let mut entry = settings(role)?;
        if JiraConfig::parse(&entry)? != config {
            return Err(PhasegentError::config("Jira role configuration changed"));
        }
        let token = entry
            .credentials
            .remove("jira")
            .map(|v| v.value)
            .filter(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_graphic()))
            .ok_or_else(|| PhasegentError::auth("missing or invalid Jira API token"))?;
        let client = Client::builder()
            .https_only(true)
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(REQUEST_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .build()
            .map_err(|_| PhasegentError::config("cannot construct Jira client"))?;
        Ok(Self {
            config,
            client,
            token,
            attested: Default::default(),
        })
    }
    fn get(&self, path: &str) -> Result<Value, PhasegentError> {
        self.request(Method::GET, path, None, 200)
    }
    fn request(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
        expected: u16,
    ) -> Result<Value, PhasegentError> {
        self.request_with_budget(method, path, body, expected, ScanBudget::default())
    }
    fn get_with_budget(&self, path: &str, budget: ScanBudget) -> Result<Value, PhasegentError> {
        self.request_with_budget(Method::GET, path, None, 200, budget)
    }
    fn request_with_budget(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
        expected: u16,
        budget: ScanBudget,
    ) -> Result<Value, PhasegentError> {
        let operation = format!("Jira {method}");
        let mut request = self
            .client
            .request(method, format!("{}/rest/api/3/{path}", self.api_base()))
            .basic_auth(&self.config.email, Some(&self.token));
        if let Some(data) = body {
            request = request.json(&data);
        }
        let response = request.timeout(budget.remaining(&operation)?).send();
        budget.remaining(&operation)?;
        let response = response.map_err(|_| PhasegentError::Request {
            operation: operation.clone(),
            message: "Jira request failed".into(),
        })?;
        let status = response.status().as_u16();
        if status != expected {
            return Err(PhasegentError::Http {
                operation,
                status,
                message: if status == 429 {
                    "Jira rate limit exceeded"
                } else {
                    "Jira request failed"
                }
                .into(),
            });
        }
        if status == 204 {
            return Ok(Value::Null);
        }
        let data = response.json();
        budget.remaining(&operation)?;
        data.map_err(|_| invalid())
    }
    fn project_id(&self, budget: ScanBudget) -> Result<u64, PhasegentError> {
        if self.config.root != self.config.site
            && self.get_with_budget("serverInfo", budget)?["baseUrl"] != self.config.site
        {
            return Err(invalid());
        }
        let project = self.get_with_budget(&format!("project/{}", self.config.key), budget)?;
        if project["key"] != self.config.key {
            return Err(invalid());
        }
        numeric(&project["id"])
    }
    pub fn get_issue(&self, number: u64) -> Result<IssueSummary, PhasegentError> {
        Ok(self.current(number)?.summary)
    }
    fn current(&self, number: u64) -> Result<issues::Current, PhasegentError> {
        self.current_with_budget(number, ScanBudget::default())
    }
    fn current_with_budget(
        &self,
        number: u64,
        budget: ScanBudget,
    ) -> Result<issues::Current, PhasegentError> {
        if number == 0 {
            return Err(PhasegentError::config(
                "positive Jira issue number required",
            ));
        }
        let attested = self.attested.get().filter(|a| a.number == number);
        let project = match attested {
            Some(a) => a.project,
            None => self.project_id(budget)?,
        };
        let current = self.read_issue(
            &format!("{}-{number}", self.config.key),
            number,
            project,
            budget,
        )?;
        let id = current.summary.id;
        if attested.is_some_and(|a| a.id != id) {
            return Err(invalid());
        }
        self.attested.set(Some(AttestedIssue {
            number,
            project,
            id,
        }));
        Ok(current)
    }
    fn read_issue(
        &self,
        selector: &str,
        number: u64,
        project: u64,
        budget: ScanBudget,
    ) -> Result<issues::Current, PhasegentError> {
        let mut issue = self.get_with_budget(
            &format!("issue/{selector}?fields=project,summary,description,status,issuetype"),
            budget,
        )?;
        let summary = self.summary(&issue, number, project)?;
        Ok(issues::Current {
            summary,
            project,
            fields: issue["fields"].take(),
        })
    }
    fn number(&self, issue: &Value) -> Result<u64, PhasegentError> {
        issue["key"]
            .as_str()
            .and_then(|s| s.strip_prefix(&self.config.key))
            .and_then(|s| s.strip_prefix('-'))
            .and_then(|v| {
                v.parse::<u64>()
                    .ok()
                    .filter(|n| *n > 0 && n.to_string() == v)
            })
            .ok_or_else(invalid)
    }
    fn summary(
        &self,
        issue: &Value,
        number: u64,
        project: u64,
    ) -> Result<IssueSummary, PhasegentError> {
        let key = format!("{}-{number}", self.config.key);
        let fields = &issue["fields"];
        if issue["key"] != key
            || fields["project"]["key"] != self.config.key
            || numeric(&fields["project"]["id"])? != project
        {
            return Err(invalid());
        }
        let state = match fields["status"]["statusCategory"]["key"].as_str() {
            Some("done") => "closed",
            Some("new" | "indeterminate") => "open",
            _ => return Err(invalid()),
        };
        let body = description(fields.get("description").ok_or_else(invalid)?)?;
        Ok(IssueSummary {
            id: numeric(&issue["id"])?,
            number,
            title: fields["summary"].as_str().ok_or_else(invalid)?.into(),
            body,
            state: state.into(),
            html_url: Some(format!("{}/browse/{key}", self.config.site)),
            project: None,
        })
    }
}
fn invalid() -> PhasegentError {
    PhasegentError::Decode {
        operation: "Jira REST v3".into(),
        message: "invalid or off-scope Jira response".into(),
    }
}
fn numeric(value: &Value) -> Result<u64, PhasegentError> {
    let raw = value.as_str().ok_or_else(invalid)?;
    raw.parse::<u64>()
        .ok()
        .filter(|n| *n > 0 && n.to_string() == raw)
        .ok_or_else(invalid)
}
fn description(doc: &Value) -> Result<String, PhasegentError> {
    if doc.is_null() {
        return Ok(String::new());
    }
    if doc["type"] != "doc" || doc["version"] != 1 {
        return Err(invalid());
    }
    let mut out = String::new();
    for (i, node) in doc["content"]
        .as_array()
        .ok_or_else(invalid)?
        .iter()
        .enumerate()
    {
        if i > 0 {
            out.push('\n');
        }
        render(node, &mut out)?;
    }
    Ok(out)
}
fn render(node: &Value, out: &mut String) -> Result<(), PhasegentError> {
    match node["type"].as_str().ok_or_else(invalid)? {
        "text" => out.push_str(node["text"].as_str().ok_or_else(invalid)?),
        "hardBreak" => out.push('\n'),
        "paragraph" if node.get("content").is_none() => (),
        _ => {
            if let Some(content) = node.get("content") {
                for child in content.as_array().ok_or_else(invalid)? {
                    render(child, out)?;
                }
            } else {
                out.push('\u{fffc}');
            }
        }
    }
    Ok(())
}
