import { SKILL_ROUTING_HINT } from "./skills.js";

const PROTOCOL_AGENTS = ["orchestrator", "executor", "reviewer", "explore"];

export function isProtocolAgent(agentId) {
  return typeof agentId === "string" && PROTOCOL_AGENTS.includes(agentId.toLowerCase());
}

// Setting agent.system would suppress OpenCode's model-specific base prompt.
export function appendSkillHint(event) {
  if (!isProtocolAgent(event.agent) || !Array.isArray(event.system)) return;
  if (event.system.some((part) => part.text === SKILL_ROUTING_HINT)) return;
  event.system.push({ type: "text", text: SKILL_ROUTING_HINT });
}
