use super::{LinearProvider, PhasegentError, invalid, pages::Pages};
use crate::pagination::PageRequest;
use crate::providers::api::{
    IssueSearchItem, IssueSearchOptions, IssueSearchResult, IssueSummaryPage,
};
use serde_json::json;
use std::collections::HashSet;

const LIST: &str = r#"query PhasegentList($after:String,$first:Int!,$filter:IssueFilter!) {
 issues(first:$first, after:$after, filter:$filter) {
  nodes { id number title description url team { id } state { type } }
  pageInfo { hasNextPage endCursor }
 }
}"#;
const SEARCH: &str = r#"query PhasegentSearch($after:String,$first:Int!,$filter:IssueFilter!,$team:String!,$term:String!) {
 searchIssues(first:$first, after:$after, filter:$filter, teamId:$team, term:$term) {
  nodes { id number title description url team { id } state { type } }
  pageInfo { hasNextPage endCursor }
 }
}"#;

impl LinearProvider {
    pub fn search_issues(
        &self,
        options: &IssueSearchOptions,
    ) -> Result<IssueSearchResult, PhasegentError> {
        let page = self.search_issue_page(options)?;
        Ok(IssueSearchResult {
            items: page
                .items
                .into_iter()
                .map(|item| IssueSearchItem::from_summary(item, options.include_body))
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
        let request =
            PageRequest::new(options.page, options.limit).map_err(PhasegentError::config)?;
        let mut filter = json!({"team":{"id":{"eq":self.team_id()}}});
        match options.state.as_str() {
            "open" => {
                filter["state"] = json!({"type":{"in":["triage","backlog","unstarted","started"]}})
            }
            "closed" => filter["state"] = json!({"type":{"in":["completed","canceled"]}}),
            _ => {}
        }
        let mut variables = json!({"filter":filter});
        let (query, field) = if let Some(term) = options.effective_query() {
            if term.chars().count() > 1024 {
                return Err(PhasegentError::config(
                    "Linear query exceeds 1024 characters",
                ));
            }
            variables["term"] = json!(term);
            variables["team"] = json!(self.team_id());
            (SEARCH, "searchIssues")
        } else {
            (LIST, "issues")
        };
        let mut items = Vec::new();
        let mut numbers = HashSet::new();
        let mut pages = Pages::default();
        let end = request.offset().saturating_add(request.limit());
        let budget = super::ScanBudget::start();
        loop {
            let first = (end - numbers.len()).min(50);
            variables["first"] = json!(first);
            variables["after"] = json!(pages.after);
            let data = self.query_with_budget(query, variables.clone(), budget)?;
            for node in pages.nodes(&data[field], first)? {
                let item = self.decode_issue(node)?.summary;
                if !numbers.insert(item.number)
                    || (options.state != "all" && item.state != options.state)
                {
                    return Err(invalid());
                }
                if numbers.len() > request.offset() && numbers.len() <= end {
                    items.push(item);
                }
            }
            budget.remaining("Linear search")?;
            if numbers.len() >= end || !pages.advance()? {
                break;
            }
        }
        Ok(IssueSummaryPage {
            items,
            page: request.page(),
            limit: request.limit(),
            total_count: pages.after.is_none().then_some(numbers.len()),
            has_more: pages.after.is_some() || numbers.len() > end,
        })
    }
}
