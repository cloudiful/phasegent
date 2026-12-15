use super::{
    LinearProvider, PhasegentError, invalid,
    issues::{NativeIssue, issue_url},
    pages::Pages,
    uuid,
};
use crate::providers::api::{CommentId, CommentOutput};
use serde_json::{Value, json};

const GET: &str = r#"query PhasegentComment($id:String!) {
 comment(id:$id) { id url body issue { id number team { id } } }
}"#;
const CREATE: &str = r#"mutation PhasegentAddComment($input:CommentCreateInput!) {
 commentCreate(input:$input) { success comment { id url body issue { id number team { id } } } }
}"#;
const LIST: &str = r#"query PhasegentComments($id:String!,$after:String) {
 issue(id:$id) { id number team { id }
  comments(first:50, after:$after) {
   nodes { id url body issue { id number team { id } } }
   pageInfo { hasNextPage endCursor }
  }
 }
}"#;

impl LinearProvider {
    fn verify_parent(&self, parent: &NativeIssue, node: &Value) -> Result<(), PhasegentError> {
        parent.verify(node)?;
        if node["team"]["id"] != self.team_id() {
            return Err(invalid());
        }
        Ok(())
    }
    fn comment(&self, parent: &NativeIssue, node: &Value) -> Result<CommentOutput, PhasegentError> {
        self.verify_parent(parent, &node["issue"])?;
        let id = node["id"]
            .as_str()
            .filter(|v| uuid(v))
            .ok_or_else(invalid)?;
        Ok(CommentOutput {
            id: CommentId::try_from(id).map_err(|_| invalid())?,
            html_url: Some(issue_url(node)?),
            body: Some(node["body"].as_str().ok_or_else(invalid)?.into()),
            marker: None,
        })
    }
    fn read_comment(
        &self,
        parent: &NativeIssue,
        id: CommentId,
    ) -> Result<CommentOutput, PhasegentError> {
        let data = self.query(GET, json!({"id":id}))?;
        let result = self.comment(parent, &data["comment"])?;
        if result.id != id {
            return Err(invalid());
        }
        Ok(result)
    }
    pub fn get_comment(&self, issue: u64, id: CommentId) -> Result<CommentOutput, PhasegentError> {
        if !uuid(&id.to_string()) {
            return Err(PhasegentError::config(
                "Linear requires a lowercase UUID comment ID",
            ));
        }
        self.read_comment(&self.native_issue(issue)?, id)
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
        let parent = self.native_issue(issue)?;
        let data = self.query(CREATE, json!({"input":{"issueId":parent.id,"body":body}}))?;
        let payload = &data["commentCreate"];
        if payload["success"] != true {
            return Err(invalid());
        }
        let created = self.comment(&parent, &payload["comment"])?;
        let mut stored = self.read_comment(&parent, created.id)?;
        if created.body.as_deref() != Some(body) || stored.body.as_deref() != Some(body) {
            return Err(PhasegentError::config(
                "Linear did not preserve the exact comment body and marker; check the stored comment before retrying",
            ));
        }
        stored.marker = Some(marker.into());
        stored.body = None;
        Ok(stored)
    }
    pub fn list_comments(&self, issue: u64) -> Result<Vec<CommentOutput>, PhasegentError> {
        let parent = self.native_issue(issue)?;
        let mut pages = Pages::default();
        let mut comments = Vec::new();
        loop {
            let data = self.query(LIST, json!({"id":parent.id,"after":pages.after}))?;
            let node = &data["issue"];
            self.verify_parent(&parent, node)?;
            for row in pages.nodes(&node["comments"])? {
                comments.push(self.comment(&parent, row)?);
            }
            if !pages.advance()? {
                return Ok(comments);
            }
        }
    }
    pub fn find_marker(&self, issue: u64, marker: &str) -> Result<CommentOutput, PhasegentError> {
        if marker.is_empty() {
            return Err(PhasegentError::config("marker cannot be empty"));
        }
        let mut result = self
            .list_comments(issue)?
            .into_iter()
            .find(|c| c.body.as_deref().is_some_and(|body| body.contains(marker)))
            .ok_or_else(|| {
                PhasegentError::not_found("comment find-marker", "marker was not found")
            })?;
        result.marker = Some(marker.into());
        result.body = None;
        Ok(result)
    }
}
