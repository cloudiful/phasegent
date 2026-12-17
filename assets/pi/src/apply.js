import { createHash, randomUUID } from "node:crypto";
import {
  closeSync, constants, fchmodSync, fstatSync, fsyncSync, lstatSync, openSync, readSync,
  renameSync, unlinkSync, writeFileSync,
} from "node:fs";
import { consent } from "./consent.js";
import { applyProposal } from "./roles.js";
import { checkMetadata, checkOutputs, prepareSnapshot } from "./snapshot.js";
import { metadataExecutable } from "./tools.js";

function ensure(ok) {
  if (!ok) throw new Error("Phasegent application unavailable");
}

function escaped(text) {
  return JSON.stringify(text).replace(/[^\x21-\x7e]/g, char => `\\u${char.charCodeAt(0).toString(16).padStart(4, "0")}`);
}

function stage({ parent, target, mode }, text, cli, visit) {
  const name = `${parent}/.phasegent-${randomUUID()}`;
  const bytes = Buffer.from(text);
  const fd = openSync(name, constants.O_RDWR | constants.O_CREAT | constants.O_EXCL | constants.O_NOFOLLOW, 0o600);
  let renamed = false;
  try {
    checkMetadata(cli, fd, fstatSync(fd, { bigint: true }));
    writeFileSync(fd, bytes);
    fchmodSync(fd, mode);
    fsyncSync(fd);
    const stat = fstatSync(fd, { bigint: true });
    ensure(stat.isFile() && stat.nlink === 1n && stat.uid === BigInt(process.getuid()) &&
      stat.gid === BigInt(process.getgid()) && Number(stat.mode & 0o7777n) === mode && stat.size === BigInt(bytes.length));
    checkMetadata(cli, fd, stat);
    function verify() {
      const copy = Buffer.alloc(bytes.length);
      ensure(readSync(fd, copy, 0, bytes.length, 0) === bytes.length && copy.equals(bytes));
      const current = lstatSync(name, { bigint: true });
      ensure(current.dev === stat.dev && current.ino === stat.ino && current.ctimeNs === stat.ctimeNs && current.nlink === 1n);
    }
    verify();
    visit({ verify, commit() {
      verify();
      renameSync(name, target);
      renamed = true;
    } });
  } finally {
    try {
      if (!renamed) {
        const stat = fstatSync(fd, { bigint: true });
        const current = lstatSync(name, { bigint: true });
        if (current.dev === stat.dev && current.ino === stat.ino) unlinkSync(name);
      }
    } finally {
      closeSync(fd);
    }
  }
}

export function digest(file) {
  return createHash("sha256").update(file.text).digest("hex");
}

export async function confirmEdit(ctx, candidate, signal, check) {
  const { plan, proposal, owner } = candidate;
  function original() {
    check();
    const [file] = plan.capture();
    ensure(digest(file) === candidate.digest);
    return file;
  }
  const file = original();
  const text = applyProposal(file, proposal);
  const cli = metadataExecutable(owner.scope.cwd);
  plan.withTarget(cli);
  const accepted = await consent(ctx, "Phasegent: overwrite one existing file?", [
    "Advisory PASS only. Replace this file atomically, not a Git operation.",
    "ACLs, extended attributes or a missing compatible CLI block this edit.",
    "No protection against concurrent writers at final rename. Stop other writers first.",
    ...disclosure(owner.scope.cwd, file, proposal),
  ], signal);
  function verify(visit) {
    ensure(applyProposal(original(), proposal) === text);
    plan.withTarget(cli, target => {
      check();
      visit?.(target);
    });
  }
  if (accepted !== true) return false;
  verify(target => stage(target, text, cli, staged => {
    verify();
    staged.commit();
  }));
  return true;
}

function disclosure(cwd, file, proposal) {
  const lines = file.text.slice(0, file.text.indexOf(proposal.before)).split("\n");
  return [
    `Directory (JSON): ${escaped(cwd)}`, `Path: ${proposal.path}`,
    `Line ${lines.length}, column ${[...lines.at(-1)].length + 1} (1-based, LF and Unicode characters)`,
    `Before (JSON): ${escaped(proposal.before)}`, `After (JSON): ${escaped(proposal.after)}`,
  ];
}

export async function confirmBatch(ctx, candidate, signal, check, verifyScope) {
  const written = [];
  try {
    const { plan, proposal, owner, issue } = candidate;
    const originals = candidate.preimage ?? candidate.originals;
    const cwd = owner.scope.cwd;
    const paths = plan.files;
    const count = paths.length;
    ensure(plan.cwd === cwd && Number.isSafeInteger(issue) && issue > 0 && count >= 2 && count <= 4 &&
      Array.isArray(originals) && originals.length === count && Array.isArray(proposal.edits) && proposal.edits.length === count);
    function active() {
      check();
      ensure(!signal.aborted);
    }
    active();
    const cli = metadataExecutable(cwd);
    const files = plan.capture();
    const edits = proposal.edits.map(edit => candidate.repair && edit === null ? null : { ...edit });
    const changed = edits.flatMap((edit, index) => edit ? [index] : []);
    ensure(changed.length > 0);
    const outputs = files.map((file, i) => {
      ensure(file.path === originals[i].path && file.text === originals[i].text);
      plan.withTarget(cli, undefined, i);
      return edits[i] === null ? file.text : applyProposal(file, edits[i]);
    });
    checkOutputs(outputs);
    await verifyScope();
    for (const [slot, i] of changed.entries()) {
      active();
      const file = files[i];
      const accepted = await consent(ctx, `Phasegent: issue #${issue}, overwrite file ${slot + 1}/${changed.length}?`, [
        "Advisory PASS only. No writes until ALL files approved. Not a Git operation.",
        "Individual atomic renames only. Partial application possible. No rollback.",
        "No protection against concurrent writers at final rename. Stop other writers first.",
        ...disclosure(cwd, file, edits[i]),
      ], signal);
      if (accepted !== true) return { state: "declined", written };
    }
    function original(i, visit) {
      active();
      ensure(plan.captureAt(i).text === files[i].text);
      plan.withTarget(cli, visit, i);
    }
    const stages = [];
    function stageAll(slot) {
      if (slot < changed.length) {
        const i = changed[slot];
        original(i, target => stage(target, outputs[i], cli, staged => {
          stages[i] = staged;
          stageAll(slot + 1);
        }));
        return;
      }
      for (const index of changed) {
        for (let j = count - 1; j >= 0; j--) {
          if (j <= index && edits[j] !== null) continue;
          stages[j]?.verify();
          original(j);
        }
        stages[index].verify();
        original(index);
        active();
        stages[index].commit();
        written.push(paths[index]);
      }
    }
    active();
    await verifyScope();
    stageAll(0);
    active();
    const appliedPlan = prepareSnapshot(cwd, paths);
    edits.forEach((edit, i) => { if (edit === null) original(i); });
    const after = appliedPlan.capture();
    ensure(after.every((file, i) => file.text === outputs[i]));
    active();
    return { state: "applied", written, appliedPlan };
  } catch {
    return { state: written.length ? "partial" : "failed", written };
  }
}
