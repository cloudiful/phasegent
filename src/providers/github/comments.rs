use super::{GithubProvider, invalid, matches_url, positive, send};
use crate::providers::api::{CommentId, CommentOutput, PhasegentError};
use serde_json::{Value, json};

impl GithubProvider {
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
        self.get_issue(issue)?;
        let op = "comment create";
        let request = self
            .client
            .post(format!("{}/{issue}/comments", self.issues_url()))
            .json(&json!({"body":body}));
        let (row, _) = send(request, op, 201)?;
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
        self.get_issue(issue)?;
        let op = "comment get";
        let request = self
            .client
            .get(format!("{}/comments/{id}", self.issues_url()));
        let (row, _) = send(request, op, 200)?;
        let result = self.comment(&row, issue, op)?;
        if result.id != comment {
            return Err(invalid(op));
        }
        Ok(result)
    }

    pub fn list_comments(&self, issue: u64) -> Result<Vec<CommentOutput>, PhasegentError> {
        self.get_issue(issue)?;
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
        let mut comment = self
            .list_comments(issue)?
            .into_iter()
            .find(|c| c.body.as_deref().is_some_and(|s| s.contains(marker)))
            .ok_or_else(|| {
                PhasegentError::not_found("comment find-marker", "marker was not found")
            })?;
        comment.marker = Some(marker.to_owned());
        comment.body = None;
        Ok(comment)
    }
}
