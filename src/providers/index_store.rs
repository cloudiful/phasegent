use serde::Serialize;

use crate::providers::api::ISSUE_SEARCH_MAX_BODY_BYTES;
use crate::providers::api::truncate_to_byte_limit;

/// Bounded envelope returned by scoped local lexical search.
#[derive(Debug, Serialize, Clone)]
pub struct IssueIndexSearchItem {
    pub source: String,
    pub project: String,
    pub external_id: String,
    pub issue_number: u64,
    pub title: String,
    pub state: String,
    pub html_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body_truncated: Option<bool>,
}

impl IssueIndexSearchItem {
    pub fn from_document(
        doc: &crate::providers::index::IssueIndexDocument,
        include_body: bool,
    ) -> Self {
        if !include_body {
            Self {
                source: doc.key.source.clone(),
                project: doc.key.project.clone(),
                external_id: doc.key.external_id.clone(),
                issue_number: doc.issue_number,
                title: doc.title.clone(),
                state: doc.state.clone(),
                html_url: doc.url.clone(),
                body: None,
                body_truncated: None,
            }
        } else {
            let truncated = doc.body.len() > ISSUE_SEARCH_MAX_BODY_BYTES;
            let body = if truncated {
                truncate_to_byte_limit(&doc.body, ISSUE_SEARCH_MAX_BODY_BYTES).to_owned()
            } else {
                doc.body.clone()
            };
            Self {
                source: doc.key.source.clone(),
                project: doc.key.project.clone(),
                external_id: doc.key.external_id.clone(),
                issue_number: doc.issue_number,
                title: doc.title.clone(),
                state: doc.state.clone(),
                html_url: doc.url.clone(),
                body: Some(body),
                body_truncated: Some(truncated),
            }
        }
    }
}

#[derive(Debug, Serialize)]
pub struct IssueIndexSearchResult {
    pub items: Vec<IssueIndexSearchItem>,
    pub offset: usize,
    pub limit: usize,
    pub total_count: usize,
    pub has_more: bool,
}

/// Deterministic scope that keys every index document.
/// `source` is the provider kind literal (`redmine`/`local`),
/// `project` is the stable project identifier for that provider.
#[derive(Debug, Clone, Eq, PartialEq)]
pub struct IssueIndexScope {
    pub source: String,
    pub project: String,
}

impl IssueIndexScope {
    pub fn new(source: impl Into<String>, project: impl Into<String>) -> Result<Self, String> {
        let source = source.into();
        let project = project.into();
        if source.trim().is_empty() || project.trim().is_empty() {
            return Err("scope source and project must be non-empty".to_owned());
        }
        Ok(Self {
            source: source.trim().to_owned(),
            project: project.trim().to_owned(),
        })
    }
}

/// Derive a stable scope from a resolved dispatcher.
/// Redmine uses the explicit project id (required); the local backend
/// warms under a stable local scope. Returns a config error when the
/// Redmine project id is missing so callers never silently index all
/// projects.
pub fn provider_scope(
    dispatcher: &crate::providers::ProviderDispatcher,
) -> Result<IssueIndexScope, crate::providers::api::PhasegentError> {
    use crate::providers::api::PhasegentError;
    match dispatcher {
        crate::providers::ProviderDispatcher::Redmine(provider) => {
            let project = provider
                .config
                .project_id
                .as_deref()
                .filter(|v| !v.trim().is_empty())
                .ok_or_else(|| {
                    PhasegentError::config(
                        "Redmine project id is required for issue index operations; use --project-id",
                    )
                })?;
            Ok(IssueIndexScope {
                source: "redmine".to_owned(),
                project: project.trim().to_owned(),
            })
        }
        crate::providers::ProviderDispatcher::Forgejo(provider) => {
            IssueIndexScope::new("forgejo", provider.repository_scope())
                .map_err(PhasegentError::config)
        }
        crate::providers::ProviderDispatcher::Gitea(provider) => {
            IssueIndexScope::new("gitea", provider.repository_scope())
                .map_err(PhasegentError::config)
        }
        crate::providers::ProviderDispatcher::Jira(provider) => {
            IssueIndexScope::new("jira", provider.project_scope()).map_err(PhasegentError::config)
        }
        crate::providers::ProviderDispatcher::Linear(provider) => {
            IssueIndexScope::new("linear", provider.team_id()).map_err(PhasegentError::config)
        }
        crate::providers::ProviderDispatcher::Github(provider) => {
            IssueIndexScope::new("github", provider.repository_scope())
                .map_err(PhasegentError::config)
        }
        crate::providers::ProviderDispatcher::Gitlab(provider) => {
            IssueIndexScope::new("gitlab", provider.repository_scope())
                .map_err(PhasegentError::config)
        }
        // Local backend warms under a stable local scope.
        crate::providers::ProviderDispatcher::Local(_) => Ok(IssueIndexScope {
            source: "local".to_owned(),
            project: "default".to_owned(),
        }),
    }
}

/// Derive a stable scope from explicit CLI args without any provider
/// credential/config/network lookup. Used only for transparent-fallback
/// scoping when the dispatcher is unavailable (resolution/auth failed).
/// Returns `None` when the explicit args do not determine a scope, in
/// which case callers must keep the original provider error instead of
/// querying an unattributable index. Never reads Storage, env provider
/// defaults, or the network.
pub fn explicit_scope(
    provider_kind: Option<crate::providers::ProviderKind>,
    repository: Option<&str>,
    project_id: Option<&str>,
) -> Option<IssueIndexScope> {
    let kind = provider_kind?;
    match kind {
        crate::providers::ProviderKind::Redmine => {
            let pid = project_id?.trim();
            if pid.is_empty() {
                return None;
            }
            IssueIndexScope::new("redmine", pid).ok()
        }
        // Local yields no narrow scope from an explicit kind; callers keep
        // the original provider error rather than querying an unscoped index.
        crate::providers::ProviderKind::Local => None,
        crate::providers::ProviderKind::Forgejo => {
            let repository = crate::providers::forgejo::validate_repository(repository?).ok()?;
            IssueIndexScope::new("forgejo", &repository).ok()
        }
        crate::providers::ProviderKind::Gitea => None,
        crate::providers::ProviderKind::Jira => None,
        crate::providers::ProviderKind::Linear => None,
        crate::providers::ProviderKind::Github => None,
        crate::providers::ProviderKind::Gitlab => {
            // The index key has no trusted-instance component, so GitLab never
            // derives a lexical scope; search stays live-only.
            let _ = repository?;
            None
        }
    }
}

/// Convert a local lexical scope plus requested search state into the
/// storage-layer [`crate::providers::index::LexicalScope`]. `state`
/// `all`/empty means no state filter.
pub fn lexical_scope_for_state(
    scope: Option<&IssueIndexScope>,
    state: &str,
) -> crate::providers::index::LexicalScope {
    use crate::providers::index::LexicalScope;
    let state_trimmed = state.trim();
    let state_filter = match state_trimmed {
        "" | "all" => None,
        "open" | "closed" => Some(state_trimmed.to_owned()),
        _ => None,
    };
    match scope {
        None => LexicalScope {
            source: None,
            project: None,
            state: state_filter,
        },
        Some(scope) => LexicalScope {
            source: Some(scope.source.clone()),
            project: Some(scope.project.clone()),
            state: state_filter,
        },
    }
}
