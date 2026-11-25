import type { ExtensionAPI } from "@oh-my-pi/pi-coding-agent";
import { fileURLToPath } from "node:url";
// The extension runs the same wrapper the skills use, so discovery sees the
// same instruction files on every host.

export default function (pi: ExtensionAPI) {
  const executable = fileURLToPath(new URL("./skills/haydn/scripts/haydn", import.meta.url));
  const treeId = /^(?:[0-9a-f]{40}|[0-9a-f]{64})$/i;
  const runId = /^[A-Za-z0-9][A-Za-z0-9_.-]*$/;
  pi.registerCommand("haydn", {
    description: "Discover repository commands, inspect a handoff, or compare two Git trees",
    handler: async (args, ctx) => {
      const fields = args.trim().split(/\s+/);
      const [first, second, third, fourth] = fields;
      const needsRun = first === "dependencies";
      const hasRun = (first === "complexity" || needsRun) && fields.length === 4 && runId.test(fourth);
      let argv: string[];
      let customType: string;
      if (first === "discover" && treeId.test(second)) {
        argv = ["discover", "--repo", ctx.cwd, "--policy-ref", second];
        if (fields.length > 2) argv.push(`--intent=${fields.slice(2).join(" ")}`);
        customType = "haydn-discovery";
      } else if ((first === "structural" || first === "complexity" || needsRun)
          && (hasRun || (!needsRun && fields.length === 3))
          && treeId.test(second) && treeId.test(third)) {
        argv = [first, "--repo", ctx.cwd, "--base", second, "--candidate", third];
        if (fourth) argv.push("--run", fourth);
        customType = `haydn-${first}`;
      } else if (fields.length === 2 && runId.test(first) && treeId.test(second)) {
        argv = ["handoff", "--repo", ctx.cwd, "--run", first, "--subject", second];
        customType = "haydn-handoff";
      } else {
        ctx.ui.notify("Use /haydn RUN_UUID TREE_ID, discover POLICY_TREE [INTENT], structural BASE_TREE CANDIDATE_TREE, complexity BASE_TREE CANDIDATE_TREE [RUN_UUID], or dependencies BASE_TREE CANDIDATE_TREE RUN_UUID", "warning");
        return;
      }
      const store = process.env.HAYDN_RUN_STORE;
      if (store && argv.includes("--run")) argv.push("--store", store);
      const result = await pi.exec(executable, argv, { cwd: ctx.cwd, timeout: first === "complexity" || needsRun ? 45000 : 30000 });
      if (result.code !== 0) {
        ctx.ui.notify(result.stderr.trim() || "Haydn inspection failed.", "error");
        return;
      }
      pi.sendMessage({ customType, content: result.stdout.trim(), display: true });
    },
  });
}
