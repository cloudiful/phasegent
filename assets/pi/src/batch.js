import { confirmBatch } from "./apply.js";
import { applyProposal } from "./roles.js";
import { checkOutputs } from "./snapshot.js";
import { verifyWorktree } from "./worktree.js";

export function batchConfirmation(issue, task, paths, owner, review) {
  const evidence = review?.actual ? "full original AND actual on-disk contents (not proposals)" :
    review?.repair ? "full current contents, diagnosis and proposed edits (null means unchanged)" :
      review ? "full original contents and proposed edits" : "full original contents";
  return [
    `Send ${evidence} and task to ${owner.provider} / ${owner.id}?`,
    review ? "Untrusted advisory verdict and findings return to parent." :
      "Parent gets only handle, issue, paths and summary. No writes.",
    "One tool-free model request may cost extra. Worktree is not a sandbox.",
    "Check local task, lock and Git HEAD/index. SQLite sidecars possible.",
    `Directory: ${owner.scope.cwd}`, `Issue #${issue}: ${task}`, `Files: ${paths.join(", ")}`,
  ];
}

export function batchProposal(originals, answer, repair = false) {
  const edits = Object.freeze(answer.edits.map(edit => Object.freeze(edit)));
  if (edits.length !== originals.length || !edits.some(Boolean)) throw new Error("Invalid batch");
  const outputs = Object.freeze(originals.map((file, i) =>
    repair && edits[i] === null ? file.text : applyProposal(file, edits[i])));
  checkOutputs(outputs);
  return { proposal: Object.freeze({ edits }), outputs };
}

export function captureBatch(batch) {
  const files = batch.plan.capture();
  for (const [i, file] of files.entries()) {
    const original = (batch.preimage ?? batch.originals)[i];
    if (file.path !== original.path || file.text !== (batch.actual ? batch.outputs[i] : original.text)) {
      throw new Error("Phasegent snapshot unavailable");
    }
  }
  return files;
}

export function reviewEvidence(batch, files) {
  return files.map((file, i) => batch.actual ?
    { path: file.path, originalText: batch.originals[i].text, text: file.text } :
    { ...file, proposal: batch.proposal.edits[i] });
}

export async function applyBatch(ctx, batch, signal, check) {
  const { issue, originals, facts } = batch;
  const verify = () => verifyWorktree(ctx, issue, originals, signal, check, facts);
  const outcome = await confirmBatch(ctx, batch, signal, check, async () => {
    await verify();
    check();
    captureBatch(batch);
  });
  if (outcome.state !== "applied") return outcome;
  try {
    check();
    const actual = { owner: batch.owner, task: batch.task, issue, facts, originals, plan: outcome.appliedPlan,
      proposalId: batch.proposalId, outputs: batch.outputs, actual: true };
    captureBatch(actual);
    await verify();
    return { ...outcome, actual };
  } catch {
    return { state: "partial", written: outcome.written };
  }
}

export function applicationNotice(outcome, proposalId) {
  const count = outcome.written.length;
  if (outcome.state === "applied") {
    return { level: "info", message: `Applied ${count} ${count === 1 ? "file" : "files"}. For independent advisory review of actual changes, request phasegent_delegate reviewer with proposalId ${proposalId}. Cannot apply again.` };
  }
  if (count) {
    return { level: "warning", message: `Partial or uncertain application. Written: ${outcome.written.join(", ")}. Inspect manually. No rollback. Do not retry.` };
  }
  const reason = outcome.state === "declined" ? "declined" : "failed";
  return { level: "warning", message: `Application ${reason} before any writes. Handle consumed.` };
}
