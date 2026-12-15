use super::{GithubProvider, invalid, matches_url, positive, send};
use crate::providers::api::{CommentId, CommentOutput, PhasegentError};
use serde_json::{Value, json};

impl GithubProvider {
    fn check_comment_parent(
        &self,
        issue: u64,
        fresh: bool,
    ) -> Result<Option<usize>, PhasegentError> {
        let op = "issue get";
        if issue == 0 {
            return Err(PhasegentError::config("issue number must be positive"));
        }
        if !fresh
            && self
                .comment_parent
                .get()
                .is_some_and(|(number, _)| *number == issue)
        {
            return Ok(None);
        }
        let request = self.client.get(format!("{}/{issue}", self.issues_url()));
        let (row, _) = self.scan_get(request, op)?;
        let parent = self.summary(&row, Some(issue), op)?;
        let &(number, id) = self.comment_parent.get_or_init(|| (issue, parent.id));
        if number == issue && id != parent.id {
            return Err(invalid(op));
        }
        Ok(row["comments"]
            .as_u64()
            .and_then(|n| usize::try_from(n).ok()))
    }

    fn comment(&self, row: &Value, issue: u64, op: &str) -> Result<CommentOutput, PhasegentError> {
        let id = positive(row, "id", op)?;
        let url = format!(
            "https://github.com/{}/issues/{issue}#issuecomment-{id}",
            self.repository_scope()
        );
        if !matches_url(row, "issue_url", &format!("{}/{issue}", self.issues_url()))
            || !matches_url(row, "html_url", &url)
        {
            return Err(invalid(op));
        }
        let body = row["body"].as_str().ok_or_else(|| invalid(op))?;
        Ok(CommentOutput {
            id: id.into(),
            html_url: Some(url),
            marker: None,
            body: Some(body.into()),
        })
    }

    pub fn create_comment(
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
        self.check_comment_parent(issue, true)?;
        let op = "comment create";
        let request = self
            .client
            .post(format!("{}/{issue}/comments", self.issues_url()))
            .json(&json!({"body":body}));
        let (row, _) = send(request.timeout(self.remaining(op)?), op, 201)?;
        let mut comment = self.comment(&row, issue, op)?;
        if comment.body.as_deref() != Some(body) {
            return Err(invalid(op));
        }
        comment.marker = Some(marker.to_owned());
        comment.body = None;
        Ok(comment)
    }

    pub fn get_comment(
        &self,
        issue: u64,
        comment: CommentId,
    ) -> Result<CommentOutput, PhasegentError> {
        let id = comment.numeric()?;
        if id == 0 {
            return Err(PhasegentError::config("comment ID must be positive"));
        }
        self.check_comment_parent(issue, false)?;
        let op = "comment get";
        let request = self
            .client
            .get(format!("{}/comments/{id}", self.issues_url()));
        let (row, _) = self.scan_get(request, op)?;
        let result = self.comment(&row, issue, op)?;
        if result.id != comment {
            return Err(invalid(op));
        }
        Ok(result)
    }

    pub(crate) fn list_comments_page(
        &self,
        issue: u64,
        page: crate::pagination::PageRequest,
    ) -> Result<crate::pagination::Paged<CommentOutput>, PhasegentError> {
        let count = self.check_comment_parent(issue, true)?;
        let op = "comment list";
        let (rows, has_more) = self.row_page(
            op,
            &format!("{}/{issue}/comments", self.issues_url()),
            &[],
            page,
        )?;
        let mut ids = std::collections::HashSet::new();
        let mut items = Vec::with_capacity(rows.len());
        for row in rows {
            let comment = self.comment(&row, issue, op)?;
            if !ids.insert(comment.id.numeric()?) {
                return Err(PhasegentError::pagination(op, "repeated GitHub row"));
            }
            items.push(comment);
        }
        let total_count = count.filter(|n| {
            n.saturating_sub(page.offset()).min(page.limit()) == items.len()
                && (*n > page.offset().saturating_add(items.len())) == has_more
        });
        self.remaining(op)?;
        Ok(crate::pagination::Paged {
            items,
            page: page.page(),
            limit: page.limit(),
            total_count,
            has_more,
        })
    }

    pub fn list_comments(&self, issue: u64) -> Result<Vec<CommentOutput>, PhasegentError> {
        self.check_comment_parent(issue, false)?;
        let mut comments = Vec::new();
        let op = "comment list";
        self.walk_rows(
            op,
            &format!("{}/{issue}/comments", self.issues_url()),
            &[],
            |row| {
                comments.push(self.comment(row, issue, op)?);
                Ok(false)
            },
        )?;
        Ok(comments)
    }

    pub fn find_marker(&self, issue: u64, marker: &str) -> Result<CommentOutput, PhasegentError> {
        if marker.is_empty() {
            return Err(PhasegentError::config("marker cannot be empty"));
        }
        self.check_comment_parent(issue, false)?;
        let op = "comment find-marker";
        let mut found = None;
        self.walk_rows(
            op,
            &format!("{}/{issue}/comments", self.issues_url()),
            &[],
            |row| {
                let comment = self.comment(row, issue, op)?;
                if found.is_none() && comment.body.as_deref().is_some_and(|s| s.contains(marker)) {
                    found = Some(comment);
                }
                Ok(found.is_some())
            },
        )?;
        let mut comment = found.ok_or_else(|| {
            PhasegentError::not_found("comment find-marker", "marker was not found")
        })?;
        comment.marker = Some(marker.to_owned());
        comment.body = None;
        Ok(comment)
    }
}
