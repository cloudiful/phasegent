use crate::infra::config_file::runtime;
use crate::policy::{Capability, Role};
use crate::providers::api::PhasegentError;
use crate::providers::forgejo::{ForgejoConfig, ForgejoProvider, V1Host};
use crate::providers::{IssueProvider, IssueSummary, ProviderCapabilities};
use crate::remote::OriginRepositoryEvidence;

pub struct GiteaConfig(ForgejoConfig);

impl GiteaConfig {
    pub(crate) fn new(base: &str, repository: &str) -> Result<Self, PhasegentError> {
        ForgejoConfig::for_host(V1Host::Gitea, base, repository).map(Self)
    }

    pub(crate) fn resolve(
        role: Role,
        base: Option<&str>,
        repository: Option<&str>,
    ) -> Result<Self, PhasegentError> {
        ForgejoConfig::resolve_gitea(role, base, repository).map(Self)
    }

    pub(crate) fn api_base(&self) -> &str {
        self.0.api_base()
    }
    pub(crate) fn repository(&self) -> &str {
        self.0.repository()
    }
    pub(crate) fn attest(
        &self,
        origin: &OriginRepositoryEvidence,
    ) -> Result<String, PhasegentError> {
        self.0.attest(origin)
    }
}

pub struct GiteaProvider(ForgejoProvider);

impl GiteaProvider {
    pub(crate) const CAPABILITIES: ProviderCapabilities = ProviderCapabilities {
        issue_lifecycle: true,
        comments: true,
        project_discovery: false,
        legacy_numeric_leases: false,
    };

    pub(crate) fn for_role(config: GiteaConfig, role: Role) -> Result<Self, PhasegentError> {
        let stored = runtime::load_gitea_config(role)
            .map_err(PhasegentError::config)?
            .ok_or_else(|| PhasegentError::config("Gitea role instance is not configured"))?;
        let trusted = GiteaConfig::new(&stored.api_base, config.repository())?;
        if trusted.api_base() != config.api_base() {
            return Err(PhasegentError::config(
                "Gitea endpoint does not match the configured role instance",
            ));
        }
        let token = runtime::gitea_token(role, &stored.api_base)
            .map_err(|_| PhasegentError::auth("could not load Gitea role credential"))?
            .filter(|value| !value.trim().is_empty())
            .ok_or_else(|| PhasegentError::auth("Gitea role credential is not configured"))?;
        ForgejoProvider::new(config.0, &token).map(Self)
    }

    pub(crate) fn api_base(&self) -> &str {
        self.0.api_base()
    }
    pub(crate) fn repository_scope(&self) -> &str {
        self.0.repository_scope()
    }
    pub(crate) fn capabilities(&self) -> ProviderCapabilities {
        Self::CAPABILITIES
    }
    pub(crate) fn supports(&self, capability: Capability) -> bool {
        matches!(
            capability,
            Capability::IssueRead
                | Capability::IssueSearch
                | Capability::IssueCreate
                | Capability::IssueUpdateBody
                | Capability::IssueClose
                | Capability::CommentCreate
                | Capability::CommentRead
                | Capability::CommentFindMarker
        )
    }
    pub(crate) fn issues(&self) -> &impl IssueProvider<Error = PhasegentError> {
        &self.0
    }
    pub(crate) fn get_issue(&self, number: u64) -> Result<IssueSummary, PhasegentError> {
        if number == 0 {
            return Err(PhasegentError::config("issue number must be positive"));
        }
        self.0.get_issue(number)
    }
}
