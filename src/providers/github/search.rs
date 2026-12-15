use super::{GithubProvider, invalid, matches_url, positive};
use crate::pagination::PageRequest;
use crate::providers::api::{
    IssueSearchItem, IssueSearchOptions, IssueSearchResult, IssueSummaryPage, PhasegentError,
};
use std::collections::HashSet;

const OP: &str = "issue search";
const CAP: usize = 1000;

impl GithubProvider {
    pub fn search_issues(
        &self,
        options: &IssueSearchOptions,
    ) -> Result<IssueSearchResult, PhasegentError> {
        let page = self.search_issue_page(options)?;
        Ok(IssueSearchResult {
            items: page
                .items
                .into_iter()
                .map(|issue| IssueSearchItem::from_summary(issue, options.include_body))
                .collect(),
            page: page.page,
            limit: page.limit,
            total_count: page.total_count,
            has_more: page.has_more,
        })
    }

    pub fn search_issue_page(
        &self,
        options: &IssueSearchOptions,
    ) -> Result<IssueSummaryPage, PhasegentError> {
        options.validate()?;
        let request =
            PageRequest::new(options.page, options.limit).map_err(PhasegentError::config)?;
        let mut page = IssueSummaryPage {
            items: Vec::new(),
            page: request.page(),
            limit: request.limit(),
            total_count: None,
            has_more: false,
        };
        let mut numbers = HashSet::new();
        let state = options.state.as_str();
        if let Some(text) = options.effective_query() {
            let cap_error = || {
                PhasegentError::pagination(
                    OP,
                    "GitHub search is limited to 1000 results; narrow the query",
                )
            };
            if request.offset() >= CAP {
                return Err(cap_error());
            }
            if !text
                .chars()
                .all(|c| c.is_alphanumeric() || matches!(c, ' ' | '_' | '-' | '.'))
                || !text.chars().any(char::is_alphanumeric)
            {
                return Err(PhasegentError::config(
                    "GitHub search accepts literal letters, digits, spaces, dots, underscores and hyphens only",
                ));
            }
            let mut query = format!("repo:{} is:issue", self.repository_scope());
            if state != "all" {
                query.push_str(&format!(" is:{state}"));
            }
            query.push_str(&format!(" \"{text}\""));
            if query.chars().count() > 256 {
                return Err(PhasegentError::config(
                    "GitHub scoped query exceeds 256 characters",
                ));
            }
            let mut retried = false;
            loop {
                let http = self
                    .client
                    .get(format!("{}/search/issues", self.api_base()))
                    .query(&[("q", &query)])
                    .query(&[("page", page.page), ("per_page", page.limit)]);
                let (response, _) = self.scan_get(http, OP)?;
                if response["incomplete_results"].as_bool() != Some(false) {
                    return Err(PhasegentError::pagination(OP, "GitHub search incomplete"));
                }
                let total = response["total_count"]
                    .as_u64()
                    .ok_or_else(|| invalid(OP))?;
                if total > CAP as u64 {
                    return Err(cap_error());
                }
                let total = total as usize;
                let rows = response["items"].as_array().ok_or_else(|| invalid(OP))?;
                if rows.len() != total.saturating_sub(request.offset()).min(page.limit) {
                    return Err(PhasegentError::pagination(
                        OP,
                        "inconsistent GitHub search count",
                    ));
                }
                let mut ids = HashSet::new();
                for row in rows {
                    let issue = self.summary(row, None, OP)?;
                    if !ids.insert(issue.id) || !numbers.insert(issue.number) {
                        return Err(invalid(OP));
                    }
                    page.items.push(issue);
                }
                if let Some(stale) = page
                    .items
                    .iter()
                    .find(|issue| state != "all" && issue.state != state)
                {
                    if retried {
                        return Err(PhasegentError::pagination(
                            OP,
                            &format!(
                                "GitHub search index inconsistent after retry: expected {state}, issue #{} returned {}; retry later",
                                stale.number, stale.state
                            ),
                        ));
                    }
                    retried = true;
                    page.items.clear();
                    numbers.clear();
                    std::thread::sleep(std::time::Duration::from_millis(150));
                    continue;
                }
                page.total_count = Some(total);
                page.has_more = request.offset() + page.items.len() < total;
                break;
            }
        } else {
            let mut skip = request.offset();
            let repository_url = format!("{}/repos/{}", self.api_base(), self.repository_scope());
            self.walk_rows(OP, &self.issues_url(), &[("state", state)], |row| {
                let number = positive(row, "number", OP)?;
                if !numbers.insert(number)
                    || !matches_url(row, "repository_url", &repository_url)
                    || !matches!(row["state"].as_str(), Some("open" | "closed"))
                {
                    return Err(invalid(OP));
                }
                if let Some(pr) = row.get("pull_request") {
                    if !pr.is_object() {
                        return Err(invalid(OP));
                    }
                    return Ok(false);
                }
                let issue = self.summary(row, None, OP)?;
                if state != "all" && issue.state != state {
                    return Ok(false);
                }
                if skip > 0 {
                    skip -= 1;
                } else if page.items.len() < page.limit {
                    page.items.push(issue);
                } else {
                    page.has_more = true;
                }
                Ok(page.has_more)
            })?;
        }
        self.remaining(OP)?;
        Ok(page)
    }
}
