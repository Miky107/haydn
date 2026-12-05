// Drives a host shim with a fake host and a stub `haydn`, and prints what
// the stub was asked and what the host was told, per scenario, as JSON.
// usage: node host_shims.mjs PACKAGE_DIR omp|opencode
import { readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { pathToFileURL } from "node:url";

const [, , dir, host] = process.argv;
const log = process.env.STUB_LOG;

let clock = 1_000_000;
Date.now = () => clock;
const tick = (ms) => { clock += ms; };

const REPLIES = {
  deny: { hookSpecificOutput: { hookEventName: "PreToolUse", permissionDecision: "deny", permissionDecisionReason: "outside the scope" } },
  hold: { decision: "block", reason: "verification test is missing" },
  advise: { hookSpecificOutput: { hookEventName: "SessionStart", additionalContext: "Hand the run off now." } },
  detect: { hookSpecificOutput: { hookEventName: "PostToolUse", additionalContext: "Open a run." } },
  notes: { hookSpecificOutput: { hookEventName: "PreToolUse", additionalContext: "Notes about src/a.rs: retries double." } },
  proceed: { continue: true },
};
// What the stub prints for each hook event: a reply above, raw text or nothing.
const answer = (event, reply) => {
  process.env[`STUB_REPLY_${event.toUpperCase().replaceAll("-", "_")}`] = reply in REPLIES ? JSON.stringify(REPLIES[reply]) : reply;
};
const asked = () => {
  const lines = readFileSync(log, "utf8").split("\n").filter(Boolean);
  writeFileSync(log, "");
  return lines.map((line) => {
    const [argv, payload] = line.split("\t");
    return { argv, payload: JSON.parse(payload) };
  });
};
const settle = () => new Promise((resolve) => setTimeout(resolve, 30));

const out = {};
const synthetic = [];
const prompts = [];
const scenario = async (name, run) => {
  asked();
  synthetic.length = prompts.length = 0;
  out[name] = await run();
};

async function omp() {
  const shim = await import(pathToFileURL(join(dir, "index.ts")));
  // omp can load an extension twice; both copies see every event.
  const load = () => {
    const on = {};
    const sent = [];
    shim.default({
      registerCommand() {},
      exec: async () => ({ code: 0, stdout: "", stderr: "" }),
      on: (name, handler) => (on[name] ??= []).push(handler),
      sendMessage: (message, options) => sent.push({ message, options }),
    });
    return { on, sent };
  };
  const copies = [load(), load()];
  const fire = async (name, event, ctx) => {
    const results = [];
    for (const copy of copies) for (const handler of copy.on[name] ?? []) results.push(await handler(event, ctx));
    return results;
  };
  const sent = () => copies.flatMap((copy) => copy.sent.splice(0));
  const agent = (kind, session) => ({
    cwd: "/work",
    agent: { kind, id: kind === "main" ? "0-Main" : "1-Sub" },
    sessionManager: { getSessionId: () => session },
  });
  const call = (toolName, toolCallId, input) => ({ toolName, toolCallId, input });
  const stop = (session, count, active = false) => ({
    session_id: session, stop_hook_active: active,
    messages: Array.from({ length: count }, (_, at) => ({ timestamp: at })),
  });

  await scenario("tool call denied", async () => {
    answer("pre-tool-use", "deny");
    return { results: await fire("tool_call", call("bash", "c1", { command: "git push" }), agent("main", "s1")), calls: asked() };
  });
  await scenario("tool inputs", async () => {
    answer("pre-tool-use", "");
    const results = [
      ...(await fire("tool_call", call("edit", "c2", { path: "src/a.rs" }), agent("main", "s1"))),
      ...(await fire("tool_call", call("write", "c3", { path: "src/b.rs", content: "x" }), agent("main", "s1"))),
      ...(await fire("tool_call", call("read", "c4", { path: "src/c.rs" }), agent("main", "s1"))),
    ];
    return { results, calls: asked() };
  });
  await scenario("edit notes", async () => {
    answer("pre-tool-use", "notes");
    const results = await fire("tool_call", call("edit", "n1", { path: "src/a.rs" }), agent("main", "s1"));
    return { results, calls: asked(), sent: sent() };
  });
  await scenario("subagent tool call", async () => {
    answer("pre-tool-use", "deny");
    const results = await fire("tool_call", call("bash", "c1", { command: "git push" }), agent("sub", "s1"));
    return { results, calls: asked() };
  });
  await scenario("stop held", async () => {
    answer("stop", "hold");
    const first = await fire("session_stop", stop("s1", 2), agent("main", "s1"));
    const again = await fire("session_stop", stop("s1", 4), agent("main", "s1"));
    const active = await fire("session_stop", stop("s1", 4, true), agent("main", "s1"));
    return { first, again, active, calls: asked() };
  });
  await scenario("stop allowed", async () => {
    answer("stop", "proceed");
    const results = await fire("session_stop", stop("s2", 2), agent("main", "s2"));
    return { results, calls: asked() };
  });
  await scenario("subagent stop", async () => {
    answer("stop", "hold");
    const results = await fire("session_stop", stop("s3", 2), agent("sub", "s3"));
    return { results, calls: asked() };
  });
  await scenario("session start advises", async () => {
    answer("session-start", "advise");
    await fire("session_start", {}, agent("main", "s4"));
    const first = { calls: asked(), sent: sent() };
    tick(1000);
    await fire("session_start", {}, agent("main", "s4"));
    const repeat = { calls: asked(), sent: sent() };
    tick(6000);
    await fire("session_start", {}, agent("main", "s4"));
    return { first, repeat, later: { calls: asked(), sent: sent() } };
  });
  await scenario("subagent session start", async () => {
    answer("session-start", "advise");
    await fire("session_start", {}, agent("sub", "s5"));
    return { calls: asked(), sent: sent() };
  });
  await scenario("compaction", async () => {
    answer("session-start", "");
    await fire("session_compact", { compactionEntry: { id: "e1" } }, agent("main", "s6"));
    const first = asked();
    await fire("session_compact", { compactionEntry: { id: "e1" } }, agent("main", "s6"));
    const repeat = asked();
    await fire("session_compact", { compactionEntry: { id: "e2" } }, agent("main", "s6"));
    const second = asked();
    await fire("session_compact", { compactionEntry: { id: "e3" } }, agent("sub", "s6"));
    return { first, repeat, second, subagent: asked() };
  });
  await scenario("finished edits and skill reads", async () => {
    answer("post-tool-use", "detect");
    const result = (toolName, toolCallId, input, isError = false) => ({ toolName, toolCallId, input, isError });
    const results = [
      ...(await fire("tool_result", result("edit", "r1", { path: "src/a.rs" }), agent("main", "s8"))),
      ...(await fire("tool_result", result("read", "r2", { path: "skill://haydn-build/SKILL.md" }), agent("main", "s8"))),
      ...(await fire("tool_result", result("read", "r3", { path: "src/c.rs" }), agent("main", "s8"))),
      ...(await fire("tool_result", result("write", "r4", { path: "src/d.rs" }, true), agent("main", "s8"))),
    ];
    return { results, calls: asked() };
  });
  await scenario("a delegation", async () => {
    answer("pre-tool-use", "detect");
    const results = await fire("tool_call", call("task", "k1", { agent: "task", name: "Review it", model: "opus", task: "Review the packet. haydn-packet sha256:" + "a".repeat(64) }), agent("main", "s9"));
    return { results, calls: asked(), sent: sent() };
  });
  await scenario("the user types", async () => {
    answer("user-prompt-submit", "advise");
    const typed = (text, source, ctx) => fire("input", { type: "input", text, source }, ctx);
    const results = [
      ...(await typed("approve ap-1a2b3c4d", "interactive", agent("main", "s11"))),
      ...(await typed("approve ap-1a2b3c4d", "rpc", agent("main", "s11"))),
      ...(await typed("please continue", "interactive", agent("main", "s11"))),
      ...(await typed(`${"x".repeat(300)} ap-1a2b3c4d`, "interactive", agent("main", "s11"))),
      ...(await typed("deny ap-1a2b3c4d", "interactive", agent("sub", "s11"))),
    ];
    return { results, calls: asked(), sent: sent() };
  });
  await scenario("a stop carries the reply", async () => {
    answer("stop", "proceed");
    const messages = [{ role: "user", content: "hi" }, { role: "assistant", content: [{ type: "text", text: "I used haydn:build." }, { type: "thinking", text: "no" }] }];
    await fire("session_stop", { session_id: "s10", stop_hook_active: false, messages }, agent("main", "s10"));
    return { calls: asked() };
  });
  await scenario("failures allow", async () => {
    answer("pre-tool-use", "not json");
    answer("stop", "");
    return {
      garbled: await fire("tool_call", call("bash", "c9", { command: "ls" }), agent("main", "s7")),
      silent: await fire("session_stop", stop("s7", 2), agent("main", "s7")),
      calls: asked(),
    };
  });
}

async function opencode() {
  const shim = (await import(pathToFileURL(join(dir, "plugins/haydn.ts")))).default;
  const records = {};
  const open = (id, parentID) => { records[id] = { id, parentID, location: { directory: "/work" } }; return id; };
  const idle = (session) => ({ sessionID: session, background: false });
  out.exports = { id: shim.id, generations: [typeof shim.setup, typeof shim.server] };

  // 2.x: hooks registered on the context and an event stream.
  const registered = { tool: {}, session: {} };
  const queue = [];
  let wake;
  const context = {
    location: { directory: "/fallback" },
    tool: { hook: async (name, handler) => { registered.tool[name] = handler; } },
    session: {
      hook: async (name, handler) => { registered.session[name] = handler; },
      get: async ({ sessionID }) => {
        if (!records[sessionID]) throw new Error("no such session");
        return records[sessionID];
      },
      synthetic: async (input) => { synthetic.push(input); },
    },
    event: {
      subscribe: ({ signal }) => ({
        async *[Symbol.asyncIterator]() {
          while (!signal.aborted) {
            if (!queue.length) await new Promise((resolve) => { wake = resolve; signal.addEventListener("abort", resolve, { once: true }); });
            while (queue.length) yield queue.shift();
          }
        },
      }),
    },
  };
  const dispose = await shim.setup(context);
  const emit = async (type, data) => { queue.push({ type, data }); wake?.(); await settle(); };
  const attempt = async (call) => {
    try {
      await registered.tool["execute.before"](call);
      return "allowed";
    } catch (error) {
      return error.message;
    }
  };
  const said = () => synthetic.splice(0);

  await scenario("tool call denied", async () => {
    answer("pre-tool-use", "deny");
    const call = { sessionID: open("ses_t1"), tool: "shell", id: "t1", input: { command: "git push" } };
    return { results: [await attempt(call), await attempt(call)], calls: asked() };
  });
  await scenario("tool inputs", async () => {
    answer("pre-tool-use", "");
    const results = [
      await attempt({ sessionID: "ses_t1", tool: "edit", id: "t2", input: { filePath: "src/a.rs" } }),
      await attempt({ sessionID: "ses_t1", tool: "write", id: "t3", input: { path: "src/b.rs" } }),
      await attempt({ sessionID: "ses_t1", tool: "read", id: "t4", input: { filePath: "src/c.rs" } }),
    ];
    return { results, calls: asked() };
  });
  await scenario("edit notes", async () => {
    answer("pre-tool-use", "notes");
    const results = [
      await attempt({ sessionID: "ses_t1", tool: "edit", id: "n1", input: { filePath: "src/a.rs" } }),
      await attempt({ sessionID: "ses_t1", tool: "edit", id: "n1", input: { filePath: "src/a.rs" } }),
    ];
    return { results, calls: asked(), said: said() };
  });
  await scenario("child tool call", async () => {
    answer("pre-tool-use", "deny");
    const child = open("ses_t2", "ses_t1");
    return { results: [await attempt({ sessionID: child, tool: "shell", id: "t5", input: { command: "git push" } })], calls: asked() };
  });
  await scenario("unknown session", async () => {
    answer("pre-tool-use", "");
    await attempt({ sessionID: "ses_gone", tool: "shell", id: "t6", input: { command: "ls" } });
    return { calls: asked() };
  });
  const finished = async (call) => registered.tool["execute.after"]({ status: "completed", ...call });
  await scenario("finished edits, skills and delegations", async () => {
    answer("post-tool-use", "detect");
    answer("pre-tool-use", "detect");
    const main = open("ses_f1");
    await finished({ sessionID: main, tool: "edit", id: "f1", input: { filePath: "src/a.rs" } });
    await finished({ sessionID: main, tool: "edit", id: "f1", input: { filePath: "src/a.rs" } });
    await finished({ sessionID: main, tool: "skill", id: "f2", input: { name: "haydn-build" } });
    await finished({ sessionID: main, tool: "read", id: "f3", input: { filePath: "src/b.rs" } });
    await registered.tool["execute.after"]({ status: "error", sessionID: main, tool: "write", id: "f4", input: { path: "x" } });
    const recorded = { calls: asked(), said: said() };
    await attempt({ sessionID: main, tool: "task", id: "f5", input: { subagent_type: "general", description: "Review it", model: "opus", prompt: "haydn-packet sha256:" + "b".repeat(64) } });
    return { recorded, delegated: { calls: asked(), said: said() } };
  });
  await scenario("first prompt starts a session", async () => {
    answer("session-start", "advise");
    const main = open("ses_p1");
    await registered.session.prompt({ sessionID: main });
    const first = { calls: asked(), said: said() };
    await registered.session.prompt({ sessionID: main });
    const second = { calls: asked(), said: said() };
    await registered.session.prompt({ sessionID: open("ses_p2", main) });
    return { first, second, child: { calls: asked(), said: said() } };
  });
  await scenario("idle holds and releases", async () => {
    const main = open("ses_i1");
    answer("stop", "hold");
    const held = [];
    const idleOnce = async (label) => {
      await registered.session["experimental.idle"](idle(main));
      held.push({ label, calls: asked().map((c) => c.payload.stop_hook_active), said: said().map((s) => s.text) });
    };
    await idleOnce("first idle holds");
    await idleOnce("repeat inside the window");
    tick(2000);
    await idleOnce("held again, now active");
    answer("stop", "proceed");
    tick(2000);
    await idleOnce("released");
    tick(2000);
    await idleOnce("fresh after release");
    return { held };
  });
  await scenario("prompt clears the hold", async () => {
    const main = open("ses_i2");
    answer("stop", "hold");
    await registered.session["experimental.idle"](idle(main));
    asked();
    said();
    tick(2000);
    await registered.session.prompt({ sessionID: main });
    asked();
    said();
    await registered.session["experimental.idle"](idle(main));
    return { calls: asked().map((c) => c.payload.stop_hook_active) };
  });
  await scenario("child idle", async () => {
    answer("stop", "hold");
    await registered.session["experimental.idle"](idle(open("ses_i3", "ses_i2")));
    return { calls: asked(), said: said() };
  });
  await scenario("compaction", async () => {
    answer("session-start", "");
    const main = open("ses_c1");
    await emit("session.compaction.started", { sessionID: main });
    const started = asked();
    await emit("session.compaction.ended", { sessionID: main });
    const first = asked();
    tick(1000);
    await emit("session.compaction.ended", { sessionID: main });
    const repeat = asked();
    tick(6000);
    await emit("session.compaction.ended", { sessionID: main });
    const later = asked();
    await emit("session.compaction.ended", { sessionID: open("ses_c2", main) });
    return { started, first, repeat, later, child: asked() };
  });
  await dispose();
  await scenario("disposed", async () => {
    answer("session-start", "");
    const main = open("ses_c3");
    await emit("session.compaction.ended", { sessionID: main });
    return { calls: asked() };
  });

  // 1.x: hooks returned from `server`, events on one handler.
  const client = {
    session: {
      get: async ({ path }) => ({ data: records[path.id] }),
      prompt: async (input) => { prompts.push(input); },
    },
  };
  const hooks = await shim.server({ client, directory: "/work" });
  const event = (type, properties) => hooks.event({ event: { type, properties } });
  const spoke = () => prompts.splice(0).map((p) => ({ id: p.path.id, noReply: p.body.noReply, text: p.body.parts[0].text }));
  const guard = async (input, args) => {
    try {
      await hooks["tool.execute.before"](input, { args });
      return "allowed";
    } catch (error) {
      return error.message;
    }
  };

  await scenario("v1 tool call denied", async () => {
    answer("pre-tool-use", "deny");
    const call = { sessionID: open("ses_v1"), tool: "bash", callID: "v1" };
    return { results: [await guard(call, { command: "git push" }), await guard(call, { command: "git push" })], calls: asked() };
  });
  await scenario("v1 edit notes", async () => {
    answer("pre-tool-use", "notes");
    const call = { sessionID: open("ses_v7"), tool: "edit", callID: "vn1" };
    return { results: [await guard(call, { filePath: "src/a.rs" }), await guard(call, { filePath: "src/a.rs" })], calls: asked(), said: spoke() };
  });
  await scenario("v1 finished edits and skills", async () => {
    answer("post-tool-use", "detect");
    const main = open("ses_v5");
    const after = (tool, callID, args) => hooks["tool.execute.after"]({ sessionID: main, tool, callID, args });
    await after("patch", "v5", { patchText: "*** Begin Patch\n*** End Patch" });
    await after("skill", "v6", { name: "haydn-review" });
    await after("grep", "v7", {});
    return { calls: asked(), said: spoke() };
  });
  await scenario("v1 the user types", async () => {
    answer("user-prompt-submit", "advise");
    const main = open("ses_v6");
    const typed = (parts) => hooks["chat.message"]({ sessionID: main }, { message: {}, parts });
    await typed([{ type: "text", text: "approve ap-1a2b3c4d" }]);
    await typed([{ type: "text", text: "approve ap-1a2b3c4d", synthetic: true }]);
    await typed([{ type: "text", text: "please continue" }]);
    await typed([{ type: "text", text: `${"x".repeat(300)} ap-1a2b3c4d` }]);
    await typed([{ type: "text", text: "   " }]);
    await typed([{ type: "text", text: "deny ap-1a2b3c4d" }, { type: "file", url: "f" }]);
    return { calls: asked(), said: spoke() };
  });
  await scenario("v1 questions answered", async () => {
    answer("post-tool-use", "advise");
    const main = open("ses_v8");
    const child = open("ses_v9", main);
    const ask = (id, session, questions) => event("question.asked", { id, sessionID: session, questions });
    const reply = (id, session, answers) => event("question.replied", { sessionID: session, requestID: id, answers });
    await ask("q1", main, [{ question: "Which color?" }, { question: "Which size?" }]);
    await reply("q1", main, [["Blue"], ["S", "M"]]);
    await reply("q1", main, [["Blue"], ["S", "M"]]);
    await reply("q404", main, [["x"]]);
    await ask("q2", child, [{ question: "Child?" }]);
    await reply("q2", child, [["no"]]);
    return { calls: asked(), said: spoke() };
  });
  await scenario("v1 session created", async () => {
    answer("session-start", "advise");
    const main = open("ses_v2");
    await event("session.created", { info: { id: main } });
    await event("session.created", { info: { id: main } });
    const first = { calls: asked(), said: spoke() };
    await event("session.created", { info: { id: open("ses_v3", main) } });
    return { first, child: { calls: asked(), said: spoke() } };
  });
  await scenario("v1 idle and compaction", async () => {
    const main = open("ses_v4");
    answer("stop", "hold");
    await event("session.idle", { sessionID: main });
    const held = { calls: asked().map((c) => c.payload.stop_hook_active), said: spoke() };
    answer("session-start", "");
    await event("session.compacted", { sessionID: main });
    return { held, compaction: asked() };
  });
}

await (host === "omp" ? omp() : opencode());
process.stdout.write(JSON.stringify(out));
process.exit(0);
