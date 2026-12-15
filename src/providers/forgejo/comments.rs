use super::{ForgejoProvider, model::Comment};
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
        self.load_issue(issue, &self.repository()?)?;
        let index = issue.to_string();
        let path = ["issues", &index, "comments"];
        let comments = if self.config.host == super::V1Host::Gitea {
            let request = self.http.request(Method::GET, &path)?;
            let (rows, headers, _) = self
                .http
                .get_page::<Vec<Comment>>(request, "comment list")?;
            let metadata = self.page_metadata(&headers, "comment list")?;
            if metadata.total != Some(rows.len() as u64) || metadata.linked_next == Some(true) {
                return Err(PhasegentError::pagination(
                    "comment list",
                    "Gitea comment list requires an exact total and no next page",
                ));
            }
            rows
        } else {
            self.collect::<Comment>(&path, &[], "comment list")?
        };
        let mut ids = std::collections::HashSet::new();
        comments
            .into_iter()
            .map(|comment| {
                if !ids.insert(comment.id) {
                    return Err(PhasegentError::pagination(
                        "comment list",
                        "duplicate comment id",
                    ));
                }
                self.comment_output(issue, comment, None, true)
            })
            .collect()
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
            .issue_comments(issue)?
            .into_iter()
            .find(|item| {
                item.body
                    .as_deref()
                    .is_some_and(|body| body.contains(marker))
            })
            .ok_or_else(|| {
                PhasegentError::not_found("comment find-marker", "marker was not found")
            })?;
        comment.marker = Some(marker.to_owned());
        comment.body = None;
        Ok(comment)
    }
}
