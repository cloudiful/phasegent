use super::{LinearProvider, PhasegentError, invalid, uuid};
use crate::providers::api::IssueSummary;
use serde_json::{Value, json};

const GET: &str = r#"query PhasegentIssue($team: ID!, $number: Float!) {
 issues(first: 2, filter: {team: {id: {eq: $team}}, number: {eq: $number}}) {
   nodes { id number title description url team { id } state { type } }
   pageInfo { hasNextPage }
 }
}"#;
const CREATE: &str = r#"mutation PhasegentCreate($input:IssueCreateInput!) {
 issueCreate(input:$input) { success issue { id number title description url team { id } state { type } } }
}"#;
const UPDATE: &str = r#"mutation PhasegentUpdate($id:String!, $input:IssueUpdateInput!) {
 issueUpdate(id:$id,input:$input) { success issue { id number title description url team { id } state { id type } } }
}"#;
const COMPLETED: &str = r#"query PhasegentCompleted($team:ID!) {
 workflowStates(first:2,filter:{team:{id:{eq:$team}},type:{eq:"completed"}}) {
  nodes { id type team { id } }
  pageInfo { hasNextPage }
 }
}"#;
const MAX_NUMBER: u64 = (1 << 53) - 1;

pub(super) struct NativeIssue {
    pub id: String,
    pub summary: IssueSummary,
}

pub(super) fn issue_url(node: &Value) -> Result<String, PhasegentError> {
    let url = node["url"].as_str().ok_or_else(invalid)?;
    let parsed = reqwest::Url::parse(url).map_err(|_| invalid())?;
    if !url.starts_with("https://linear.app/")
        || parsed.host_str() != Some("linear.app")
        || !parsed.path().contains("/issue/")
    {
        return Err(invalid());
    }
    Ok(url.into())
}

impl NativeIssue {
    pub(super) fn verify(&self, node: &Value) -> Result<(), PhasegentError> {
        if node["id"] != self.id || node["number"].as_f64() != Some(self.summary.number as f64) {
            return Err(invalid());
        }
        Ok(())
    }
}

impl LinearProvider {
    pub fn get_issue(&self, number: u64) -> Result<IssueSummary, PhasegentError> {
        Ok(self.native_issue(number)?.summary)
    }

    pub(super) fn native_issue(&self, number: u64) -> Result<NativeIssue, PhasegentError> {
        self.native_with_budget(number, super::ScanBudget::default())
    }
    pub(super) fn native_with_budget(
        &self,
        number: u64,
        budget: super::ScanBudget,
    ) -> Result<NativeIssue, PhasegentError> {
        if !(1..=MAX_NUMBER).contains(&number) {
            return Err(PhasegentError::config(
                "Linear issue number must be a positive safe integer",
            ));
        }
        let data =
            self.query_with_budget(GET, json!({"team":self.team_id(),"number":number}), budget)?;
        let connection = &data["issues"];
        if connection["pageInfo"]["hasNextPage"] != false {
            return Err(invalid());
        }
        let node = match connection["nodes"]
            .as_array()
            .ok_or_else(invalid)?
            .as_slice()
        {
            [] => {
                return Err(PhasegentError::not_found(
                    "Linear issue get",
                    "Linear issue not found",
                ));
            }
            [node] => node,
            _ => return Err(invalid()),
        };
        let issue = self.decode_issue(node)?;
        if issue.summary.number != number {
            return Err(invalid());
        }
        Ok(issue)
    }

    pub(super) fn decode_issue(&self, node: &Value) -> Result<NativeIssue, PhasegentError> {
        let id = node["id"]
            .as_str()
            .filter(|v| uuid(v))
            .ok_or_else(invalid)?;
        let value = node["number"].as_f64().ok_or_else(invalid)?;
        if node["team"]["id"] != self.team_id()
            || !(1.0..=MAX_NUMBER as f64).contains(&value)
            || value.fract() != 0.0
        {
            return Err(invalid());
        }
        let number = value as u64;
        let state = match node["state"]["type"].as_str() {
            Some("completed" | "canceled") => "closed",
            Some("triage" | "backlog" | "unstarted" | "started") => "open",
            _ => return Err(invalid()),
        };
        let body = match node.get("description") {
            Some(Value::Null) => String::new(),
            Some(Value::String(s)) => s.clone(),
            _ => return Err(invalid()),
        };
        Ok(NativeIssue {
            id: id.into(),
            summary: IssueSummary {
                id: number,
                number,
                title: node["title"].as_str().ok_or_else(invalid)?.into(),
                body,
                state: state.into(),
                html_url: Some(issue_url(node)?),
                project: None,
            },
        })
    }

    pub fn create_issue(&self, title: &str, body: &str) -> Result<IssueSummary, PhasegentError> {
        let data = self.query(
            CREATE,
            json!({"input":{"teamId":self.team_id(),"title":title,"description":body}}),
        )?;
        let payload = &data["issueCreate"];
        if payload["success"] != true {
            return Err(invalid());
        }
        let issue = self.decode_issue(&payload["issue"])?.summary;
        if issue.title != title || issue.body != body || issue.state != "open" {
            return Err(invalid());
        }
        Ok(issue)
    }

    pub fn update_body(&self, number: u64, body: &str) -> Result<IssueSummary, PhasegentError> {
        let current = self.native_issue(number)?;
        let data = self.query(
            UPDATE,
            json!({"id":current.id,"input":{"description":body}}),
        )?;
        let issue = self.updated(&current, &data)?;
        if issue.body != body || issue.state != current.summary.state {
            return Err(invalid());
        }
        Ok(issue)
    }

    fn updated(&self, current: &NativeIssue, data: &Value) -> Result<IssueSummary, PhasegentError> {
        let payload = &data["issueUpdate"];
        if payload["success"] != true {
            return Err(invalid());
        }
        current.verify(&payload["issue"])?;
        Ok(self.decode_issue(&payload["issue"])?.summary)
    }

    pub fn close_issue(&self, number: u64) -> Result<IssueSummary, PhasegentError> {
        let current = self.native_issue(number)?;
        if current.summary.state == "closed" {
            return Ok(current.summary);
        }
        let data = self.query(COMPLETED, json!({"team":self.team_id()}))?;
        let connection = &data["workflowStates"];
        let nodes = connection["nodes"].as_array().ok_or_else(invalid)?;
        if nodes.len() != 1 || connection["pageInfo"]["hasNextPage"] != false {
            return Err(PhasegentError::config(
                "Linear close requires exactly one completed workflow state for the team",
            ));
        }
        let state = &nodes[0];
        let id = state["id"]
            .as_str()
            .filter(|v| uuid(v))
            .ok_or_else(invalid)?;
        if state["team"]["id"] != self.team_id() || state["type"] != "completed" {
            return Err(invalid());
        }
        let data = self.query(UPDATE, json!({"id":current.id,"input":{"stateId":id}}))?;
        let issue = self.updated(&current, &data)?;
        let result = &data["issueUpdate"]["issue"]["state"];
        if result["id"] != id || result["type"] != "completed" {
            return Err(invalid());
        }
        Ok(issue)
    }
}
