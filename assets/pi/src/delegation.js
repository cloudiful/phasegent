import { randomUUID } from "node:crypto";
import { confirmEdit, digest } from "./apply.js";
import { applicationNotice, applyBatch, batchConfirmation, batchProposal, captureBatch, reviewEvidence } from "./batch.js";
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
  let pending, candidate;

  function cancel() {
    pending?.controller.abort();
  }

  function clear() {
    candidate = undefined;
    cancel();
  }

  function refresh(ctx) {
    const conflict = hostConflict(ctx);
    if (conflict || (candidate && !owns(candidate.owner, ctx)) || (pending && !owns(pending.owner, ctx))) clear();
    return !conflict;
  }

  function status(ctx) {
    refresh(ctx);
    const proposal = candidate ? `${candidate.proposalId} (${candidate.verdict ?? "unreviewed"}, advisory only)` : "none";
    if (candidate?.actual) return `Delegation: ${pending?.role ?? "idle"}. Actual changes: ${proposal}. Review only; cannot apply again.`;
    const inspect = candidate?.verdict === "PASS" ? ` Inspect and confirm with /phasegent apply ${candidate.proposalId}.` : "";
    return `Delegation: ${pending?.role ?? "idle"}. Proposal: ${proposal}.${inspect}`;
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
      task = target.task;
      issue = target.issue;
      if (issue) target.verdict = undefined;
    } else if (role !== "executor" || files.length === 1) {
      issue = undefined;
    }
    const signal = issue && ctx.signal ? AbortSignal.any([controller.signal, ctx.signal]) : controller.signal;
    pending = { controller, role, owner };
    let timer, invalidate = false;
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
      ensure(accepted === true);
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
      const answer = await runChild({ model, registry, role, question: task, files: input, signal, check: childCheck });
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
          return result({ untrustedProposal: { proposalId: candidate.proposalId, issue, paths: plan.files,
            summary: `${plan.files.length} proposed replacements in memory; not applied or reviewed.` } });
        }
        target.verdict = answer.verdict;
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
  return { cancel, clear, status, apply, tools: [exploreTool(execute), delegate] };
}
