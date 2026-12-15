use crate::policy::{Capability, Role};

pub(crate) fn print_comment_help(role: Option<Role>) {
    println!(
        "Comment commands for {}:\n",
        role.map_or("all roles", Role::as_str)
    );
    for (name, capability) in [
        ("create", Capability::CommentCreate),
        ("get", Capability::CommentRead),
        ("list", Capability::CommentRead),
        ("find-marker", Capability::CommentFindMarker),
    ] {
        if role.is_none_or(|role| role.allows(capability)) {
            println!("  {name:<14} {}", capability.description());
        }
    }
    println!("\nUse 'phasegent --help comment <command>' for options.");
}

pub(crate) fn print_comment_command_help(role: Option<Role>, command: &str) {
    let (capability, text) = match command {
        "create" => (
            Capability::CommentCreate,
            "Usage: comment create <ISSUE> (--body TEXT | --body-file PATH [--keep-body-file]) --marker MARKER [--authorized]\n\n--body-file reads the body from a one-shot Markdown file (regular file, at most 2 MiB, valid UTF-8) instead of passing long text through the shell. It is mutually exclusive with --body. The file is read and validated locally before any provider or network access. After a successful write the file is deleted unless --keep-body-file is given; any read, validation, or provider failure keeps the file, and a path that was replaced or modified after the read is never deleted (a bounded warning is emitted instead). The file content must contain the --marker text.\n\nValues beginning with `-` must use the inline form: --body=TEXT or --marker=MARKER.",
        ),
        "get" => (
            Capability::CommentRead,
            "Usage: comment get <ISSUE> <COMMENT_ID>",
        ),
        "list" => (
            Capability::CommentRead,
            "Usage: comment list <ISSUE> [--page N] [--limit N]\n\nReturns `{items,page,limit,total_count,has_more,issue}` with 50 full comment bodies in provider order by default (page 1, limit 50); --page is positive and 1-based, and --limit is 1..100. total_count is exact when known and null otherwise; use has_more to continue. Local uses native database pages. GitLab requests the selected notes page. Forgejo and Gitea may return the entire collection in one response. Linear follows cursors to the requested window; Jira uses an offset. Redmine pagination is output-only: all journals are fetched before slicing, with no network savings. Use successive pages for the complete note collection; prefer this command over raw provider calls. See docs/cli-pagination.md.",
        ),
        "find-marker" => (
            Capability::CommentFindMarker,
            "Usage: comment find-marker <ISSUE> --marker MARKER\n\nMarker beginning with `-` must use the inline form: --marker=MARKER.",
        ),
        _ => {
            print_comment_help(role);
            return;
        }
    };
    if role.is_none_or(|role| role.allows(capability)) {
        println!(
            "{text}\n\nForgejo, Gitea, GitLab, Jira and Linear share a 30-second budget across requests within each comment scan. Exhaustion fails the scan rather than returning partial results.\n\nJira Cloud uses issue key suffixes and numeric comment IDs. Scans are limited to 50 pages of up to 100 comments. Only plain text matches markers; duplicate matches fail. Creation verifies exact ADF text on readback.\n\nLinear uses team issue numbers and lowercase UUID comment IDs. Comment scans are capped at 20 pages of up to 100 comments. Marker lookup stops after the first matching page. Creation requires the exact body and marker to survive readback.\n\n{}",
            capability.description()
        );
    } else {
        println!(
            "No command available for {}.",
            role.map_or("this role", Role::as_str)
        );
    }
}
