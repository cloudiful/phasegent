import { spawn } from "node:child_process";
import { accessSync, constants, existsSync, lstatSync, readlinkSync, realpathSync } from "node:fs";
import { isAbsolute, join } from "node:path";
import { consent, visible } from "./consent.js";

const recipes = new Map([
  ["cargo-build", ["Cargo.toml", "cargo", ["build", "--offline"]]],
  ["cargo-test", ["Cargo.toml", "cargo", ["test", "--offline", "--all-targets"]]],
  ["bun-test", ["package.json", "bun", ["test"]]],
]);

export const recipeUsage = [...recipes.keys()].join("|");

export function isRecipe(name) {
  return recipes.has(name);
}

function ensure(ok) {
  if (!ok) throw new Error("Check unavailable");
}

function external(root, path) {
  ensure(isAbsolute(path));
  let current = "/", links = 0;
  const parts = path.split("/");
  while (parts.length) {
    const part = parts.shift();
    if (!part || part === ".") continue;
    const next = join(current, part);
    ensure(next !== root && !next.startsWith(`${root}/`));
    if (lstatSync(next).isSymbolicLink()) {
      ensure(++links <= 40);
      const target = readlinkSync(next);
      if (isAbsolute(target)) current = "/";
      parts.unshift(...target.split("/"));
    } else current = next;
  }
  ensure(realpathSync(path) === current);
  return current;
}

function pin(path, directory = false) {
  const stat = lstatSync(path, { bigint: true });
  ensure(directory ? stat.isDirectory() : stat.isFile());
  return [stat.dev, stat.ino, stat.ctimeNs, stat.size].join(":");
}

function prepare(batch, recipe) {
  ensure(process.env.NODE_V8_COVERAGE === undefined);
  const { issue, proposalId, owner: { scope: { cwd, id } } } = batch;
  ensure(batch.actual === true && Number.isSafeInteger(issue) && issue > 0 && visible(proposalId, 64) &&
    visible(cwd, 512) && cwd !== "/" && realpathSync(cwd) === cwd && typeof id === "string" && id.length > 0);
  if (!process.versions.bun) {
    ensure(process.release.name === "node" && typeof process.execve === "function" &&
      external(cwd, process.execPath) === readlinkSync("/proc/self/exe"));
  }
  const [manifest, program, args] = recipes.get(recipe);
  const dirs = new Set();
  for (const path of process.env.PATH.split(":")) {
    try {
      const dir = external(cwd, path);
      if (!dir.includes(":") && lstatSync(dir).isDirectory()) dirs.add(dir);
    } catch {}
  }
  const home = external(cwd, process.env.HOME);
  const env = { HOME: home, PATH: [...dirs].join(":"), PI_SESSION_ID: id };
  const root = pin(cwd, true), file = pin(join(cwd, manifest));
  for (const dir of dirs) {
    const command = join(dir, program);
    if (!lstatSync(command, { throwIfNoEntry: false })) continue;
    const target = external(cwd, command);
    ensure(visible(command, 512) && visible(target, 512));
    accessSync(command, constants.X_OK);
    return { issue, proposalId, cwd, command, target, args, env, root, file, executable: pin(target) };
  }
  throw new Error("Missing executable");
}

function group(pid, signal) {
  try {
    process.kill(-pid, signal);
    return true;
  } catch (error) {
    return error.code === "ESRCH" ? false : undefined;
  }
}

const launchFailure = 125;
const execve = `
  try {
    const { HOME, PATH, PI_SESSION_ID } = process.env;
    process.execve(process.argv[1], process.argv.slice(1), { HOME, PATH, PI_SESSION_ID });
  } catch {}
  process.exit(${launchFailure});
`;

function execute({ command, args, cwd, env }, signal) {
  return new Promise(resolve => {
    const options = { cwd, env, detached: true, shell: false, stdio: "ignore" };
    const direct = !!process.versions.bun;
    const child = direct ? spawn(command, args, options) :
      spawn("/proc/self/exe", ["--input-type=commonjs", "-e", execve, "--", command, ...args], options);
    const pid = child.pid;
    let finished = false;
    function cancel() { finish({ state: "cancelled" }); }
    const timer = setTimeout(() => finish({ state: "timeout" }), 120000);
    signal.addEventListener("abort", cancel, { once: true });
    function finish(result) {
      if (finished) return;
      finished = true;
      clearTimeout(timer);
      signal.removeEventListener("abort", cancel);
      if (!Number.isSafeInteger(pid) || pid <= 1 || pid === process.pid) return resolve({ state: "unavailable" });
      if ((child.exitCode !== null || child.signalCode !== null) && existsSync(`/proc/${pid}`)) {
        return resolve({ state: "uncertain" });
      }
      if (group(pid, "SIGKILL") === false) return resolve(result);
      let retries = 100;
      function confirm() {
        if (group(pid, 0) === false) return resolve(result);
        if (--retries) return setTimeout(confirm, 10);
        child.unref();
        resolve({ state: "uncertain" });
      }
      confirm();
    }
    child.once("error", () => finish({ state: "unavailable" }));
    child.once("exit", (code, termination) => {
      if (termination || !Number.isInteger(code)) return finish({ state: "uncertain" });
      if (!direct && code === launchFailure) return finish({ state: "unavailable" });
      finish({ state: code === 0 ? "passed" : "failed", code });
    });
  });
}

export async function runCheck(ctx, batch, recipe, signal, check, verifyScope) {
  try {
    ensure(process.platform === "linux" && recipes.has(recipe) && typeof verifyScope === "function");
    ensure(!signal.aborted && check() !== false);
    const plan = prepare(batch, recipe);
    const accepted = await consent(ctx, `Phasegent: run ${recipe} for issue #${plan.issue}?`, [
      `Handle: ${plan.proposalId}`, `Directory: ${plan.cwd}`, `Executable: ${plan.command}`,
      `Target: ${plan.target}`, `Arguments: ${plan.args.join(" ")}`,
      "Trust arbitrary project code with your user access. No sandbox.",
      "May access disk, network and toolchain config, change other files or leave detached helpers.",
      "No input or output. Timeout: 120 seconds. Stop other writers before approval.",
    ], signal);
    if (!accepted || signal.aborted) return { state: signal.aborted ? "cancelled" : "declined" };
    ensure(check() !== false && await verifyScope() !== false);
    ensure(!signal.aborted && check() !== false && JSON.stringify(prepare(batch, recipe)) === JSON.stringify(plan));
    return await execute(plan, signal);
  } catch {
    return { state: signal?.aborted ? "cancelled" : "unavailable" };
  }
}
