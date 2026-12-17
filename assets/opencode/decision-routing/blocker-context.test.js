import { expect, test } from "bun:test";
import plugin from "../phasegent-worktree.js";

test("generated plugin preserves the model prompt and appends one routing hint per protocol request", () => {
  const { appendSkillHint, SKILL_ROUTING_HINT } = plugin.redirect;
  for (const agent of ["executor", "reviewer", "explore", "orchestrator", "general"]) {
    const base = { type: "text", text: `Host ${agent} instructions.` };
    const event = { agent, system: [{ ...base }] };
    appendSkillHint(event);
    appendSkillHint(event);
    expect(event.system).toEqual(agent === "general"
      ? [base]
      : [base, { type: "text", text: SKILL_ROUTING_HINT }]);
  }
});
