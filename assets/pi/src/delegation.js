import { randomUUID } from "node:crypto";
import { confirmEdit, digest } from "./apply.js";
import { consent, visible } from "./consent.js";
import { exploreTool } from "./explore.js";
import { matches, session } from "./identity.js";
import { prepareSnapshot } from "./snapshot.js";

function ensure(ok) {
  if (!ok) throw new Error("Phasegent delegation unavailable");
}

const handle = "^[a-f0-9]{8}-[a-f0-9]{4}-4[a-f0-9]{3}-[89ab][a-f0-9]{3}-[a-f0-9]{12}$";

function validate(params) {
  ensure(params && typeof params === "object" && !Array.isArray(params));
  const keys = Reflect.ownKeys(params);
  ensure(keys.includes("role"));
  if (params.role === "executor") {
    ensure(keys.length === 3 && keys.includes("task") && keys.includes("files") && visible(params.task, 512) &&
      Array.isArray(params.files) && params.files.length === 1 && visible(params.files[0], 240));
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
    const inspect = candidate?.verdict === "PASS" ? ` Inspect and confirm with /phasegent apply ${candidate.proposalId}.` : "";
    return `Delegation: ${pending?.role ?? "idle"}. Proposal: ${proposal}.${inspect}`;
  }

  async function apply(proposalId, ctx) {
    if (!refresh(ctx) || pending || !candidate || candidate.proposalId !== proposalId || candidate.verdict !== "PASS") return false;
    const current = candidate;
    const controller = new AbortController();
    const signal = ctx.signal ? AbortSignal.any([controller.signal, ctx.signal]) : controller.signal;
    pending = { controller, role: "apply", owner: current.owner };
    try {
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

  async function execute({ role, task, files, proposalId }, toolSignal, ctx) {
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
    const { signal } = controller;
    pending = { controller, role, owner };
    let timer;
    try {
      toolSignal?.addEventListener("abort", cancel, { once: true });
      function check() {
        ensure(pending?.controller === controller && refresh(ctx) && !signal.aborted && !toolSignal?.aborted);
      }
      check();
      const review = role === "reviewer";
      if (review) {
        ensure(candidate && candidate.proposalId === proposalId);
        task = candidate.task;
      }
      const plan = review ? candidate.plan : prepareSnapshot(scope.cwd, files, role === "explore" ? signal : undefined);
      const message = confirmation(role, task, plan.files, scope.cwd, provider, id);
      if (review) message.push(`Proposal: ${proposalId}`);
      const title = role === "explore" ? "Phasegent Explore" : `Phasegent ${role}`;
      const accepted = await consent(ctx, title, message, signal);
      check();
      ensure(accepted === true);
      if (role === "executor") candidate = undefined;
      function capture() {
        try {
          const snapshot = plan.capture();
          if (review) ensure(digest(snapshot[0]) === candidate.digest);
          return snapshot;
        } catch {
          if (review) candidate = undefined;
          throw new Error("Snapshot unavailable");
        }
      }
      const snapshot = capture();
      const input = review ? [{ ...snapshot[0], proposal: candidate.proposal }] : snapshot;
      check();
      timer = setTimeout(cancel, 60000);
      const answer = await runChild({ model, registry, role, question: task, files: input, signal, check });
      check();
      if (role === "explore") return result({ untrustedExploreEvidence: answer });
      if (review) {
        capture();
        candidate.verdict = answer.verdict;
        return result({ untrustedAdvisoryReview: answer });
      }
      const original = digest(snapshot[0]);
      ensure(digest(capture()[0]) === original);
      candidate = { owner, plan, task, proposalId: randomUUID(), proposal: Object.freeze(answer), digest: original };
      return result({ untrustedProposal: { proposalId: candidate.proposalId, path: answer.path,
        summary: "One proposed replacement in memory; not applied or reviewed." } });
    } catch {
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
    description: "Request a tool-free executor proposal for one file (task, files) or independent advisory reviewer assessment (proposalId only). Fresh confirmation and possible cost each time. Untrusted results; no edits or trusted verdicts.",
    parameters: {
      type: "object", additionalProperties: false, required: ["role"],
      properties: {
        role: { type: "string", enum: ["executor", "reviewer"] },
        task: { type: "string", minLength: 1, maxLength: 512 },
        files: { type: "array", minItems: 1, maxItems: 1, items: { type: "string", minLength: 1, maxLength: 240 } },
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
