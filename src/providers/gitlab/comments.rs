use super::{GitlabProvider, MAX_PAGES, PER_PAGE, ScanBudget, model::Note};
use crate::pagination::{PageRequest, Paged};
use crate::providers::api::{CommentOutput, PhasegentError};
use reqwest::Method;
use serde_json::json;
use std::collections::HashSet;

impl GitlabProvider {
    fn comment_output(
        &self,
        issue: u64,
        note: Note,
        marker: Option<&str>,
        include_body: bool,
        issue_url: Option<&str>,
    ) -> Result<CommentOutput, PhasegentError> {
        if note.id == 0 {
            return Err(PhasegentError::config("invalid GitLab note identity"));
        }
        if note
            .noteable_iid
            .is_some_and(|noteable_iid| noteable_iid != issue)
        {
            return Err(PhasegentError::config(
                "GitLab note issue association mismatch",
            ));
        }
        if note
            .noteable_type
            .as_deref()
            .is_some_and(|kind| !kind.eq_ignore_ascii_case("issue"))
        {
            return Err(PhasegentError::config(
                "GitLab note is not attached to an issue",
            ));
        }
        let html_url = note
            .web_url
            .or_else(|| issue_url.map(|base| format!("{base}#note_{}", note.id)));
        Ok(CommentOutput {
            id: note.id.into(),
            html_url,
            marker: marker.map(str::to_owned),
            body: include_body.then_some(note.body),
        })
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
        let summary = self.load_issue(issue, &self.project()?)?;
        let index = issue.to_string();
        let request = self
            .http
            .request(
                Method::POST,
                &[
                    "projects",
                    self.config.repository(),
                    "issues",
                    &index,
                    "notes",
                ],
            )?
            .json(&json!({"body": body}));
        let note: Note = self.http.write(request, "comment create")?;
        if !note.body.contains(marker) {
            return Err(PhasegentError::config(
                "created comment did not contain marker",
            ));
        }
        self.comment_output(
            issue,
            note,
            Some(marker),
            false,
            summary.html_url.as_deref(),
        )
    }

    pub(super) fn comment_page(
        &self,
        issue: u64,
        page: PageRequest,
    ) -> Result<Paged<CommentOutput>, PhasegentError> {
        self.scan_notes(issue, Some(page), |_| false)
    }

    pub(super) fn issue_comments(&self, issue: u64) -> Result<Vec<CommentOutput>, PhasegentError> {
        Ok(self.scan_notes(issue, None, |_| false)?.items)
    }

    fn scan_notes(
        &self,
        issue: u64,
        requested: Option<PageRequest>,
        matches: impl Fn(&CommentOutput) -> bool,
    ) -> Result<Paged<CommentOutput>, PhasegentError> {
        const OP: &str = "comment list";
        let invalid = |message| PhasegentError::pagination(OP, message);
        let budget = ScanBudget::start();
        let summary = self.load_with_budget(issue, &self.project_with_budget(budget)?, budget)?;
        let index = issue.to_string();
        let limit = requested.map_or(PER_PAGE, PageRequest::limit);
        let mut page = requested.map_or(1, PageRequest::page);
        let mut items = Vec::new();
        let mut ids = HashSet::new();
        let mut total_count = None;
        let mut page_count = None;
        loop {
            let request = self
                .http
                .request(
                    Method::GET,
                    &[
                        "projects",
                        self.config.repository(),
                        "issues",
                        &index,
                        "notes",
                    ],
                )?
                .query(&[("page", page), ("per_page", limit)]);
            let (notes, headers, _) = self.http.get_page::<Vec<Note>>(request, OP, budget)?;
            let super::issues::PageMetadata { total, more, pages } =
                Self::page_metadata(&headers, page, limit, notes.len(), OP)?;
            if let Some(pages) = pages
                && page_count.replace(pages).is_some_and(|old| old != pages)
            {
                return Err(invalid("inconsistent page count"));
            }
            if let Some(total) = total
                && total_count.replace(total).is_some_and(|old| old != total)
            {
                return Err(invalid("inconsistent note count"));
            }
            let has_more = if requested.is_none() {
                let next = super::next_page(&headers, page as u64, notes.len(), OP)?.is_some();
                if page_count.is_some_and(|pages| (page < pages) != next)
                    || (page > 1 && notes.is_empty())
                {
                    return Err(invalid("inconsistent page count"));
                }
                next
            } else {
                more.ok_or_else(|| invalid("full note page without pagination metadata"))?
            };
            let mut found = false;
            for note in notes {
                if !ids.insert(note.id) {
                    return Err(invalid("duplicate note identity"));
                }
                let item =
                    self.comment_output(issue, note, None, true, summary.html_url.as_deref())?;
                found |= matches(&item);
                items.push(item);
            }
            if requested.is_none()
                && total_count.is_some_and(|n| items.len() > n || (items.len() < n) != has_more)
            {
                return Err(invalid("inconsistent note count"));
            }
            budget.remaining(OP)?;
            if requested.is_some() || found || !has_more {
                return Ok(Paged {
                    items,
                    page,
                    limit,
                    total_count,
                    has_more,
                });
            }
            if page as u64 >= MAX_PAGES {
                return Err(invalid("GitLab page limit exceeded"));
            }
            page += 1;
        }
    }

    pub(super) fn get_issue_comment(
        &self,
        issue: u64,
        comment: u64,
    ) -> Result<CommentOutput, PhasegentError> {
        let matches = |item: &CommentOutput| item.id == comment.into();
        self.scan_notes(issue, None, matches)?
            .items
            .into_iter()
            .find(matches)
            .ok_or_else(|| {
                PhasegentError::not_found(
                    "comment get",
                    "comment was not found in the specified issue",
                )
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
        let matches = |item: &CommentOutput| {
            item.body
                .as_deref()
                .is_some_and(|body| body.contains(marker))
        };
        let mut comment = self
            .scan_notes(issue, None, matches)?
            .items
            .into_iter()
            .find(matches)
            .ok_or_else(|| {
                PhasegentError::not_found("comment find-marker", "marker was not found")
            })?;
        comment.marker = Some(marker.to_owned());
        comment.body = None;
        Ok(comment)
    }
}
