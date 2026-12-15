use crate::infra::config_file::runtime;
use crate::infra::storage::PROVIDER_REDMINE;
// `PROVIDER_LOCAL` is imported from `storage_schema` directly because the
// `storage` aggregator re-export lists only the non-local provider constants.
use crate::infra::storage_schema::PROVIDER_LOCAL;
use crate::policy::Role;
use serde::{Deserialize, Serialize};
use std::io::{self, Read};

// The canonical configuration structs live here so existing
// `auth::StoredConfig` / `auth::RedmineStoredConfig` call sites keep
// compiling and the legacy `group_name` / `group_role` JSON fields
// remain decodable for backward compatibility.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct StoredConfig {
    #[serde(default)]
    pub provider: Option<String>,
    pub api_base: Option<String>,
    pub repository: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct RedmineStoredConfig {
    #[serde(default)]
    pub api_base: Option<String>,
    /// Legacy Redmine project identifier. Preserved for backward-compatible
    /// decoding and for a lossless migration; it is never resolved from and
    /// never written back — resolution uses only explicit `--project-id`.
    /// The migrated value is kept in the configuration file so nothing is
    /// lost, and the runtime ignores it.
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub close_status_id: Option<u64>,
    /// Legacy `AI Agents` group name. Preserved for backward-compatible JSON
    /// decoding of older config files; active bootstrap orchestration no
    /// longer reads or writes this field.
    #[serde(default)]
    pub group_name: Option<String>,
    /// Legacy role assigned to the `AI Agents` group. Preserved for
    /// backward-compatible JSON decoding; active bootstrap orchestration no
    /// longer reads or writes this field.
    #[serde(default)]
    pub group_role: Option<String>,
}

pub struct SetupOptions {
    pub read_stdin: bool,
    pub api_base: Option<String>,
    pub repository: Option<String>,
    pub close_status_id: Option<String>,
}

pub fn setup_provider(
    role: Role,
    provider: &str,
    options: SetupOptions,
) -> Result<serde_json::Value, String> {
    let SetupOptions {
        read_stdin,
        api_base,
        repository,
        close_status_id,
    } = options;
    validate_provider_options(provider, &repository, &close_status_id)?;
    if provider == PROVIDER_LOCAL {
        // The local provider keeps no credential, needs no repository and no
        // close-status-id (both rejected above), and has no backend table.
        // Flip the role-scoped provider preference only so `resolve_kind`
        // and `config show` report `local` while redmine rows stay intact.
        // `api_base`/`read_stdin` are inert: there is nowhere to persist a
        // base URL and nothing to read from stdin.
        runtime::update_provider(role, PROVIDER_LOCAL)?;
        return Ok(serde_json::json!({
            "configured": true,
            "role": role.as_str(),
            "provider": provider
        }));
    }
    if provider == "gitea" {
        let config = crate::providers::gitea::GiteaConfig::new(
            api_base.as_deref().ok_or("Gitea --api-base is required")?,
            repository
                .as_deref()
                .ok_or("Gitea --repository is required")?,
        )
        .map_err(|error| error.to_string())?;
        let credential = read_credential("Gitea personal access token", read_stdin)?;
        if credential.trim().is_empty() {
            return Err("Gitea token cannot be empty".into());
        }
        runtime::save_gitea_auth(
            role,
            config.api_base(),
            config.repository(),
            credential.trim(),
        )?;
        return Ok(serde_json::json!({"configured":true,"role":role.as_str(),"provider":provider}));
    }
    if provider == "jira" {
        crate::providers::jira::validate_options(
            api_base.as_deref(),
            repository.as_deref(),
            None,
            close_status_id.as_deref(),
        )
        .map_err(|e| e.to_string())?;
        crate::providers::jira::JiraConfig::resolve(role).map_err(|e| e.to_string())?;
        let key = read_credential("Jira API token", read_stdin)?;
        if key.is_empty() || !key.bytes().all(|b| b.is_ascii_graphic()) {
            return Err("invalid Jira API token".into());
        }
        runtime::save_credential(role, provider, &key)?;
        return Ok(serde_json::json!({"configured":true,"role":role.as_str(),"provider":provider}));
    }
    if provider == "linear" {
        crate::providers::linear::validate_options(
            api_base.as_deref(),
            repository.as_deref(),
            None,
            close_status_id.as_deref(),
        )
        .map_err(|e| e.to_string())?;
        crate::providers::linear::LinearConfig::resolve(role).map_err(|e| e.to_string())?;
        let key = read_credential("Linear personal API key", read_stdin)?;
        if key.is_empty() || key.contains(char::is_whitespace) {
            return Err("invalid Linear personal API key".into());
        }
        runtime::save_credential(role, provider, &key)?;
        return Ok(serde_json::json!({"configured":true,"role":role.as_str(),"provider":provider}));
    }
    if provider == "github" {
        if close_status_id.is_some() {
            return Err("--close-status-id requires the redmine provider".into());
        }
        let config = crate::providers::github::GithubConfig::new(
            api_base.as_deref().unwrap_or(crate::providers::github::API),
            repository
                .as_deref()
                .ok_or("GitHub --repository is required")?,
        )
        .map_err(|e| e.to_string())?;
        let credential = read_credential("GitHub personal access token", read_stdin)?;
        if credential.trim().is_empty() {
            return Err("GitHub token cannot be empty".into());
        }
        runtime::save_github_auth(role, config.repository(), credential.trim())?;
        return Ok(serde_json::json!({"configured":true,"role":role.as_str(),"provider":provider}));
    }
    if provider == crate::infra::storage::PROVIDER_FORGEJO {
        let base = api_base
            .as_deref()
            .ok_or_else(|| "Forgejo --api-base is required".to_owned())?;
        let repo = repository
            .as_deref()
            .ok_or_else(|| "Forgejo --repository is required".to_owned())?;
        let config = crate::providers::forgejo::ForgejoConfig::new(base, repo)
            .map_err(|error| error.to_string())?;
        let credential = read_credential("Forgejo token", read_stdin)?;
        if credential.trim().is_empty() {
            return Err("Forgejo token cannot be empty".to_owned());
        }
        runtime::save_forgejo_auth(
            role,
            config.api_base(),
            config.repository(),
            credential.trim(),
        )?;
        return Ok(
            serde_json::json!({"configured": true, "role": role.as_str(), "provider": provider}),
        );
    }
    if provider == crate::infra::storage::PROVIDER_GITLAB {
        let base = api_base
            .as_deref()
            .ok_or_else(|| "GitLab --api-base is required".to_owned())?;
        let repo = repository
            .as_deref()
            .ok_or_else(|| "GitLab --repository is required".to_owned())?;
        let config = crate::providers::gitlab::GitlabConfig::new(base, repo)
            .map_err(|error| error.to_string())?;
        let credential = read_credential("GitLab token", read_stdin)?;
        if credential.trim().is_empty() {
            return Err("GitLab token cannot be empty".to_owned());
        }
        runtime::save_gitlab_auth(
            role,
            config.api_base(),
            config.repository(),
            credential.trim(),
        )?;
        return Ok(
            serde_json::json!({"configured": true, "role": role.as_str(), "provider": provider}),
        );
    }
    if provider != PROVIDER_REDMINE {
        return Err(format!("unsupported provider '{provider}'"));
    }
    let credential = read_credential("Redmine API key", read_stdin)?;
    let credential = credential.trim().to_owned();
    if credential.is_empty() {
        return Err("Redmine API key cannot be empty".to_owned());
    }

    runtime::save_credential(role, provider, &credential)?;
    save_redmine_config(role, api_base, close_status_id)?;

    Ok(serde_json::json!({
        "configured": true,
        "role": role.as_str(),
        "provider": provider
    }))
}

fn validate_provider_options(
    provider: &str,
    repository: &Option<String>,
    close_status_id: &Option<String>,
) -> Result<(), String> {
    // Provider-agnostic: the messages describe which provider owns each
    // option rather than which provider was configured. Credentials are
    // not validated here; the `setup_provider` local arm skips credential
    // handling entirely.
    if provider == PROVIDER_REDMINE && repository.is_some() {
        return Err("--repository is not a Redmine option".to_owned());
    }
    if provider == PROVIDER_LOCAL && repository.is_some() {
        return Err("--repository is not a local option".to_owned());
    }
    if (provider == PROVIDER_LOCAL
        || provider == "gitea"
        || provider == crate::infra::storage::PROVIDER_FORGEJO
        || provider == crate::infra::storage::PROVIDER_GITLAB)
        && close_status_id.is_some()
    {
        return Err("--close-status-id requires the redmine provider".to_owned());
    }
    Ok(())
}

fn read_credential(label: &str, read_stdin: bool) -> Result<String, String> {
    if read_stdin {
        let mut input = String::new();
        io::stdin()
            .read_to_string(&mut input)
            .map_err(|error| format!("could not read credential from stdin: {error}"))?;
        Ok(input.trim().to_owned())
    } else {
        rpassword::prompt_password(format!("{label}: "))
            .map_err(|error| format!("could not read credential securely: {error}"))
            .map(|value| value.trim().to_owned())
    }
}

/// Load the role-scoped configuration: the provider preference plus the
/// inert legacy `api_base`/`repository` values. The JSONC configuration
/// file is the only source; the business database is never opened.
pub fn load_config(role: Role) -> Result<Option<StoredConfig>, String> {
    runtime::load_role_config(role)
}

/// Load the Redmine-specific configuration of a role. The `api_base`
/// field is a legacy read/migration input only: runtime address
/// resolution goes through [`redmine_api_base`], and new writes never
/// populate it. `close_status_id` stays role-scoped.
pub fn load_redmine_config(role: Role) -> Result<Option<RedmineStoredConfig>, String> {
    runtime::load_redmine_config(role)
}

/// Roles scanned by the bounded legacy Redmine address migration.
const REDMINE_ROLES: [Role; 5] = [
    Role::Admin,
    Role::Orchestrator,
    Role::Executor,
    Role::Reviewer,
    Role::Explore,
];

/// Resolve the canonical global Redmine REST API base.
///
/// Precedence, highest first (callers apply an explicit `--api-base`
/// above this):
///   1. `PHASEGENT_REDMINE_API_BASE` environment variable (Redmine
///      runtime override).
///   2. `PHASEGENT_API_BASE` environment variable (generic runtime
///      compatibility alias).
///   3. The persisted `PHASEGENT_REDMINE_API_BASE` setting in the JSONC
///      configuration file.
///   4. Bounded legacy migration: when no canonical value exists yet,
///      the effective per-role addresses (the role-scoped Redmine
///      configuration, which is what [`load_redmine_config`] returns) are
///      normalised. A single distinct address is migrated into the global
///      setting and returned; distinct addresses fail closed so no role,
///      first value, or credential-derived value is ever chosen.
///
/// The address is non-secret. Credentials, identities, provider
/// selection, close-status ids, and the mirror bearer key keep their
/// independent paths and are never consulted here. Environment and CLI
/// values are runtime overrides only and are never persisted; only the
/// legacy migration writes the global setting.
pub fn redmine_api_base() -> Result<Option<String>, String> {
    redmine_api_base_with_legacy(true)
}

/// Non-mutating variant for admission and routing: identical precedence
/// (env, persisted global setting, legacy role lookup) but a legacy
/// value is returned without migrating the role config.
pub fn redmine_api_base_read_only() -> Result<Option<String>, String> {
    redmine_api_base_with_legacy(false)
}

fn redmine_api_base_with_legacy(persist_legacy: bool) -> Result<Option<String>, String> {
    if let Some(value) = read_env_trimmed("PHASEGENT_REDMINE_API_BASE")? {
        return Ok(Some(value));
    }
    if let Some(value) = read_env_trimmed("PHASEGENT_API_BASE")? {
        return Ok(Some(value));
    }
    if let Some(value) =
        runtime::load_global_setting(crate::infra::config_file::setting_path::REDMINE_API_BASE)?
    {
        return Ok(Some(value));
    }
    legacy_redmine_api_base(persist_legacy)
}

/// Resolve the single legacy per-role Redmine address (or fail closed when
/// the legacy values conflict). `persist` writes the canonical global row on
/// the mutating path; the read-only routing path leaves role config intact.
fn legacy_redmine_api_base(persist: bool) -> Result<Option<String>, String> {
    let mut distinct: Vec<String> = Vec::new();
    let mut roles_with_values: Vec<&'static str> = Vec::new();
    for role in REDMINE_ROLES {
        let Some(config) = load_redmine_config(role)? else {
            continue;
        };
        let Some(raw) = config.api_base.as_deref() else {
            continue;
        };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        // Reject credential-bearing/invalid legacy addresses before they
        // can reach the canonical non-sensitive global row. The error is
        // bounded and never echoes the address.
        validate_redmine_api_base(trimmed).map_err(|_| {
            format!(
                "legacy Redmine API base for role '{}' is invalid; \
                 set the global redmine_api_base (config set redmine-api-base)",
                role.as_str()
            )
        })?;
        let normalized = crate::remote::normalize_redmine_api_base(trimmed).map_err(|_| {
            format!(
                "legacy Redmine API base for role '{}' is invalid; \
                 set the global redmine_api_base (config set redmine-api-base)",
                role.as_str()
            )
        })?;
        if !distinct.iter().any(|existing| existing == &normalized) {
            distinct.push(normalized);
        }
        roles_with_values.push(role.as_str());
    }
    match distinct.len() {
        0 => Ok(None),
        1 => {
            let value = distinct.pop().expect("one distinct legacy address");
            if persist {
                runtime::save_global_setting(
                    crate::infra::config_file::setting_path::REDMINE_API_BASE,
                    &value,
                )?;
            }
            Ok(Some(value))
        }
        _ => Err(format!(
            "conflicting legacy Redmine API base addresses across roles ({}); \
             set the global redmine_api_base (config set redmine-api-base) to one address",
            roles_with_values.join(", ")
        )),
    }
}

pub fn persist_redmine_bootstrap(
    role: Role,
    api_base: Option<String>,
    project_id: u64,
    close_status_id: u64,
) -> Result<(), String> {
    runtime::persist_redmine_bootstrap(role, api_base, project_id, close_status_id)
}

pub fn load_redmine_user(role: Role) -> Result<Option<(u64, String)>, String> {
    runtime::load_redmine_user(role)
}

/// Persist the admin-provisioned Redmine identity for `role`. The API key
/// itself stays in the credential map; this entry only carries the
/// non-secret identity so reruns can reuse without re-listing users.
pub fn save_redmine_user(role: Role, user_id: u64, login: &str) -> Result<(), String> {
    runtime::save_redmine_user(role, user_id, login)
}

pub(crate) enum RedmineKeyError {
    Missing(&'static str),
    Storage(String),
}

impl RedmineKeyError {
    fn message(self) -> String {
        match self {
            Self::Missing(message) => message.to_owned(),
            Self::Storage(message) => message,
        }
    }
}

pub(crate) fn redmine_api_key_checked(role: Role) -> Result<String, RedmineKeyError> {
    let value = runtime::load_credential(role, PROVIDER_REDMINE)
        .map_err(RedmineKeyError::Storage)?
        .ok_or(RedmineKeyError::Missing(
            "could not read Redmine API key: missing",
        ))?;
    if value.is_empty() {
        return Err(RedmineKeyError::Missing("Redmine API key is empty"));
    }
    Ok(value)
}

pub fn redmine_api_key(role: Role) -> Result<String, String> {
    redmine_api_key_checked(role).map_err(RedmineKeyError::message)
}

/// Resolve the `redmine_git_mirror` plugin bearer key at use time.
///
/// Precedence is `PHASEGENT_REDMINE_GIT_MIRROR_API_KEY` (environment)
/// → the persisted configuration setting → absent. Operators persist the
/// value via `phasegent admin config set redmine-git-mirror-api-key --stdin`
/// (or the secure interactive prompt) so a long-lived deployment does
/// not have to ship the key in every shell that runs `workflow bootstrap`.
/// The environment variable still wins for one-off rotations because the
/// resolver only falls back when the env var is unset or empty.
///
/// Returns `Ok(None)` when neither source yields a non-empty trimmed
/// string so callers can decide whether registration is optional or
/// required. Returning `Ok(Some)` only when the value is a non-empty
/// trimmed string keeps the value out of error messages, JSON output,
/// and test fixtures.
pub fn redmine_git_mirror_api_key() -> Result<Option<String>, String> {
    if let Some(value) = read_env_trimmed("PHASEGENT_REDMINE_GIT_MIRROR_API_KEY")? {
        return Ok(Some(value));
    }
    runtime::load_global_setting(
        crate::infra::config_file::setting_path::REDMINE_GIT_MIRROR_API_KEY,
    )
    .map_err(|error| {
        format!(
            "could not read the persisted Redmine git mirror key from the configuration file: {error}; \
             set PHASEGENT_REDMINE_GIT_MIRROR_API_KEY in the environment"
        )
    })
}

/// Optional override for the repository URL passed to the mirror plugin.
///
/// Precedence is `PHASEGENT_REDMINE_REPOSITORY_URL` (environment) →
/// the persisted configuration setting → absent. Persisting the URL is
/// done with `phasegent admin config set redmine-repository-url <URL>`
/// (or `PHASEGENT_REDMINE_REPOSITORY_URL`) so a long-lived deployment
/// does not have to ship the URL in every shell that runs
/// `workflow bootstrap`. The environment variable still wins so ad-hoc
/// runs can override the persisted value without rewriting it.
pub fn redmine_repository_url_override() -> Result<Option<String>, String> {
    if let Some(value) = read_env_trimmed("PHASEGENT_REDMINE_REPOSITORY_URL")? {
        return Ok(Some(value));
    }
    runtime::load_global_setting(crate::infra::config_file::setting_path::REDMINE_REPOSITORY_URL)
        .map_err(|error| {
            format!(
                "could not read the persisted Redmine repository URL from the configuration file: {error}"
            )
        })
}

/// Read an environment variable and return its non-empty trimmed value
/// as `Some`. Surfaces every `VarError` other than `NotPresent` so a
/// true environment read error is not silently swallowed by the
/// persisted-configuration fallback.
fn read_env_trimmed(name: &str) -> Result<Option<String>, String> {
    let value = match std::env::var(name) {
        Ok(value) => value,
        Err(std::env::VarError::NotPresent) => return Ok(None),
        Err(error) => return Err(format!("could not read {name}: {error}")),
    };
    let trimmed = value.trim().to_owned();
    Ok((!trimmed.is_empty()).then_some(trimmed))
}

/// Persist the `admin auth setup --provider redmine` fields: the
/// non-secret REST address routes to the canonical global setting, the
/// close-status id stays role-scoped, and the role provider preference is
/// flipped to `redmine`. Exposed `pub(crate)` so focused config regression
/// tests can drive the exact write path without a credential prompt.
pub(crate) fn save_redmine_config(
    role: Role,
    api_base: Option<String>,
    close_status_id: Option<String>,
) -> Result<(), String> {
    if let Some(value) = api_base {
        // The canonical Redmine REST address is global and non-secret, so
        // `auth setup --provider redmine --api-base` writes the global
        // setting instead of a role-scoped address entry. Validation runs
        // before any write and never echoes the value.
        let trimmed = value.trim();
        if trimmed.is_empty() {
            return Err("Redmine API base cannot be empty".to_owned());
        }
        validate_redmine_api_base(trimmed)?;
        runtime::save_global_setting(
            crate::infra::config_file::setting_path::REDMINE_API_BASE,
            trimmed,
        )?;
    }
    if let Some(value) = close_status_id {
        // Only the role-scoped close-status id is written here. A
        // pre-existing legacy address entry is left untouched (inert) rather
        // than rewritten; setup never originates a role-scoped address.
        let mut config = runtime::load_redmine_config(role)?.unwrap_or_default();
        config.close_status_id = Some(
            value
                .parse()
                .map_err(|_| "Redmine close status id must be numeric".to_owned())?,
        );
        runtime::save_redmine_config(role, &config)?;
    }
    runtime::update_provider(role, PROVIDER_REDMINE)
}

/// Validate a non-sensitive Redmine REST base before it is persisted into
/// the canonical global setting. Rejects a non-http(s) scheme, a missing
/// host, userinfo (embedded credentials), and a query or fragment. Every
/// error is bounded and never echoes the input so a credential-bearing
/// value cannot leak through the diagnostic.
fn validate_redmine_api_base(value: &str) -> Result<(), String> {
    let parsed =
        url::Url::parse(value).map_err(|_| "Redmine API base is not a valid URL".to_owned())?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err("Redmine API base must use http or https".to_owned());
    }
    if parsed.host_str().is_none() {
        return Err("Redmine API base must include a host".to_owned());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("Redmine API base must not contain credentials".to_owned());
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err("Redmine API base must not contain a query or fragment".to_owned());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auth_setup_local_rejects_inapplicable_options() {
        // Local takes neither a repository nor a Redmine close-status-id,
        // and the message names the owning provider.
        let err = setup_provider(
            Role::Executor,
            PROVIDER_LOCAL,
            SetupOptions {
                read_stdin: true,
                api_base: None,
                repository: Some("owner/repo".to_owned()),
                close_status_id: None,
            },
        )
        .unwrap_err();
        assert_eq!(err, "--repository is not a local option");

        let err = setup_provider(
            Role::Executor,
            PROVIDER_LOCAL,
            SetupOptions {
                read_stdin: true,
                api_base: None,
                repository: None,
                close_status_id: Some("1".to_owned()),
            },
        )
        .unwrap_err();
        assert_eq!(err, "--close-status-id requires the redmine provider");
    }
}
