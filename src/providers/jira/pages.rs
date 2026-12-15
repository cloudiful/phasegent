use super::{JiraProvider, PhasegentError, Value, invalid};
use crate::pagination::PageRequest;

pub(super) const SIZE: usize = 50;
pub(super) const MAX_PAGES: usize = 20;

impl JiraProvider {
    pub(super) fn offsets(
        &self,
        path: &str,
        field: &str,
        request: Option<PageRequest>,
        mut visit: impl FnMut(&Value) -> Result<(), PhasegentError>,
    ) -> Result<usize, PhasegentError> {
        let mut start = request.map_or(0, PageRequest::offset);
        let end = request.map_or(usize::MAX, |p| start.saturating_add(p.limit()));
        let mut total = None;
        for _ in 0..MAX_PAGES {
            let limit = SIZE.min(end - start);
            let page = self.get(&format!("{path}?startAt={start}&maxResults={limit}"))?;
            let count = page["total"]
                .as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .ok_or_else(invalid)?;
            let max = page["maxResults"].as_u64().ok_or_else(invalid)?;
            if page["startAt"].as_u64() != Some(start as u64)
                || max == 0
                || total.replace(count).is_some_and(|n| n != count)
            {
                return Err(invalid());
            }
            let mut rows = page.get(field);
            if field == "fields"
                && let Some(results) = page.get("results")
            {
                if rows.is_some_and(|r| r != results) {
                    return Err(invalid());
                }
                rows = Some(results);
            }
            let rows = rows.and_then(Value::as_array).ok_or_else(invalid)?;
            if rows.len() > limit
                || rows.len() as u64 > max
                || rows.len() > count.saturating_sub(start)
                || (rows.is_empty() && start < count)
            {
                return Err(invalid());
            }
            for row in rows {
                visit(row)?;
            }
            start += rows.len();
            if start >= count || start == end {
                return Ok(count);
            }
        }
        Err(PhasegentError::pagination(
            "Jira scan",
            "Jira scan exceeded 20 pages",
        ))
    }
}
