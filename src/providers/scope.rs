use super::{
    ProviderDispatcher, ProviderKind,
    forgejo::ForgejoConfig,
    gitea::GiteaConfig,
    github::{self, GithubConfig},
    gitlab::GitlabConfig,
    jira, linear,
};

/// The resolved `(provider, project)` scope of a provider, when it has one.
pub(crate) fn resolved_scope(provider: &ProviderDispatcher) -> Option<(&'static str, &str)> {
    match provider {
        ProviderDispatcher::Forgejo(forgejo) => Some(("forgejo", forgejo.repository_scope())),
        ProviderDispatcher::Gitea(gitea) => Some(("gitea", gitea.repository_scope())),
        ProviderDispatcher::Jira(p) => Some(("jira", p.project_scope())),
        ProviderDispatcher::Linear(p) => Some(("linear", p.team_id())),
        ProviderDispatcher::Github(github) => Some(("github", github.repository_scope())),
        ProviderDispatcher::Gitlab(gitlab) => Some(("gitlab", gitlab.repository_scope())),
        ProviderDispatcher::Redmine(redmine) => redmine
            .config
            .project_id
            .as_deref()
            .map(|project| ("redmine", project)),
        // Local backend warms under a stable local scope.
        ProviderDispatcher::Local(_) => Some(("local", "default")),
    }
}

pub(crate) fn validate_worktree_project(provider: &str, project: &str) -> Result<(), &'static str> {
    match provider {
        "gitea" if GiteaConfig::new("http://localhost", project).is_err() => {
            Err("Gitea worktree project must be canonical owner/repo")
        }
        "forgejo" if ForgejoConfig::new("http://localhost", project).is_err() => {
            Err("Forgejo worktree project must be canonical owner/repo")
        }
        "jira" if jira::scope_root(project).is_none() => Err("invalid Jira scope"),
        "linear" if !linear::uuid(project) => Err("invalid Linear team UUID"),
        "github"
            if !GithubConfig::new(github::API, project)
                .is_ok_and(|config| config.repository() == project) =>
        {
            Err("GitHub worktree project must be canonical owner/repo")
        }
        "gitlab" if GitlabConfig::new("http://localhost", project).is_err() => {
            Err("GitLab worktree project must be a canonical namespace/project path")
        }
        _ => Ok(()),
    }
}

pub(crate) fn validate_worktree_instance(
    provider: &str,
    project: &str,
    instance: &str,
) -> Result<(), &'static str> {
    match provider {
        "gitea"
            if !GiteaConfig::new(instance, project)
                .is_ok_and(|config| config.api_base() == instance) =>
        {
            Err("invalid Gitea task instance")
        }
        "jira" if jira::scope_root(project).as_deref() != Some(instance) => {
            Err("invalid Jira instance")
        }
        "linear" if instance != linear::API => Err("invalid Linear instance"),
        "github" if instance != github::API => Err("invalid GitHub task instance"),
        _ => Ok(()),
    }
}

fn invalid_instance(name: &str, error: super::api::PhasegentError) -> String {
    format!(
        "invalid {name} task instance: {}",
        error
            .json()
            .get("message")
            .and_then(|value| value.as_str())
            .unwrap_or("invalid endpoint or project")
    )
}

/// Normalize a non-secret instance endpoint into its canonical identity.
///
/// Local is the credential-free sentinel `local`; Redmine, Forgejo, and GitLab keep
/// their validated http(s) base, including any significant port and subpath,
/// with a trailing slash removed. Credentials, query strings and fragments
/// are never accepted or stored.
pub(crate) fn canonical_instance(
    provider: ProviderKind,
    endpoint: Option<&str>,
    project: &str,
) -> Result<String, String> {
    let required = |name: &str| {
        endpoint.ok_or_else(|| format!("{name} task identity requires an instance endpoint"))
    };
    match provider {
        ProviderKind::Local => {
            if project != "default" {
                return Err("Local task project must be 'default'".to_owned());
            }
            Ok("local".to_owned())
        }
        ProviderKind::Gitea => GiteaConfig::new(required("Gitea")?, project)
            .map(|config| config.api_base().to_owned())
            .map_err(|error| invalid_instance("Gitea", error)),
        ProviderKind::Forgejo => ForgejoConfig::new(required("Forgejo")?, project)
            .map(|config| config.api_base().to_owned())
            .map_err(|error| invalid_instance("Forgejo", error)),
        ProviderKind::Jira => {
            let root = jira::scope_root(project).ok_or("invalid Jira scope")?;
            if endpoint != Some(root.as_str()) {
                return Err("invalid Jira instance".into());
            }
            Ok(root)
        }
        ProviderKind::Linear => {
            if endpoint != Some(linear::API) || !linear::uuid(project) {
                return Err("invalid Linear scope".to_owned());
            }
            Ok(linear::API.to_owned())
        }
        ProviderKind::Github => GithubConfig::new(required("GitHub")?, project)
            .map(|config| config.api_base().to_owned())
            .map_err(|error| invalid_instance("GitHub", error)),
        ProviderKind::Gitlab => GitlabConfig::new(required("GitLab")?, project)
            .map(|config| config.api_base().to_owned())
            .map_err(|error| invalid_instance("GitLab", error)),
        ProviderKind::Redmine => {
            let endpoint = required("Redmine")?;
            let url = url::Url::parse(endpoint)
                .map_err(|error| format!("invalid Redmine task instance: {error}"))?;
            if !url.username().is_empty() || url.password().is_some() {
                return Err("Redmine task instance must not include userinfo".to_owned());
            }
            crate::remote::normalize_redmine_api_base(endpoint)
                .map_err(|error| format!("invalid Redmine task instance: {error}"))
        }
    }
}
