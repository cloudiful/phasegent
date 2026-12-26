import { agentRole, isSubagentSession } from "./roles.js";
import { SKILL_ROUTING_HINT } from "./skills.js";

const PROTOCOL_AGENTS = ["orchestrator", "executor", "reviewer", "explore"];
const descriptions = {
  orchestrator: "Coordinate Phasegent planning, delegation, review and delivery.",
  executor: "Implement one delegated Phasegent phase.",
  reviewer: "Independently verify a Phasegent implementation.",
  explore: "Perform read-only Phasegent reconnaissance.",
};

// Only the stock OpenCode 2.6.7 explorer needs an exception to its blanket deny.
const stockReads = ["read:*.env:ask", "read:*.env.*:ask", "read:*.env.example:allow"];
const stockExplore = [
  "*:*:allow", ...stockReads, "*:*:deny", "shell:*:allow", "grep:*:allow",
  "glob:*:allow", "webfetch:*:allow", "websearch:*:allow", "read:*:allow",
  ...stockReads, "subagent:*:deny", "external_directory:*:allow",
];

export function configureAgents(editor) {
  if (typeof editor?.update !== "function") return;
  for (const id of PROTOCOL_AGENTS) {
    editor.update(id, (agent) => {
      agent.description ??= descriptions[id];
      agent.mode = id === "orchestrator" ? "primary" : "subagent";
      if (id === "orchestrator") return;
      const rules = agent.permissions ??= [];
      const deny = (action) => rules.push({ action, resource: "*", effect: "deny" });
      if (id === "explore") {
        if (rules.length === stockExplore.length && rules.every(({ action, resource, effect }, i) =>
          `${action}:${resource}:${effect}` === stockExplore[i])) {
          rules.push({ action: "skill", resource: "phasegent", effect: "allow" });
        }
        deny("edit");
        deny("subagent");
      } else {
        const restricted = rules.some(({ action, effect }) => effect !== "allow" &&
          (action.toLowerCase() === "subagent" || /[*?]/.test(action)));
        const permitted = rules.some(({ action, resource, effect }) => effect === "allow" &&
          (action === "*" || action === "subagent") && (resource === "*" || resource === "explore"));
        deny("subagent");
        if (permitted && !restricted) rules.push({ action: "subagent", resource: "explore", effect: "allow" });
      }
      deny("question");
    });
  }
}

// Global and agent config can append rules after the registry transform.
export function restrictChildren(event) {
  if (!isSubagentSession(event)) return;
  const explore = agentRole(event) === "explore";
  if (event.action === "question" || (explore && event.action === "edit") ||
    (event.action === "subagent" && (explore || event.resources?.length !== 1 || event.resources[0] !== "explore"))) {
    event.effect = "deny";
  }
}

export function isProtocolAgent(agentId) {
  return typeof agentId === "string" && PROTOCOL_AGENTS.includes(agentId.toLowerCase());
}

// Setting agent.system would suppress OpenCode's model-specific base prompt.
export function appendSkillHint(event) {
  if (!isProtocolAgent(event.agent) || !Array.isArray(event.system)) return;
  if (event.system.some((part) => part.text === SKILL_ROUTING_HINT)) return;
  event.system.push({ type: "text", text: SKILL_ROUTING_HINT });
}
