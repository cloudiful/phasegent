import { realpathSync, statSync } from "node:fs";
import { isAbsolute, normalize } from "node:path";
import { consent, visible } from "./consent.js";
import { outside } from "./tools.js";
import { isolateWorktree } from "./worktree.js";

const refused = "Isolation declined or unavailable. Use /phasegent isolate <issue> in a persisted primary TUI session.";
const uncertain = "Isolation outcome uncertain. Inspect git worktree list, branches and registry manually before retrying. Keep worktrees locked until Pi stops.";

export function createIsolation() {
  let pending;

  async function isolate(number, ctx) {
    const issue = Number(number);
    if (pending || !/^[1-9][0-9]*$/.test(number) || !Number.isSafeInteger(issue)) return refused;
    const controller = new AbortController();
    pending = controller;
    let started = false;
    try {
      const signal = ctx.signal ? AbortSignal.any([ctx.signal, controller.signal]) : controller.signal;
      const approve = (cwd, head) => consent(ctx, `Isolate existing task #${issue}?`, [
        `Trusted repository: ${JSON.stringify(cwd)}`,
        `HEAD: ${head}`,
        "Excludes uncommitted changes. Creates a new branch, locked checkout and local registry association.",
        "Git checkout hooks and filters may run. Configured storage may be initialized.",
        "Start Pi manually there. Unlock manually only after Pi stops.",
      ], signal);
      const { cwd, result } = await isolateWorktree(ctx, issue, signal, approve, () => { started = true; });
      if (result.created !== true || !visible(result.path, 512) || !isAbsolute(result.path) || normalize(result.path) !== result.path ||
          !outside(cwd, result.path) || realpathSync(result.path) !== result.path || !statSync(result.path).isDirectory()) return uncertain;
      return `Created branch ${result.branch} and locked worktree. Start Pi manually in ${JSON.stringify(result.path)}. Keep the worktree locked until Pi stops, then unlock manually.`;
    } catch {
      return started ? uncertain : refused;
    } finally {
      controller.abort();
      pending = undefined;
    }
  }

  return { isolate, cancel: () => pending?.abort() };
}
