use super::{GithubProvider, invalid, positive, send};
use crate::providers::api::PhasegentError;
use reqwest::header::{HeaderMap, LINK};
use serde_json::Value;
use std::collections::HashSet;

const MAX_PAGES: usize = 100;

impl GithubProvider {
    pub(super) fn walk_rows(
        &self,
        op: &str,
        url: &str,
        params: &[(&str, &str)],
        mut visit: impl FnMut(&Value) -> Result<bool, PhasegentError>,
    ) -> Result<(), PhasegentError> {
        let mut ids = HashSet::new();
        for page in 1..=MAX_PAGES {
            let request = self
                .client
                .get(url)
                .query(params)
                .query(&[("per_page", 100), ("page", page)]);
            let (response, headers) = send(request, op, 200)?;
            let rows = response.as_array().ok_or_else(|| invalid(op))?;
            let more = has_next(&headers, page, op)?;
            if rows.len() > 100 || (rows.is_empty() && (page > 1 || more)) {
                return Err(invalid(op));
            }
            let mut done = false;
            for row in rows {
                if !ids.insert(positive(row, "id", op)?) {
                    return Err(PhasegentError::pagination(op, "repeated GitHub row"));
                }
                done |= visit(row)?;
            }
            if done || !more {
                return Ok(());
            }
        }
        Err(PhasegentError::pagination(
            op,
            "GitHub scan exceeded 100 pages",
        ))
    }
}

fn has_next(headers: &HeaderMap, page: usize, op: &str) -> Result<bool, PhasegentError> {
    let bad = || PhasegentError::pagination(op, "invalid GitHub pagination link");
    let mut next = false;
    for value in headers.get_all(LINK) {
        for link in value.to_str().map_err(|_| bad())?.split(',') {
            let (target, relation) = link.trim().split_once(';').ok_or_else(bad)?;
            let target = target
                .strip_prefix('<')
                .and_then(|s| s.strip_suffix('>'))
                .ok_or_else(bad)?;
            match relation.trim() {
                "rel=\"next\"" => {
                    let url = url::Url::parse(target).map_err(|_| bad())?;
                    let mut pages = url.query_pairs().filter(|(k, _)| k == "page");
                    if next
                        || pages.next().and_then(|(_, v)| v.parse::<usize>().ok()) != Some(page + 1)
                        || pages.next().is_some()
                    {
                        return Err(bad());
                    }
                    next = true;
                }
                "rel=\"first\"" | "rel=\"last\"" | "rel=\"prev\"" => {}
                _ => return Err(bad()),
            }
        }
    }
    Ok(next)
}
