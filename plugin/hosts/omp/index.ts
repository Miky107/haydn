import type { ExtensionAPI } from "@oh-my-pi/pi-coding-agent";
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
}
