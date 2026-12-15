use crate::infra::http_client::ScanBudget;
use crate::providers::api::PhasegentError;
use crate::providers::config::RedmineProvider;
use crate::providers::redmine::model::RedmineNewProject;
use crate::providers::redmine::model::{
    RedmineBootstrap, RedmineCurrentUser, RedmineIssueStatus, RedmineProject,
    RedmineProjectCollection, RedmineProjectResponse, RedmineUserMembershipOutcome, RedmineVersion,
    RedmineVersionCollection,
};
use crate::providers::redmine::pagination;

impl RedmineProvider {
    pub(crate) fn list_projects_page(
        &self,
        page: crate::pagination::PageRequest,
    ) -> Result<crate::pagination::Paged<RedmineProject>, PhasegentError> {
        crate::pagination::native_page(
            page,
            |offset, limit| {
                let result: RedmineProjectCollection = self.http.get(
                    "projects.json",
                    &[("limit", limit.to_string()), ("offset", offset.to_string())],
                    "project list",
                )?;
                Ok((result.projects, result.total_count))
            },
            |message| PhasegentError::pagination("project list", message),
        )
    }

    pub(crate) fn list_versions_page(
        &self,
        page: crate::pagination::PageRequest,
    ) -> Result<crate::pagination::Paged<RedmineVersion>, PhasegentError> {
        let project = self.config.require_project_id()?;
        let path = format!("projects/{project}/versions.json");
        crate::pagination::native_page(
            page,
            |offset, limit| {
                let result: RedmineVersionCollection = self.http.get(
                    &path,
                    &[("limit", limit.to_string()), ("offset", offset.to_string())],
                    "version list",
                )?;
                Ok((result.versions, result.total_count))
            },
            |message| PhasegentError::pagination("version list", message),
        )
    }

    pub fn bootstrap_project(
        &self,
        repository: &str,
        identifier: &str,
        close_status_id: Option<&str>,
        close_status_name: Option<&str>,
    ) -> Result<RedmineBootstrap, PhasegentError> {
        let project = self.find_project(identifier)?;
        let statuses = self.list_issue_statuses()?;
        let close_status =
            Self::select_close_status(&statuses, close_status_id, close_status_name)?.clone();
        let created = project.is_none();
        let project = match project {
            Some(project) => project,
            None => self.create_project(
                repository,
                identifier,
                Some(&format!("Workflow issues for {repository}")),
            )?,
        };
        Ok(RedmineBootstrap {
            project,
            close_status,
            created,
        })
    }

    /// Identify the user bound to this provider's API key via
    /// `/users/current.json`. Bootstrap uses this to map a role-scoped
    /// credential to a concrete Redmine user without a separate login flow.
    ///
    /// Reserved for future provisioning scans.
    #[allow(dead_code)]
    pub fn current_user(&self) -> Result<RedmineCurrentUser, PhasegentError> {
        self.http.current_user()
    }

    /// Ensure the given user holds `role_name` on the project, adding the
    /// membership or appending the role without dropping any unrelated
    /// roles. Bootstrap reconciles one such outcome per agent identity.
    pub fn ensure_user_membership(
        &self,
        project_id: u64,
        user: &RedmineCurrentUser,
        role_name: &str,
    ) -> Result<RedmineUserMembershipOutcome, PhasegentError> {
        self.http
            .ensure_user_membership(project_id, user, role_name)
    }

    pub fn list_projects(&self) -> Result<Vec<RedmineProject>, PhasegentError> {
        let mut projects = Vec::new();
        let mut offset: usize = 0;
        let mut previous_signature = None;
        let budget = ScanBudget::start();
        for _ in 0..super::MAX_PAGES {
            let params = [
                ("limit", super::PAGE_SIZE.to_string()),
                ("offset", offset.to_string()),
            ];
            let page: RedmineProjectCollection =
                self.http
                    .get_with_budget("projects.json", &params, "project list", budget)?;
            budget.remaining("project list")?;
            let signature = page
                .projects
                .iter()
                .map(|project| project.id.to_string())
                .collect::<Vec<_>>()
                .join(",");
            if previous_signature.as_deref() == Some(signature.as_str())
                && !page.projects.is_empty()
            {
                return Err(PhasegentError::pagination(
                    "project list",
                    "Redmine returned the same non-empty page repeatedly",
                ));
            }

            let count = page.projects.len();
            let response_limit = page.limit.unwrap_or(super::PAGE_SIZE).max(1);
            let total_count = page.total_count;
            let complete = pagination::page_is_complete(
                "project list",
                offset,
                count,
                total_count,
                response_limit,
            )?;
            projects.extend(page.projects);
            if complete {
                return Ok(projects);
            }
            let next_offset = offset.saturating_add(count);
            if next_offset <= offset {
                return Err(PhasegentError::pagination(
                    "project list",
                    "Redmine pagination offset did not advance",
                ));
            }
            offset = next_offset;
            previous_signature = Some(signature);
        }
        Err(PhasegentError::pagination(
            "project list",
            "pagination exceeded the safety limit",
        ))
    }

    pub fn create_project(
        &self,
        name: &str,
        identifier: &str,
        description: Option<&str>,
    ) -> Result<RedmineProject, PhasegentError> {
        if name.trim().is_empty() {
            return Err(PhasegentError::config("project name cannot be empty"));
        }
        if identifier.trim().is_empty() {
            return Err(PhasegentError::config("project identifier cannot be empty"));
        }
        let payload =
            RedmineNewProject::new(name, identifier, description).with_repository_module();
        let response: RedmineProjectResponse =
            self.http
                .post("projects.json", &payload, "project create")?;
        Ok(response.project)
    }

    /// List the versions of the configured project
    /// (`/projects/:id/versions.json`), including shared versions Redmine
    /// makes visible for planning. Results are paginated across all pages
    /// with repeated-page and non-advancing-offset safeguards so large
    /// roadmaps never silently miss versions during `--fixed-version`
    /// resolution. Version discovery is project-scoped, so a configured
    /// project id is required.
    pub fn list_versions(&self) -> Result<Vec<RedmineVersion>, PhasegentError> {
        let project_id = self.config.require_project_id()?;
        let path = format!("projects/{project_id}/versions.json");
        let mut versions = Vec::new();
        let mut offset: usize = 0;
        let mut previous_signature = None;
        let budget = ScanBudget::start();
        for _ in 0..super::MAX_PAGES {
            let params = [
                ("limit", super::PAGE_SIZE.to_string()),
                ("offset", offset.to_string()),
            ];
            let page: RedmineVersionCollection =
                self.http
                    .get_with_budget(&path, &params, "version list", budget)?;
            budget.remaining("version list")?;
            let signature = page
                .versions
                .iter()
                .map(|version| version.id.to_string())
                .collect::<Vec<_>>()
                .join(",");
            if previous_signature.as_deref() == Some(signature.as_str())
                && !page.versions.is_empty()
            {
                return Err(PhasegentError::pagination(
                    "version list",
                    "Redmine returned the same non-empty page repeatedly",
                ));
            }

            let count = page.versions.len();
            let response_limit = page.limit.unwrap_or(super::PAGE_SIZE).max(1);
            let total_count = page.total_count;
            let complete = pagination::page_is_complete(
                "version list",
                offset,
                count,
                total_count,
                response_limit,
            )?;
            versions.extend(page.versions);
            if complete {
                return Ok(versions);
            }
            let next_offset = offset.saturating_add(count);
            if next_offset <= offset {
                return Err(PhasegentError::pagination(
                    "version list",
                    "Redmine pagination offset did not advance",
                ));
            }
            offset = next_offset;
            previous_signature = Some(signature);
        }
        Err(PhasegentError::pagination(
            "version list",
            "pagination exceeded the safety limit",
        ))
    }

    pub fn find_project(&self, identifier: &str) -> Result<Option<RedmineProject>, PhasegentError> {
        let response: Option<RedmineProjectResponse> = self.http.get_optional(
            &format!("projects/{identifier}.json"),
            &[],
            "project lookup",
        )?;
        Ok(response.and_then(|response| {
            let project = response.project;
            (project.identifier == identifier).then_some(project)
        }))
    }

    pub fn select_close_status<'a>(
        statuses: &'a [RedmineIssueStatus],
        close_status_id: Option<&str>,
        close_status_name: Option<&str>,
    ) -> Result<&'a RedmineIssueStatus, PhasegentError> {
        if let Some(value) = close_status_id {
            let id = value
                .parse::<u64>()
                .map_err(|_| PhasegentError::config("Redmine close status id must be numeric"))?;
            if id == 0 {
                return Err(PhasegentError::config(
                    "Redmine close status id must be greater than zero",
                ));
            }
            return match statuses.iter().find(|status| status.id == id) {
                None => Err(PhasegentError::config(format!(
                    "Redmine status id {id} was not found"
                ))),
                Some(status) if !status.is_closed => Err(PhasegentError::config(format!(
                    "Redmine status id {id} was found but is not closed"
                ))),
                Some(status) => Ok(status),
            };
        }
        if let Some(name) = close_status_name {
            let matches = statuses
                .iter()
                .filter(|status| status.name == name)
                .collect::<Vec<_>>();
            return match matches.as_slice() {
                [status] if status.is_closed => Ok(status),
                [] => Err(PhasegentError::config(format!(
                    "Redmine status name '{name}' was not found"
                ))),
                [_] => Err(PhasegentError::config(format!(
                    "Redmine status name '{name}' was found but is not closed"
                ))),
                _ => Err(PhasegentError::config(format!(
                    "Redmine status name '{name}' is ambiguous"
                ))),
            };
        }
        let mut closed = statuses.iter().filter(|status| status.is_closed);
        let status = closed
            .next()
            .ok_or_else(|| PhasegentError::config("Redmine has no closed issue status"))?;
        if closed.next().is_some() {
            return Err(PhasegentError::config(
                "Redmine has multiple closed issue statuses; use --close-status-id or --close-status-name",
            ));
        }
        Ok(status)
    }
}
