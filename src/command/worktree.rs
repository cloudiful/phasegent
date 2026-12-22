//! Parser for the `worktree` command group.
//!
//! Phase 2 of issue #239 (worktree-seamless) exposes the Rust core to the
//! CLI. The parser follows the existing `command/<name>.rs` pattern used
//! by `comment`, `timer`, `notify`, and others:
//!
//! * `args.first()` is the subcommand name (`acquire` / `status` /
//!   `list` / `probe` / `prune`); a
//!   missing or `--help` first token returns
//!   `Command::Help(HelpTopic::Worktree)`, and a trailing `--help`
//!   returns `Command::Help(HelpTopic::WorktreeCommand(name))`.
//! * Each subcommand uses the standard `validate_options` /
//!   `optional_option` / `required_nonempty_option` / `has_flag`
//!   helpers so the leading-dash escape hatch (`--option=VALUE`) works
//!   for values that begin with `-`.
//! * No provider / network is touched here; the role gate lives in
//!   `cli::worktree::execute_worktree`.

use super::parse_helpers::{
    has_flag, optional_nonempty_option, optional_option, page_request, required_nonempty_option,
    split_inline, validate_options,
};
use super::{Command, HelpTopic, PruneSelection, RetireLegacySelection, WorktreeCommand};

pub(crate) fn parse_worktree(args: &[String]) -> Result<Command, String> {
    let name = args.first().map(String::as_str);
    if name.is_none() || matches!(name, Some("--help" | "-h")) {
        return Ok(Command::Help(HelpTopic::Worktree));
    }
    if args
        .iter()
        .skip(1)
        .any(|value| value == "--help" || value == "-h")
    {
        return Ok(Command::Help(HelpTopic::WorktreeCommand(
            name.unwrap().to_owned(),
        )));
    }
    match name.unwrap() {
        "handoff" => parse_handoff(&args[1..]),
        "acquire" => parse_acquire(args),
        "status" => parse_status(args),
        "list" => parse_list(args),
        "probe" => parse_probe(args),
        "prune" => parse_prune(args),
        "detach-legacy" => parse_detach_legacy(args),
        "relocate" => parse_relocate(args),
        value => Err(format!("unknown worktree command '{value}'")),
    }
}

fn parse_handoff(args: &[String]) -> Result<Command, String> {
    let invalid = "invalid worktree handoff options";
    let mut values = std::collections::BTreeMap::new();
    for pair in args.chunks(2) {
        let [key, value] = pair else {
            return Err(invalid.into());
        };
        if !matches!(
            key.as_str(),
            "--host" | "--issue" | "--base" | "--session" | "--format"
        ) || values.insert(key.as_str(), value.as_str()).is_some()
        {
            return Err(invalid.into());
        }
    }
    let number = *values.get("--issue").ok_or(invalid)?;
    let issue = number.parse::<u64>().map_err(|_| invalid)?;
    let base = *values.get("--base").ok_or(invalid)?;
    let session = *values.get("--session").ok_or(invalid)?;
    if values.get("--host") != Some(&"claude")
        || values.get("--format").is_some_and(|v| *v != "json")
        || !(1..=9_007_199_254_740_991).contains(&issue)
        || issue.to_string() != number
        || !matches!(base.len(), 40 | 64)
        || !base
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        || !(1..=64).contains(&session.len())
        || !session
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return Err(invalid.into());
    }
    Ok(Command::Worktree(WorktreeCommand::Handoff {
        issue,
        base: base.into(),
        session: session.into(),
    }))
}

fn parse_acquire(args: &[String]) -> Result<Command, String> {
    validate_options(
        args,
        0,
        &["--issue", "--session", "--base", "--format"],
        &["--isolate", "--reuse", "--no-sync"],
        "worktree acquire",
    )?;
    let issue_raw = required_nonempty_option(args, "--issue", "worktree acquire")?;
    let issue: u64 = issue_raw
        .parse()
        .map_err(|_| "worktree acquire --issue must be a positive integer".to_owned())?;
    if issue == 0 {
        return Err("worktree acquire --issue must be greater than zero".to_owned());
    }
    let session = match optional_option(args, "--session") {
        Some(raw) => Some(validate_session_id(&raw, "worktree acquire")?),
        None => None,
    };
    let base = optional_nonempty_option(args, "--base", "worktree acquire")?;
    let format = optional_option(args, "--format")
        .map(|value| value.trim().to_ascii_lowercase())
        .unwrap_or_else(|| "json".to_owned());
    if format != "json" {
        return Err("worktree acquire --format must be 'json'".to_owned());
    }
    let isolate = has_flag(args, "--isolate");
    // `--reuse` states the default reuse preference explicitly (issue
    // 651 P3): it is accepted and otherwise a no-op, because the
    // default table never bypasses an occupied checkout path. Stating
    // both preferences at once is contradictory, so it fails fast here
    // instead of reaching the decision table.
    if isolate && has_flag(args, "--reuse") {
        return Err(
            "worktree acquire --reuse and --isolate are mutually exclusive; pass one or neither"
                .to_owned(),
        );
    }
    Ok(Command::Worktree(WorktreeCommand::Acquire {
        issue,
        session,
        base,
        format,
        isolate,
        no_sync: has_flag(args, "--no-sync"),
    }))
}

fn parse_status(args: &[String]) -> Result<Command, String> {
    validate_options(
        args,
        0,
        &["--issue", "--page", "--limit"],
        &[],
        "worktree status",
    )?;
    let issue_raw = required_nonempty_option(args, "--issue", "worktree status")?;
    let issue: u64 = issue_raw
        .parse()
        .map_err(|_| "worktree status --issue must be a positive integer".to_owned())?;
    if issue == 0 {
        return Err("worktree status --issue must be greater than zero".to_owned());
    }
    Ok(Command::Worktree(WorktreeCommand::Status {
        issue,
        page: Some(page_request(args, "worktree status")?),
    }))
}

fn parse_list(args: &[String]) -> Result<Command, String> {
    validate_options(
        args,
        0,
        &["--repo", "--page", "--limit"],
        &["--no-sync"],
        "worktree list",
    )?;
    let repo = optional_option(args, "--repo")
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty());
    Ok(Command::Worktree(WorktreeCommand::List {
        repo,
        no_sync: has_flag(args, "--no-sync"),
        page: Some(page_request(args, "worktree list")?),
    }))
}

fn parse_probe(args: &[String]) -> Result<Command, String> {
    validate_options(
        args,
        0,
        &["--path", "--issue", "--session"],
        &[],
        "worktree probe",
    )?;
    let path = optional_nonempty_option(args, "--path", "worktree probe")?;
    let issue = match optional_option(args, "--issue") {
        Some(raw) => {
            let parsed: u64 = raw
                .parse()
                .map_err(|_| "worktree probe --issue must be a positive integer".to_owned())?;
            if parsed == 0 {
                return Err("worktree probe --issue must be greater than zero".to_owned());
            }
            Some(parsed)
        }
        None => None,
    };
    let session = match optional_option(args, "--session") {
        Some(raw) => Some(validate_session_id(&raw, "worktree probe")?),
        None => None,
    };
    if path.is_some() && issue.is_some() {
        return Err("worktree probe --path and --issue are mutually exclusive".to_owned());
    }
    if session.is_some() && issue.is_none() {
        return Err("worktree probe --session requires --issue".to_owned());
    }
    Ok(Command::Worktree(WorktreeCommand::Probe {
        path,
        issue,
        session,
    }))
}

fn parse_detach_legacy(args: &[String]) -> Result<Command, String> {
    validate_options(
        args,
        0,
        &["--directory-id", "--issues"],
        &["--apply"],
        "worktree detach-legacy",
    )?;
    let apply = has_flag(args, "--apply");
    let directory_id = optional_nonempty_option(args, "--directory-id", "worktree detach-legacy")?;
    let issues_raw = optional_nonempty_option(args, "--issues", "worktree detach-legacy")?;
    if !apply {
        if directory_id.is_some() || issues_raw.is_some() {
            return Err(
                "worktree detach-legacy --directory-id and --issues require --apply".to_owned(),
            );
        }
        return Ok(Command::Worktree(WorktreeCommand::DetachLegacy {
            apply: false,
            directory_id: None,
            issues: Vec::new(),
        }));
    }
    let directory_id = directory_id
        .ok_or_else(|| "worktree detach-legacy --apply requires --directory-id".to_owned())?;
    let issues_raw =
        issues_raw.ok_or_else(|| "worktree detach-legacy --apply requires --issues".to_owned())?;
    let mut issues = Vec::new();
    for raw in issues_raw.split(',') {
        let text = raw.trim();
        if text.is_empty() {
            return Err(
                "worktree detach-legacy --issues must be a non-empty comma-separated list of issue numbers"
                    .to_owned(),
            );
        }
        let issue: u64 = text.parse().map_err(|_| {
            "worktree detach-legacy --issues must be a comma-separated list of positive integers"
                .to_owned()
        })?;
        if issue == 0 || issue > i64::MAX as u64 {
            return Err(
                "worktree detach-legacy --issues must contain positive issue numbers within range"
                    .to_owned(),
            );
        }
        if issues.contains(&issue) {
            return Err(
                "worktree detach-legacy --issues must contain unique issue numbers".to_owned(),
            );
        }
        issues.push(issue);
    }
    if issues.is_empty() {
        return Err("worktree detach-legacy --issues must not be empty".to_owned());
    }
    Ok(Command::Worktree(WorktreeCommand::DetachLegacy {
        apply: true,
        directory_id: Some(directory_id),
        issues,
    }))
}

fn parse_relocate(args: &[String]) -> Result<Command, String> {
    validate_options(
        args,
        0,
        &[
            "--from",
            "--directory-id",
            "--forgejo-from",
            "--forgejo-repo-id",
        ],
        &["--apply"],
        "worktree relocate",
    )?;
    let from_values = repeated_option_values(args, "--from");
    let forgejo_from_values = repeated_option_values(args, "--forgejo-from");
    let repo_id_values = repeated_option_values(args, "--forgejo-repo-id");
    let has_forgejo = !forgejo_from_values.is_empty() || !repo_id_values.is_empty();
    if !from_values.is_empty() && has_forgejo {
        return Err(
            "worktree relocate --from and --forgejo-from/--forgejo-repo-id are mutually exclusive"
                .to_owned(),
        );
    }
    let (from, forgejo_from, forgejo_repo_id) = if !from_values.is_empty() {
        if from_values.len() != 1 {
            return Err("worktree relocate requires exactly one --from".to_owned());
        }
        let from = from_values[0].clone();
        if from.trim().is_empty() {
            return Err("worktree relocate --from must not be empty".to_owned());
        }
        (Some(from), None, None)
    } else if has_forgejo {
        if forgejo_from_values.len() != 1 {
            return Err("worktree relocate requires exactly one --forgejo-from".to_owned());
        }
        if repo_id_values.len() != 1 {
            return Err("worktree relocate requires exactly one --forgejo-repo-id".to_owned());
        }
        let forgejo_from = forgejo_from_values[0].clone();
        if forgejo_from.trim().is_empty()
            || crate::providers::forgejo::validate_repository(&forgejo_from).is_err()
        {
            return Err(
                "worktree relocate --forgejo-from must be OWNER/OLD using letters, digits, '-', '_', or '.'"
                    .to_owned(),
            );
        }
        let raw_id = &repo_id_values[0];
        if raw_id.is_empty()
            || raw_id.starts_with('0')
            || !raw_id.bytes().all(|byte| byte.is_ascii_digit())
        {
            return Err(
                "worktree relocate --forgejo-repo-id must be a positive integer ID".to_owned(),
            );
        }
        let repo_id: u64 = raw_id.parse().map_err(|_| {
            "worktree relocate --forgejo-repo-id must be a positive integer ID".to_owned()
        })?;
        if repo_id == 0 {
            return Err(
                "worktree relocate --forgejo-repo-id must be a positive integer ID".to_owned(),
            );
        }
        (None, Some(forgejo_from), Some(repo_id))
    } else {
        return Err(
            "worktree relocate requires --from or --forgejo-from with --forgejo-repo-id".to_owned(),
        );
    };
    let raw_ids = repeated_option_values(args, "--directory-id");
    let apply = has_flag(args, "--apply");
    if !apply && !raw_ids.is_empty() {
        return Err("worktree relocate --directory-id requires --apply".to_owned());
    }
    if apply && raw_ids.is_empty() {
        return Err("worktree relocate --apply requires at least one --directory-id".to_owned());
    }
    let mut directory_ids = Vec::with_capacity(raw_ids.len());
    for raw in raw_ids {
        let id = raw.trim();
        if id.is_empty() {
            return Err("worktree relocate --directory-id must not be empty".to_owned());
        }
        if id.chars().any(char::is_whitespace) {
            return Err("worktree relocate --directory-id must not contain whitespace".to_owned());
        }
        if directory_ids.iter().any(|known| known == id) {
            return Err(format!(
                "worktree relocate --directory-id must contain unique IDs; duplicate '{id}'"
            ));
        }
        directory_ids.push(id.to_owned());
    }
    Ok(Command::Worktree(WorktreeCommand::Relocate {
        from,
        forgejo_from,
        forgejo_repo_id,
        apply,
        directory_ids,
    }))
}

fn parse_prune(args: &[String]) -> Result<Command, String> {
    validate_options(
        args,
        0,
        &["--repo", "--format", "--directory-id", "--retire-legacy"],
        &[
            "--remove",
            "--no-sync",
            "--dryrun",
            "--dry-run",
            "--json",
            "--verbose",
            "--absent-only",
        ],
        "worktree prune",
    )?;
    let repo = optional_option(args, "--repo")
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty());
    let directory_ids = repeated_option_values(args, "--directory-id");
    let retire_raw = repeated_option_values(args, "--retire-legacy");
    let absent_only = has_flag(args, "--absent-only");
    if absent_only && repo.is_some() {
        return Err("worktree prune --absent-only and --repo are mutually exclusive".to_owned());
    }
    if absent_only && (!directory_ids.is_empty() || !retire_raw.is_empty()) {
        return Err(
            "worktree prune --absent-only and --directory-id/--retire-legacy are mutually exclusive"
                .to_owned(),
        );
    }
    if repo.is_none() && (!directory_ids.is_empty() || !retire_raw.is_empty()) {
        return Err(
            "worktree prune --directory-id and --retire-legacy require an explicit --repo"
                .to_owned(),
        );
    }
    if !directory_ids.is_empty() && !retire_raw.is_empty() {
        return Err("worktree prune --directory-id and --retire-legacy cannot be mixed".to_owned());
    }
    let selection = if !directory_ids.is_empty() {
        let mut ids: Vec<String> = Vec::with_capacity(directory_ids.len());
        for raw in directory_ids {
            let id = raw.trim();
            if id.is_empty() {
                return Err("worktree prune --directory-id must not be empty".to_owned());
            }
            if id.chars().any(char::is_whitespace) {
                return Err("worktree prune --directory-id must not contain whitespace".to_owned());
            }
            if ids.iter().any(|known| known == id) {
                return Err(format!(
                    "worktree prune --directory-id must contain unique IDs; duplicate '{id}'"
                ));
            }
            ids.push(id.to_owned());
        }
        PruneSelection::Directories(ids)
    } else if !retire_raw.is_empty() {
        let mut entries: Vec<RetireLegacySelection> = Vec::with_capacity(retire_raw.len());
        for raw in retire_raw {
            let entry = parse_retire_legacy(&raw)?;
            if entries
                .iter()
                .any(|known| known.directory_id == entry.directory_id)
            {
                return Err(format!(
                    "worktree prune --retire-legacy must contain unique directory IDs; duplicate '{}'",
                    entry.directory_id
                ));
            }
            entries.push(entry);
        }
        PruneSelection::RetireLegacy(entries)
    } else if absent_only {
        PruneSelection::AbsentOnly
    } else {
        PruneSelection::All
    };
    // Accepted compatibility no-op: removal is the default now, so `--remove`
    // is recorded but never changes the outcome. `--dryrun`/`--dry-run` is the
    // explicit preview and wins when the two are combined.
    let remove = has_flag(args, "--remove");
    let dry_run = has_flag(args, "--dryrun") || has_flag(args, "--dry-run");
    let json_flag = has_flag(args, "--json");
    let explicit_format =
        optional_option(args, "--format").map(|value| value.trim().to_ascii_lowercase());
    // The legacy format selection. The stored default is `"text"`, but the
    // effective output format follows the global `--output` selection unless a
    // legacy format was requested explicitly; the parser records which case
    // applies.
    let format = match (explicit_format, json_flag) {
        (Some(value), _) if value != "text" && value != "json" => {
            return Err("worktree prune --format must be 'text' or 'json'".to_owned());
        }
        (Some(value), true) if value != "json" => {
            return Err(
                "worktree prune --json and --format text are mutually exclusive".to_owned(),
            );
        }
        (Some(value), _) => value,
        (None, true) => "json".to_owned(),
        (None, false) => "text".to_owned(),
    };
    Ok(Command::Worktree(WorktreeCommand::Prune {
        repo,
        remove,
        dry_run,
        selection,
        format,
        verbose: has_flag(args, "--verbose"),
        no_sync: has_flag(args, "--no-sync"),
    }))
}

fn repeated_option_values(args: &[String], option: &str) -> Vec<String> {
    let mut values = Vec::new();
    for (index, argument) in args.iter().enumerate() {
        if let Some(value) = split_inline(argument, option) {
            values.push(value);
        } else if argument == option
            && let Some(value) = args.get(index + 1)
        {
            values.push(value.clone());
        }
    }
    values
}

fn parse_retire_legacy(raw: &str) -> Result<RetireLegacySelection, String> {
    let (id, issues_raw) = raw.split_once(':').ok_or_else(|| {
        "worktree prune --retire-legacy requires ID:comma-separated-positive-numbers".to_owned()
    })?;
    let directory_id = id.trim();
    if directory_id.is_empty() {
        return Err("worktree prune --retire-legacy requires a non-empty directory ID".to_owned());
    }
    if directory_id.chars().any(char::is_whitespace) {
        return Err(
            "worktree prune --retire-legacy directory ID must not contain whitespace".to_owned(),
        );
    }
    if issues_raw.trim().is_empty() {
        return Err(
            "worktree prune --retire-legacy requires a non-empty issue list after ':'".to_owned(),
        );
    }
    let mut issues = Vec::new();
    for item in issues_raw.split(',') {
        let text = item.trim();
        if text.is_empty() {
            return Err(
                "worktree prune --retire-legacy issues must be comma-separated positive integers"
                    .to_owned(),
            );
        }
        let issue: u64 = text.parse().map_err(|_| {
            "worktree prune --retire-legacy issues must be comma-separated positive integers"
                .to_owned()
        })?;
        if issue == 0 || issue > i64::MAX as u64 {
            return Err(
                "worktree prune --retire-legacy issues must be positive integers within range"
                    .to_owned(),
            );
        }
        if issues.contains(&issue) {
            return Err(format!(
                "worktree prune --retire-legacy issues must be unique; duplicate {issue}"
            ));
        }
        issues.push(issue);
    }
    Ok(RetireLegacySelection {
        directory_id: directory_id.to_owned(),
        issues,
    })
}

/// Validate an explicit session id at parse time so blanks and overlong
/// values fail fast with a parser error (exit 2) instead of reaching the
/// lease table. `resolve_session` also trims the value, which keeps the
/// stored session id canonical.
pub(crate) fn validate_session_id(raw: &str, operation: &str) -> Result<String, String> {
    crate::worktree::resolve_session(Some(raw))
        .map(|context| context.id)
        .map_err(|error| format!("{operation}: {}", error.message))
}

#[cfg(test)]
mod tests {
    use super::super::{Command, PruneSelection, WorktreeCommand};
    use crate::command;

    fn strings<const N: usize>(values: [&str; N]) -> Vec<String> {
        values.into_iter().map(str::to_owned).collect()
    }

    #[test]
    fn acquire_parses_minimal_args() {
        let invocation = command::parse_with_role_env(
            &strings(["worktree", "acquire", "--issue", "239"]),
            Some("orchestrator"),
        )
        .unwrap();
        match invocation.command {
            Command::Worktree(WorktreeCommand::Acquire {
                issue,
                session,
                base,
                format,
                isolate,
                no_sync,
            }) => {
                assert_eq!(issue, 239);
                assert_eq!(session, None);
                assert_eq!(base, None);
                assert_eq!(format, "json");
                assert!(!isolate, "--isolate must default off");
                assert!(!no_sync, "--no-sync must default off");
            }
            other => panic!("unexpected command {other:?}"),
        }
    }

    #[test]
    fn acquire_parses_session_base_and_format() {
        let invocation = command::parse_with_role_env(
            &strings([
                "worktree",
                "acquire",
                "--issue",
                "239",
                "--session",
                "alpha",
                "--base",
                "main",
                "--format",
                "json",
            ]),
            Some("orchestrator"),
        )
        .unwrap();
        match invocation.command {
            Command::Worktree(WorktreeCommand::Acquire {
                issue,
                session,
                base,
                format,
                isolate,
                no_sync,
            }) => {
                assert_eq!(issue, 239);
                assert_eq!(session.as_deref(), Some("alpha"));
                assert_eq!(base.as_deref(), Some("main"));
                assert_eq!(format, "json");
                assert!(!isolate);
                assert!(!no_sync);
            }
            other => panic!("unexpected command {other:?}"),
        }
    }

    #[test]
    fn acquire_rejects_zero_issue() {
        let err = command::parse_with_role_env(
            &strings(["worktree", "acquire", "--issue", "0"]),
            Some("orchestrator"),
        )
        .unwrap_err();
        assert!(err.contains("--issue"));
    }

    #[test]
    fn acquire_rejects_blank_session() {
        let err = command::parse_with_role_env(
            &strings(["worktree", "acquire", "--issue", "1", "--session", ""]),
            Some("orchestrator"),
        )
        .unwrap_err();
        assert!(err.contains("session"), "unexpected error: {err}");
    }

    #[test]
    fn acquire_rejects_overlong_session() {
        let overlong = "s".repeat(129);
        let err = command::parse_with_role_env(
            &strings([
                "worktree",
                "acquire",
                "--issue",
                "1",
                "--session",
                &overlong,
            ]),
            Some("orchestrator"),
        )
        .unwrap_err();
        assert!(
            err.contains("session") && err.contains("128"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn status_parses_issue() {
        let invocation = command::parse_with_role_env(
            &strings(["worktree", "status", "--issue", "42"]),
            Some("orchestrator"),
        )
        .unwrap();
        match invocation.command {
            Command::Worktree(WorktreeCommand::Status { issue, .. }) => assert_eq!(issue, 42),
            other => panic!("unexpected command {other:?}"),
        }
    }

    #[test]
    fn list_parses_repo_optional() {
        let invocation = command::parse_with_role_env(
            &strings(["worktree", "list", "--repo", "/tmp/repo"]),
            Some("executor"),
        )
        .unwrap();
        match invocation.command {
            Command::Worktree(WorktreeCommand::List { repo, .. }) => {
                assert_eq!(repo.as_deref(), Some("/tmp/repo"));
            }
            other => panic!("unexpected command {other:?}"),
        }
    }

    #[test]
    fn prune_parses_remove_and_repo() {
        let invocation = command::parse_with_role_env(
            &strings(["worktree", "prune", "--remove", "--repo", "/tmp/repo"]),
            Some("orchestrator"),
        )
        .unwrap();
        match invocation.command {
            Command::Worktree(WorktreeCommand::Prune { repo, remove, .. }) => {
                assert_eq!(repo.as_deref(), Some("/tmp/repo"));
                assert!(remove, "--remove stays an accepted no-op");
            }
            other => panic!("unexpected command {other:?}"),
        }
    }

    #[test]
    fn prune_rejects_the_removed_lease_flags() {
        for flag in ["--release-stale", "--stale-days", "--reason"] {
            let err = command::parse_with_role_env(
                &strings(["worktree", "prune", flag]),
                Some("orchestrator"),
            )
            .unwrap_err();
            assert!(
                err.contains("unknown option"),
                "{flag} must be rejected, got {err}"
            );
        }
    }

    // Issue 552 Phase 2: `acquire` / `list` / `prune` accept `--no-sync`,
    // the opt-out for the pre-subcommand reconciliation pass.

    #[test]
    fn acquire_parses_no_sync_flag() {
        let invocation = command::parse_with_role_env(
            &strings(["worktree", "acquire", "--issue", "552", "--no-sync"]),
            Some("orchestrator"),
        )
        .unwrap();
        match invocation.command {
            Command::Worktree(WorktreeCommand::Acquire { no_sync, .. }) => {
                assert!(no_sync, "--no-sync must round-trip to the command");
            }
            other => panic!("unexpected command {other:?}"),
        }
    }

    #[test]
    fn list_parses_no_sync_flag() {
        let invocation = command::parse_with_role_env(
            &strings(["worktree", "list", "--no-sync"]),
            Some("orchestrator"),
        )
        .unwrap();
        match invocation.command {
            Command::Worktree(WorktreeCommand::List { repo, no_sync, .. }) => {
                assert_eq!(repo, None);
                assert!(no_sync, "--no-sync must round-trip to the command");
            }
            other => panic!("unexpected command {other:?}"),
        }
    }

    #[test]
    fn prune_parses_no_sync_flag_without_actions() {
        let invocation = command::parse_with_role_env(
            &strings(["worktree", "prune", "--no-sync"]),
            Some("orchestrator"),
        )
        .unwrap();
        match invocation.command {
            Command::Worktree(WorktreeCommand::Prune {
                remove, no_sync, ..
            }) => {
                assert!(no_sync);
                assert!(!remove, "--no-sync does not imply --remove");
            }
            other => panic!("unexpected command {other:?}"),
        }
    }

    #[test]
    fn read_only_subcommands_have_no_sync_switch() {
        for command in [
            WorktreeCommand::Status {
                issue: 1,
                page: None,
            },
            WorktreeCommand::Probe {
                path: None,
                issue: None,
                session: None,
            },
        ] {
            assert!(command.sync_taxi().is_none());
        }
        assert!(
            WorktreeCommand::List {
                repo: None,
                no_sync: true,
                page: None,
            }
            .sync_taxi()
            .is_none(),
            "--no-sync removes the list pass"
        );
        assert_eq!(
            WorktreeCommand::List {
                repo: None,
                no_sync: false,
                page: None,
            }
            .sync_taxi(),
            Some(("worktree list", None)),
            "without --repo the pass targets the current directory"
        );
        assert_eq!(
            WorktreeCommand::Acquire {
                issue: 552,
                session: None,
                base: None,
                format: "json".to_owned(),
                isolate: false,
                no_sync: false,
            }
            .sync_taxi(),
            Some(("worktree acquire", None))
        );
        assert!(
            WorktreeCommand::Prune {
                repo: Some("/tmp/repo".to_owned()),
                remove: true,
                dry_run: false,
                selection: PruneSelection::All,
                format: "text".to_owned(),
                verbose: false,
                no_sync: false,
            }
            .sync_taxi()
            .is_none(),
            "issue 913 removed prune from the reconciliation set"
        );
    }
}
