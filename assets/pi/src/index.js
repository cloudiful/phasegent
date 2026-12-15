import { runChild } from "./child.js";
import { createDelegation } from "./delegation.js";
import { createPiIdentity } from "./identity.js";
import { createIsolation } from "./isolate.js";
import { createTool, hostConflict } from "./tools.js";

export default function phasegent(pi) {
  const identity = createPiIdentity();
  const delegation = createDelegation(runChild, hostConflict);
  const isolation = createIsolation();
  function revoke() {
    isolation.cancel();
    delegation.clear();
    identity.revoke();
  }
  pi.on("session_start", revoke);
  pi.on("session_shutdown", revoke);
  pi.on("model_select", () => {
    isolation.cancel();
    delegation.clear();
    identity.cancelPending();
  });
  pi.registerCommand("phasegent", {
    description: "Phasegent: status (default), authorize, revoke, cancel, isolate <issue>, apply <proposalId>",
    async handler(args, ctx) {
      const action = args.trim();
      let message = "";
      if (hostConflict(ctx)) {
        revoke();
        message = "Conflicting host identity. ";
      } else if (action === "authorize") {
        try {
          if (!(await identity.authorize(ctx))) message = "Authorization declined or unavailable. ";
        } catch {
          message = "Confirmation unavailable. ";
        }
      } else if (action === "revoke") {
        revoke();
      } else if (action === "cancel") {
        isolation.cancel();
        delegation.cancel();
      } else if (action.startsWith("isolate ")) {
        const result = await isolation.isolate(action.slice(8), ctx);
        ctx.ui.notify(result, result.startsWith("Created ") ? "info" : "warning");
        return;
      } else if (action.startsWith("apply ")) {
        const applied = await delegation.apply(action.slice(6), ctx);
        if (applied?.message) {
          ctx.ui.notify(applied.message, applied.level);
          return;
        }
        ctx.ui.notify(applied ? "Proposal applied to one file." : "Application declined or unavailable. Check /phasegent status.",
          applied ? "info" : "warning");
        return;
      } else if (action && action !== "status") {
        message = "Use /phasegent [status|authorize|revoke|cancel|isolate <issue>|apply <proposalId>]. ";
      }
      const status = identity.isAuthorized(ctx) ? "authorized" : "not authorized";
      ctx.ui.notify(
        `${message}Phasegent: ${status}. Read-only issues, comments and records for this persisted primary TUI session only. No shell roles. Each delegation requires separate approval. ${delegation.status(ctx)}`,
        message ? "warning" : "info",
      );
    },
  });
  pi.registerTool(createTool(identity));
  for (const tool of delegation.tools) pi.registerTool(tool);
}
