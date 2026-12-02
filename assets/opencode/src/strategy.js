// v2 worktree strategy. `editor.add` selects the strategy as the default, and
// the v2 editor has no way to wrap the host git strategy, so the strategy is
// only claimed when the checkout is already phasegent-bound; otherwise the host
// keeps its own git implementation. A host "create worktree" action is the
// explicit isolation opt-in (issue 616), so `create` passes `isolate` and a
// dedicated directory is really created instead of quietly reusing the current
// checkout. Host removal is refused: the directory, its branch and its registry
// row belong to the phasegent cleanup lifecycle.

import {
  acquireWorktree,
  directoryMatchesBinding,
  readBranchBinding,
  readRepositoryDirectories,
} from "./binding.js";
import { locationDirectory, phasegentCallsDisabled, safeText, warn } from "./runtime.js";
import { verifiedDirectory } from "./directory.js";

// Mirrors the host git strategy's command (packages/core/src/git.ts:657) so a
// failed acquire never breaks worktree creation in a phasegent checkout.
export async function gitWorktreeAdd(input) {
  const directory = input && input.directory;
  const sourceDirectory = input && input.sourceDirectory;
  if (typeof directory !== "string" || directory.length === 0) {
    throw new Error("phasegent: worktree create requires a destination directory");
  }
  const ref = input && typeof input.branch === "string" && input.branch.length > 0
    ? input.branch
    : "HEAD";
  const command = Bun.$`git worktree add --detach -- ${directory} ${ref}`;
  const result = await safeText((sourceDirectory ? command.cwd(sourceDirectory) : command).quiet());
  if (!result.ok) {
    throw new Error(`phasegent: git worktree add failed: ${result.error}`);
  }
  return { directory };
}

export function worktreeStrategyDefinition(options) {
  const binding = options.binding;
  const issueId = binding.issueId;
  const fallbackDirectory = options.directory;
  return {
    id: "phasegent",
    async create(input) {
      const sourceDirectory = input && typeof input.sourceDirectory === "string"
        ? input.sourceDirectory
        : fallbackDirectory;
      // A host "create worktree" action is the explicit opt-in (issue 616):
      // without `--isolate` the acquire may reuse the current checkout, which
      // would not honour the create request. The host action carries no
      // session, and anonymous acquisition is refused since issue 651 P4, so
      // this always degrades to the plain git worktree below — no directory
      // association is ever recorded without an owner.
      const acquired = await options.acquire(issueId, null, sourceDirectory, { isolate: true });
      if (acquired && typeof acquired.path === "string" && acquired.path.length > 0 &&
          (options.verifyDirectory || verifiedDirectory)(acquired.path)) {
        return { directory: acquired.path };
      }
      warn("phasegent: worktree acquire failed; falling back to a plain git worktree");
      return await options.gitAdd(input);
    },
    async remove() {
      // The host drops the worktree from its inventory once this resolves, so
      // a silent success would hide a worktree that still exists. The
      // directory, its branch and its registry row belong to the phasegent
      // cleanup lifecycle, so refuse.
      throw new Error(
        "phasegent: host removal is unsupported for phasegent worktrees; remove them through the phasegent-managed issue cleanup lifecycle (`phasegent issue close`, `phasegent issue sync`)",
      );
    },
    async list(sourceDirectory) {
      const root = typeof sourceDirectory === "string" && sourceDirectory.length > 0
        ? sourceDirectory
        : fallbackDirectory;
      const entries = [];
      const seen = new Set();
      const push = (directory, type) => {
        if (typeof directory !== "string" || directory.length === 0) return;
        if (seen.has(directory)) return;
        seen.add(directory);
        entries.push({ directory, type });
      };
      push(root, "root");
      const directories = await options.readDirectories(root);
      for (const directory of directories || []) {
        if (!directory || typeof directory !== "object") continue;
        if (!directoryMatchesBinding(directory, binding)) continue;
        if (!(options.verifyDirectory || verifiedDirectory)(directory.worktree_path)) continue;
        push(directory.worktree_path, "worktree");
      }
      return entries;
    },
  };
}

// `deps` is an internal seam so tests can exercise the strategy without the
// phasegent CLI; production callers pass nothing. `PHASEGENT_WORKTREE_NO_DISCOVER=1`
// keeps the adapter from running the CLI at all, and then the host keeps its own
// git strategy. The binding is probed once per plugin instance: a checkout that
// gains its binding later keeps the host git strategy until the plugin reloads.
export async function registerWorktreeStrategy(context, deps) {
  if (phasegentCallsDisabled()) return null;
  const worktree = context && context.worktree;
  const transform = worktree && worktree.transform;
  if (typeof transform !== "function") {
    warn("phasegent: host exposes no worktree.transform; the git strategy stays in place");
    return null;
  }
  const directory = locationDirectory(context);
  const readBinding = (deps && deps.readBinding) || readBranchBinding;
  const binding = await readBinding(directory);
  if (!binding) return null;
  const definition = worktreeStrategyDefinition({
    binding,
    directory,
    acquire: (deps && deps.acquire) || acquireWorktree,
    gitAdd: (deps && deps.gitAdd) || gitWorktreeAdd,
    readDirectories: (deps && deps.readDirectories) || readRepositoryDirectories,
    verifyDirectory: (deps && deps.verifyDirectory) || verifiedDirectory,
  });
  return await transform((editor) => {
    editor.add(definition);
  });
}
