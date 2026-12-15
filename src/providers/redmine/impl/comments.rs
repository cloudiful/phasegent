use crate::providers::api::{CommentOutput, PhasegentError};
use crate::providers::config::RedmineProvider;
use crate::providers::redmine::model::RedmineIssueResponse;

impl RedmineProvider {
    pub(crate) fn list_comments_page(
        &self,
        issue: u64,
        page: crate::pagination::PageRequest,
    ) -> Result<crate::pagination::Paged<CommentOutput>, PhasegentError> {
        self.list_comments(issue)
            .map(|comments| crate::pagination::slice(comments, page))
    }

    pub fn create_comment(
        &self,
        issue: u64,
        body: &str,
        marker: &str,
    ) -> Result<CommentOutput, PhasegentError> {
        if marker.is_empty() {
            return Err(PhasegentError::config("marker cannot be empty"));
        }
        let payload = crate::providers::redmine::model::RedmineNotes {
            issue: crate::providers::redmine::model::RedmineNotesFields { notes: body },
        };
        let response: Option<RedmineIssueResponse> =
            self.http
                .put(&self.issue_path(issue), &payload, "comment create")?;
        let issue = match response {
            Some(response) if response.issue.find_journal(body, marker).is_some() => response.issue,
            _ => self.issue_with_journals(issue, "comment create")?,
        };
        let journal = issue.find_journal(body, marker).ok_or_else(|| {
            PhasegentError::not_found(
                "comment create",
                "Redmine did not return the created journal",
            )
        })?;
        Ok(journal.to_comment(&self.http.issue_url(issue.id), Some(marker), false))
    }

    pub fn get_comment(&self, issue: u64, comment: u64) -> Result<CommentOutput, PhasegentError> {
        let issue_data = self.issue_with_journals(issue, "comment get")?;
        let journal = issue_data
            .journals
            .iter()
            .find(|journal| journal.id == comment)
            .ok_or_else(|| {
                PhasegentError::not_found(
                    "comment get",
                    "comment was not found in the specified issue",
                )
            })?;
        Ok(journal.to_comment(&self.http.issue_url(issue_data.id), None, true))
    }

    /// Full bodies of every journal on the issue, in API order.
    /// Backs `comment list` through the trait forwarder.
    pub fn list_comments(&self, issue: u64) -> Result<Vec<CommentOutput>, PhasegentError> {
        let issue_data = self.issue_with_journals(issue, "comment list")?;
        let url = self.http.issue_url(issue_data.id);
        Ok(issue_data
            .journals
            .iter()
            .map(|journal| journal.to_comment(&url, None, true))
            .collect())
    }

    pub fn find_marker(&self, issue: u64, marker: &str) -> Result<CommentOutput, PhasegentError> {
        if marker.is_empty() {
            return Err(PhasegentError::config("marker cannot be empty"));
        }
        let issue_data = self.issue_with_journals(issue, "comment find-marker")?;
        let audit = marker.ends_with("-->")
            && !marker.contains('\n')
            && matches!(crate::record::decode_stored_body(marker), Ok(Some(_)));
        let mut matches = issue_data.journals.iter().filter(|journal| {
            if audit {
                journal.notes.lines().next() == Some(marker)
            } else {
                journal.notes.contains(marker)
            }
        });
        let journal = matches.next().ok_or_else(|| {
            PhasegentError::not_found("comment find-marker", "marker was not found")
        })?;
        if audit && matches.next().is_some() {
            return Err(PhasegentError::config(
                "multiple Redmine journals match the audit marker",
            ));
        }
        Ok(journal.to_comment(&self.http.issue_url(issue_data.id), Some(marker), false))
    }
}
