import { execFile } from "node:child_process";
import { randomBytes } from "node:crypto";
import { realpathSync, statSync } from "node:fs";
import { basename, delimiter, dirname, isAbsolute, normalize } from "node:path";
import { promisify } from "node:util";
import { BROKER_ADDR_ENV, BROKER_TOKEN_ENV, createIdentityBroker } from "../../opencode/src/broker.js";
import { consent, visible } from "./consent.js";
import { matches, session } from "./identity.js";
import { externalExecutable, hostConflict, metadataExecutable, outside } from "./tools.js";

const run = promisify(execFile);
const refused = "Isolation declined or unavailable. Use /phasegent isolate <issue> in a persisted primary TUI session.";
const uncertain = "Isolation outcome uncertain. Inspect git worktree list, branches and registry manually before retrying. Keep worktrees locked until Pi stops.";

function available(ctx, scope, signal) {
  return !signal.aborted && matches(scope, ctx) && !hostConflict(ctx) &&
    !Object.keys(process.env).some((key) => /^(GIT_|CODEX_(SESSION_ID|THREAD_ID|TOOL_CALL_ID)$)/i.test(key)) &&
    realpathSync(scope.cwd) === scope.cwd;
}

function executables(cwd) {
  const cli = metadataExecutable(cwd);
  const git = externalExecutable(cwd, "git");
  if (process.platform === "win32" || basename(git) !== "git" || dirname(git).includes(delimiter)) {
    throw new Error("Unavailable Git path");
  }
  return { cli, git };
}

function resultOf(stdout, issue, cwd) {
  const result = JSON.parse(stdout);
  if (JSON.stringify(result) + "\n" !== stdout || result?.created !== true || Object.keys(result).length !== 3 ||
      typeof result.branch !== "string" || !new RegExp(`^phasegent/${issue}-[0-9a-f]{12}$`).test(result.branch) ||
      !visible(result.path, 512) || !isAbsolute(result.path) || normalize(result.path) !== result.path ||
      !outside(cwd, result.path) || realpathSync(result.path) !== result.path || !statSync(result.path).isDirectory()) return null;
  return result;
}

export function createIsolation() {
  let pending;

  async function isolate(number, ctx) {
    const issue = Number(number);
    if (pending || !/^[1-9][0-9]*$/.test(number) || !Number.isSafeInteger(issue)) return refused;
    const controller = new AbortController();
    pending = controller;
    let broker, started = false, consumed = false;
    try {
      const signal = ctx.signal ? AbortSignal.any([ctx.signal, controller.signal]) : controller.signal;
      const scope = session(ctx);
      if (!scope || !/^[A-Za-z0-9_-]{1,128}$/.test(scope.id) || scope.id.startsWith("ses_") ||
          !visible(scope.cwd, 512) || !isAbsolute(scope.cwd) || !available(ctx, scope, signal)) return refused;
      const { cwd, id: sessionId } = scope;
      const { cli, git } = executables(cwd);
      const options = { cwd, shell: false, maxBuffer: 8192, killSignal: "SIGKILL" };
      const probe = await run(git, ["rev-parse", "--show-toplevel", "--verify", "HEAD"], {
        ...options, signal, timeout: 5000, env: { ...process.env, PATH: dirname(git), GIT_ALLOW_PROTOCOL: "", GIT_NO_LAZY_FETCH: "1" },
      });
      const [root, head] = probe.stdout.split("\n");
      if (root !== cwd || probe.stdout !== `${cwd}\n${head}\n` || !/^(?:[0-9a-f]{40}|[0-9a-f]{64})$/.test(head) ||
          !available(ctx, scope, signal)) return refused;
      if (!await consent(ctx, `Isolate existing task #${issue}?`, [
        `Trusted repository: ${JSON.stringify(cwd)}`,
        `HEAD: ${head}`,
        "Excludes uncommitted changes. Creates a new branch, locked checkout and local registry association.",
        "Git checkout hooks and filters may run. Configured storage may be initialized.",
        "Start Pi manually there. Unlock manually only after Pi stops.",
      ], signal)) return refused;
      function current() {
        if (!available(ctx, scope, signal)) return false;
        const check = executables(cwd);
        return check.cli === cli && check.git === git;
      }
      if (!current()) return refused;
      const token = randomBytes(32).toString("hex");
      const expires = performance.now() + 10000;
      broker = createIdentityBroker({ customRequest(request, line) {
        if (consumed || performance.now() >= expires || Object.keys(request).length !== 7 || JSON.stringify(request) !== line ||
            request.v !== 1 || request.op !== "pi_isolate" || request.token !== token ||
            request.session !== sessionId || request.issue !== issue || request.head !== head ||
            request.cwd !== cwd || !current()) return { v: 1, ok: false };
        consumed = true;
        return { v: 1, op: "pi_isolate", ok: true, role: "orchestrator", session: sessionId, issue, head, cwd };
      } });
      const address = await broker.start();
      if (!address || !current()) return refused;
      signal.addEventListener("abort", () => broker.stop(), { once: true });
      started = true;
      const result = await run(cli, ["__pi_isolate_v1", number, head], {
        ...options, timeout: 60000,
        env: { ...process.env, PATH: dirname(git), PI_SESSION_ID: sessionId, PHASEGENT_SESSION_ID: sessionId,
          [BROKER_ADDR_ENV]: address, [BROKER_TOKEN_ENV]: token },
      });
      if (!consumed || !current()) return uncertain;
      const checkout = resultOf(result.stdout, issue, cwd);
      if (!checkout) return uncertain;
      return `Created branch ${checkout.branch} and locked worktree. Start Pi manually in ${JSON.stringify(checkout.path)}. Keep the worktree locked until Pi stops, then unlock manually.`;
    } catch {
      return started ? uncertain : refused;
    } finally {
      controller.abort();
      broker?.stop();
      pending = undefined;
    }
  }

  return { isolate, cancel: () => pending?.abort() };
}
