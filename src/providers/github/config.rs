use crate::policy::Role;
use crate::providers::api::PhasegentError;

pub const API: &str = "https://api.github.com";

pub struct GithubConfig(String);

impl GithubConfig {
    pub fn new(base: &str, repository: &str) -> Result<Self, PhasegentError> {
        if !matches!(base, API | "https://api.github.com/") {
            return Err(PhasegentError::config(
                "GitHub requires https://api.github.com",
            ));
        }
        let invalid = || PhasegentError::config("GitHub requires owner/repo");
        let (owner, repo) = repository.split_once('/').ok_or_else(invalid)?;
        if owner.is_empty()
            || owner.len() > 39
            || owner.starts_with('-')
            || owner.ends_with('-')
            || owner.contains("--")
            || !owner
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            || matches!(repo, "" | "." | "..")
            || repo.len() > 100
            || !repo
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        {
            return Err(invalid());
        }
        Ok(Self(repository.to_ascii_lowercase()))
    }

    pub fn resolve(
        role: Role,
        base: Option<&str>,
        repository: Option<&str>,
    ) -> Result<Self, PhasegentError> {
        let base = base.unwrap_or(API);
        if let Some(repo) = repository {
            return Self::new(base, repo);
        }
        let cwd = std::env::current_dir()
            .map_err(|_| PhasegentError::config("cannot determine working directory"))?;
        if crate::worktree::is_inside_work_tree(
            &crate::worktree::ProcessWorktreeRunner::new(),
            &cwd,
        )
        .map_err(|e| PhasegentError::config(e.message))?
        {
            let repo = crate::remote::github_origin_at(&cwd).map_err(PhasegentError::config)?;
            return Self::new(base, &repo);
        }
        let repo = crate::infra::config_file::runtime::github_repository(role)
            .map_err(|_| PhasegentError::config("cannot read GitHub role settings"))?
            .ok_or_else(|| PhasegentError::config("GitHub requires --repository outside Git"))?;
        Self::new(base, &repo)
    }

    pub fn repository(&self) -> &str {
        &self.0
    }
    pub fn api_base(&self) -> &'static str {
        API
    }
}
