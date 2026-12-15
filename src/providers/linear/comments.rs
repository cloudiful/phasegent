use super::{
    LinearProvider, PhasegentError, invalid,
    issues::{NativeIssue, issue_url},
    pages::Pages,
    uuid,
};
use crate::pagination::{PageRequest, Paged};
use crate::providers::api::{CommentId, CommentOutput};
use serde_json::{Value, json};

const GET: &str = r#"query PhasegentComment($id:String!) {
 comment(id:$id) { id url body issue { id number team { id } } }
}"#;
const CREATE: &str = r#"mutation PhasegentAddComment($input:CommentCreateInput!) {
 commentCreate(input:$input) { success comment { id url body issue { id number team { id } } } }
}"#;
const LIST: &str = r#"query PhasegentComments($id:String!,$after:String,$first:Int!) {
 issue(id:$id) { id number team { id }
  comments(first:$first, after:$after) {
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
        Ok(self.scan_comments(issue, None, None)?.items)
    }
    pub fn list_comments_page(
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
        const SIZE: usize = 100;
        let offset = requested.map_or(0, PageRequest::offset);
        let end = requested.map_or(usize::MAX, |page| offset.saturating_add(page.limit()));
        let budget = super::ScanBudget::start();
        let parent = self.native_with_budget(issue, budget)?;
        let mut pages = Pages::default();
        let mut items = Vec::new();
        let mut seen = 0;
        loop {
            let first = if marker.is_some() && seen == 0 {
                50
            } else {
                (end - seen).min(SIZE)
            };
            let data = self.query_with_budget(
                LIST,
                json!({"id":parent.id,"after":pages.after,"first":first}),
                budget,
            )?;
            let node = &data["issue"];
            self.verify_parent(&parent, node)?;
            for row in pages.nodes(&node["comments"], first)? {
                let item = self.comment(&parent, row)?;
                if seen >= offset
                    && marker
                        .is_none_or(|m| item.body.as_deref().is_some_and(|body| body.contains(m)))
                {
                    items.push(item);
                }
                seen += 1;
            }
            budget.remaining("Linear comments")?;
            if seen >= end || (marker.is_some() && !items.is_empty()) || !pages.advance()? {
                return Ok(Paged {
                    items,
                    page: requested.map_or(1, PageRequest::page),
                    limit: requested.map_or(SIZE, PageRequest::limit),
                    total_count: pages.after.is_none().then_some(seen),
                    has_more: pages.after.is_some(),
                });
            }
        }
    }
    pub fn find_marker(&self, issue: u64, marker: &str) -> Result<CommentOutput, PhasegentError> {
        if marker.is_empty() {
            return Err(PhasegentError::config("marker cannot be empty"));
        }
        let mut result = self
            .scan_comments(issue, None, Some(marker))?
            .items
            .into_iter()
            .next()
            .ok_or_else(|| {
                PhasegentError::not_found("comment find-marker", "marker was not found")
            })?;
        result.marker = Some(marker.into());
        result.body = None;
        Ok(result)
    }
}
