use reqwest::Method;
use serde_json::json;

use super::{
    GitlabProvider, ScanBudget,
    model::{Issue, Project},
    status::{CLOSED, native_state_name},
};
use crate::policy::Capability;
use crate::providers::api::{
    IssueProjectRef, IssueSearchItem, IssueSearchOptions, IssueSearchResult, IssueSummary,
    IssueSummaryPage, PhasegentError,
};
use crate::providers::{IssueProvider, ProviderCapabilities};

pub(super) struct PageMetadata {
    pub total: Option<usize>,
    pub pages: Option<usize>,
    pub more: Option<bool>,
}

impl GitlabProvider {
    pub(super) fn summary(
        &self,
        issue: Issue,
        project: &Project,
        expected: Option<u64>,
    ) -> Result<IssueSummary, PhasegentError> {
        if issue.id == 0 || issue.iid == 0 || expected.is_some_and(|iid| iid != issue.iid) {
            return Err(PhasegentError::config("GitLab issue identity mismatch"));
        }
        let state = native_state_name(&issue.state)?;
        Ok(IssueSummary {
            id: issue.id,
            number: issue.iid,
            title: issue.title,
            body: issue.description.unwrap_or_default(),
            state: if state == CLOSED { "closed" } else { "open" }.to_owned(),
            html_url: issue.web_url,
            project: Some(IssueProjectRef {
                id: project.id,
                name: project.name.clone(),
                identifier: Some(project.path_with_namespace.clone()),
            }),
        })
    }

    pub(super) fn load_issue(
        &self,
        iid: u64,
        project: &Project,
    ) -> Result<IssueSummary, PhasegentError> {
        self.load_with_budget(iid, project, ScanBudget::default())
    }

    pub(super) fn load_with_budget(
        &self,
        iid: u64,
        project: &Project,
        budget: ScanBudget,
    ) -> Result<IssueSummary, PhasegentError> {
        if iid == 0 {
            return Err(PhasegentError::config("issue number must be positive"));
        }
        let index = iid.to_string();
        let (issue, _, _) = self.http.get_page(
            self.http.request(
                Method::GET,
                &["projects", self.config.repository(), "issues", &index],
            )?,
            "issue get",
            budget,
        )?;
        self.summary(issue, project, Some(iid))
    }

    pub(super) fn page_metadata(
        headers: &reqwest::header::HeaderMap,
        page: usize,
        limit: usize,
        count: usize,
        operation: &str,
    ) -> Result<PageMetadata, PhasegentError> {
        let invalid = |message| PhasegentError::pagination(operation, message);
        let end = page
            .checked_mul(limit)
            .ok_or_else(|| invalid("offset overflow"))?;
        let number = |name: &str| {
            let mut result = None;
            for value in headers.get_all(name) {
                let parsed = value
                    .to_str()
                    .ok()
                    .and_then(|v| v.trim().parse::<usize>().ok())
                    .ok_or_else(|| invalid("invalid numeric pagination header"))?;
                if result.replace(parsed).is_some_and(|old| old != parsed) {
                    return Err(invalid("conflicting pagination headers"));
                }
            }
            Ok(result)
        };
        if number("x-page")?.is_some_and(|n| n != page)
            || number("x-per-page")?.is_some_and(|n| n != limit)
            || count > limit
        {
            return Err(invalid("unexpected GitLab page or page size"));
        }
        let total = number("x-total")?;
        if total.is_some_and(|n| n.saturating_sub(end - limit).min(limit) != count) {
            return Err(invalid("page disagrees with reported total"));
        }
        let mut more = total.map(|n| end < n);
        let pages = number("x-total-pages")?;
        if let Some(pages) = pages {
            let empty_collection = total == Some(0) && pages == 1;
            if !empty_collection
                && (total.is_some_and(|n| n.div_ceil(limit) != pages)
                    || (pages >= page && count == 0)
                    || (pages < page && count != 0))
            {
                return Err(invalid("inconsistent page count"));
            }
            more = Some(page < pages);
        }
        let next =
            super::parse_next_page(headers, page as u64, u64::MAX, operation)?.map(|n| n.is_some());
        let linked = crate::providers::forgejo::parse_link_next(headers, operation)
            .map_err(|_| invalid("invalid Link header"))?;
        for hint in [next, linked].into_iter().flatten() {
            if more.replace(hint).is_some_and(|expected| expected != hint) {
                return Err(invalid("conflicting pagination metadata"));
            }
        }
        if count < limit {
            if more == Some(true) {
                return Err(invalid("short page advertises more results"));
            }
            more = Some(false);
        }
        Ok(PageMetadata { total, pages, more })
    }

    fn issue_page(&self, options: &IssueSearchOptions) -> Result<IssueSummaryPage, PhasegentError> {
        options.validate()?;
        let budget = ScanBudget::start();
        let project = self.project_with_budget(budget)?;
        let state = match options.state.as_str() {
            "open" => "opened",
            "closed" => "closed",
            "all" => "all",
            _ => {
                return Err(PhasegentError::config(
                    "issue state must be open, closed, or all",
                ));
            }
        };
        let mut query = vec![("state", state.to_owned()), ("scope", "all".to_owned())];
        if let Some(value) = options.effective_query() {
            query.push(("search", value.to_owned()));
        }
        let invalid = |message| PhasegentError::pagination("issue search", message);
        let limit = options.limit;
        query.push(("per_page", limit.to_string()));
        let fetch = |page: usize| {
            page.checked_mul(limit)
                .ok_or_else(|| invalid("offset overflow"))?;
            let request = self
                .http
                .request(
                    Method::GET,
                    &["projects", self.config.repository(), "issues"],
                )?
                .query(&query)
                .query(&[("page", page)]);
            let (rows, headers, _) =
                self.http
                    .get_page::<Vec<Issue>>(request, "issue search", budget)?;
            let PageMetadata { total, more, .. } =
                Self::page_metadata(&headers, page, limit, rows.len(), "issue search")?;
            Ok((rows, total, more))
        };
        let (issues, total_count, more) = fetch(options.page)?;
        let has_more = match more {
            Some(more) => more,
            None => {
                let (probe, _, _) = fetch(
                    options
                        .page
                        .checked_add(1)
                        .ok_or_else(|| invalid("page overflow"))?,
                )?;
                if probe
                    .iter()
                    .any(|row| issues.iter().any(|issue| issue.id == row.id))
                {
                    return Err(invalid("duplicate issue across pages"));
                }
                !probe.is_empty()
            }
        };
        let items = issues
            .into_iter()
            .map(|issue| self.summary(issue, &project, None))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(IssueSummaryPage {
            has_more,
            items,
            page: options.page,
            limit,
            total_count,
        })
    }
}

impl GitlabProvider {
    pub(crate) const CAPABILITIES: ProviderCapabilities = ProviderCapabilities {
        issue_lifecycle: true,
        comments: true,
        project_discovery: false,
        legacy_numeric_leases: false,
    };
}

impl IssueProvider for GitlabProvider {
    type Error = PhasegentError;
    fn capabilities(&self) -> ProviderCapabilities {
        Self::CAPABILITIES
    }
    fn supports(&self, capability: Capability) -> bool {
        super::capabilities::supports(capability)
    }
    fn get_issue(&self, number: u64) -> Result<IssueSummary, Self::Error> {
        self.load_issue(number, &self.project()?)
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
                .map(|value| IssueSearchItem::from_summary(value, options.include_body))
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
        let project = self.project()?;
        let request = self
            .http
            .request(
                Method::POST,
                &["projects", self.config.repository(), "issues"],
            )?
            .json(&json!({"title": title, "description": body}));
        let issue: Issue = self.http.write(request, "issue create")?;
        self.summary(issue, &project, None)
    }
    fn update_body(&self, number: u64, body: &str) -> Result<IssueSummary, Self::Error> {
        let project = self.project()?;
        self.load_issue(number, &project)?;
        let index = number.to_string();
        let request = self
            .http
            .request(
                Method::PUT,
                &["projects", self.config.repository(), "issues", &index],
            )?
            .json(&json!({"description": body}));
        let issue: Issue = self.http.write(request, "issue update")?;
        self.summary(issue, &project, Some(number))
    }
    fn close_issue(&self, number: u64) -> Result<IssueSummary, Self::Error> {
        self.transition_status(number, CLOSED)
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
