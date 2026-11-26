import { spawnSync } from "node:child_process";
import { fileURLToPath } from "node:url";
// Translates opencode events into the hook payload `haydn hook` reads
// (tests/fixtures/hooks/opencode.json) and runs the skills' wrapper.

const executable = fileURLToPath(new URL("../skills/haydn/scripts/haydn", import.meta.url));
const tools: Record<string, string> = { edit: "Edit", write: "Write", patch: "apply_patch", bash: "Bash" };

function decide(event: "stop" | "pre-tool-use", payload: Record<string, unknown>) {
  const store = process.env.HAYDN_RUN_STORE;
  const argv = ["hook", event, ...(store ? ["--store", store] : [])];
  const result = spawnSync(executable, argv, { input: JSON.stringify(payload), encoding: "utf8", timeout: 30000 });
  if (result.status !== 0 || !result.stdout.trim()) return undefined;
  const reply = JSON.parse(result.stdout);
  return reply.hookSpecificOutput?.permissionDecisionReason ?? (reply.decision === "block" ? reply.reason : undefined);
}

export const HaydnHooks = async ({ client, directory }: any) => {
  const held = new Set<string>();
  return {
    "tool.execute.before": async (input: any, output: any) => {
      const name = tools[input.tool];
      if (!name) return;
      const args = output.args ?? {};
      const reason = decide("pre-tool-use", {
        cwd: directory, hook_event_name: "PreToolUse", session_id: input.sessionID, tool_name: name,
        tool_input: { file_path: args.filePath ?? args.path, command: args.command ?? args.patchText },
      });
      if (reason) throw new Error(reason);
    },
    event: async ({ event }: any) => {
      if (event.type !== "session.idle") return;
      const session = event.properties.sessionID;
      const reason = decide("stop", {
        cwd: directory, hook_event_name: "Stop", session_id: session, stop_hook_active: held.has(session),
      });
      if (!reason) {
        held.delete(session);
        return;
      }
      held.add(session);
      await client.session.prompt({ path: { id: session }, body: { parts: [{ type: "text", text: reason }] } });
    },
  };
};
