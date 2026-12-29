#[cfg(test)]
use super::common::render_group_help;
use super::common::{HelpRow, print_group_help};
use crate::policy::{Capability, Role};

/// Issue commands listed in `issue` help: command name, the one-line row
/// description, and the registry path gating the row for a role.
pub(crate) fn normal_issue_commands() -> Vec<HelpRow<'static>> {
    vec![
        (
            "get",
            Capability::IssueRead.description(),
            &["issue", "get"],
        ),
        (
            "snapshot",
            "Export one issue as offline JSON (Operator only)",
            &["issue", "snapshot"],
        ),
        (
            "search",
            Capability::IssueSearch.description(),
            &["issue", "search"],
        ),
        (
            "create",
            Capability::IssueCreate.description(),
            &["issue", "create"],
        ),
        (
            "update",
            Capability::IssueUpdateBody.description(),
            &["issue", "update"],
        ),
        (
            "close",
            Capability::IssueClose.description(),
            &["issue", "close"],
        ),
        (
            "sync",
            "Reconcile worktrees of issues the provider already closed",
            &["issue", "sync"],
        ),
        (
            "upload-attachment",
            Capability::IssueAttachmentUpload.description(),
            &["issue", "upload-attachment"],
        ),
    ]
}

fn issue_help_parts(role: Option<Role>) -> (String, Vec<HelpRow<'static>>, Vec<HelpRow<'static>>) {
    let header = format!(
        "Issue commands for {}:",
        role.map_or("all roles", Role::as_str)
    );
    let main: Vec<HelpRow<'static>> = normal_issue_commands();
    let local: Vec<HelpRow<'static>> = vec![
        (
            "bind",
            "Link the current branch to one or more issues in the durable branch-link store",
            &["issue", "bind"],
        ),
        (
            "unbind",
            "Detach named issues, or every linked issue in scope, from the current branch",
            &["issue", "unbind"],
        ),
        (
            "status",
            "Show the current branch and its linked or branch-named issue",
            &["issue", "status"],
        ),
        (
            "branches",
            "List branch links for an issue across all scopes",
            &["issue", "branches"],
        ),
    ];
    (header, main, local)
}

#[cfg(test)]
pub(crate) fn render_issue_help(role: Option<Role>) -> String {
    let (header, main, local) = issue_help_parts(role);
    render_group_help(
        role,
        &header,
        &[
            (None, &main),
            (
                Some("Local branch context (no provider or network access)"),
                &local,
            ),
        ],
        "Use 'phasegent --help issue <command>' for options.",
    )
}

pub(crate) fn print_issue_help(role: Option<Role>) {
    let (header, main, local) = issue_help_parts(role);
    print_group_help(
        role,
        &header,
        &[
            (None, &main),
            (
                Some("Local branch context (no provider or network access)"),
                &local,
            ),
        ],
        "Use 'phasegent --help issue <command>' for options.",
    )
}

/// Resolve the help entry for one `issue` subcommand, or `None` when the
/// command is unknown. Split out from [`print_issue_command_help`] so the
/// help text itself is testable without capturing stdout.
pub(crate) fn issue_command_help_entry(command: &str) -> Option<(Capability, &'static str)> {
    let entry = match command {
        "get" => (
            Capability::IssueRead,
            "Usage: issue get <NUMBER> [<NUMBER>...] (at most 20, unique, positive)\n\nOne number returns the legacy single-issue object. Two or more return an {issues, errors} envelope: successes and per-number failures are collected side by side so one missing issue never discards the rest; the exit code is 0 only when every fetch succeeds. Index warming follows single-get policy. Gitea, GitHub and GitLab reads are live-only. Gitea uses --repository owner/repo or a matching origin on the role's trusted instance, including its deployment prefix. Pull requests are rejected. Jira Cloud reads live by issue key suffix (number); id is the native issue ID. Jira reads are live-only. Configure the role’s site and project; Git origin and CLI scope overrides are not used. Rich descriptions are displayed as text. Linear reads live by team issue number (numeric id and number), requires the role’s linearTeamId UUID, ignores Git origin and uses only https://api.linear.app/graphql. Completed and canceled are closed. GitHub uses --repository owner/repo or a github.com HTTPS/SSH origin, rejects pull requests, and connects only to https://api.github.com.",
        ),

        "snapshot" => (
            Capability::IssueRead,
            concat!(
                "Usage: issue snapshot <NUMBER>\n\n",
                "Unmanaged human Operator only. Supply one positive issue number. Use global provider selectors before issue to disambiguate. Normal config preparation and local provider store initialization may occur, as for issue get. No index warming.\n\n",
                "Writes one compact phasegent.issue.v1 JSON object to stdout even in text mode: provider and issue number (string), title, state and body. Maximum 65536 UTF-8 bytes including the final newline; larger snapshots fail without truncation. No automatic files or model sharing. Review and redact secrets in free text before manually sharing with a model.",
            ),
        ),
        "search" => (
            Capability::IssueSearch,
            concat!(
                "Usage: issue search (--query TEXT | --all) [--state open|closed|all] [--page N] [--limit N] [--include-body]\n\n",
                "Bounded single-page search (default page 1, limit 50, max 100). Redmine uses limit/offset. Other providers may need multiple requests to reach the selected page. On Forgejo, Gitea, GitLab, Jira and Linear, each search scan has a cumulative 30-second budget. Ordinary search is provider-fresh by default and automatically warms the selected local index with the returned full summaries (index open/write failures are bounded stderr warnings only).\n\n",
                "--query filters by subject/search text; empty or whitespace-only queries are rejected unless --all is given for a bounded listing of all visible issues.\n--state selects open (default all shows both), closed, or all.\n--page and --limit control the single page returned (page >=1, 1 <= limit <= 100).\nDefault output is compact metadata without bodies (id, number, title, state, html_url). Pass --include-body to include bounded bodies (byte cap 8192, truncated bodies report body_truncated: true).\nOutput envelope: { items: [...], page, limit, total_count?, has_more } where total_count is present when the provider returns it and has_more is derived from provider pagination metadata or item count.\n\n",
                "When provider resolution, auth, network, or search fails for a non-empty --query, search falls back to the local lexical index without provider credential/network lookup. Fallback requires a known provider other than Gitea, GitLab or GitHub and a proven source/project scope from the live provider or explicit arguments; without both, and for any Gitea, GitLab or GitHub selection, the original error is preserved and no unscoped rows are returned. A scoped fallback returns { items: [{id, number, title, state, html_url, body?, body_truncated?, source?, project?, external_id?}], page, limit, total_count, has_more, data_source: \"local_index\", stale: true } with a concise stderr warning. Queryless --all has no fallback; with no local match/backend the original provider error is preserved. The index has no coverage/freshness model, so local-first is never the default; do not treat stale rows as fresh.\n\n",
                "Gitea searches issues in one repository using the native query. Numeric keywords use the database; text results depend on the server indexer. No client-side sort is applied.\n\n",
                "GitHub search is live-only and restricted to issues in one repository. Queries are literal phrases (letters, digits, spaces, dots, underscores and hyphens). Incomplete searches and matches over the 1000-result API cap fail explicitly. --all skips pull requests; repository and comment scans are limited to 100 pages of 100 rows.\n\n",
                "GitLab never uses the local lexical fallback or warms the shared index: search is live-only. An explicit GitLab selection or configured GitLab default whose provider resolution fails returns the original error instead of stale rows.\n\n",
                "Successful get/create/update/close opportunistically upsert the returned summary into the selected index (close is the closed document); index failures are warnings only. Backend selection is URL-driven: a non-empty PHASEGENT_INDEX_PG_URL (env overrides persisted) selects PostgreSQL, absent selects SQLite; PHASEGENT_INDEX_BACKEND is legacy and ignored.\n\n",
                "Redmine: when --project-id is omitted the current Git origin is matched against existing redmine_git_mirror records. Exactly one match uses that project; multiple matches fail with a listing of candidate ids/names and require --project-id; no match runs internal auto-bootstrap as system preparation with the admin credential (no caller admin authority, no fallback, no role switch), distinct from explicit `admin workflow bootstrap`. Authorized orchestrator issue create reaches this internal path without invoking admin commands or touching credentials. Ordinary CLI needs no agent role; managed sessions without a role fail closed. Explicit --project-id always wins and skips discovery. An explicit --repository that does not equal the origin is not silently matched; it keeps the existing bootstrap behavior.\n\n",
                "Values beginning with `-` must use the inline form: --query=TEXT or --state=STATE.",
            ),
        ),
        "create" => (
            Capability::IssueCreate,
            "Usage: issue create --title TEXT [--body TEXT | --body-file PATH [--keep-body-file]] [--tracker NAME_OR_ID] [--parent-issue ID] [--fixed-version NAME_OR_ID] [--start-date YYYY-MM-DD] [--due-date YYYY-MM-DD] [--estimated-hours HOURS] [--done-ratio 0-100] [--assignee ID_OR_USERNAME | --no-assign] [--branch [NAME]] [--base REF]\n\n--body-file reads the body from a one-shot Markdown file (regular file, at most 2 MiB, valid UTF-8) instead of passing long text through the shell. It is mutually exclusive with --body. The file is read and validated locally before any provider or network access. After a successful write the file is deleted unless --keep-body-file is given; any read, validation, or provider failure keeps the file, and a path that was replaced or modified after the read is never deleted (a bounded warning is emitted instead).\n\n--tracker accepts a validated tracker name (Bug, Feature) or numeric id. Planning flags set native Redmine fields; --fixed-version resolves by exact version name or numeric id within the configured project. The local provider ignores tracker and planning flags.\n\n--assignee has no supported provider and is rejected before any write; --no-assign is a no-op that keeps the legacy payload.\n\nForgejo and Gitea: the repository is explicit --repository, else the current checkout's origin when its host and deployment prefix attest the role's trusted instance, else the stored default outside Git. An explicit --api-base must normalize exactly to that trusted instance; inside Git an unusable origin refuses with --repository guidance, and a bound task keeps its stored repository.\n\n--branch creates and binds a local branch explicitly (explicit --branch is Redmine-only; --base requires --branch). Bare --branch generates <type>/<id> from the tracker (Bug->fix, everything else->feat, e.g. feat/452); --branch NAME uses NAME verbatim; --base selects the new branch start point and defaults to HEAD. When --branch is given the target branch is created when missing and linked durably to the new issue instead of the current branch. Without --branch (the default path) the provider-scoped issue branch is linked only once it is current. Automatic creation and switching require a clean checkout on the detected default (cached-only), verified task scope, no conflicting links or occupancy and successful baseline preflight. A refused switch creates neither branch nor link. The default path works for every provider kind with a known scope, derived from local provider configuration only (Redmine project id or local default) without a provider request; when the scope cannot be established (Redmine without a project id) the create still succeeds and an explicit warning names the fix instead of silently skipping. Dirty, unknown, detached, or foreign-active checkouts stay untouched with an actionable warning; nothing is stashed, discarded, or deleted. Local failures warn on stderr; stdout JSON is unchanged.\n\nA successful create keeps the session in its current checkout: reuse and lease bookkeeping stay automatic, but a new worktree is never created implicitly. An occupied checkout path reports guidance naming `phasegent worktree acquire --issue N --isolate` instead.\n\nRedmine: when --project-id is omitted the current Git origin is matched against existing redmine_git_mirror records. Exactly one match uses that project and bypasses bootstrap; multiple matches fail before any write with candidate ids/names and require --project-id; no match runs internal auto-bootstrap as system preparation with the admin credential (no caller admin authority, no fallback, no role switch), distinct from explicit `admin workflow bootstrap`. Authorized orchestrator issue create reaches this internal path without invoking admin commands or touching credentials. Ordinary CLI needs no agent role; managed sessions without a role fail closed. Explicit --project-id always wins and skips discovery. An explicit --repository that does not equal the origin is not silently matched; it keeps the existing bootstrap behavior.\n\nValues beginning with `-` (Markdown bullets, separator lines) must use the inline form: --title=TEXT or --body=TEXT.",
        ),
        "update" => (
            Capability::IssueUpdateBody,
            "Usage: issue update <NUMBER> (--body TEXT | --body-file PATH [--keep-body-file]) [--tracker NAME_OR_ID] [--parent-issue ID] [--fixed-version NAME_OR_ID] [--start-date YYYY-MM-DD] [--due-date YYYY-MM-DD] [--estimated-hours HOURS] [--done-ratio 0-100]\n\nUpdate one issue in a single PUT. --body-file reads the body from a one-shot Markdown file (regular file, at most 2 MiB, valid UTF-8) instead of passing long text through the shell. It is mutually exclusive with --body. The file is read and validated locally before any provider or network access. After a successful write the file is deleted unless --keep-body-file is given; any read, validation, or provider failure keeps the file, and a path that was replaced or modified after the read is never deleted (a bounded warning is emitted instead).\n\n--tracker re-targets the issue's tracker in the same update. Planning flags update native Redmine fields in the same PUT; --fixed-version resolves by exact version name or numeric id within the configured project. The local provider ignores tracker and planning flags.\n\nValues beginning with `-` (Markdown bullets, separator lines) must use the inline form: --body=TEXT.",
        ),
        "close" => (
            Capability::IssueClose,
            "Usage: issue close <NUMBER> [--worktree-session SESSION]\n\nClose the issue on the provider. Redmine preflight: when the issue has open native children (subtasks), the close fails before any status write with a bounded list of child identity/title/status; close each child individually first, then retry the parent. Phasegent never cascade-closes children. Forgejo and Gitea: the close is the native state close — the dependency preflight runs first, then the issue's native state is patched to closed. No status label is read, written or removed, and an issue that is already closed is a read-only no-op. --worktree-session, else PHASEGENT_SESSION_ID, is optional and only names the closer in cleanup diagnostics; without either, no owner is guessed. A failed remote close leaves the local registry untouched, and other issues and repo identities are never affected.\n\nOnly after the remote close succeeds does the close remove this issue's registered worktree directories in the resolved repo when the directory is clean (uncommitted or untracked files count as dirty, except a verified root `.cache`-only worktree: a real root `.cache` directory with no tracked paths below it, porcelain status naming only `??` paths under that exact root, and a bounded symlink-free inventory of reliable device/inode and high-resolution change evidence re-read identically immediately before a guarded cache removal, with the initial eligibility baseline carried across session movement and a platform without reliable identity failing closed; any other untracked, tracked, staged, modified, renamed, unmerged, nested, symlinked, cross-filesystem, unreadable, over-bound, same-length or root-replaced, or otherwise changed content keeps the directory; every applicable local, closure, and fresh host gate is re-checked after cache clearance before the ordinary no-force worktree removal runs), it is not the repository's main checkout, and every other associated task is confirmed closed through its own durable task. A still-open, ambiguous or unreadable associated task keeps the directory. A kept directory emits one stderr warning naming the guard that kept it.\n\nA directory associated with an OpenCode session (`ses_…`) is protected until the host confirms the session is no longer hosted there. The close reads that directory's occupancy and the lineage the host reports for it, and returns the idle members of its session family — the sessions the registry associations name and the descendants that descend from them — to the repository's verified main checkout with `opencode api session.move`: every safe family member is requested once before any confirmation wait, pending requests are then confirmed with fresh reads, and a close keeps the directory without waiting when any request remains pending. A session of another family, and a running session other than the closing session the close is finishing, keeps the directory and is never moved. Anything unproven keeps the directory and warns: an unreachable API, an incomplete listing, a typed non-absence failure, a session the instance does not own, an unreadable, mismatched, or cyclic lineage, or a move that has not taken effect yet. A missing associated idle session is skipped unless the host's current listing still names it, which is contradictory and keeps. A pure CLI worktree never reaches the API. The close never waits for the move; `issue sync` removes a deferred directory once the host reports it free. Branches are never deleted; a removed directory's registry row is deleted only after its tree is gone, and the cleanup is best-effort: it never changes the exit code or the stdout document.\n\nAfter cleanup, close may return the verified main checkout to the live default branch reported by `git ls-remote --symref origin HEAD`. Without a baseline, a clean, idle checkout attached to that default with exact origin upstream and matching local HEAD, tracking and live commits is rechecked without fetching, switching or requiring host occupancy or session identity. Only after verified completion of a captured automatic switch in this main checkout may close soft-detach its exact unshared task link. It checks all worktrees of this Git common directory and rejects other known same-origin clones or uncertain registry or baseline evidence. It does not scan the filesystem for unrecorded clones. Without a captured automatic switch, including manual recovery, links stay intact. Git changes require the captured issue branch, a unique active binding proving the closing task, or an already restored target. Missing ownership evidence requires manual verification. For changes the checkout must be clean (including untracked files), with no Git operation in progress, competing task or other hosted OpenCode session and a verifiable closing session. Before switching, close verifies an existing local branch, its exact origin upstream, the fetched commit and fast-forward ancestry. It fast-forwards only and verifies final branch, cleanliness and HEAD against the upstream. No force, stash, reset, clean, branch deletion or merge commit. Uncertainty, ahead or divergence stops restoration with a warning. Repeat `issue close` retries incomplete updates without fetching again after success. Verify the main checkout separately after merge or auto-close, including isolated work and INLINE without an issue; an open PR is not completion. Respect explicit revision instructions and project baseline overrides. Manual completion requires independent proof of task ownership and all the same guards. Report branch, SHA, upstream equality and cleanliness or blockers separately from delivery. This best-effort restoration never changes the close's stdout or exit code.",
        ),
        "sync" => (
            Capability::IssueClose,
            "Usage: issue sync [--all] [--no-clean] [--verbose]\n\nReconcile the local directory registry with the provider state (orchestrator-only). Candidates are the issue associations whose registered directory still exists; each candidate's remote state is read, and one the provider already closed converges exactly the way `issue close` converges it locally: its directories run the same close guards (clean, never the main checkout, every other associated task confirmed closed, fresh host occupancy), and a directory a guard keeps stays on disk with the guard's reason in the report. Branches are never deleted and registry rows are never discarded while a directory still exists. A verified main checkout is excluded before candidate generation and from directory counts and results even when it carries the same issue as a linked directory, so a main-only association causes no remote read and keeps its registry row untouched; when no main checkout can be verified nothing is excluded on that basis and every other guard keeps failing closed.\n\nDefault scope is the repository of the current working directory. --all scans every repository identity recorded in the directory registry through its main checkout; a checkout that is missing or resolves to a different identity is reported under skipped_repos instead of being guessed. In --all mode each legacy candidate is resolved against its own repository checkout's attested provider scope and dispatcher independently of the current directory and any single-repository selection, and when no provider was explicitly selected an unambiguous recorded GitHub, GitLab, Forgejo, or Gitea provider is respected only after the role instance and the actual checkout origin attest the recorded project, so same-number issues in different repositories are read on their own instances; explicit selections never redirect a candidate to another repository's scope, and a checkout whose scope cannot be resolved skips its legacy associations with a reason instead of authorizing cleanup. --no-clean is the report mode: the same candidates and the same local guard verdicts with per-directory would_clean/would_keep actions, and no write at all. Each candidate issue is read through its own durable task, which pins its provider and instance, and same-number durable tasks remain independently routable. A legacy-only number is filtered before any remote read: an unscoped legacy number is eligible only when the selected provider supports legacy numeric leases, and a scoped legacy record must carry a complete scope whose provider and project match the verified resolved provider/project scope and whose external id matches the issue number. Ineligible legacy associations are skipped before any remote read and reported once per association under skipped_associations with repo_identity, provider, issue and reason, including in --no-clean; they are never treated as closed or used to authorize cleanup. Clean mode proves the exact issue closed and re-reads fresh scope evidence before removal, while --no-clean never removes a directory.\n\nA directory associated with an OpenCode session (`ses_…`) is removed only once the host confirms no session is still hosted there, and the pass never moves a session: a close that could not return one leaves its directory behind, and this pass removes it once the host reports the session elsewhere. An incomplete or unreachable host answer, a missing associated idle session still named by the current listing, or a typed non-absence failure keeps the directory with its reason. In report mode an OpenCode-associated directory is always would_keep and the host is not contacted at all. After a hosted directory is removed, the inventory refresh resolves that scope's surviving main checkout (including for --all run outside any repository) before refreshing it; when no project matches that main checkout the refresh is skipped without a refresh request, while every distinct globally unique project ID matching that main checkout is refreshed once, continuing after an individual refresh failure and surfacing the errors, and a repeated project ID is a genuine collision that warns with the (bounded, control-safe) main checkout path, is never refreshed, and never guesses a project, and a genuine failure to verify or refresh it still warns.\n\nstdout is one JSON envelope {mode, all, checked, not_closed, not_found, cleaned, kept, skipped_repos?, skipped_associations?, issues:[...]}. The kept total counts each kept directory once per unique canonical repository/path across every issue and excludes a directory removed later in the same pass, while directory records carry the actual path; the issue count stays separate. Human (text) output defaults to compact counts with one label per count distinguishing cleaned and unique kept directories from closed issues, groups skipped associations by reason with counts and shows limited repository and issue context for actionable problems such as missing credentials, redirects, and incompatible origins, shows actionable repository and issue-warning exceptions, and ends with a detail hint; --verbose renders the full text report, and JSON output always carries the full envelope. In --all mode, a typed HTTP 301 or 308 repository get error, or a typed HTTP 404 repository get or GitLab project get error, skips only that candidate and reports it under skipped_associations with repo_identity, provider, issue and a bounded reason including the operation and status; the pass does not follow redirects, change bindings, or treat the failed lookup as checked, not_found or closed, and continues with the other candidates. In --all mode the gated human progress surface reports reading progress as completed/total candidates for the scope being read. Single-repository sync keeps that redirect a hard structured error, as it does authentication, network and other-operation failures; for eligible candidates a remote read failure is a structured error with a non-zero exit that deletes nothing, while a remote 404 counts into not_found and the pass continues. `worktree acquire` and `worktree list` run the same pass for their repository before doing their own work and append its warnings to stderr; --no-sync skips that pass. `worktree prune` never runs a sync pass; its --no-sync spelling is a compatibility no-op.\n\n`phasegent worktree prune --remove` is the explicit removal path described by `phasegent --help worktree prune`.",
        ),
        "upload-attachment" => (
            Capability::IssueAttachmentUpload,
            "Usage: issue upload-attachment <NUMBER> --path PATH [--description TEXT]\n\nUniformly not-supported (Phase 1 parity + Phase 4 sink); every provider rejects the command with `not_supported` (exit 1) before any file, network, or credential access. The capability stays reserved (orchestrator or reviewer) so a future phase may re-enable the underlying upload path. The wire shape it would have used is documented for reference only: raw POST /uploads.json?filename=<basename> with Content-Type application/octet-stream, then PUT /issues/<id>.json {\"issue\":{\"uploads\":[{\"token\":...,\"filename\":...}],\"notes\":...}}; the transient upload token is never printed; outputs compact JSON with issue, filename, bytes, and success. Values beginning with `-` must use the inline form: --path=PATH or --description=TEXT.",
        ),
        "bind" => (
            Capability::IssueRead,
            "Usage: issue bind <ID> [<ID>...]\n\nLinks the current named branch to one or more issues in the durable branch/issue store (keyed by the canonical repository origin plus the provider/project scope from global options or stored role config). Ids are positive, at most 20 distinct ids per invocation, and duplicates collapse before that cap; every id is validated before the single atomic write runs, so a partial bind is impossible. A resolvable scope is required: without one the command fails with a structured scope error instead of assigning the issues to an unrelated provider/project, and it never touches local Git config. Detached HEAD is rejected, and the detected default branch cannot be bound (cached-only detection; a conventional main/master with unknown detection is refused too). A bind adds another link rather than replacing history; the command never creates a worktree implicitly. Output keeps the single-id fields (issue_id, already_bound, replaced) and adds bound_count, issue_ids, and per-issue results.",
        ),
        "unbind" => (
            Capability::IssueRead,
            "Usage: issue unbind [<ID>...]\n\nDetaches the named links, or every linked issue of the current branch in scope when no id is given, retaining each link as detached history. Ids are positive, at most 20 distinct ids per invocation, and duplicates collapse before that cap; the whole request is applied in one transaction. Absence of a link is a no-op: the output reports each requested id's result (detached, already_detached, or not_linked).",
        ),
        "status" => (
            Capability::IssueRead,
            "Usage: issue status\n\nPrints the current branch with its compatible single issue (a durable link, else the `<type>/<id>` branch name; populated only when unambiguous and the branch is not the detected default; never guessed across multiple links), how it resolved (`linked`/`named`/`none`), the durable linked issues with each issue's last-known local-index state/source/indexed time (missing state is unknown; Gitea, GitHub and GitLab are always unknown because their reads are live-only), the reverse branches of the active issue, and the detected default branch. Read-only: no provider or network access, no writes. Detached HEAD is an error.",
        ),
        "branches" => (
            Capability::IssueRead,
            "Usage: issue branches <NUMBER> [--page N] [--limit N]\n\nReturns `{items,page,limit,total_count,has_more,issue,repo_key,local_only,ambiguous}` by default (page 1, limit 50); --page is positive and 1-based, and --limit is 1..100. Pagination uses native database queries; total_count is exact and ambiguous reflects all scopes, not just the visible page. See docs/cli-pagination.md.\n\nLists branch links for issue <NUMBER> in this repository across all provider/project scopes, with each branch's link status/source plus its last-known local-index state/source/indexed time (missing state is unknown; Gitea, GitHub and GitLab are always unknown because their reads are live-only). Same-number rows from distinct scopes stay distinct and set ambiguous=true instead of being collapsed; detached history is included. Read-only: no provider or network access, no writes. An issue with no links yields an empty branches list.",
        ),
        _ => return None,
    };
    Some(entry)
}

/// Full rendered text for one `issue` subcommand help entry: the usage body
/// plus the capability description. Split out from
/// [`print_issue_command_help`] so the rendered text is testable without
/// capturing stdout.
pub(crate) fn issue_command_help_text(command: &str) -> Option<(Capability, String)> {
    let (capability, entry) = issue_command_help_entry(command)?;
    let jira = match command {
        "search" => {
            "\n\nJira Cloud searches the configured project live with enhanced JQL. --query is a literal phrase (up to 1024 printable characters), not JQL. --all omits the text filter. Open excludes the Done category. Cursor walks are limited to 20 pages of up to 50 issues."
        }
        "create" => {
            "\n\nJira Cloud requires jiraIssueTypeId for this role. Only non-subtask types with compatible create metadata are supported. Missing mandatory inputs fail before creation."
        }
        "update" => {
            "\n\nJira Cloud replaces plain ADF descriptions only. Rich text is refused. Inspect the issue before retrying an unconfirmed write."
        }
        "close" => {
            "\n\nJira Cloud requires exactly one available screenless Done transition without required inputs, optionally restricted by the role’s jiraDoneStatusId. Already closed issues do not change."
        }
        "bind" | "unbind" | "status" | "branches" => {
            "\n\nJira Cloud uses the issue key suffix within the configured site, optional cloud ID and project key."
        }
        _ => "",
    };
    let linear = match command {
        "search" => {
            "\n\nLinear is live-only: --query uses searchIssues (1–1024 characters), --all uses issues without a query. Team and state filters run on the server. Cursor walks are limited to 20 pages of up to 50 issues; narrow the query if the requested page is unreachable. Completed and canceled are closed."
        }
        "create" | "update" => {
            "\n\nLinear creates issues in the role’s linearTeamId team and updates only the description by verified issue UUID. Use the team issue number on the command line. No Git repository or project override is accepted."
        }
        "close" => {
            "\n\nLinear moves an active issue to the team’s only completed state. Missing or ambiguous completed states fail; completed or canceled issues are already closed. No archive or delete is performed."
        }
        "bind" | "unbind" | "status" | "branches" => {
            "\n\nLinear links use the role’s linearTeamId UUID as project and the team issue number. No Git inference or local issue-index state is used for Linear."
        }
        _ => "",
    };
    Some((
        capability,
        format!("{entry}{jira}{linear}\n\n{}", capability.description()),
    ))
}

pub(crate) fn print_issue_command_help(role: Option<Role>, command: &str) {
    let Some((_capability, text)) = issue_command_help_text(command) else {
        print_issue_help(role);
        return;
    };
    let path = ["issue", command];
    if role.is_some_and(|role| !crate::command::registry_allows_role(role, &path)) {
        println!(
            "No command available for {}.",
            role.map_or("this role", Role::as_str)
        );
    } else {
        println!("{text}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normal_help_lists_only_supported_commands() {
        let names: Vec<&str> = normal_issue_commands()
            .into_iter()
            .map(|(name, _, _)| name)
            .collect();
        assert!(!names.iter().any(|name| name.starts_with("index")));
        assert!(names.contains(&"get"));
        assert!(names.contains(&"search"));
        assert!(names.contains(&"sync"));
    }

    #[test]
    fn close_help_documents_worktree_session_release_and_cleanup_rules() {
        let (capability, text) = issue_command_help_entry("close").expect("close help entry");
        assert_eq!(capability, Capability::IssueClose);
        assert!(
            text.contains("--worktree-session"),
            "close help must advertise --worktree-session; got: {text}"
        );
        assert!(
            text.contains("PHASEGENT_SESSION_ID"),
            "close help must document the session environment variable; got: {text}"
        );
        assert!(
            text.contains("registered worktree directories"),
            "close help must document the directory cleanup; got: {text}"
        );
        assert!(
            text.contains("failed remote close leaves the local registry untouched"),
            "close help must state the remote-failure boundary; got: {text}"
        );
        assert!(
            text.contains("uncommitted or untracked files count as dirty")
                && text.contains("main checkout"),
            "close help must document the worktree cleanup guards; got: {text}"
        );
        assert!(
            text.contains("Branches are never deleted"),
            "close help must state that branches survive the cleanup; got: {text}"
        );
        // The close owns the API return of the candidate's idle session
        // family, and every way that can stay unproven must be documented as
        // a keep.
        assert!(
            text.contains("opencode api session.move")
                && text.contains("verified main checkout")
                && text.contains("fresh read"),
            "close help must document the API-backed session return; got: {text}"
        );
        assert!(
            text.contains("keeps the directory and is never moved")
                && text.contains("pure CLI worktree never reaches the API"),
            "close help must state the move boundary; got: {text}"
        );
        assert!(
            text.contains("descendants that descend from them"),
            "close help must name the session family it returns; got: {text}"
        );
        assert!(
            text.contains("through its own durable task") && text.contains("confirmed closed"),
            "close help must state the other-issue closure gate; got: {text}"
        );
        assert!(
            text.contains("`issue sync` removes a deferred directory"),
            "close help must say the close never waits for the move; got: {text}"
        );
    }

    /// Issue 552 Phase 2 shipped `issue sync` without a help topic; the
    /// entry must now advertise the scope switches, the report mode, and
    /// the `worktree` reconciliation pass it shares.
    #[test]
    fn sync_help_documents_scope_report_and_taxi_switches() {
        let (capability, text) = issue_command_help_entry("sync").expect("sync help entry");
        assert_eq!(capability, Capability::IssueClose);
        assert!(
            text.contains("Usage: issue sync [--all] [--no-clean]"),
            "sync help must carry the usage line; got: {text}"
        );
        assert!(
            text.contains("would_clean") && text.contains("would_keep"),
            "sync help must document the report-mode verdicts; got: {text}"
        );
        assert!(
            text.contains("Branches are never deleted"),
            "sync help must state the deletion boundary; got: {text}"
        );
        assert!(
            text.contains("--no-sync"),
            "sync help must name the switch that disables the worktree pass; got: {text}"
        );
        // Issue 747: sync is the pass that never moves a session, and the
        // report mode is the pass that never contacts the host at all.
        assert!(
            text.contains("the pass never moves a session")
                && text.contains("once the host reports the session elsewhere"),
            "sync help must document the move boundary; got: {text}"
        );
        assert!(
            text.contains("the host is not contacted at all"),
            "sync help must state the report-mode host boundary; got: {text}"
        );
        // Prune is an explicit, independent removal path; the help must not let
        // the close-guard wording imply it inherits them.
        assert!(
            text.contains("explicit removal path"),
            "sync help must scope the guards to close and sync only; got: {text}"
        );
        assert!(
            render_issue_help(Some(Role::Orchestrator)).contains("sync"),
            "the orchestrator issue overview must list sync"
        );
        assert!(
            !render_issue_help(Some(Role::Executor)).contains("sync"),
            "executor must not see the orchestrator-only sync row"
        );
    }

    #[test]
    fn unknown_issue_command_has_no_help_entry() {
        assert!(issue_command_help_entry("fly").is_none());
    }

    /// Help text never enumerates `--provider`: it resolves from configuration
    /// and is named only in the root options list, so no issue page may tag it
    /// onto a usage line or repeat a global-option position note.
    #[test]
    fn issue_help_omits_the_global_option_note_and_never_advertises_provider() {
        for command in [
            "get",
            "search",
            "create",
            "update",
            "close",
            "sync",
            "upload-attachment",
            "bind",
            "unbind",
            "status",
            "branches",
        ] {
            let (_, text) = issue_command_help_text(command).expect("issue help must render");
            assert!(
                !text.contains("Global options ("),
                "{command} help must not carry the global-option position note; got: {text}"
            );
            assert!(
                !text.contains("--provider"),
                "{command} help must not advertise --provider; got: {text}"
            );
        }
    }

    /// Issue 337 renamed `issue update-body` to `issue update`; the removed
    /// token must stay unreachable from the help surface and from the CLI
    /// parser, while `update` remains the single write entry carrying body,
    /// tracker, and planning fields.
    #[test]
    fn update_is_the_write_entry_and_removed_update_body_surface_is_rejected() {
        let (capability, text) = issue_command_help_entry("update").expect("update help entry");
        assert_eq!(capability, Capability::IssueUpdateBody);
        assert!(text.contains("Usage: issue update <NUMBER>"), "got: {text}");
        assert!(
            issue_command_help_entry("update-body").is_none(),
            "the removed update-body topic must not resolve"
        );

        let invocation = crate::command::parse_with_role_env(
            &["--help".to_owned(), "issue".to_owned(), "update".to_owned()],
            Some("orchestrator"),
        )
        .expect("help issue update must route");
        match invocation.command {
            crate::command::Command::Help(crate::command::HelpTopic::IssueCommand(value)) => {
                assert_eq!(value, "update");
            }
            other => panic!("unexpected command {other:?}"),
        }
        let help_error = crate::command::parse_with_role_env(
            &[
                "--help".to_owned(),
                "issue".to_owned(),
                "update-body".to_owned(),
            ],
            Some("orchestrator"),
        )
        .expect_err("help issue update-body must be rejected");
        assert!(
            help_error.contains("unknown issue help topic 'update-body'"),
            "unexpected error: {help_error}"
        );

        let update = [
            "issue",
            "update",
            "9",
            "--body",
            "Updated",
            "--tracker",
            "Bug",
            "--due-date",
            "2026-09-15",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect::<Vec<_>>();
        match crate::command::parse_with_role_env(&update, Some("orchestrator"))
            .unwrap()
            .command
        {
            crate::command::Command::Issue(crate::command::IssueCommand::Update {
                number,
                body,
                tracker,
                planning,
                ..
            }) => {
                assert_eq!(number, 9);
                assert_eq!(body, "Updated");
                assert_eq!(tracker.as_deref(), Some("Bug"));
                assert_eq!(planning.due_date.as_deref(), Some("2026-09-15"));
            }
            other => panic!("unexpected command: {other:?}"),
        }
        let removed = ["issue", "update-body", "9", "--body", "x"]
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        let error = crate::command::parse_with_role_env(&removed, Some("orchestrator"))
            .expect_err("removed update-body must be rejected");
        assert!(error.contains("unknown issue command"), "got: {error}");
    }

    #[test]
    fn help_routes_branch_commands_through_outer_dispatch() {
        for topic in ["bind", "unbind", "status", "branches"] {
            let invocation = crate::command::parse_with_role_env(
                &["--help".to_owned(), "issue".to_owned(), topic.to_owned()],
                Some("executor"),
            )
            .unwrap_or_else(|error| panic!("help issue {topic} must route; got: {error}"));
            match invocation.command {
                crate::command::Command::Help(crate::command::HelpTopic::IssueCommand(value)) => {
                    assert_eq!(value, topic);
                }
                other => panic!("unexpected command {other:?}"),
            }
            let (capability, text) = issue_command_help_entry(topic)
                .unwrap_or_else(|| panic!("issue {topic} must have a help entry"));
            assert_eq!(capability, Capability::IssueRead);
            assert!(
                text.contains(&format!("Usage: issue {topic}")),
                "issue {topic} help must document its own usage; got: {text}"
            );
        }
    }

    #[test]
    fn overview_keeps_local_branch_table() {
        let text = render_issue_help(None);
        assert!(
            text.contains("Issue commands for all roles:"),
            "got: {text}"
        );
        assert!(
            text.contains("Local branch context (no provider or network access):"),
            "Local section must stay; got: {text}"
        );
        for command in ["bind", "unbind", "status", "branches"] {
            assert!(text.contains(command), "got: {text}");
        }
        assert!(
            text.contains("Use 'phasegent --help issue <command>' for options."),
            "got: {text}"
        );
        for (name, desc) in [
            ("get", Capability::IssueRead.description()),
            ("search", Capability::IssueSearch.description()),
        ] {
            assert!(
                text.contains(&format!("  {name:<14} {desc}")),
                "main rows stay one-command-per-line; got: {text}"
            );
        }
    }

    #[test]
    fn overview_filters_by_role_without_touching_detail_pages() {
        let text = render_issue_help(Some(Role::Executor));
        assert!(text.contains("  get"), "executor keeps get; got: {text}");
        assert!(
            !text.contains("create"),
            "executor denies create; got: {text}"
        );
        assert!(
            text.contains("  status"),
            "executor keeps the role-open local status row; got: {text}"
        );
        assert!(
            text.contains("  branches"),
            "executor keeps the IssueRead-gated branches row; got: {text}"
        );
        assert!(
            !text.contains("  bind") && !text.contains("  unbind"),
            "executor denies the orchestrator-only bind/unbind rows; got: {text}"
        );
        let full = render_issue_help(Some(Role::Orchestrator));
        for command in ["get", "search", "create", "update", "close", "bind"] {
            assert!(
                full.contains(command),
                "orchestrator sees {command}; got: {full}"
            );
        }
        let (_, bind_text) = issue_command_help_text("bind").expect("bind detail stays");
        assert!(
            bind_text.contains("Usage: issue bind <ID> [<ID>...]"),
            "got: {bind_text}"
        );
        let (_, unbind_text) = issue_command_help_text("unbind").expect("unbind detail stays");
        assert!(
            unbind_text.contains("Usage: issue unbind [<ID>...]"),
            "got: {unbind_text}"
        );
    }
}
