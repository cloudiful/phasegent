import { consent, visible } from "./consent.js";
import {
  BROKER_ADDR_ENV,
  BROKER_TOKEN_ENV,
  createIdentityBroker,
} from "../../opencode/src/broker.js";

function nonblank(value) {
  return typeof value === "string" && value.trim().length > 0;
}

export function session(ctx) {
  if (ctx?.mode !== "tui" || ctx.hasUI !== true) return null;
  const manager = ctx.sessionManager;
  const id = manager?.getSessionId?.();
  const file = manager?.getSessionFile?.();
  const header = manager?.getHeader?.();
  const cwd = ctx.cwd;
  if (!nonblank(id) || id.trim() !== id || !nonblank(file) || !nonblank(cwd)) return null;
  if (header?.id !== id || header.parentSession !== undefined) return null;
  return { id, file, cwd };
}

export function matches(expected, ctx) {
  const current = session(ctx);
  return current?.id === expected.id && current.file === expected.file && current.cwd === expected.cwd;
}

export function confirmProvider(ctx, scope, signal) {
  if (!visible(scope.cwd, 512)) return false;
  return consent(ctx, "Authorize Phasegent orchestrator?", [
    "Allow provider reads in this Pi session until revoked or the session ends?",
    `Directory: ${scope.cwd}`,
    "Remote issues, comments and records go to the current model.",
    "Pagination limits returned items, not necessarily provider downloads.",
    "Reads may upgrade config and initialize or update stores and indexes, including PostgreSQL.",
    "No shell or delegation access.",
  ], signal);
}

export function createPiIdentity() {
  let generation = 0;
  let active = null;
  let pending;

  function cancelPending() {
    generation++;
    pending?.abort();
  }

  function revoke() {
    cancelPending();
    active?.broker.stop();
    active = null;
  }

  async function authorize(ctx) {
    revoke();
    const attempt = generation;
    const scope = session(ctx);
    if (!scope) return false;
    const controller = new AbortController();
    pending = controller;
    const signal = ctx.signal ? AbortSignal.any([controller.signal, ctx.signal]) : controller.signal;
    try {
      if (!await confirmProvider(ctx, scope, signal)) return false;
    } finally {
      if (pending === controller) pending = undefined;
    }
    if (signal.aborted || attempt !== generation || !matches(scope, ctx)) return false;
    const broker = createIdentityBroker();
    try {
      const address = await broker.start();
      if (!address || signal.aborted || attempt !== generation || !matches(scope, ctx)) return false;
      active = { scope, broker, address, calls: new Set() };
      return true;
    } finally {
      if (active?.broker !== broker) broker.stop();
    }
  }

  function isAuthorized(ctx) {
    if (!active) return false;
    if (matches(active.scope, ctx)) return true;
    revoke();
    return false;
  }

  async function withGrant(ctx, callId, callback) {
    if (!isAuthorized(ctx) || !nonblank(callId) || active.calls.has(callId)) {
      throw new Error("Phasegent tool call not authorized");
    }
    const { scope, broker, address, calls } = active;
    const token = broker.mint("orchestrator", scope.id, callId);
    if (!token) throw new Error("Phasegent credential unavailable");
    calls.add(callId);
    try {
      const result = await callback({
        PI_SESSION_ID: scope.id,
        PHASEGENT_SESSION_ID: scope.id,
        [BROKER_ADDR_ENV]: address,
        [BROKER_TOKEN_ENV]: token,
      });
      if (active?.broker !== broker || !isAuthorized(ctx)) {
        throw new Error("Phasegent access expired");
      }
      return result;
    } finally {
      broker.revokeToolCall(callId);
      calls.delete(callId);
    }
  }

  return { authorize, revoke, cancelPending, isAuthorized, withGrant };
}
