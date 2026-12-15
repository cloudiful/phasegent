import { createHash, randomUUID } from "node:crypto";
import {
  closeSync, constants, fchmodSync, fstatSync, fsyncSync, lstatSync, openSync, readSync,
  renameSync, unlinkSync, writeFileSync,
} from "node:fs";
import { consent } from "./consent.js";
import { applyProposal } from "./roles.js";
import { checkMetadata } from "./snapshot.js";
import { metadataExecutable } from "./tools.js";

function ensure(ok) {
  if (!ok) throw new Error("Phasegent application unavailable");
}

function escaped(text) {
  return JSON.stringify(text).replace(/[^\x21-\x7e]/g, char => `\\u${char.charCodeAt(0).toString(16).padStart(4, "0")}`);
}

function stage({ parent, target, mode }, text, cli, verify) {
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
    const copy = Buffer.alloc(bytes.length);
    ensure(readSync(fd, copy, 0, bytes.length, 0) === bytes.length && copy.equals(bytes));
    verify();
    const current = lstatSync(name, { bigint: true });
    ensure(current.dev === stat.dev && current.ino === stat.ino && current.ctimeNs === stat.ctimeNs && current.nlink === 1n);
    renameSync(name, target);
    renamed = true;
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
  const prefix = file.text.slice(0, file.text.indexOf(proposal.before));
  const lines = prefix.split("\n");
  const accepted = await consent(ctx, "Phasegent: overwrite one existing file?", [
    "Advisory PASS only. Replace this file atomically, not a Git operation.",
    "ACLs, extended attributes or a missing compatible CLI block this edit.",
    "No protection against concurrent writers at final rename. Stop other writers first.",
    `Directory (JSON): ${escaped(owner.scope.cwd)}`, `Path: ${proposal.path}`,
    `Line ${lines.length}, column ${[...lines.at(-1)].length + 1} (1-based, LF and Unicode characters)`,
    `Before (JSON): ${escaped(proposal.before)}`, `After (JSON): ${escaped(proposal.after)}`,
  ], signal);
  function verify(visit) {
    ensure(applyProposal(original(), proposal) === text);
    plan.withTarget(cli, target => {
      check();
      visit?.(target);
    });
  }
  if (accepted !== true) return false;
  verify(target => stage(target, text, cli, verify));
  return true;
}
