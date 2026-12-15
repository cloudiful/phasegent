use super::{GithubProvider, invalid, matches_url, positive, send};
use crate::providers::api::{IssueSummary, PhasegentError};
use serde_json::{Value, json};

impl GithubProvider {
    pub fn get_issue(&self, number: u64) -> Result<IssueSummary, PhasegentError> {
        if number == 0 {
            return Err(PhasegentError::config("issue number must be positive"));
        }
        let request = self.client.get(format!("{}/{number}", self.issues_url()));
        let (row, _) = send(request, "issue get", 200)?;
        self.summary(&row, Some(number), "issue get")
    }

    pub fn create_issue(&self, title: &str, body: &str) -> Result<IssueSummary, PhasegentError> {
        let op = "issue create";
        let request = self
            .client
            .post(self.issues_url())
            .json(&json!({"title":title,"body":body}));
        let (row, _) = send(request, op, 201)?;
        let issue = self.summary(&row, None, op)?;
        if issue.title != title || issue.body != body || issue.state != "open" {
            return Err(invalid(op));
        }
        Ok(issue)
    }

    pub fn update_body(&self, number: u64, body: &str) -> Result<IssueSummary, PhasegentError> {
        self.patch_issue(number, Some(body))
    }

    pub fn close_issue(&self, number: u64) -> Result<IssueSummary, PhasegentError> {
        self.patch_issue(number, None)
    }

    fn patch_issue(&self, number: u64, body: Option<&str>) -> Result<IssueSummary, PhasegentError> {
        let before = self.get_issue(number)?;
        let (op, payload, state) = match body {
            Some(text) => ("issue update", json!({"body":text}), before.state.as_str()),
            None if before.state == "closed" => return Ok(before),
            None => ("issue close", json!({"state":"closed"}), "closed"),
        };
        let request = self
            .client
            .patch(format!("{}/{number}", self.issues_url()))
            .json(&payload);
        let (row, _) = send(request, op, 200)?;
        let issue = self.summary(&row, Some(number), op)?;
        if issue.id != before.id
            || issue.state != state
            || body.is_some_and(|text| issue.body != text)
        {
            return Err(invalid(op));
        }
        Ok(issue)
    }

    pub(super) fn summary(
        &self,
        row: &Value,
        expected: Option<u64>,
        op: &str,
    ) -> Result<IssueSummary, PhasegentError> {
        if row.get("pull_request").is_some() {
            return Err(PhasegentError::not_supported("github", "pull requests"));
        }
        let number = positive(row, "number", op)?;
        let repo = self.repository_scope();
        let url = format!("https://github.com/{repo}/issues/{number}");
        if expected.is_some_and(|n| n != number)
            || !matches_url(
                row,
                "repository_url",
                &format!("{}/repos/{repo}", self.api_base()),
            )
            || !matches_url(row, "html_url", &url)
        {
            return Err(invalid(op));
        }
        let title = row["title"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| invalid(op))?;
        let state = row["state"]
            .as_str()
            .filter(|s| matches!(*s, "open" | "closed"))
            .ok_or_else(|| invalid(op))?;
        let body = match row.get("body") {
            Some(Value::Null) => String::new(),
            Some(Value::String(s)) => s.clone(),
            _ => return Err(invalid(op)),
        };
        Ok(IssueSummary {
            id: positive(row, "id", op)?,
            number,
            title: title.into(),
            body,
            state: state.into(),
            html_url: row["html_url"].as_str().map(str::to_owned),
            project: None,
        })
    }
}
