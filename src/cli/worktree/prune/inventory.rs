use crate::worktree::host::HostApi;
use std::collections::HashSet;
use std::path::Path;

use crate::infra::diag_log::RunCounts;

#[derive(Default)]
pub(super) struct Pass {
    attempted: HashSet<String>,
    refreshed: u64,
    failures: u64,
}

impl Pass {
    pub(super) fn after_removal(
        &mut self,
        api: &dyn HostApi,
        main: Result<&Path, &str>,
        identity: &str,
    ) {
        let Ok(main) = main else {
            self.failures += 1;
            return;
        };
        if self.attempted.insert(identity.to_owned()) {
            if api.refresh_repository_worktrees(main).is_ok() {
                self.refreshed += 1;
            } else {
                self.failures += 1;
            }
        }
    }

    pub(super) fn finish(self, mut counts: RunCounts) -> RunCounts {
        counts.inventory_refreshed = self.refreshed;
        counts.inventory_failures = self.failures;
        if counts.inventory_failures > 0 {
            crate::cli::report_local_warnings(
                "OpenCode worktree inventory",
                Some(format!(
                    "refreshed {}, failures {}",
                    counts.inventory_refreshed, counts.inventory_failures
                )),
            );
        }
        counts
    }
}
