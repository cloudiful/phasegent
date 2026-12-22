//! The curated issue views: the issue detail, the search result, and the
//! concise write result.

use serde_json::Value;

use crate::output::context::OutputContext;
use crate::output::render::{Lines, single_line};

/// The curated `issue get` rendering.
pub(crate) fn render_detail(value: &Value, context: &OutputContext) -> String {
    let mut lines = Lines::new(context);
    lines.heading(&issue_heading(value));
    if let Some(state) = value.get("state").and_then(Value::as_str) {
        lines.field(0, "State", state);
    }
    if let Some(project) = project_label(value) {
        lines.field(0, "Project", &project);
    }
    if let Some(url) = value.get("html_url").and_then(Value::as_str) {
        lines.field(0, "URL", url);
    }
    lines.blank();
    lines.group(0, "Body");
    let body = value
        .get("body")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if body.trim().is_empty() {
        lines.text(1, "(empty)");
    } else {
        lines.text(1, body);
    }
    lines.finish()
}

/// The curated `issue search` rendering.
pub(crate) fn render_search(value: &Value, context: &OutputContext) -> String {
    let mut lines = Lines::new(context);
    let items = value.get("items").and_then(Value::as_array);
    let Some(items) = items else {
        return super::generic::render(value, context);
    };
    lines.heading(&search_summary(value, items.len()));
    if items.is_empty() {
        lines.blank();
        lines.text(0, "No issues matched the search.");
        return lines.finish();
    }
    lines.blank();
    // The state column keeps a fixed width so the rows stay readable.
    let state_width = items
        .iter()
        .filter_map(|item| item.get("state").and_then(Value::as_str))
        .map(console::measure_text_width)
        .max()
        .unwrap_or(0);
    for item in items {
        let number = item
            .get("number")
            .and_then(Value::as_u64)
            .or_else(|| item.get("id").and_then(Value::as_u64))
            .map(|number| format!("#{number}"))
            .unwrap_or_else(|| "-".to_owned());
        let state = item.get("state").and_then(Value::as_str).unwrap_or("-");
        let title = item
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or("(no title)");
        let padding = " ".repeat(state_width.saturating_sub(console::measure_text_width(state)));
        // The row is one structural line: a line break in an untrusted title
        // never starts a line of its own.
        lines.item(
            0,
            &format!("{number}  {state}{padding}  {}", single_line(title)),
        );
    }
    lines.finish()
}

/// The curated `issue create`, `issue update`, and `issue close` rendering.
/// The written body is not echoed back; the result states what changed.
pub(crate) fn render_write(value: &Value, context: &OutputContext) -> String {
    let mut lines = Lines::new(context);
    lines.heading(&issue_heading(value));
    if let Some(state) = value.get("state").and_then(Value::as_str) {
        lines.field(0, "State", state);
    }
    if let Some(project) = project_label(value) {
        lines.field(0, "Project", &project);
    }
    if let Some(url) = value.get("html_url").and_then(Value::as_str) {
        lines.field(0, "URL", url);
    }
    lines.finish()
}

pub(crate) fn render_sync(value: &Value, context: &OutputContext) -> String {
    let checked = value.get("checked").and_then(Value::as_u64);
    let issues = value.get("issues").and_then(Value::as_array);
    let (Some(checked), Some(issues)) = (checked, issues) else {
        return super::generic::render(value, context);
    };
    let count = |key: &str| value.get(key).and_then(Value::as_u64).unwrap_or(0);
    let mut lines = Lines::new(context);
    lines.heading("Issue sync");
    if let Some(mode) = value.get("mode").and_then(Value::as_str) {
        lines.field(0, "Mode", mode);
    }
    lines.field(0, "Checked", &checked.to_string());
    lines.field(0, "Not closed", &count("not_closed").to_string());
    lines.field(0, "Not found", &count("not_found").to_string());
    lines.field(0, "Cleaned directories", &count("cleaned").to_string());
    lines.field(0, "Unique kept directories", &count("kept").to_string());
    lines.field(0, "Closed issues", &issues.len().to_string());
    let issue_warnings: Vec<&str> = issues
        .iter()
        .flat_map(|issue| {
            issue
                .get("warnings")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
        })
        .filter_map(|warning| warning.as_str())
        .collect();
    if !issue_warnings.is_empty() {
        lines.field(0, "Issue warnings", &issue_warnings.len().to_string());
        for warning in issue_warnings.iter().take(3) {
            lines.item(0, &single_line(warning));
        }
        if issue_warnings.len() > 3 {
            lines.item(
                0,
                &format!("{} more issue warnings not shown", issue_warnings.len() - 3),
            );
        }
    }
    if let Some(repos) = value.get("skipped_repos").and_then(Value::as_array)
        && !repos.is_empty()
    {
        lines.field(0, "Skipped repositories", &repos.len().to_string());
        for repo in repos.iter().take(3) {
            let identity = repo
                .get("repo_identity")
                .and_then(Value::as_str)
                .unwrap_or("-");
            let reason = repo.get("reason").and_then(Value::as_str).unwrap_or("-");
            lines.item(0, &format!("{identity}: {reason}"));
        }
        if repos.len() > 3 {
            lines.item(
                0,
                &format!("{} more skipped repositories not shown", repos.len() - 3),
            );
        }
    }
    if let Some(skipped) = value.get("skipped_associations").and_then(Value::as_array)
        && !skipped.is_empty()
    {
        lines.field(0, "Skipped associations", &skipped.len().to_string());
        let mut groups: std::collections::BTreeMap<String, Vec<&Value>> =
            std::collections::BTreeMap::new();
        for entry in skipped {
            let reason = entry
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or("-")
                .to_owned();
            groups.entry(reason).or_default().push(entry);
        }
        let mut ordered: Vec<(String, Vec<&Value>)> = groups.into_iter().collect();
        ordered.sort_by(|left, right| {
            right
                .1
                .len()
                .cmp(&left.1.len())
                .then_with(|| left.0.cmp(&right.0))
        });
        let short_label = |reason: &str| -> String {
            let lowered = reason.to_ascii_lowercase();
            if lowered.contains("unscoped legacy") {
                return "unscoped legacy associations".to_owned();
            }
            if lowered.contains("redirect") {
                if let Some(pos) = lowered.find("http ") {
                    let status: String = lowered[pos + 5..]
                        .chars()
                        .take_while(|c| c.is_ascii_digit())
                        .collect();
                    if !status.is_empty() {
                        return format!("repository redirect (HTTP {status})");
                    }
                }
                return "repository redirect".to_owned();
            }
            if lowered.contains("http 404")
                && (lowered.contains("repository get") || lowered.contains("project get"))
            {
                let operation = reason
                    .split(" returned")
                    .next()
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .unwrap_or("repository get");
                return format!("{operation} not found (HTTP 404)");
            }
            if lowered.contains("credential") || lowered.contains("not configured") {
                return "missing provider credentials".to_owned();
            }
            if lowered.contains("could not resolve") {
                return "unresolved provider scope".to_owned();
            }
            if lowered.contains("conflicting recorded provider scopes") {
                return "conflicting recorded provider scopes".to_owned();
            }
            if lowered.contains("incompatible")
                || lowered.contains("does not match")
                || lowered.contains("not attest")
            {
                return "incompatible recorded provider scope".to_owned();
            }
            let flat = single_line(reason);
            if flat.chars().count() > 64 {
                format!("{}…", flat.chars().take(63).collect::<String>())
            } else {
                flat
            }
        };
        let is_actionable = |reason: &str| {
            let lowered = reason.to_ascii_lowercase();
            !lowered.contains("unscoped legacy")
                && (lowered.contains("redirect")
                    || lowered.contains("http 404")
                    || lowered.contains("credential")
                    || lowered.contains("not configured")
                    || lowered.contains("could not resolve")
                    || lowered.contains("origin")
                    || lowered.contains("does not match")
                    || lowered.contains("incompatible")
                    || lowered.contains("not attest")
                    || lowered.contains("conflicting"))
        };
        for (reason, entries) in ordered.iter().take(3) {
            let label = short_label(reason);
            let mut line = if entries.len() > 1 {
                format!("{label} (x{})", entries.len())
            } else {
                label
            };
            if is_actionable(reason)
                && let Some(entry) = entries.first()
            {
                let repo = entry
                    .get("repo_identity")
                    .and_then(Value::as_str)
                    .unwrap_or("-");
                let provider = entry.get("provider").and_then(Value::as_str).unwrap_or("-");
                match entry.get("issue").and_then(Value::as_u64) {
                    Some(issue) => {
                        line.push_str(&format!(
                            " — {} {provider} issue {issue}",
                            single_line(repo)
                        ));
                    }
                    None => {
                        line.push_str(&format!(" — {} {provider}", single_line(repo)));
                    }
                }
            }
            lines.item(0, &line);
        }
        if ordered.len() > 3 {
            lines.item(
                0,
                &format!(
                    "{} more skipped-association reasons not shown",
                    ordered.len() - 3
                ),
            );
        }
    }
    lines.blank();
    lines.text(
        0,
        "Run with --output json for the full report or --verbose for the full text report.",
    );
    lines.finish()
}

/// The heading of one issue: its number and its single-line title. The
/// heading itself keeps untrusted content on one line, so a title can never
/// imitate a field line.
fn issue_heading(value: &Value) -> String {
    let number = value
        .get("number")
        .and_then(Value::as_u64)
        .or_else(|| value.get("id").and_then(Value::as_u64));
    let title = value
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("(no title)");
    match number {
        Some(number) => format!("#{number} {title}"),
        None => title.to_owned(),
    }
}

/// The readable owning project of one issue.
fn project_label(value: &Value) -> Option<String> {
    let project = value.get("project")?;
    let name = project.get("name").and_then(Value::as_str)?;
    let identifier = project.get("identifier").and_then(Value::as_str);
    match identifier {
        Some(identifier) if identifier != name => Some(format!("{name} ({identifier})")),
        _ => Some(name.to_owned()),
    }
}

/// The summary line of a search result.
fn search_summary(value: &Value, shown: usize) -> String {
    let total = value
        .get("total_count")
        .and_then(Value::as_u64)
        .unwrap_or(shown as u64);
    let page = value.get("page").and_then(Value::as_u64).unwrap_or(1);
    let limit = value.get("limit").and_then(Value::as_u64).unwrap_or(0);
    let noun = if total == 1 { "result" } else { "results" };
    let mut summary = format!("{total} {noun} (page {page}, limit {limit})");
    if value
        .get("has_more")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        summary.push_str(", more available");
    }
    if let Some(source) = value.get("data_source").and_then(Value::as_str) {
        summary.push_str(&format!(", source {source}"));
    }
    if value.get("stale").and_then(Value::as_bool).unwrap_or(false) {
        summary.push_str(", stale");
    }
    summary
}
