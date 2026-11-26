import type { ExtensionAPI } from "@oh-my-pi/pi-coding-agent";
import { spawnSync } from "node:child_process";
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
  const decide = (event: "stop" | "pre-tool-use", payload: Record<string, unknown>) => {
    const store = process.env.HAYDN_RUN_STORE;
    const argv = ["hook", event, ...(store ? ["--store", store] : [])];
    const result = spawnSync(executable, argv, { input: JSON.stringify(payload), encoding: "utf8", timeout: 30000 });
    if (result.status !== 0 || !result.stdout.trim()) return undefined;
    const reply = JSON.parse(result.stdout);
    return reply.hookSpecificOutput?.permissionDecisionReason ?? (reply.decision === "block" ? reply.reason : undefined);
  };
  pi.on("tool_call", async (event, ctx) => {
    const name = tools[event.toolName];
    if (!name) return;
    const input = event.input as Record<string, unknown>;
    const reason = decide("pre-tool-use", {
      cwd: ctx.cwd, hook_event_name: "PreToolUse", tool_name: name,
      tool_input: { file_path: input.path ?? input.file_path, command: input.command },
    });
    return reason ? { block: true, reason } : undefined;
  });
  let held = false;
  pi.on("agent_end", async (_event, ctx) => {
    const reason = decide("stop", { cwd: ctx.cwd, hook_event_name: "Stop", stop_hook_active: held });
    held = reason !== undefined;
    if (reason) pi.sendUserMessage(reason, { deliverAs: "followUp" });
  });
}
