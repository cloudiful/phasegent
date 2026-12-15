use super::{
    JiraProvider, Method, PhasegentError, Value, invalid,
    pages::{MAX_PAGES, SIZE},
};
use crate::pagination::PageRequest;
use crate::providers::api::{
    IssueSearchItem, IssueSearchOptions, IssueSearchResult, IssueSummaryPage,
};
use serde_json::json;
use std::collections::HashSet;

fn phrase(term: &str) -> Result<String, PhasegentError> {
    if term.chars().count() > 1024 || term.chars().any(char::is_control) {
        return Err(PhasegentError::config(
            "Jira search requires at most 1024 printable characters",
        ));
    }
    let mut literal = String::from("\"");
    for c in term.chars() {
        if r#"+-&|!(){}[]^~*?:\/"#.contains(c) || c == '"' {
            literal.push('\\');
        }
        literal.push(c);
    }
    literal.push('"');
    Ok(format!(
        "\"{}\"",
        literal.replace('\\', "\\\\").replace('"', "\\\"")
    ))
}

impl JiraProvider {
    pub fn search_issues(
        &self,
        options: &IssueSearchOptions,
    ) -> Result<IssueSearchResult, PhasegentError> {
        let page = self.search_issue_page(options)?;
        Ok(IssueSearchResult {
            items: page
                .items
                .into_iter()
                .map(|s| IssueSearchItem::from_summary(s, options.include_body))
                .collect(),
            page: page.page,
            limit: page.limit,
            total_count: page.total_count,
            has_more: page.has_more,
        })
    }
    pub fn search_issue_page(
        &self,
        options: &IssueSearchOptions,
    ) -> Result<IssueSummaryPage, PhasegentError> {
        options.validate()?;
        let page = PageRequest::new(options.page, options.limit).map_err(PhasegentError::config)?;
        let end = page
            .offset()
            .checked_add(page.limit())
            .ok_or_else(invalid)?;
        let term = options.effective_query().map(phrase).transpose()?;
        let budget = super::ScanBudget::start();
        let project = self.project_id(budget)?;
        let mut jql = format!("project = {project}");
        match options.state.as_str() {
            "closed" => jql.push_str(" AND statusCategory = Done"),
            "open" => jql.push_str(" AND statusCategory != Done"),
            _ => (),
        }
        if let Some(literal) = term {
            jql.push_str(&format!(" AND text ~ {literal}"));
        }
        jql.push_str(" ORDER BY key ASC");
        let mut payload = json!({"jql":jql,"maxResults":SIZE,"fields":["project","summary","description","status"]});
        let mut ids = HashSet::new();
        let mut numbers = HashSet::new();
        let mut cursors = HashSet::new();
        let mut items = Vec::new();
        for _ in 0..MAX_PAGES {
            let data = self.request_with_budget(
                Method::POST,
                "search/jql",
                Some(payload.clone()),
                200,
                budget,
            )?;
            let rows = data["issues"].as_array().ok_or_else(invalid)?;
            if rows.len() > SIZE
                || data
                    .get("warnings")
                    .is_some_and(|v| v.as_array().is_none_or(|a| !a.is_empty()))
            {
                return Err(invalid());
            }
            let next = match data.get("nextPageToken") {
                None | Some(Value::Null) => None,
                Some(Value::String(token))
                    if !token.trim().is_empty()
                        && !rows.is_empty()
                        && cursors.insert(token.clone()) =>
                {
                    Some(token)
                }
                _ => return Err(invalid()),
            };
            if data
                .get("isLast")
                .is_some_and(|v| v.as_bool() != Some(next.is_none()))
            {
                return Err(invalid());
            }
            for row in rows {
                let item = self.summary(row, self.number(row)?, project)?;
                if !ids.insert(item.id)
                    || !numbers.insert(item.number)
                    || (options.state != "all" && options.state != item.state)
                {
                    return Err(invalid());
                }
                if ids.len() > page.offset() && ids.len() <= end {
                    items.push(item);
                }
            }
            budget.remaining("Jira search")?;
            if next.is_none() || ids.len() >= end {
                return Ok(IssueSummaryPage {
                    items,
                    page: page.page(),
                    limit: page.limit(),
                    total_count: next.is_none().then_some(ids.len()),
                    has_more: next.is_some() || ids.len() > end,
                });
            }
            payload["nextPageToken"] = json!(next);
        }
        Err(PhasegentError::config(
            "Jira search exceeded 20 pages; narrow the query",
        ))
    }
}
