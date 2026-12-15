use super::{ForgejoProvider, ScanBudget, model::Comment};
use crate::pagination::{PageRequest, Paged};
use crate::providers::api::{CommentOutput, PhasegentError};
use reqwest::Method;
use serde_json::json;

impl ForgejoProvider {
    fn comment_output(
        &self,
        issue: u64,
        comment: Comment,
        marker: Option<&str>,
        include_body: bool,
    ) -> Result<CommentOutput, PhasegentError> {
        if self.config.host == super::V1Host::Gitea {
            let parent = format!(
                "{}/{}/issues/{issue}",
                self.api_base(),
                self.repository_scope()
            );
            if comment.id == 0
                || comment.issue_url != parent
                || comment
                    .pull_request_url
                    .as_deref()
                    .is_some_and(|url| !url.is_empty())
                || comment
                    .html_url
                    .as_deref()
                    .is_some_and(|url| url != format!("{parent}#issuecomment-{}", comment.id))
            {
                return Err(PhasegentError::config(
                    "Gitea comment issue association mismatch",
                ));
            }
        } else {
            self.validate_forgejo_comment(issue, &comment)?;
        }
        Ok(CommentOutput {
            id: comment.id.into(),
            html_url: comment.html_url,
            marker: marker.map(str::to_owned),
            body: include_body.then_some(comment.body),
        })
    }

    fn validate_forgejo_comment(
        &self,
        issue: u64,
        comment: &Comment,
    ) -> Result<(), PhasegentError> {
        let index = issue.to_string();
        let expected = self
            .http
            .request(Method::GET, &["issues", &index])?
            .build()
            .map_err(|_| PhasegentError::config("invalid Forgejo issue URL"))?
            .url()
            .clone();
        let html = url::Url::parse(&format!(
            "{}/{}/issues/{issue}",
            self.config.api_base().trim_end_matches('/'),
            self.config.repository()
        ))
        .map_err(|_| PhasegentError::config("invalid Forgejo HTML issue URL"))?;
        let actual = url::Url::parse(&comment.issue_url)
            .map_err(|_| PhasegentError::config("invalid Forgejo comment issue association"))?;
        let clean = actual.query().is_none()
            && actual.fragment().is_none()
            && actual.username().is_empty()
            && actual.password().is_none();
        if comment.id == 0 || !clean || (actual != expected && actual != html) {
            return Err(PhasegentError::config(
                "Forgejo comment issue association mismatch",
            ));
        }
        Ok(())
    }

    pub(super) fn create_issue_comment(
        &self,
        issue: u64,
        body: &str,
        marker: &str,
    ) -> Result<CommentOutput, PhasegentError> {
        if marker.is_empty() || !body.contains(marker) {
            return Err(PhasegentError::config(
                "comment body must contain a nonempty marker",
            ));
        }
        self.load_issue(issue, &self.repository()?)?;
        let index = issue.to_string();
        let request = self
            .http
            .request(Method::POST, &["issues", &index, "comments"])?
            .json(&json!({"body": body}));
        let comment: Comment = self.http.write(request, "comment create")?;
        if !comment.body.contains(marker) {
            return Err(PhasegentError::config(
                "created comment did not contain marker",
            ));
        }
        self.comment_output(issue, comment, Some(marker), false)
    }

    pub(super) fn issue_comments(&self, issue: u64) -> Result<Vec<CommentOutput>, PhasegentError> {
        Ok(self.scan_comments(issue, None, None)?.items)
    }

    pub(super) fn comment_page(
        &self,
        issue: u64,
        page: PageRequest,
    ) -> Result<Paged<CommentOutput>, PhasegentError> {
        self.scan_comments(issue, Some(page), None)
    }

    fn scan_comments(
        &self,
        issue: u64,
        requested: Option<PageRequest>,
        marker: Option<&str>,
    ) -> Result<Paged<CommentOutput>, PhasegentError> {
        const OP: &str = "comment list";
        const LIMIT: usize = 100;
        let invalid = |message| PhasegentError::pagination(OP, message);
        let offset = requested.map_or(0, PageRequest::offset);
        let end = match requested {
            Some(page) => offset
                .checked_add(page.limit())
                .ok_or_else(|| invalid("offset overflow"))?,
            None => usize::MAX,
        };
        let budget = ScanBudget::start();
        self.load_with_budget(issue, &self.repository_with_budget(budget)?, budget)?;
        let index = issue.to_string();
        let path = ["issues", &index, "comments"];
        let mut items = Vec::new();
        let mut ids = std::collections::HashSet::new();
        let mut total_count = None;
        let mut start = 0usize;
        let mut page = 1usize;
        let mut width = None;
        let mut promised = false;
        for _ in 0..1000 {
            let request = self
                .http
                .request(Method::GET, &path)?
                .query(&[("page", page), ("limit", LIMIT)]);
            let (rows, headers, _) = self.http.get_page::<Vec<Comment>>(request, OP, budget)?;
            let metadata = self.page_metadata(&headers, OP)?;
            if let Some(total) = metadata.total {
                let total = usize::try_from(total).map_err(|_| invalid("total overflow"))?;
                if total_count.replace(total).is_some_and(|old| old != total) {
                    return Err(invalid("reported total changed"));
                }
            }
            let count = rows.len();
            let next = start
                .checked_add(count)
                .ok_or_else(|| invalid("offset overflow"))?;
            if count > LIMIT
                && !(page == 1 && total_count == Some(count) && metadata.linked_next != Some(true))
            {
                return Err(invalid("server exceeded page limit"));
            }
            if total_count.is_some_and(|total| {
                next > total
                    || metadata
                        .linked_next
                        .is_some_and(|linked| linked != (next < total))
            }) {
                return Err(invalid("page disagrees with reported total"));
            }
            let more = total_count
                .map(|total| next < total)
                .or(metadata.linked_next);
            if count == 0 && (promised || more == Some(true)) {
                return Err(invalid("empty comment page before completion"));
            }
            if page == 1 && more == Some(true) {
                width = Some(count);
            }
            if width.is_some_and(|w| count > w || (count < w && more == Some(true))) {
                return Err(invalid("inconsistent comment page width"));
            }
            for (i, row) in rows.into_iter().enumerate() {
                if !ids.insert(row.id) {
                    return Err(invalid("duplicate comment id"));
                }
                let item = self.comment_output(issue, row, None, true)?;
                if (offset..end).contains(&(start + i))
                    && marker.is_none_or(|m| item.body.as_deref().is_some_and(|b| b.contains(m)))
                {
                    items.push(item);
                }
            }
            budget.remaining(OP)?;
            let complete = more == Some(false) || count == 0;
            let past_end = total_count.is_some_and(|n| offset >= n);
            let has_more = next > end || (next == end && more == Some(true));
            if complete || has_more || past_end || (marker.is_some() && !items.is_empty()) {
                return Ok(Paged {
                    items,
                    page: requested.map_or(1, PageRequest::page),
                    limit: requested.map_or(LIMIT, PageRequest::limit),
                    total_count: total_count.or_else(|| complete.then_some(next)),
                    has_more,
                });
            }
            start = next;
            page += 1;
            if let Some(w) = width
                && total_count.is_some()
                && offset / w >= page
            {
                page = offset / w + 1;
                start = (page - 1) * w;
            }
            promised = more == Some(true);
        }
        Err(invalid("comment page limit exceeded"))
    }

    pub(super) fn get_issue_comment(
        &self,
        issue: u64,
        comment: u64,
    ) -> Result<CommentOutput, PhasegentError> {
        self.load_issue(issue, &self.repository()?)?;
        let not_found = || {
            PhasegentError::not_found(
                "comment get",
                "comment was not found in the specified issue",
            )
        };
        if comment == 0 {
            return Err(not_found());
        }
        let id = comment.to_string();
        let request = self
            .http
            .request(Method::GET, &["issues", "comments", &id])?;
        let found: Option<Comment> = match self.http.get_optional(request, "comment get") {
            Err(PhasegentError::Http { status: 404, .. }) => return Err(not_found()),
            other => other?,
        };
        let found = found.ok_or_else(not_found)?;
        if found.id != comment {
            return Err(not_found());
        }
        self.comment_output(issue, found, None, true)
            .map_err(|error| match error {
                PhasegentError::Config(_) => not_found(),
                other => other,
            })
    }

    pub(super) fn find_issue_marker(
        &self,
        issue: u64,
        marker: &str,
    ) -> Result<CommentOutput, PhasegentError> {
        if marker.is_empty() {
            return Err(PhasegentError::config("marker cannot be empty"));
        }
        let mut comment = self
            .scan_comments(issue, None, Some(marker))?
            .items
            .into_iter()
            .next()
            .ok_or_else(|| {
                PhasegentError::not_found("comment find-marker", "marker was not found")
            })?;
        comment.marker = Some(marker.to_owned());
        comment.body = None;
        Ok(comment)
    }
}
