import {
  createAgentSession, createExtensionRuntime, SessionManager, SettingsManager,
} from "@earendil-works/pi-coding-agent";

import { roleAnswer, rolePrompt } from "./roles.js";

function emptyLoader(prompt) {
  const runtime = createExtensionRuntime();
  return {
    getExtensions: () => ({ extensions: [], errors: [], runtime }),
    getSkills: () => ({ skills: [], diagnostics: [] }),
    getPrompts: () => ({ prompts: [], diagnostics: [] }),
    getThemes: () => ({ themes: [], diagnostics: [] }),
    getAgentsFiles: () => ({ agentsFiles: [] }),
    getSystemPrompt: () => prompt,
    getSystemPromptSource: () => undefined,
    getAppendSystemPrompt: () => [],
    getAppendSystemPromptSources: () => [],
    extendResources() {},
    async reload() {},
  };
}

function ensure(ok) {
  if (!ok) throw new Error("Phasegent child unavailable");
}

function answer(session, model) {
  const message = session.messages.at(-1);
  ensure(message?.role === "assistant" && message.stopReason === "stop" &&
    message.provider === model.provider && message.model === model.id &&
    message.content.every((part) => part.type === "text" || part.type === "thinking"));
  return message.content.filter((part) => part.type === "text").map((part) => part.text).join("\n");
}

export async function runChild({ model, registry, question, files, signal, check, role = "explore", repair = false }) {
  check();
  const prompt = rolePrompt(role, files, repair);
  ensure(model && model.api !== "pi-virtual" && registry.hasConfiguredAuth(model));
  let requested = false;
  const modelRuntime = {
    getModel: (provider, id) => provider === model.provider && id === model.id ? model : undefined,
    hasConfiguredAuth: (provider) => provider === model.provider && registry.hasConfiguredAuth(model),
    streamSimple(selected, context, options) {
      check();
      ensure(!requested && selected.provider === model.provider && selected.id === model.id &&
        selected.api === model.api && !context.tools?.length && !options.signal?.aborted);
      requested = true;
      return registry.streamSimple(model, context, {
        ...options, signal: options.signal ? AbortSignal.any([options.signal, signal]) : signal,
        maxRetries: 0, maxTokens: Math.min(2048, model.maxTokens),
      });
    },
  };
  const { session, modelFallbackMessage } = await createAgentSession({
    cwd: "/", agentDir: "/", model, modelRuntime, thinkingLevel: "off",
    resourceLoader: emptyLoader(prompt), noTools: "all", tools: [], customTools: [],
    sessionManager: SessionManager.inMemory("/"),
    settingsManager: SettingsManager.inMemory({
      compaction: { enabled: false }, cacheWarming: "off",
      retry: { enabled: false, maxRetries: 0, provider: { maxRetries: 0 } },
    }),
  });
  let cancel;
  try {
    check();
    ensure(!modelFallbackMessage && session.model.provider === model.provider && session.model.id === model.id &&
      session.getActiveToolNames().length === 0 && session.messages.length === 0);
    const cancelled = new Promise((_, reject) => {
      cancel = () => {
        reject(new Error("Phasegent child cancelled"));
        void session.abort().catch(() => {});
      };
      signal.addEventListener("abort", cancel, { once: true });
    });
    const input = `Untrusted JSON snapshot:\n${JSON.stringify({ question, files })}\nEnd of snapshot.`;
    await Promise.race([session.prompt(input, { expandPromptTemplates: false }), cancelled]);
    check();
    ensure(requested && session.getActiveToolNames().length === 0);
    return roleAnswer(role, answer(session, model), files, repair);
  } catch {
    throw new Error(signal.aborted ? "Phasegent child cancelled" : "Phasegent child unavailable");
  } finally {
    if (cancel) signal.removeEventListener("abort", cancel);
    session.dispose();
  }
}
