import { execFile } from "node:child_process";
import { createHash, randomBytes } from "node:crypto";
import { realpathSync } from "node:fs";
import { basename, delimiter, dirname, isAbsolute } from "node:path";
import { promisify } from "node:util";
import { BROKER_ADDR_ENV, BROKER_TOKEN_ENV, createIdentityBroker } from "../../opencode/src/broker.js";
import { visible } from "./consent.js";
import { matches, session } from "./identity.js";
import { checkOutputs, validate } from "./snapshot.js";
import { externalExecutable, hostConflict, metadataExecutable } from "./tools.js";

const run = promisify(execFile);

function ensure(ok) {
  if (!ok) throw new Error("Phasegent worktree unavailable");
}

function executables(cwd) {
  const cli = metadataExecutable(cwd);
  const git = externalExecutable(cwd, "git");
  ensure(process.platform !== "win32" && basename(git) === "git" && !dirname(git).includes(delimiter));
  return { cli, git };
}

async function checkout(ctx, issue, signal, check) {
  const scope = session(ctx);
  ensure(Number.isSafeInteger(issue) && issue > 0 && scope && /^[A-Za-z0-9_-]{1,128}$/.test(scope.id) &&
    !scope.id.startsWith("ses_") && visible(scope.cwd, 512) && isAbsolute(scope.cwd));
  const { cwd, id: sessionId } = scope;
  function active() {
    check();
    ensure(!signal.aborted && matches(scope, ctx) && !hostConflict(ctx) &&
      !Object.keys(process.env).some(key => /^(GIT_|CODEX_(SESSION_ID|THREAD_ID|TOOL_CALL_ID)$)/i.test(key)) &&
      realpathSync(cwd) === cwd);
  }
  active();
  const { cli, git } = executables(cwd);
  const options = { cwd, shell: false, maxBuffer: 8192, killSignal: "SIGKILL" };
  function current() {
    active();
    const tools = executables(cwd);
    ensure(tools.cli === cli && tools.git === git);
  }
  async function probe(args) {
    current();
    const result = await run(git, ["-c", "core.fsmonitor=false", "--literal-pathspecs", ...args], {
      ...options, signal, timeout: 5000,
      env: { ...process.env, PATH: dirname(git), GIT_ALLOW_PROTOCOL: "", GIT_NO_LAZY_FETCH: "1",
        GIT_OPTIONAL_LOCKS: "0", GIT_NO_REPLACE_OBJECTS: "1" },
    });
    current();
    return result.stdout;
  }
  const stdout = await probe(["rev-parse", "--show-toplevel", "--verify", "HEAD"]);
  const head = stdout.split("\n")[1];
  ensure(stdout === `${cwd}\n${head}\n` && /^(?:[0-9a-f]{40}|[0-9a-f]{64})$/.test(head));
  return { sessionId, issue, head, cli, git, options, signal, current, probe };
}

async function invoke(base, op, started) {
  const { sessionId, issue, head, cli, git, options, signal, current } = base;
  const { cwd } = options;
  current();
  const token = randomBytes(32).toString("hex");
  const expires = performance.now() + 10000;
  let consumed = false;
  const broker = createIdentityBroker({ customRequest(request, line) {
    try {
      ensure(!consumed && performance.now() < expires && Object.keys(request).length === 7 && JSON.stringify(request) === line &&
        request.v === 1 && request.op === op && request.token === token && request.session === sessionId &&
        request.issue === issue && request.head === head && request.cwd === cwd);
      current();
      consumed = true;
      return { v: 1, op, ok: true, role: "orchestrator", session: sessionId, issue, head, cwd };
    } catch {
      return { v: 1, ok: false };
    }
  } });
  const stop = () => broker.stop();
  try {
    const address = await broker.start();
    ensure(address);
    current();
    signal.addEventListener("abort", stop, { once: true });
    started?.();
    const result = await run(cli, [`__${op}_v1`, String(issue), head], {
      ...options, timeout: 60000, signal: op === "pi_verify" ? signal : undefined,
      env: { ...process.env, PATH: dirname(git), PI_SESSION_ID: sessionId, PHASEGENT_SESSION_ID: sessionId,
        [BROKER_ADDR_ENV]: address, [BROKER_TOKEN_ENV]: token },
    });
    ensure(consumed);
    current();
    const value = JSON.parse(result.stdout);
    ensure(JSON.stringify(value) + "\n" === result.stdout && Object.keys(value).length === 3 &&
      typeof value.branch === "string" && new RegExp(`^phasegent/${issue}-[0-9a-f]{12}$`).test(value.branch));
    return value;
  } finally {
    signal.removeEventListener("abort", stop);
    stop();
  }
}

export async function isolateWorktree(ctx, issue, signal, approve, started) {
  const base = await checkout(ctx, issue, signal, () => {});
  const { cwd } = base.options;
  ensure(await approve(cwd, base.head));
  const result = await invoke(base, "pi_isolate", started);
  return { cwd, result };
}

function verifyEntries(stdout, paths, hashes, modes, index) {
  const lines = stdout.split("\0");
  ensure(lines.pop() === "" && lines.length === paths.length);
  const remaining = new Set(paths);
  for (const line of lines) {
    const path = line.slice(line.indexOf("\t") + 1);
    ensure(remaining.delete(path));
    const mode = line.slice(0, 6);
    const hash = hashes[paths.indexOf(path)];
    if (index) {
      ensure(mode === modes.get(path) && line === `${mode} ${hash} 0\t${path}`);
    } else {
      ensure((mode === "100644" || mode === "100755") && line === `${mode} blob ${hash}\t${path}`);
      modes.set(path, mode);
    }
  }
}

export async function verifyWorktree(ctx, issue, originals, signal, check, expected) {
  try {
    ensure(Array.isArray(originals) && originals.length >= 2 && originals.length <= 4);
    const paths = validate(originals.map(file => file.path));
    const texts = originals.map(file => file.text);
    checkOutputs(texts);
    const base = await checkout(ctx, issue, signal, check);
    const { head, probe } = base;
    if (expected !== undefined) ensure(expected.issue === issue && expected.head === head);
    const hashes = texts.map(text => createHash(head.length === 40 ? "sha1" : "sha256")
      .update(`blob ${Buffer.byteLength(text)}\0`).update(text).digest("hex"));
    const modes = new Map();
    verifyEntries(await probe(["ls-tree", "-z", head, "--", ...paths]), paths, hashes, modes, false);
    verifyEntries(await probe(["ls-files", "--stage", "-z", "--", ...paths]), paths, hashes, modes, true);
    const { branch, directoryId, taskId } = await invoke(base, "pi_verify");
    ensure(typeof directoryId === "string" && /^dir-[0-9a-f]{16}$/.test(directoryId) &&
      typeof taskId === "string" && /^[1-9][0-9]{0,18}$/.test(taskId) && BigInt(taskId) <= 9223372036854775807n);
    const facts = Object.freeze({ issue, head, branch, directoryId, taskId });
    if (expected !== undefined) ensure(Object.keys(facts).every(key => expected[key] === facts[key]));
    return facts;
  } catch {
    throw new Error("Phasegent worktree verification unavailable");
  }
}
