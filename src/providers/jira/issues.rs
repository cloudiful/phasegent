use super::{IssueSummary, JiraProvider, Method, PhasegentError, Value, adf, invalid, numeric};
use serde_json::json;
use std::collections::HashSet;

pub(super) struct Current {
    pub summary: IssueSummary,
    pub project: u64,
    pub fields: Value,
}

impl JiraProvider {
    fn create_metadata(
        &self,
        project: u64,
        kind: u64,
        body: &str,
        budget: super::ScanBudget,
    ) -> Result<(), PhasegentError> {
        let path = format!("issue/createmeta/{project}/issuetypes");
        let mut types = HashSet::new();
        self.offsets(&path, "issueTypes", None, budget, |row| {
            let id = numeric(&row["id"])?;
            if !types.insert(id) {
                return Err(invalid());
            }
            if id == kind && row["subtask"] != false {
                return Err(PhasegentError::config(
                    "Jira creation requires a non-subtask issue type",
                ));
            }
            Ok(())
        })?;
        if !types.contains(&kind) {
            return Err(PhasegentError::config(
                "jiraIssueTypeId is not available in this project",
            ));
        }
        let mut fields = HashSet::new();
        self.offsets(&format!("{path}/{kind}"), "fields", None, budget, |row| {
            let name = row["fieldId"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or_else(invalid)?;
            if !fields.insert(name.to_owned()) || row["key"] != name {
                return Err(invalid());
            }
            let required = row["required"].as_bool().ok_or_else(invalid)?;
            match name {
                "project" | "issuetype" => (),
                "summary" | "description" => {
                    if !row["operations"]
                        .as_array()
                        .is_some_and(|ops| ops.iter().any(|op| op == "set"))
                    {
                        return Err(PhasegentError::config("Jira create field cannot be set"));
                    }
                    if name == "description" && required && body.trim().is_empty() {
                        return Err(PhasegentError::config("Jira requires a description"));
                    }
                }
                _ if required && row["hasDefaultValue"] != true => {
                    return Err(PhasegentError::config(
                        "Jira creation requires unsupported fields",
                    ));
                }
                _ => (),
            }
            Ok(())
        })?;
        if !fields.contains("summary") || (!body.is_empty() && !fields.contains("description")) {
            return Err(PhasegentError::config(
                "Jira create metadata does not permit the requested fields",
            ));
        }
        Ok(())
    }
    fn readback(&self, project: u64, number: u64, id: u64) -> Result<Current, PhasegentError> {
        let stored = self.read_issue(
            &id.to_string(),
            number,
            project,
            super::ScanBudget::default(),
        )?;
        if stored.summary.id != id {
            return Err(invalid());
        }
        Ok(stored)
    }
    pub fn create_issue(&self, title: &str, body: &str) -> Result<IssueSummary, PhasegentError> {
        if title.trim().is_empty() {
            return Err(PhasegentError::config("Jira summary cannot be empty"));
        }
        let kind = self
            .config
            .issue_type
            .ok_or_else(|| PhasegentError::config("Jira creation requires jiraIssueTypeId"))?;
        let budget = super::ScanBudget::start();
        let project = self.project_id(budget)?;
        self.create_metadata(project, kind, body, budget)?;
        let mut fields = json!({"project":{"id":project.to_string()},"issuetype":{"id":kind.to_string()},"summary":title});
        if !body.is_empty() {
            fields["description"] = adf::encode(body);
        }
        let created = self.request(Method::POST, "issue", Some(json!({"fields":fields})), 201)?;
        let stored = self.readback(project, self.number(&created)?, numeric(&created["id"])?)?;
        if numeric(&stored.fields["issuetype"]["id"])? != kind
            || stored.summary.title != title
            || adf::plain(&stored.fields["description"])? != body
        {
            return Err(invalid());
        }
        Ok(stored.summary)
    }
    pub fn update_body(&self, number: u64, body: &str) -> Result<IssueSummary, PhasegentError> {
        let current = self.current(number)?;
        adf::plain(&current.fields["description"])?;
        let id = current.summary.id;
        self.request(
            Method::PUT,
            &format!("issue/{id}"),
            Some(json!({"fields":{"description":adf::encode(body)}})),
            204,
        )?;
        let stored = self.readback(current.project, number, id)?;
        if adf::plain(&stored.fields["description"])? != body {
            return Err(invalid());
        }
        Ok(stored.summary)
    }
    fn transition(&self, data: &Value) -> Result<(u64, u64), PhasegentError> {
        let mut selected = None;
        let mut ids = HashSet::new();
        let unsafe_route = || {
            PhasegentError::config(
                "Jira close requires exactly one available screenless Done transition without required inputs",
            )
        };
        for row in data["transitions"].as_array().ok_or_else(invalid)? {
            let id = numeric(&row["id"])?;
            if !ids.insert(id) {
                return Err(invalid());
            }
            if row["isAvailable"] == false {
                continue;
            }
            match row["to"]["statusCategory"]["key"].as_str() {
                Some("new" | "indeterminate") => continue,
                Some("done") => (),
                _ => return Err(invalid()),
            }
            let target = numeric(&row["to"]["id"])?;
            if self.config.done_status.is_some_and(|want| want != target) {
                continue;
            }
            if row["isAvailable"] != true
                || row["hasScreen"] != false
                || row["fields"]
                    .as_object()
                    .is_none_or(|fields| fields.values().any(|field| field["required"] != false))
                || selected.replace((id, target)).is_some()
            {
                return Err(unsafe_route());
            }
        }
        selected.ok_or_else(unsafe_route)
    }
    pub fn close_issue(&self, number: u64) -> Result<IssueSummary, PhasegentError> {
        let current = self.current(number)?;
        if current.summary.state == "closed" {
            return Ok(current.summary);
        }
        let id = current.summary.id;
        let path = format!("issue/{id}/transitions");
        let (transition, target) =
            self.transition(&self.get(&format!("{path}?expand=transitions.fields"))?)?;
        self.request(
            Method::POST,
            &path,
            Some(json!({"transition":{"id":transition.to_string()}})),
            204,
        )?;
        let stored = self.readback(current.project, number, id)?;
        if stored.summary.state != "closed" || numeric(&stored.fields["status"]["id"])? != target {
            return Err(invalid());
        }
        Ok(stored.summary)
    }
}
