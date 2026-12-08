//! Branch-name parsing for active-issue resolution.
//!
//! A branch whose name carries an issue id resolves without any durable
//! link, so the worktree naming convention (`<type>/<id>`, e.g.
//! `feat/452`) stays readable. This is the only supported fallback:
//! nothing here reads Git config, storage, or the network.
//!
//! Precedence (first match wins, strictly positive ids only):
//! 1. `type/id[-slug]` — the segment after `/` starts with digits
//!    (e.g. `feat/452` -> 452, `feat/452-slug` -> 452).
//! 2. Bare digits (e.g. `452` -> 452).
//!
//! A trailing `-`/`_` number is not an identity: a descriptive name such as
//! `feat/help-unify-447` or a date-suffixed name such as
//! `chore/http-forgejo-origin-20261208` resolves nothing here and needs an
//! explicit `phasegent issue bind`.

/// Parse the issue id encoded in `branch`, or `None` when the name carries
/// no positive numeric identity.
pub fn parse_issue_id_from_branch_name(branch: &str) -> Option<u64> {
    for (index, _) in branch.match_indices('/') {
        let rest = &branch[index + 1..];
        let digit_prefix: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if !digit_prefix.is_empty()
            && let Ok(id) = digit_prefix.parse::<u64>()
            && id > 0
        {
            return Some(id);
        }
    }
    if !branch.is_empty()
        && branch.chars().all(|c| c.is_ascii_digit())
        && let Ok(id) = branch.parse::<u64>()
        && id > 0
    {
        return Some(id);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::parse_issue_id_from_branch_name;

    #[test]
    fn numeric_first_and_bare_names_resolve() {
        let cases = [
            ("feat/452", Some(452)),
            ("feat/452-slug", Some(452)),
            ("452", Some(452)),
            ("release/20261208", Some(20261208)),
        ];
        for (branch, expected) in cases {
            assert_eq!(
                parse_issue_id_from_branch_name(branch),
                expected,
                "branch {branch}"
            );
        }
    }

    #[test]
    fn suffix_numbers_and_ordinary_names_resolve_nothing() {
        let cases = [
            "feat/help-unify-447",
            "chore/http-forgejo-origin-20261208",
            "chore/name_308",
            "feat/0",
            "main",
            "master",
        ];
        for branch in cases {
            assert_eq!(
                parse_issue_id_from_branch_name(branch),
                None,
                "branch {branch}"
            );
        }
    }
}
