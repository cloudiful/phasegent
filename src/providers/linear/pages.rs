use super::{PhasegentError, invalid};
use serde_json::Value;
use std::collections::HashSet;

#[derive(Default)]
pub(super) struct Pages {
    cursors: HashSet<String>,
    ids: HashSet<String>,
    pub after: Option<String>,
    count: usize,
}

impl Pages {
    pub fn nodes<'a>(
        &mut self,
        connection: &'a Value,
        first: usize,
    ) -> Result<&'a [Value], PhasegentError> {
        let nodes = connection["nodes"].as_array().ok_or_else(invalid)?;
        let info = &connection["pageInfo"];
        if nodes.len() > first || (self.after.is_some() && nodes.is_empty()) {
            return Err(invalid());
        }
        self.count += 1;
        self.after = if info["hasNextPage"].as_bool().ok_or_else(invalid)? {
            let cursor = info["endCursor"]
                .as_str()
                .filter(|v| !v.trim().is_empty())
                .ok_or_else(invalid)?;
            if nodes.is_empty() || !self.cursors.insert(cursor.into()) {
                return Err(invalid());
            }
            Some(cursor.into())
        } else {
            None
        };
        for node in nodes {
            let id = node["id"].as_str().ok_or_else(invalid)?;
            if !self.ids.insert(id.into()) {
                return Err(invalid());
            }
        }
        Ok(nodes)
    }
    pub fn advance(&self) -> Result<bool, PhasegentError> {
        if self.after.is_some() && self.count >= 20 {
            return Err(PhasegentError::pagination(
                "Linear pagination",
                "Linear cursor limit exceeded (20 requests); narrow the result set",
            ));
        }
        Ok(self.after.is_some())
    }
}
