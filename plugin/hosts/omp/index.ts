import type { ExtensionAPI } from "@oh-my-pi/pi-coding-agent";
import { spawnSync } from "node:child_process";
import { dirname } from "node:path";
import { fileURLToPath } from "node:url";
// The extension runs the same wrapper the skills use, so discovery sees the
// same instruction files on every host. It passes the arguments through
// unchanged: the CLI owns the grammar (ADR 0051).

// Split on whitespace, keeping single- or double-quoted words together.
function words(args: string): string[] {
  const result: string[] = [];
  let word = "";
  let quote = "";
  let started = false;
  for (const c of args) {
    if (quote) {
      if (c === quote) quote = "";
      else word += c;
    } else if (c === "'" || c === '"') {
      quote = c;
      started = true;
    } else if (c.trim() === "") {
      if (started) result.push(word);
      word = "";
      started = false;
    } else {
      word += c;
      started = true;
    }
  }
  if (started) result.push(word);
  return result;
}

// What `haydn hook` answered: hold or deny with a reason, or advise.
type Verdict = { block?: string; context?: string };
type Context = { cwd: string; agent?: { kind: string; id?: string }; sessionManager?: { getSessionId?(): string } };

// omp can load an extension twice and runs subagents' events in the same
// process, so a host event is answered once per process: a repeat gets the
// first answer back and runs no second `haydn hook`.
type Answer = { verdict: Verdict | undefined; expires: number };
const answers = ((globalThis as Record<symbol, unknown>)[Symbol.for("haydn.omp")] ??= new Map<string, Answer>()) as Map<string, Answer>;
function once(key: string | undefined, work: () => Verdict | undefined, window = Infinity) {
  if (!key) return work();
  const now = Date.now();
  const known = answers.get(key);
  if (known && known.expires > now) return known.verdict;
  const verdict = work();
  answers.set(key, { verdict, expires: now + window });
  if (answers.size > 512) answers.delete(answers.keys().next().value!);
  return verdict;
}

// The text of the last assistant message, which a detector reads and nothing keeps.
function replyOf(messages: unknown): string | undefined {
  const last = (messages as { role?: string; content?: unknown }[] | undefined)?.at(-1);
  if (last?.role !== "assistant") return undefined;
  if (typeof last.content === "string") return last.content;
  if (!Array.isArray(last.content)) return undefined;
  const text = last.content.filter((part: { type?: string }) => part?.type === "text").map((part: { text?: string }) => part.text ?? "").join("\n");
  return text || undefined;
}

export default function (pi: ExtensionAPI) {
  const executable = fileURLToPath(new URL("./skills/haydn/scripts/haydn", import.meta.url));
  pi.registerCommand("haydn", {
    description: "Run a Haydn command, such as status --run RUN_UUID or continue",
    handler: async (args, ctx) => {
      const argv = words(args);
      if (argv.length === 0) {
        ctx.ui.notify("Use /haydn COMMAND [ARGS], for example status --run RUN_UUID or continue --run RUN_UUID --request-id NEW_UUID --max-transitions N. /haydn help lists the commands.", "warning");
        return;
      }
      const result = await pi.exec(executable, argv, { cwd: ctx.cwd, timeout: 120000 });
      if (result.code !== 0) {
        ctx.ui.notify(result.stderr.trim() || `haydn ${argv[0]} failed.`, "error");
        return;
      }
      pi.sendMessage({ customType: `haydn-${argv[0]}`, content: result.stdout.trim(), display: true });
    },
  });

  // `haydn hook` reads the payload in tests/fixtures/hooks/omp.json.
  const tools: Record<string, string> = { edit: "Edit", write: "Write", bash: "Bash" };
  // `skills`: this host reports skill loads (a `read` of `skill://NAME`), so
  // a stop can say which skills a reply names without loading them.
  const root = dirname(dirname(dirname(dirname(executable))));
  const decide = (event: "stop" | "pre-tool-use" | "post-tool-use" | "user-prompt-submit" | "session-start", payload: Record<string, unknown>): Verdict | undefined => {
    const store = process.env.HAYDN_RUN_STORE;
    const argv = ["hook", event, ...(store ? ["--store", store] : []), ...(event === "stop" ? ["--skills"] : []), ...(event === "session-start" ? ["--answers"] : [])];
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
  };
  const sessionOf = (ctx: Context) => ctx.sessionManager?.getSessionId?.();
  // What a detector said, for the model's next turn: omp delivers it with the
  // next prompt, as the session-start advice is.
  const tell = (text: string | undefined) => {
    if (text) pi.sendMessage({ customType: "haydn-detect", content: text, display: true }, { deliverAs: "nextTurn" });
  };

  // Every agent's edits and commands are guarded, subagents included.
  pi.on("tool_call", async (event, ctx) => {
    const input = event.input as Record<string, unknown>;
    // A subagent about to launch (`task`): a detector may name a Haydn role; it never blocks.
    if (event.toolName === "task") {
      const id = event.toolCallId && `agent:${ctx.agent?.id}:${event.toolCallId}`;
      const detail = typeof input.name === "string" ? input.name : typeof input.task === "string" ? input.task.slice(0, 200) : "";
      once(id, () => {
        const verdict = decide("pre-tool-use", {
          cwd: ctx.cwd, hook_event_name: "PreToolUse", session_id: sessionOf(ctx), tool_name: "Agent", tool_use_id: event.toolCallId,
          // The task's own text is the subagent prompt: Haydn reads its packet hash and lints it, and keeps neither the text nor the model.
          tool_input: {
            subagent_type: typeof input.agent === "string" ? input.agent : undefined, description: detail,
            prompt: typeof input.task === "string" ? input.task : undefined,
            model: typeof input.model === "string" ? input.model : undefined,
          },
        });
        tell(verdict?.context);
        return verdict;
      });
      return;
    }
    const name = tools[event.toolName];
    if (!name) return;
    const id = event.toolCallId && `tool:${ctx.agent?.id}:${event.toolCallId}`;
    const verdict = once(id, () => {
      const verdict = decide("pre-tool-use", {
        cwd: ctx.cwd, hook_event_name: "PreToolUse", session_id: sessionOf(ctx), tool_name: name,
        tool_input: { file_path: input.path ?? input.file_path, command: input.command },
      });
      // What memory knows about the file about to be edited rides on the next turn.
      if (!verdict?.block) tell(verdict?.context);
      return verdict;
    });
    return verdict?.block ? { block: true, reason: verdict.block } : undefined;
  });

  // A finished edit, or a skill read: recorded, and a detector may speak.
  pi.on("tool_result", async (event, ctx) => {
    if (event.isError) return;
    const input = event.input as Record<string, unknown>;
    const path = String(input.path ?? input.file_path ?? "");
    const skill = event.toolName === "read" && path.startsWith("skill://") ? path.slice("skill://".length).split("/")[0] : undefined;
    const name = skill ? "Skill" : tools[event.toolName] === "Edit" || tools[event.toolName] === "Write" ? tools[event.toolName] : undefined;
    if (!name) return;
    const id = event.toolCallId && `post:${ctx.agent?.id}:${event.toolCallId}`;
    const verdict = once(id, () => decide("post-tool-use", {
      cwd: ctx.cwd, hook_event_name: "PostToolUse", session_id: sessionOf(ctx), tool_name: name, tool_use_id: event.toolCallId,
      tool_input: skill ? { skill } : { file_path: path },
    }));
    return verdict?.context ? { additionalContext: verdict.context } : undefined;
  });

  // What the user types, read for an answer to an approval request
  // (`approve ap-...` or `deny ap-...`); only the user's own input counts, and
  // nothing else reaches `haydn hook` as one.
  pi.on("input", async (event, ctx) => {
    if (event.source !== "interactive" || ctx.agent?.kind === "sub") return;
    const text = String(event.text ?? "");
    if (text.length > 200 || !/ap-[0-9a-f]{8}/i.test(text)) return;
    once(`answer:${sessionOf(ctx)}:${text}`, () => {
      const verdict = decide("user-prompt-submit", {
        cwd: ctx.cwd, hook_event_name: "UserPromptSubmit", session_id: sessionOf(ctx), prompt: text,
      });
      tell(verdict?.context);
      return verdict;
    }, 2000);
  });

  // Only the main agent's turn ends, and ends once: `agent_end` also fires
  // for each subagent and after `session_stop`, so it cannot hold a stop.
  pi.on("session_stop", async (event, ctx) => {
    if (ctx.agent?.kind === "sub") return;
    const last = event.messages?.at(-1) as { timestamp?: unknown } | undefined;
    const id = event.messages && `stop:${event.session_id}:${event.messages.length}:${last?.timestamp}:${event.stop_hook_active}`;
    const verdict = once(id, () => decide("stop", {
      cwd: ctx.cwd, hook_event_name: "Stop", session_id: event.session_id, stop_hook_active: event.stop_hook_active === true,
      last_assistant_message: replyOf(event.messages),
    }));
    return verdict?.block ? { decision: "block", reason: verdict.block } : undefined;
  });

  // A session's start, and its compaction, are the main agent's; the advice
  // rides on the next turn's context.
  const begin = (ctx: Context, source: "startup" | "compact", key: string, window: number) => {
    if (ctx.agent?.kind === "sub") return;
    once(key, () => {
      const verdict = decide("session-start", {
        cwd: ctx.cwd, hook_event_name: "SessionStart", session_id: sessionOf(ctx), source,
      });
      if (verdict?.context) pi.sendMessage({ customType: "haydn-handoff", content: verdict.context, display: true }, { deliverAs: "nextTurn" });
      return verdict;
    }, window);
  };
  pi.on("session_start", async (_event, ctx) => begin(ctx, "startup", `start:${sessionOf(ctx)}`, 5000));
  pi.on("session_compact", async (event, ctx) => {
    const entry = (event as { compactionEntry?: { id?: string } }).compactionEntry?.id;
    begin(ctx, "compact", `compact:${sessionOf(ctx)}:${entry ?? Date.now()}`, Infinity);
  });
}
