use super::{GithubProvider, invalid, positive};
use crate::pagination::PageRequest;
use crate::providers::api::PhasegentError;
use reqwest::header::{HeaderMap, LINK};
use serde_json::Value;
use std::collections::HashSet;

const MAX_PAGES: usize = 100;

impl GithubProvider {
    pub(super) fn row_page(
        &self,
        op: &str,
        url: &str,
        params: &[(&str, &str)],
        page: PageRequest,
    ) -> Result<(Vec<Value>, bool), PhasegentError> {
        let request = self
            .client
            .get(url)
            .query(params)
            .query(&[("per_page", page.limit()), ("page", page.page())]);
        let (response, headers) = self.scan_get(request, op)?;
        let Value::Array(rows) = response else {
            return Err(invalid(op));
        };
        let more = has_next(&headers, url, page, rows.is_empty(), op)?;
        if rows.len() > page.limit() || (rows.is_empty() && more) {
            return Err(invalid(op));
        }
        Ok((rows, more))
    }

    pub(super) fn walk_rows(
        &self,
        op: &str,
        url: &str,
        params: &[(&str, &str)],
        mut visit: impl FnMut(&Value) -> Result<bool, PhasegentError>,
    ) -> Result<(), PhasegentError> {
        let mut ids = HashSet::new();
        for page in 1..=MAX_PAGES {
            let request = PageRequest::new(page, 100).map_err(PhasegentError::config)?;
            let (rows, more) = self.row_page(op, url, params, request)?;
            if rows.is_empty() && page > 1 {
                return Err(invalid(op));
            }
            let mut done = false;
            for row in &rows {
                if !ids.insert(positive(row, "id", op)?) {
                    return Err(PhasegentError::pagination(op, "repeated GitHub row"));
                }
                done |= visit(row)?;
            }
            self.remaining(op)?;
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

fn has_next(
    headers: &HeaderMap,
    endpoint: &str,
    page: PageRequest,
    empty: bool,
    op: &str,
) -> Result<bool, PhasegentError> {
    let bad = || PhasegentError::pagination(op, "invalid GitHub pagination link");
    let mut relations = HashSet::new();
    let mut last = None;
    for value in headers.get_all(LINK) {
        for link in value.to_str().map_err(|_| bad())?.split(',') {
            let (target, relation) = link.trim().split_once(';').ok_or_else(bad)?;
            let target = target
                .strip_prefix('<')
                .and_then(|s| s.strip_suffix('>'))
                .ok_or_else(bad)?;
            let url = url::Url::parse(target).map_err(|_| bad())?;
            let path = url.path();
            let canonical = path
                .strip_prefix("/repositories/")
                .and_then(|s| s.split_once('/'))
                .is_some_and(|(id, suffix)| {
                    id.parse::<u64>().is_ok_and(|n| n > 0)
                        && (suffix == "issues" || suffix.starts_with("issues/"))
                        && endpoint.ends_with(&format!("/{suffix}"))
                });
            if url.origin().ascii_serialization() != super::API
                || url.fragment().is_some()
                || !url.username().is_empty()
                || url.password().is_some()
                || !(canonical || format!("{}{path}", super::API).eq_ignore_ascii_case(endpoint))
            {
                return Err(bad());
            }
            let mut pages = url.query_pairs().filter(|(k, _)| k == "page");
            let n = pages
                .next()
                .and_then(|(_, v)| v.parse::<usize>().ok())
                .filter(|n| *n > 0)
                .ok_or_else(bad)?;
            let mut limits = url.query_pairs().filter(|(k, _)| k == "per_page");
            let rel = relation.trim();
            if pages.next().is_some()
                || limits
                    .next()
                    .is_none_or(|(_, v)| v.parse::<usize>().ok() != Some(page.limit()))
                || limits.next().is_some()
                || !relations.insert(rel)
            {
                return Err(bad());
            }
            match rel {
                "rel=\"next\"" if page.page().checked_add(1) == Some(n) => (),
                "rel=\"first\"" if n == 1 => (),
                "rel=\"prev\"" if n == page.page() - 1 => (),
                "rel=\"last\"" => last = Some(n),
                _ => return Err(bad()),
            }
        }
    }
    let next = relations.contains("rel=\"next\"");
    if last.is_some_and(|n| (n > page.page()) != next || (!empty && n < page.page())) {
        return Err(bad());
    }
    Ok(next)
}
