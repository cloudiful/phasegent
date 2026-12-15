use reqwest::Method;
use serde_json::json;

use super::{
    ForgejoProvider, ScanBudget,
    model::{Issue, Repository},
};
use crate::policy::Capability;
use crate::providers::api::{
    IssueProjectRef, IssueSearchItem, IssueSearchOptions, IssueSearchResult, IssueSummary,
    IssueSummaryPage, PhasegentError,
};
use crate::providers::{IssueProvider, ProviderCapabilities};

impl ForgejoProvider {
    pub(super) fn summary(
        &self,
        issue: Issue,
        repo: &Repository,
        expected: Option<u64>,
    ) -> Result<IssueSummary, PhasegentError> {
        let name = self.config.host.name();
        if issue.pull_request.is_some() {
            return Err(PhasegentError::config(format!(
                "{name} response is a pull request, not an issue",
            )));
        }
        if issue.id == 0 || issue.number == 0 || expected.is_some_and(|n| n != issue.number) {
            return Err(PhasegentError::config(format!(
                "{name} issue identity mismatch"
            )));
        }
        if self.config.host == super::V1Host::Gitea {
            let base = self.api_base();
            let path = format!("{}/issues/{}", self.repository_scope(), issue.number);
            if issue.repository.is_none()
                || issue
                    .url
                    .as_deref()
                    .is_some_and(|url| url != format!("{base}/api/v1/repos/{path}"))
                || issue
                    .html_url
                    .as_deref()
                    .is_some_and(|url| url != format!("{base}/{path}"))
            {
                return Err(PhasegentError::config("Gitea issue scope mismatch"));
            }
        }
        if let Some(associated) = &issue.repository {
            self.validate_repository(associated)?;
            if associated.id != repo.id {
                return Err(PhasegentError::config(format!(
                    "{name} issue repository identity mismatch",
                )));
            }
        }
        if !matches!(issue.state.as_str(), "open" | "closed") {
            return Err(PhasegentError::config(format!(
                "invalid {name} issue state"
            )));
        }
        Ok(IssueSummary {
            id: issue.id,
            number: issue.number,
            title: issue.title,
            body: issue.body.unwrap_or_default(),
            state: issue.state,
            html_url: issue.html_url,
            project: Some(IssueProjectRef {
                id: repo.id,
                name: repo.name.clone(),
                identifier: Some(repo.full_name.clone()),
            }),
        })
    }

    pub(super) fn load_issue(
        &self,
        number: u64,
        repo: &Repository,
    ) -> Result<IssueSummary, PhasegentError> {
        self.load_with_budget(number, repo, ScanBudget::default())
    }

    pub(super) fn load_with_budget(
        &self,
        number: u64,
        repo: &Repository,
        budget: ScanBudget,
    ) -> Result<IssueSummary, PhasegentError> {
        if number == 0 {
            return Err(PhasegentError::config("issue number must be positive"));
        }
        let index = number.to_string();
        let (issue, _, _) = self.http.get_page(
            self.http.request(Method::GET, &["issues", &index])?,
            "issue get",
            budget,
        )?;
        self.summary(issue, repo, Some(number))
    }

    fn issue_page(&self, options: &IssueSearchOptions) -> Result<IssueSummaryPage, PhasegentError> {
        options.validate()?;
        let budget = ScanBudget::start();
        let repo = self.repository_with_budget(budget)?;
        let mut query = vec![
            ("type", "issues".to_owned()),
            ("state", options.state.clone()),
        ];
        if let Some(value) = options.effective_query() {
            let query_text = match self.config.host {
                super::V1Host::Gitea => options.query.as_deref().unwrap_or(value),
                super::V1Host::Forgejo => value,
            };
            query.push(("q", query_text.to_owned()));
        }
        let invalid = |message| PhasegentError::pagination("issue search", message);
        let end = options
            .page
            .checked_mul(options.limit)
            .ok_or_else(|| invalid("offset overflow"))?;
        let offset = end - options.limit;
        query.push(("limit", options.limit.to_string()));
        let mut items = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut numbers = std::collections::HashSet::new();
        let mut total_count = None;
        let mut width = options.limit;
        let mut start = 0usize;
        let mut promised = false;
        let has_more = loop {
            let page = (start / width)
                .checked_add(1)
                .ok_or_else(|| invalid("page overflow"))?;
            let request = self
                .http
                .request(Method::GET, &["issues"])?
                .query(&query)
                .query(&[("page", page)]);
            let (rows, headers, _) =
                self.http
                    .get_page::<Vec<Issue>>(request, "issue search", budget)?;
            let metadata = self.page_metadata(&headers, "issue search")?;
            if let Some(total) = metadata.total {
                let total = usize::try_from(total).map_err(|_| invalid("total overflow"))?;
                if total_count.replace(total).is_some_and(|old| old != total) {
                    return Err(invalid("reported total changed"));
                }
            }
            if rows.len() > width || (promised && rows.is_empty()) {
                return Err(invalid("unexpected page size"));
            }
            if start == 0 && !rows.is_empty() {
                width = rows.len();
            }
            let next = start
                .checked_add(rows.len())
                .ok_or_else(|| invalid("offset overflow"))?;
            if total_count.is_some_and(|total| {
                total.saturating_sub(start).min(width) != rows.len()
                    || metadata
                        .linked_next
                        .is_some_and(|linked| linked != (next < total))
            }) {
                return Err(invalid("page disagrees with reported total"));
            }
            let more = total_count
                .map(|total| next < total)
                .or(metadata.linked_next);
            if rows.len() < width && more == Some(true) {
                return Err(invalid("short page advertises more results"));
            }
            for (index, issue) in rows.into_iter().enumerate() {
                let item = self.summary(issue, &repo, None)?;
                if self.config.host == super::V1Host::Gitea
                    && options.state != "all"
                    && item.state != options.state
                {
                    return Err(invalid("Gitea issue does not match the requested state"));
                }
                if !seen.insert(item.id)
                    || (self.config.host == super::V1Host::Gitea && !numbers.insert(item.number))
                {
                    return Err(invalid("duplicate issue across pages"));
                }
                if (offset..end).contains(&(start + index)) {
                    items.push(item);
                }
            }
            if next > end {
                break true;
            }
            if more == Some(false) || next - start < width {
                break false;
            }
            if next == end && more == Some(true) {
                break true;
            }
            if total_count.is_some_and(|total| offset >= total) {
                break false;
            }
            start = next.max(offset / width * width);
            promised = more == Some(true) && start == next;
        };
        Ok(IssueSummaryPage {
            has_more,
            items,
            page: options.page,
            limit: options.limit,
            total_count,
        })
    }
}

impl ForgejoProvider {
    /// The provider's fixed capability facts, available without building a
    /// credentialed provider so selection and lifecycle decisions stay local.
    pub(crate) const CAPABILITIES: ProviderCapabilities = ProviderCapabilities {
        issue_lifecycle: true,
        comments: true,
        project_discovery: false,
        legacy_numeric_leases: false,
    };
}

impl IssueProvider for ForgejoProvider {
    type Error = PhasegentError;
    fn capabilities(&self) -> ProviderCapabilities {
        Self::CAPABILITIES
    }
    fn supports(&self, capability: Capability) -> bool {
        super::capabilities::supports(capability)
    }
    fn get_issue(&self, number: u64) -> Result<IssueSummary, Self::Error> {
        self.load_issue(number, &self.repository()?)
    }
    fn search_issues(
        &self,
        options: &IssueSearchOptions,
    ) -> Result<IssueSearchResult, Self::Error> {
        let page = self.issue_page(options)?;
        Ok(IssueSearchResult {
            items: page
                .items
                .into_iter()
                .map(|v| IssueSearchItem::from_summary(v, options.include_body))
                .collect(),
            page: page.page,
            limit: page.limit,
            total_count: page.total_count,
            has_more: page.has_more,
        })
    }
    fn search_issue_page(
        &self,
        options: &IssueSearchOptions,
    ) -> Result<IssueSummaryPage, Self::Error> {
        self.issue_page(options)
    }
    fn create_issue(&self, title: &str, body: &str) -> Result<IssueSummary, Self::Error> {
        let repo = self.repository()?;
        // The native issue starts open: no status label is required, read or
        // sent, so no label catalogue can block a create.
        let request = self
            .http
            .request(Method::POST, &["issues"])?
            .json(&json!({"title": title, "body": body}));
        let issue = self.http.write(request, "issue create")?;
        let created = self.summary(issue, &repo, None)?;
        if self.config.host == super::V1Host::Gitea
            && (created.state != "open" || created.title != title || created.body != body)
        {
            return Err(PhasegentError::request(
                "issue create",
                "Gitea creation unconfirmed; inspect repository before retrying".to_owned(),
            ));
        }
        Ok(created)
    }
    fn update_body(&self, number: u64, body: &str) -> Result<IssueSummary, Self::Error> {
        let repo = self.repository()?;
        let before = self.load_issue(number, &repo)?;
        let index = number.to_string();
        let request = self
            .http
            .request(Method::PATCH, &["issues", &index])?
            .json(&json!({"body": body}));
        let issue = self.http.write(request, "issue update")?;
        let updated = self.summary(issue, &repo, Some(number))?;
        if self.config.host == super::V1Host::Gitea
            && (updated.id != before.id || updated.body != body || updated.state != before.state)
        {
            return Err(PhasegentError::request(
                "issue update",
                "Gitea update unconfirmed; inspect issue before retrying".to_owned(),
            ));
        }
        Ok(updated)
    }
    fn close_issue(&self, number: u64) -> Result<IssueSummary, Self::Error> {
        self.transition_status(number, "Closed")
    }
    fn create_comment(
        &self,
        issue: u64,
        body: &str,
        marker: &str,
    ) -> Result<crate::providers::api::CommentOutput, Self::Error> {
        self.create_issue_comment(issue, body, marker)
    }
    fn get_comment(
        &self,
        issue: u64,
        comment: crate::providers::api::CommentId,
    ) -> Result<crate::providers::api::CommentOutput, Self::Error> {
        self.get_issue_comment(issue, comment.numeric()?)
    }
    fn find_marker(
        &self,
        issue: u64,
        marker: &str,
    ) -> Result<crate::providers::api::CommentOutput, Self::Error> {
        self.find_issue_marker(issue, marker)
    }
    fn list_comments(
        &self,
        issue: u64,
    ) -> Result<Vec<crate::providers::api::CommentOutput>, Self::Error> {
        self.issue_comments(issue)
    }
    fn list_comments_page(
        &self,
        issue: u64,
        page: crate::pagination::PageRequest,
    ) -> Result<crate::pagination::Paged<crate::providers::api::CommentOutput>, Self::Error> {
        self.comment_page(issue, page)
    }
}
