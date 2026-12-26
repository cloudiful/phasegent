export async function registerCommands({ command, session }) {
  if (typeof command?.transform !== "function" || typeof command.list !== "function" ||
      typeof session?.get !== "function" || typeof session.switchAgent !== "function" ||
      typeof session.prompt !== "function") return;
  const { data } = await command.list();
  if (!Array.isArray(data)) return;
  const taken = new Set(data.map(({ name }) => name));
  return command.transform((editor) => {
    if (typeof editor?.add !== "function") return;
    function add(name, description) {
      if (taken.has(name)) return;
      editor.add({
        name,
        description,
        async execute({ sessionID, prompt, delivery }) {
          const current = await session.get({ sessionID });
          const info = current?.data ?? current;
          if (info?.id !== sessionID || info.parentID) throw new Error("Phasegent requires a primary session");
          await session.switchAgent({ sessionID, agent: "orchestrator" });
          await session.prompt({
            ...prompt, sessionID, delivery,
            text: `${description} Load the phasegent skill. This command grants no additional authority.\n\n${prompt.text}`,
          });
        },
      });
    }
    add("orchestrate", "Coordinate the requested work with Phasegent.");
    add(taken.has("review") ? "phasegent-review" : "review", "Coordinate an independent Phasegent review.");
  });
}
