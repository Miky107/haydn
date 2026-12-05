import { spawnSync } from "node:child_process";
import { dirname } from "node:path";
import { fileURLToPath } from "node:url";
// Translates opencode events into the hook payload `haydn hook` reads
// (tests/fixtures/hooks/opencode.json) and runs the skills' wrapper. One
// default export serves both plugin generations: `setup` is the 2.x entry
// point and `server` the 1.x one; each calls the same `behaviour`.

const executable = fileURLToPath(new URL("../skills/haydn/scripts/haydn", import.meta.url));
const root = dirname(dirname(dirname(dirname(executable))));
const tools: Record<string, string> = { edit: "Edit", write: "Write", patch: "apply_patch", shell: "Bash", bash: "Bash" };
// What a finished tool call records: an edit, or a skill the `skill` tool loaded.
const edits = new Set(["edit", "write", "patch"]);

// What `haydn hook` answered: hold or deny with a reason, or advise.
type Verdict = { block?: string; context?: string };
type Answer = { verdict: Verdict | undefined; expires: number };

// A host can load a plugin twice, and its events carry no id, so an event
// is answered once per process within a window: a repeat gets the first
// answer back and runs no second `haydn hook`. `held` is the sessions a
// stop hook has already held once.
const shared = ((globalThis as Record<symbol, unknown>)[Symbol.for("haydn.opencode")] ??= {
  answers: new Map<string, Answer>(),
  held: new Set<string>(),
  questions: new Map<string, string[]>(),
}) as { answers: Map<string, Answer>; held: Set<string>; questions: Map<string, string[]> };

function once(key: string | undefined, work: () => Verdict | undefined, window = Infinity) {
  if (!key) return { verdict: work(), fresh: true };
  const now = Date.now();
  const known = shared.answers.get(key);
  if (known && known.expires > now) return { verdict: known.verdict, fresh: false };
  const verdict = work();
  shared.answers.set(key, { verdict, expires: now + window });
  if (shared.answers.size > 512) shared.answers.delete(shared.answers.keys().next().value!);
  return { verdict, fresh: true };
}

function decide(event: "stop" | "pre-tool-use" | "post-tool-use" | "user-prompt-submit" | "session-start", payload: Record<string, unknown>, answers = false): Verdict | undefined {
  const store = process.env.HAYDN_RUN_STORE;
  // `--skills`: this host reports skill loads, so a stop can say which skills a reply names unloaded.
  const argv = ["hook", event, ...(store ? ["--store", store] : []), ...(event === "stop" ? ["--skills"] : []), ...(event === "session-start" && answers ? ["--answers"] : [])];
  const result = spawnSync(executable, argv, {
    input: JSON.stringify(payload), encoding: "utf8", timeout: 30000, env: { ...process.env, HAYDN_PLUGIN_ROOT: root },
  });
  if (result.status !== 0 || !result.stdout.trim()) return undefined;
  try {
    const reply = JSON.parse(result.stdout);
    const block = reply.hookSpecificOutput?.permissionDecisionReason ?? (reply.decision === "block" ? reply.reason : undefined);
    if (block) return { block };
    const context = reply.hookSpecificOutput?.additionalContext;
    return context ? { context } : undefined;
  } catch {
    return undefined;
  }
}

// What a plugin generation gives `behaviour`: a session's directory and
// whether it is a main session, and a way to put text in front of the model.
type Host = {
  session(id: string): Promise<{ main: boolean; directory: string }>;
  say(id: string, text: string, reply: boolean): Promise<unknown>;
  // This generation reports what the user types, so an approval can be asked for in the chat.
  answers: boolean;
};

function behaviour(host: Host) {
  return {
    // Every session's edits and commands are guarded, subagents' included.
    async guard(sessionID: string, tool: string, id: string | undefined, args: Record<string, any>) {
      // A subagent about to launch: a detector may name a Haydn role; it never blocks.
      if (tool === "task") {
        const { directory } = await host.session(sessionID);
        const { verdict, fresh } = once(id && `agent:${id}`, () => decide("pre-tool-use", {
          cwd: directory, hook_event_name: "PreToolUse", session_id: sessionID, tool_name: "Agent", tool_use_id: id,
          // The task's prompt carries the packet hash Haydn looks for, and the model it was asked to run on, when named.
          tool_input: {
            subagent_type: args.subagent_type, description: args.description,
            prompt: typeof args.prompt === "string" ? args.prompt : undefined,
            model: typeof args.model === "string" ? args.model : undefined,
          },
        }));
        if (fresh && verdict?.context) await host.say(sessionID, verdict.context, false);
        return undefined;
      }
      const name = tools[tool];
      if (!name) return undefined;
      const { directory } = await host.session(sessionID);
      const { verdict, fresh } = once(id && `tool:${id}`, () => decide("pre-tool-use", {
        cwd: directory, hook_event_name: "PreToolUse", session_id: sessionID, tool_name: name,
        tool_input: { file_path: args.filePath ?? args.path, command: args.command ?? args.patchText },
      }));
      // What memory knows about the file about to be edited goes in front of the model.
      if (!verdict?.block && fresh && verdict?.context) await host.say(sessionID, verdict.context, false);
      return verdict?.block;
    },
    // A finished edit or a loaded skill is recorded, and a detector may speak.
    async record(sessionID: string, tool: string, id: string | undefined, args: Record<string, any>) {
      const skill = tool === "skill" && typeof args.name === "string" ? args.name : undefined;
      const name = skill ? "Skill" : edits.has(tool) ? tools[tool] : undefined;
      if (!name) return;
      const { directory } = await host.session(sessionID);
      const { verdict, fresh } = once(id && `post:${id}`, () => decide("post-tool-use", {
        cwd: directory, hook_event_name: "PostToolUse", session_id: sessionID, tool_name: name, tool_use_id: id,
        tool_input: skill ? { skill } : { file_path: args.filePath ?? args.path, command: args.patchText },
      }));
      if (fresh && verdict?.context) await host.say(sessionID, verdict.context, false);
    },
    // A main session's start, and its compaction; the advice goes in front of the model.
    async start(sessionID: string, source: "startup" | "compact") {
      const { main, directory } = await host.session(sessionID);
      if (!main) return;
      const { verdict, fresh } = once(`${source}:${sessionID}`, () => decide("session-start", {
        cwd: directory, hook_event_name: "SessionStart", session_id: sessionID, source,
      }, host.answers), source === "startup" ? Infinity : 5000);
      if (fresh && verdict?.context) await host.say(sessionID, verdict.context, false);
    },
    // What the user typed reaches `haydn hook` as on Claude Code: an approval
    // answer, and the last turn to quote.
    async answer(sessionID: string, text: string) {
      if (!text.trim()) return;
      const { main, directory } = await host.session(sessionID);
      if (!main) return;
      const { verdict, fresh } = once(`answer:${sessionID}:${text}`, () => decide("user-prompt-submit", {
        cwd: directory, hook_event_name: "UserPromptSubmit", session_id: sessionID, prompt: text,
      }), 2000);
      if (fresh && verdict?.context) await host.say(sessionID, verdict.context, false);
    },
    // The user's answers to a question the agent asked (`question.asked`, then
    // `question.replied`), recorded as the ruling an `AskUserQuestion` answer is.
    async asked(requestID: string, questions: { question?: string }[]) {
      shared.questions.set(requestID, questions.map((item) => String(item.question ?? "")));
      if (shared.questions.size > 64) shared.questions.delete(shared.questions.keys().next().value!);
    },
    async replied(sessionID: string, requestID: string, replies: string[][]) {
      const texts = shared.questions.get(requestID);
      shared.questions.delete(requestID);
      if (!texts) return;
      const { main, directory } = await host.session(sessionID);
      if (!main) return;
      const answers: Record<string, string[]> = {};
      texts.forEach((text, index) => { if (text && replies[index]) answers[text] = replies[index]; });
      if (Object.keys(answers).length === 0) return;
      const { verdict, fresh } = once(`question:${requestID}`, () => decide("post-tool-use", {
        cwd: directory, hook_event_name: "PostToolUse", session_id: sessionID, tool_name: "AskUserQuestion", tool_use_id: requestID,
        tool_input: { questions: texts.map((question) => ({ question })) }, tool_response: { answers },
      }));
      if (fresh && verdict?.context) await host.say(sessionID, verdict.context, false);
    },
    // A main session going idle; a hold sends the reason back as the next turn.
    async stop(sessionID: string) {
      const { main, directory } = await host.session(sessionID);
      if (!main) return;
      const { verdict, fresh } = once(`stop:${sessionID}`, () => decide("stop", {
        cwd: directory, hook_event_name: "Stop", session_id: sessionID, stop_hook_active: shared.held.has(sessionID),
      }), 1500);
      if (!fresh) return;
      if (!verdict?.block) {
        shared.held.delete(sessionID);
        return;
      }
      shared.held.add(sessionID);
      await host.say(sessionID, verdict.block, true);
    },
  };
}

// opencode 2.x: tool and session hooks, and the event stream.
async function setup(context: any) {
  const known = new Map<string, { main: boolean; directory: string }>();
  const behave = behaviour({
    async session(id) {
      let info = known.get(id);
      if (!info) {
        const record = await context.session.get({ sessionID: id }).catch(() => undefined);
        info = { main: !record?.parentID, directory: record?.location?.directory ?? context.location.directory };
        if (record) known.set(id, info);
      }
      return info;
    },
    say: (id, text) => context.session.synthetic({ sessionID: id, text, metadata: { source: "haydn" } }).catch(() => undefined),
    answers: false,
  });
  await context.tool.hook("execute.before", async (call: any) => {
    const reason = await behave.guard(call.sessionID, call.tool, call.id, call.input ?? {});
    if (reason) throw new Error(reason);
  });
  await context.tool.hook("execute.after", async (call: any) => {
    if (call.status !== "completed") return;
    await behave.record(call.sessionID, call.tool, call.id, call.input ?? {});
  });
  // A session is new to the plugin at its first prompt, which the advice then joins.
  await context.session.hook("prompt", ({ sessionID }: any) => {
    shared.held.delete(sessionID);
    return behave.start(sessionID, "startup");
  });
  await context.session.hook("experimental.idle", ({ sessionID }: any) => behave.stop(sessionID));
  const stream = new AbortController();
  (async () => {
    for await (const event of context.event.subscribe({ signal: stream.signal })) {
      if (event.type === "session.compaction.ended") await behave.start(event.data.sessionID, "compact");
      else if (event.type === "question.asked") await behave.asked(event.data.id, event.data.questions ?? []);
      else if (event.type === "question.replied") await behave.replied(event.data.sessionID, event.data.requestID, event.data.answers ?? []);
    }
  })().catch(() => undefined);
  return () => stream.abort();
}

// opencode 1.x.
async function server({ client, directory }: any) {
  const behave = behaviour({
    async session(id) {
      const record = (await client.session.get({ path: { id } }).catch(() => undefined))?.data;
      return { main: !record?.parentID, directory };
    },
    say: (id, text, reply) => client.session.prompt({ path: { id }, body: { noReply: !reply, parts: [{ type: "text", text }] } }).catch(() => undefined),
    answers: true,
  });
  return {
    "chat.message": async (input: any, output: any) => {
      const typed = (output.parts ?? []).filter((part: any) => part.type === "text" && !part.synthetic && !part.ignored);
      await behave.answer(input.sessionID, typed.map((part: any) => part.text).join("\n"));
    },
    "tool.execute.before": async (input: any, output: any) => {
      const reason = await behave.guard(input.sessionID, input.tool, input.callID, output.args ?? {});
      if (reason) throw new Error(reason);
    },
    "tool.execute.after": async (input: any) => {
      await behave.record(input.sessionID, input.tool, input.callID, input.args ?? {});
    },
    event: async ({ event }: any) => {
      if (event.type === "session.created") await behave.start(event.properties.info.id, "startup");
      else if (event.type === "session.compacted") await behave.start(event.properties.sessionID, "compact");
      else if (event.type === "session.idle") await behave.stop(event.properties.sessionID);
      else if (event.type === "question.asked") await behave.asked(event.properties.id, event.properties.questions ?? []);
      else if (event.type === "question.replied") await behave.replied(event.properties.sessionID, event.properties.requestID, event.properties.answers ?? []);
    },
  };
}

export default { id: "haydn", server, setup };
