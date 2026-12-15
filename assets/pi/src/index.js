import { runChild } from "./child.js";
import { createExplore } from "./explore.js";
import { createPiIdentity } from "./identity.js";
import { createTool, hostConflict } from "./tools.js";

export default function phasegent(pi) {
  const identity = createPiIdentity();
  const explore = createExplore(runChild, hostConflict);
  function revoke() {
    explore.cancel();
    identity.revoke();
  }
  pi.on("session_start", revoke);
  pi.on("session_shutdown", revoke);
  pi.on("model_select", () => {
    explore.cancel();
    identity.cancelPending();
  });
  pi.registerCommand("phasegent", {
    description: "Phasegent read access: status (default), authorize, revoke",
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
      } else if (action && action !== "status") {
        message = "Use /phasegent [authorize|revoke]. ";
      }
      const status = identity.isAuthorized(ctx) ? "authorized" : "not authorized";
      ctx.ui.notify(
        `${message}Phasegent: ${status}. Read-only issues, comments and records for this persisted primary TUI session only. No shell roles. Snapshot Explore requires separate approval each time.`,
        message ? "warning" : "info",
      );
    },
  });
  pi.registerTool(createTool(identity));
  pi.registerTool(explore.tool);
}
