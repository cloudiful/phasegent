import { randomUUID } from "node:crypto";
import { confirmEdit, digest } from "./apply.js";
import { applicationNotice, applyBatch, batchConfirmation, batchProposal, captureBatch, reviewEvidence } from "./batch.js";
import { runCheck } from "./checks.js";
import { consent, visible } from "./consent.js";
import { exploreTool } from "./explore.js";
import { matches, session } from "./identity.js";
import { prepareSnapshot, validate as validatePaths } from "./snapshot.js";
import { verifyWorktree } from "./worktree.js";

function ensure(ok) {
  if (!ok) throw new Error("Phasegent delegation unavailable");
}

const handle = "^[a-f0-9]{8}-[a-f0-9]{4}-4[a-f0-9]{3}-[89ab][a-f0-9]{3}-[a-f0-9]{12}$";

function validate(params) {
  ensure(params && typeof params === "object" && !Array.isArray(params));
  const keys = Reflect.ownKeys(params);
  ensure(keys.includes("role"));
  if (params.role === "executor") {
    ensure(keys.includes("task") && keys.includes("files") && visible(params.task, 512) && Array.isArray(params.files));
    if (params.files.length === 1) {
      ensure(keys.length === 3 && visible(params.files[0], 240));
    } else {
      ensure(keys.length === 4 && keys.includes("issue") && Number.isSafeInteger(params.issue) && params.issue > 0 &&
        params.files.length >= 2 && params.files.length <= 4);
      validatePaths(params.files);
    }
  } else {
    ensure(params.role === "reviewer" && keys.length === 2 && keys.includes("proposalId") &&
      typeof params.proposalId === "string" && new RegExp(handle).test(params.proposalId));
  }
  return params;
}

function confirmation(role, task, paths, cwd, provider, id) {
  const disclosure = {
    explore: "Untrusted answer goes to the parent session.",
    executor: "Keep the proposed edit in memory. Only path, handle and summary go to the parent session.",
    reviewer: "Also send the proposed edit. Untrusted advisory verdict and findings go to the parent session.",
  };
  return [
    "Send this question and the full contents of these files to the current model?",
    disclosure[role], "No tools or file writes. One extra model request may incur additional cost.",
    `Provider: ${provider}`, `Model: ${id}`, `Directory: ${cwd}`,
    `Question: ${task}`, "Files:", ...paths.map(path => `  ${path}`),
  ];
}

function result(value) {
  return { content: [{ type: "text", text: JSON.stringify(value) }], details: {} };
}

function owns(owner, ctx) {
  const { scope, model, registry, provider, id, api } = owner;
  return matches(scope, ctx) && ctx.modelRegistry === registry && ctx.model === model &&
    model.provider === provider && model.id === id && model.api === api;
}

export function createDelegation(runChild, hostConflict) {
  let pending, candidate, historyOwner;
  const events = [];

  function record(ctx, issue, proposalId, phase, outcome, recipe, code) {
    if (!issue || !refresh(ctx) || !pending || pending.cleared) return;
    historyOwner = pending.owner;
    const detail = recipe ? ` ${recipe}` : "";
    const exit = Number.isInteger(code) ? ` exit=${code}` : "";
    events.push(`${new Date().toISOString()} #${issue} ${proposalId?.slice(0, 8) ?? "-"} ${phase}${detail}: ${outcome}${exit}`);
    if (events.length > 12) events.shift();
  }

  function history(ctx) {
    refresh(ctx);
    return events.length ? `Session batch history (latest 12):\n${events.join("\n")}` : "No session batch history.";
  }

  function cancel() {
    pending?.controller.abort();
  }

  function clear() {
    candidate = historyOwner = undefined;
    events.length = 0;
    if (pending) pending.cleared = true;
    cancel();
  }

  function refresh(ctx) {
    const conflict = hostConflict(ctx);
    if (conflict || (historyOwner && !owns(historyOwner, ctx)) ||
        (candidate && !owns(candidate.owner, ctx)) || (pending && !owns(pending.owner, ctx))) clear();
    return !conflict;
  }

  function status(ctx) {
    refresh(ctx);
    const proposal = candidate ? `${candidate.proposalId} (${candidate.verdict ?? "unreviewed"}, advisory only)` : "none";
    if (candidate?.actual) {
      const last = candidate.lastCheck;
      const summary = last ? `${last.recipe}: ${last.state}` : "none";
      const option = last?.state === "failed" ? ` /phasegent repair ${candidate.proposalId} <diagnosis> (no secrets or raw output).` : "";
      return `Delegation: ${pending?.role ?? "idle"}. Actual changes: ${proposal}. Advisory review available; cannot apply again. ` +
        `Last check (historical): ${summary}. /phasegent check ${candidate.proposalId} <cargo-build|cargo-test|bun-test> or /phasegent history.${option}`;
    }
    const inspect = candidate?.verdict === "PASS" ? ` Inspect and confirm with /phasegent apply ${candidate.proposalId}.` : "";
    return `Delegation: ${pending?.role ?? "idle"}. Proposal: ${proposal}.${inspect}`;
  }

  async function checkBatch(proposalId, recipe, ctx) {
    const unavailable = { message: "Check unavailable. Check /phasegent status.", level: "warning" };
    if (!refresh(ctx) || pending || !candidate?.actual || !candidate.issue || candidate.proposalId !== proposalId ||
        !["cargo-build", "cargo-test", "bun-test"].includes(recipe)) return unavailable;
    const current = candidate;
    current.lastCheck = undefined;
    const controller = new AbortController();
    const signal = ctx.signal ? AbortSignal.any([controller.signal, ctx.signal]) : controller.signal;
    pending = { controller, role: "check", owner: current.owner };
    let stale = false, verified = false;
    function active() {
      ensure(refresh(ctx) && !signal.aborted && pending?.controller === controller && candidate === current);
    }
    async function verify() {
      try {
        active();
        await verifyWorktree(ctx, current.issue, current.originals, signal, active, current.facts);
        active();
        captureBatch(current);
        verified = true;
      } catch (error) {
        stale = true;
        throw error;
      }
    }
    try {
      let outcome = await runCheck(ctx, current, recipe, signal, active, verify);
      active();
      if (stale) outcome = { state: "stale" };
      const { state, code } = outcome;
      if (["passed", "failed", "timeout"].includes(state)) {
        ensure(verified);
        if (state === "passed") ensure(code === 0);
        if (state === "failed") ensure(Number.isInteger(code) && code > 0);
        await verify();
        active();
      }
      if (stale || state === "uncertain") candidate = undefined;
      else current.lastCheck = { recipe, state, code };
      record(ctx, current.issue, proposalId, "check", state, recipe, code);
      const exit = Number.isInteger(code) ? ` (exit ${code})` : "";
      return { message: `Check ${recipe}: ${state}${exit}. Only batch files and task proof are checked for drift.`,
        level: state === "passed" ? "info" : "warning" };
    } catch {
      candidate = undefined;
      const state = signal.aborted ? "cancelled" : "stale";
      record(ctx, current.issue, proposalId, "check", state, recipe);
      return { message: `Check ${state}. Handle discarded.`, level: "warning" };
    } finally {
      pending = undefined;
    }
  }

  async function repair(proposalId, diagnosis, ctx) {
    const unavailable = { message: "Repair unavailable. Check /phasegent status. Never enter secrets or raw output.", level: "warning" };
    if (!refresh(ctx) || pending || !candidate?.actual || candidate.proposalId !== proposalId || !visible(diagnosis, 256)) return unavailable;
    const current = candidate;
    const { lastCheck, owner, issue, task, originals, facts, plan } = current;
    if (lastCheck?.state !== "failed" || !Number.isInteger(lastCheck.code) || lastCheck.code <= 0) return unavailable;
    const question = `Original task: ${JSON.stringify(task)} | Failed check: ${lastCheck.recipe} exit ${lastCheck.code} | Human diagnosis: ${JSON.stringify(diagnosis)}`;
    const controller = new AbortController();
    const signal = ctx.signal ? AbortSignal.any([controller.signal, ctx.signal]) : controller.signal;
    pending = { controller, role: "repair", owner };
    let timer;
    function active() {
      ensure(pending?.controller === controller && refresh(ctx) && !signal.aborted && candidate === current);
    }
    function check() {
      active();
      return captureBatch(current);
    }
    try {
      check();
      const accepted = await consent(ctx, `Phasegent: propose repair for issue #${issue}?`, [
        `Send full current file contents and task below to ${owner.provider} / ${owner.id}?`,
        "No secrets or raw output. One tool-free executor request may cost extra. No writes to files.",
        "Check task, lock and Git HEAD/index. SQLite sidecars possible. Approval consumes failed check.",
        `Handle: ${proposalId}`, `Directory: ${owner.scope.cwd}`, `Files: ${plan.files.join(", ")}`, question,
      ], signal);
      active();
      if (!accepted) {
        record(ctx, issue, proposalId, "repair", "declined");
        return { message: "Repair declined.", level: "warning" };
      }
      current.lastCheck = undefined;
      await verifyWorktree(ctx, issue, originals, signal, active, facts);
      const preimage = check();
      timer = setTimeout(cancel, 60000);
      const answer = await runChild({ model: owner.model, registry: owner.registry, role: "executor", repair: true,
        question, files: preimage, signal, check });
      clearTimeout(timer);
      active();
      await verifyWorktree(ctx, issue, originals, signal, active, facts);
      check();
      candidate = { owner, issue, task, originals, facts, plan, preimage, repair: question, proposalId: randomUUID(),
        ...batchProposal(preimage, answer, true) };
      record(ctx, issue, candidate.proposalId, "repair", "proposed");
      const count = candidate.proposal.edits.filter(Boolean).length;
      return { message: `Repair proposed for ${count} of ${plan.files.length} files. No writes. Request independent phasegent_delegate reviewer with proposalId ${candidate.proposalId}.`, level: "info" };
    } catch {
      candidate = undefined;
      record(ctx, issue, proposalId, "repair", signal.aborted ? "cancelled" : "failed");
      return { message: "Repair cancelled or unavailable. Handle discarded.", level: "warning" };
    } finally {
      clearTimeout(timer);
      pending = undefined;
    }
  }

  async function apply(proposalId, ctx) {
    if (!refresh(ctx) || pending || !candidate || candidate.actual || candidate.proposalId !== proposalId || candidate.verdict !== "PASS") return false;
    const current = candidate;
    const controller = new AbortController();
    const signal = ctx.signal ? AbortSignal.any([controller.signal, ctx.signal]) : controller.signal;
    pending = { controller, role: "apply", owner: current.owner };
    try {
      if (current.issue) {
        candidate = undefined;
        function check() {
          ensure(refresh(ctx) && !signal.aborted && pending?.controller === controller);
        }
        const outcome = await applyBatch(ctx, current, signal, check);
        if (outcome.actual) {
          try {
            check();
            captureBatch(outcome.actual);
            candidate = outcome.actual;
          } catch {
            outcome.state = "partial";
          }
        }
        record(ctx, current.issue, proposalId, "apply", outcome.state);
        return applicationNotice(outcome, proposalId);
      }
      const applied = await confirmEdit(ctx, current, signal, () => {
        ensure(refresh(ctx) && !signal.aborted && pending?.controller === controller &&
          candidate === current && current.verdict === "PASS");
      });
      if (applied) candidate = undefined;
      return applied;
    } catch {
      candidate = undefined;
      record(ctx, current.issue, proposalId, "apply", "failed");
      return false;
    } finally {
      pending = undefined;
    }
  }

  async function execute({ role, task, files, proposalId, issue }, toolSignal, ctx) {
    ensure(refresh(ctx) && !pending);
    const scope = session(ctx);
    const model = ctx.model;
    const registry = ctx.modelRegistry;
    ensure(scope && visible(scope.cwd, 512) && visible(model?.provider, 128) && visible(model.id, 192) &&
      model.api && model.api !== "pi-virtual" && Number.isSafeInteger(model.maxTokens) && model.maxTokens > 0 &&
      typeof registry?.streamSimple === "function" && typeof registry.hasConfiguredAuth === "function");
    const { provider, id, api } = model;
    const owner = { scope, model, registry, provider, id, api };
    const controller = new AbortController();
    const review = role === "reviewer";
    const target = review ? candidate : undefined;
    if (review) {
      ensure(target && target.proposalId === proposalId);
      task = target.repair ?? target.task;
      issue = target.issue;
      if (issue) target.verdict = undefined;
    } else if (role !== "executor" || files.length === 1) {
      issue = undefined;
    }
    const signal = issue && ctx.signal ? AbortSignal.any([controller.signal, ctx.signal]) : controller.signal;
    pending = { controller, role, owner };
    const phase = !review ? "proposal" : target.actual ? "actual-review" : "proposal-review";
    let timer, invalidate = false, declined = false;
    try {
      toolSignal?.addEventListener("abort", cancel, { once: true });
      function check() {
        ensure(pending?.controller === controller && refresh(ctx) && !signal.aborted && !toolSignal?.aborted &&
          (!review || candidate === target));
      }
      check();
      const plan = review ? target.plan : prepareSnapshot(scope.cwd, files, role === "explore" ? signal : undefined);
      const message = issue ? batchConfirmation(issue, task, plan.files, owner, target) :
        confirmation(role, task, plan.files, scope.cwd, provider, id);
      if (review) message.push(`${issue ? "Handle" : "Proposal"}: ${proposalId}`);
      const title = role === "explore" ? "Phasegent Explore" : `Phasegent ${role}`;
      const accepted = await consent(ctx, title, message, signal);
      check();
      declined = accepted !== true;
      ensure(!declined);
      if (role === "executor") candidate = undefined;
      invalidate = review && !!issue;
      const batch = issue ? target ?? { plan, originals: plan.capture() } : undefined;
      function capture() {
        if (batch) return captureBatch(batch);
        try {
          const snapshot = plan.capture();
          if (review) ensure(digest(snapshot[0]) === target.digest);
          return snapshot;
        } catch {
          if (review) candidate = undefined;
          throw new Error("Snapshot unavailable");
        }
      }
      const facts = batch && await verifyWorktree(ctx, issue, batch.originals, signal, check, batch.facts);
      check();
      const snapshot = capture();
      const input = !review ? snapshot : batch ? reviewEvidence(batch, snapshot) :
        [{ ...snapshot[0], proposal: target.proposal }];
      function childCheck() {
        check();
        if (batch) captureBatch(batch);
      }
      timer = setTimeout(cancel, 60000);
      const answer = await runChild({ model, registry, role, question: task, files: input, signal, check: childCheck,
        repair: !!target?.repair });
      clearTimeout(timer);
      check();
      if (role === "explore") return result({ untrustedExploreEvidence: answer });
      if (batch) {
        await verifyWorktree(ctx, issue, batch.originals, signal, check, facts);
        check();
        captureBatch(batch);
        if (!review) {
          candidate = { owner, plan, task, issue, facts, originals: batch.originals, proposalId: randomUUID(),
            ...batchProposal(batch.originals, answer) };
          record(ctx, issue, candidate.proposalId, phase, "proposed");
          return result({ untrustedProposal: { proposalId: candidate.proposalId, issue, paths: plan.files,
            summary: `${plan.files.length} proposed replacements in memory; not applied or reviewed.` } });
        }
        target.verdict = answer.verdict;
        record(ctx, issue, proposalId, phase, answer.verdict);
        return result({ untrustedAdvisoryReview: { evidence: target.actual ? "actual" : "proposal", ...answer } });
      }
      if (review) {
        capture();
        target.verdict = answer.verdict;
        return result({ untrustedAdvisoryReview: answer });
      }
      const original = digest(snapshot[0]);
      ensure(digest(capture()[0]) === original);
      candidate = { owner, plan, task, proposalId: randomUUID(), proposal: Object.freeze(answer), digest: original };
      return result({ untrustedProposal: { proposalId: candidate.proposalId, path: answer.path,
        summary: "One proposed replacement in memory; not applied or reviewed." } });
    } catch {
      if (invalidate && candidate === target) candidate = undefined;
      record(ctx, issue, target?.proposalId, phase, signal.aborted ? "cancelled" : declined ? "declined" : "failed");
      const name = role === "explore" ? "Explore" : "delegation";
      throw new Error(`Phasegent ${name} ${signal.aborted || toolSignal?.aborted ? "cancelled" : "unavailable or declined"}`);
    } finally {
      clearTimeout(timer);
      toolSignal?.removeEventListener("abort", cancel);
      pending = undefined;
    }
  }

  const delegate = {
    name: "phasegent_delegate",
    label: "Phasegent Delegate",
    description: "Tool-free executor proposal: task and files for one file; add issue for 2–4 files in its locked Pi checkout. Independent advisory reviewer: proposalId only, for proposed edits or actual changes after batch application. Fresh approval and possible cost each time. No writes or trusted verdicts.",
    parameters: {
      type: "object", additionalProperties: false, required: ["role"],
      properties: {
        role: { type: "string", enum: ["executor", "reviewer"] },
        task: { type: "string", minLength: 1, maxLength: 512 },
        files: { type: "array", minItems: 1, maxItems: 4, uniqueItems: true, items: { type: "string", minLength: 1, maxLength: 240 } },
        issue: { type: "integer", minimum: 1, maximum: Number.MAX_SAFE_INTEGER },
        proposalId: { type: "string", pattern: handle },
      },
    },
    prepareArguments: validate,
    execute(_id, params, signal, _update, ctx) {
      return execute(validate(params), signal, ctx);
    },
  };
  return { cancel, clear, refresh, status, history, checkBatch, repair, apply, tools: [exploreTool(execute), delegate] };
}
