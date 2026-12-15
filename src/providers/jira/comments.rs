use super::{
    IssueSummary, JiraProvider, Method, PhasegentError, Value, adf, description, invalid, numeric,
};
use crate::providers::api::{CommentId, CommentOutput};
use serde_json::json;
use std::collections::HashSet;

struct Comment {
    output: CommentOutput,
    plain: bool,
}

impl JiraProvider {
    fn comment(&self, parent: &IssueSummary, row: &Value) -> Result<Comment, PhasegentError> {
        let id = numeric(&row["id"])?;
        let url = row["self"].as_str().ok_or_else(invalid)?;
        if ![self.config.site.as_str(), self.api_base()]
            .iter()
            .any(|root| url == format!("{root}/rest/api/3/issue/{}/comment/{id}", parent.id))
        {
            return Err(invalid());
        }
        let doc = &row["body"];
        if doc.is_null() {
            return Err(invalid());
        }
        let (body, plain) = match adf::plain(doc) {
            Ok(text) => (text, true),
            Err(_) => {
                let rendered = description(doc)?;
                if !matches!(crate::record::decode_stored_body(&rendered), Ok(None)) {
                    return Err(PhasegentError::config(
                        "Jira rich comment cannot be trusted as a record",
                    ));
                }
                (format!("[Jira rich text]\n{rendered}"), false)
            }
        };
        Ok(Comment {
            output: CommentOutput {
                id: id.into(),
                html_url: parent
                    .html_url
                    .as_ref()
                    .map(|base| format!("{base}?focusedCommentId={id}")),
                body: Some(body),
                marker: None,
            },
            plain,
        })
    }
    fn read_comment(&self, parent: &IssueSummary, id: u64) -> Result<Comment, PhasegentError> {
        let row = self.get(&format!("issue/{}/comment/{id}", parent.id))?;
        let comment = self.comment(parent, &row)?;
        if comment.output.id.numeric()? != id {
            return Err(invalid());
        }
        Ok(comment)
    }
    pub fn get_comment(&self, issue: u64, id: CommentId) -> Result<CommentOutput, PhasegentError> {
        let id = id.numeric()?;
        if id == 0 {
            return Err(PhasegentError::config("positive Jira comment ID required"));
        }
        Ok(self.read_comment(&self.get_issue(issue)?, id)?.output)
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
        let parent = self.get_issue(issue)?;
        let row = self.request(
            Method::POST,
            &format!("issue/{}/comment", parent.id),
            Some(json!({"body":adf::encode(body)})),
            201,
        )?;
        let created = self.comment(&parent, &row)?;
        let mut stored = self.read_comment(&parent, created.output.id.numeric()?)?;
        if !created.plain
            || !stored.plain
            || created.output.body.as_deref() != Some(body)
            || stored.output.body.as_deref() != Some(body)
        {
            return Err(PhasegentError::config(
                "Jira did not preserve the exact comment and marker; inspect before retrying",
            ));
        }
        stored.output.marker = Some(marker.into());
        stored.output.body = None;
        Ok(stored.output)
    }
    fn comments(
        &self,
        issue: u64,
        page: Option<crate::pagination::PageRequest>,
    ) -> Result<(Vec<Comment>, usize), PhasegentError> {
        let budget = super::ScanBudget::start();
        let parent = self.current_with_budget(issue, budget)?.summary;
        let mut ids = HashSet::new();
        let mut rows = Vec::new();
        let count = self.offsets(
            &format!("issue/{}/comment", parent.id),
            "comments",
            page,
            budget,
            |node| {
                let comment = self.comment(&parent, node)?;
                if !ids.insert(comment.output.id.numeric()?) {
                    return Err(invalid());
                }
                rows.push(comment);
                Ok(())
            },
        )?;
        Ok((rows, count))
    }
    pub fn list_comments_page(
        &self,
        issue: u64,
        page: crate::pagination::PageRequest,
    ) -> Result<crate::pagination::Paged<CommentOutput>, PhasegentError> {
        let (comments, total) = self.comments(issue, Some(page))?;
        Ok(crate::pagination::Paged::known(
            comments.into_iter().map(|c| c.output).collect(),
            page,
            total,
        ))
    }
    pub fn list_comments(&self, issue: u64) -> Result<Vec<CommentOutput>, PhasegentError> {
        Ok(self
            .comments(issue, None)?
            .0
            .into_iter()
            .map(|c| c.output)
            .collect())
    }
    pub fn find_marker(&self, issue: u64, marker: &str) -> Result<CommentOutput, PhasegentError> {
        if marker.is_empty() {
            return Err(PhasegentError::config("marker cannot be empty"));
        }
        let mut found =
            self.comments(issue, None)?.0.into_iter().filter(|c| {
                c.plain && c.output.body.as_deref().is_some_and(|s| s.contains(marker))
            });
        let mut output = found
            .next()
            .ok_or_else(|| {
                PhasegentError::not_found("comment find-marker", "marker was not found")
            })?
            .output;
        if found.next().is_some() {
            return Err(PhasegentError::config("ambiguous Jira comment marker"));
        }
        output.marker = Some(marker.into());
        output.body = None;
        Ok(output)
    }
}
