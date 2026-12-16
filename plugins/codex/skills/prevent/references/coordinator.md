# Local coordinator requests

Send one JSON object per invocation to `scripts/haydn coordinator` on standard input. Generate a fresh UUID for each new state-changing request. Reuse the UUID and identical payload to recover a previous result. Treat returned revisions as strings. Resolve template fields from the task, approved repository evidence, and the latest coordinator response.

Provide the authorized repository-relative paths in `scope`. Use an empty array only when the entire repository is in scope. Copy `instruction_files` exactly as shown: it is the same list the wrapper passes to `discover`, so the run and discovery read the same repository instructions.

```json
{"schema_version":1,"operation":"submit","request_id":"REQUEST_UUID","input":{"kind":"open","repository":"REPOSITORY_PATH","baseline":"BASE_REF","policy_ref":"APPROVED_REF","scope":["AUTHORIZED_PATH"],"instruction_files":["AGENTS.md","CLAUDE.md","CLAUDE.local.md","GEMINI.md"]}}
```

```json
{"schema_version":1,"operation":"inspect","run_id":"RUN_UUID"}
```

```json
{"schema_version":1,"operation":"submit","run_id":"RUN_UUID","request_id":"REQUEST_UUID","expected_revision":"CURRENT_REVISION","input":{"kind":"reserve","verifier":"VERIFIER_ID","subject":"SUBJECT_REF"}}
```

```json
{"schema_version":1,"operation":"submit","run_id":"RUN_UUID","request_id":"REQUEST_UUID","expected_revision":"CURRENT_REVISION","input":{"kind":"propose","source":"SOURCE_PATH","subject":"SUBJECT_REF","binding":{"id":"VERIFIER_ID","stage":"verify","argv":["PROGRAM","ARGUMENT"],"criterion":"CRITERION_SOURCE"}}}
```

To replay a kept input, add `"input":"sha256:HEX"` to a reserve with the verifier it was kept for. The attempt runs with that input read-only at `$HAYDN_INPUT` and judges only the input: it is not evidence about the subject.

Use `scripts/haydn approve --run RUN_UUID --attempt ATTEMPT_UUID`. Supply `--container-client`, `--container-socket`, and `--runner-image` to approval and launch, or save them once with `setup runner`. The client is the absolute path of a container client that takes the Docker command line, such as docker or podman; a bare name is rejected. The socket is a path, not a `unix://` URL; `setup runner` asks the client for it. The image is an already installed SHA-256 image ID and must include the repository command's runtime. The snapshot is read-only at `/repo` and the network is disabled. The command runs as user 65534 with `HOME=/tmp`, 256 MiB of memory, 64 processes and one CPU; the only writable path is a 64 MiB `/tmp` that cannot hold executables. A root-policy verifier can raise these with `[verifications.resources]`: `memory_mib`, `processes`, `tmp_mib`, and `work_mib` for a writable `/work` that can hold build output and executables, each up to a fixed maximum (8192 MiB of memory, 4096 processes, 4096 MiB of `/tmp`, 16384 MiB of `/work`). Approval shows the limits, and the receipt records declared limits as `limits`. A command that writes build output under `/repo`, runs a binary it built, or is killed by a signal hit these limits: another attempt in the same container fails the same way, so report the limit it hit. A container is used only when the root policy requires one (`[verification] isolation = "container"`), the operator's `setup runner` names one, or the caller passes `--runtime container` or the Docker flags. Otherwise approval uses `--runtime host`, a host process in a scratch checkout with the developer's own environment, `PATH`, network and container socket and the same deadline; `continue` approves it automatically, there is no warning, and the receipt records `isolation: process` and runner `process:developer`. Only the CPU-time and open-file limits apply to it; the receipt marks memory, processes and the network `not enforced`. `--runtime auto` uses a container when a client responds. `--runtime process` is a host process with a scrubbed environment and a `container_isolation_recommended` warning, under the limits the platform can apply: CPU time equal to the deadline, open files, a process allowance, memory where the kernel enforces it (Linux, not macOS, using `memory_mib` and so 256 MiB unless the verifier declares more) and no network where `unshare` (Linux) or `sandbox-exec` (macOS) works. The receipt lists each control as `enforcement`, and any it could not apply reads `not enforced` with the reason, so a process receipt never claims more than it did. Receipts, `status`, and `history` record the `isolation`, and a root policy with `[verification] isolation = "container"` blocks delivery on a process receipt with `isolation_below_required`.

```json
{"schema_version":1,"operation":"launch","run_id":"RUN_UUID","request_id":"REQUEST_UUID","attempt_id":"ATTEMPT_UUID"}
```

Inspect after launch for the current disposition and recorded observation. When the attempt is running or its outcome is unknown, use the same runner options and original attempt ID to recover its provider observation.

```json
{"schema_version":1,"operation":"reconcile","run_id":"RUN_UUID","request_id":"REQUEST_UUID","attempt_id":"ATTEMPT_UUID"}
```

If the observation remains pending, keep the original attempt. Use a fresh request ID when checking again. A terminal result contains the original container ID and process exit. Any recovered logs are bounded by retention. A preparation failure with `outcome: launch_unavailable` means the launch owner did not issue start.

Supply `request_id` on `inspect` to recover the recorded decision for a request in the identified run, including a confirmed terminal control. This read provides no launch authority.

## Acceptance criteria

Delivery waits for every criterion of a run. `criterion add --id ID (--check VERIFIER | --attest WHO) "behavior"` records one without writing a request. Add one for each behavior the ticket, the documents or the user require, as soon as the run is open and again whenever a new requirement appears.

```json
{"schema_version":1,"operation":"submit","run_id":"RUN_UUID","request_id":"REQUEST_UUID","expected_revision":"CURRENT_REVISION","input":{"kind":"add_criterion","criterion_id":"A1","statement":"OBSERVABLE_BEHAVIOR","proof":{"kind":"check","verifier":"VERIFIER_ID","case":"CASE_NAME"}}}
```

- A `check` proof needs a verifier that passes on the candidate, and the named `case` reported passed when you give one. The verifier is a declared one; only when the policy declares none, it is the name you give a documented command. For new behavior the same command must also have failed on another tree of the run: add the test first, run it, then implement. Set `"existing_behavior":true` for behavior the change must preserve.
- What no check can settle takes `{"kind":"attestation","by":"ROLE"}`.
- `status` lists each criterion and its `state`: `met`, `criterion_unverified`, `criterion_never_failed`, `criterion_unattested`, `criterion_repro_failing` (a proven break whose repro still fails) or `dropped`. `attest_criteria` names the operator's commands.
- You add criteria and never reword one. If one is wrong, run `criterion drop` with its reason: it applies, and the report names the drop.

## Work kinds

`scripts/haydn start --kind KIND` records what the work is; the open request takes `"work_kind":"KIND"` and, for a oneliner, `"description":"what it changes"`. Declare the kind that is true. Haydn derives gates from it and reads them from receipts, so no playbook step is copied into the run and no skip needs a reason. `status` and `report` show the kind; a run without one keeps the gates every run has.

| Kind | Delivery also needs |
| --- | --- |
| `bugfix` | a criterion whose check failed on the base tree and passes on the candidate, both recorded: `check VERIFIER --subject BASE_TREE`, then on the candidate (`kind:bugfix`) |
| `feature` | each criterion's check failed before it passed (`kind:feature:ID`), and at least one criterion |
| `refactor` | the checks the run declares passing on the base tree and on the candidate, no changed outcome in a JUnit delta, and the boy-scout gate; its checks need not fail first (`kind:refactor:VERIFIER`) |
| `perf` | a baseline-versus-candidate measurement: `performance record` for both roles, or the same check twice on each tree (`kind:perf`) |
| `oneliner` | only no-regression and boy-scout on touched units: no failing-first and no independent evaluation; delivery refuses it beyond one file or ten changed lines (`kind:oneliner`) |

A policy changes the oneliner limit in the home's `policy.toml`: `[work_kinds]` with `oneliner_max_files` and `oneliner_max_lines`. Note what you observe with `scripts/haydn log "text"`, and a choice you made without asking with `scripts/haydn log --kind decision "choice" --because "reason" --instead "alternative"`.

## Research first, and lessons that become structure

`scripts/haydn log --kind finding "TEXT" --source SRC` records what you found before acting; SRC is a pull request (`owner/repo#N`), a commit, a URL, `path:line` or `transcript:SESSION_ID` (what an agent took from a host transcript: recall calls it an agent summary until a record or a commit confirms it). A commit and a line must exist in the repository, and a URL, pull request or transcript reference is kept as given. For a bugfix, feature, refactor or perf run, the first edit without a finding that has a source is reminded, and delivery needs one recorded, whenever (`kind:research`: `research_missing`). A oneliner is exempt. `report` lists the findings with their sources first, under Researched.

A correction that says again what an earlier one said about the same paths is the second occurrence: the next edit is reminded to apply `haydn:prevent`. `check VERIFIER --fault-from COMMIT [--revert] [--only PATHSPEC]...` qualifies a check on a real past mistake (the commit's diff, or with `--revert` the inverse of the fix) and records the commit; `--only` takes git's own pathspec syntax and limits the patch, so `':(exclude)tests/'` brings a fix's code back and keeps the test it added. A fault counts as detected only by a case that failed on the faulted tree and passed on the candidate (`caught_by_cases`); a command that fails with no failing case is not detected, and a check with no case results reads `exit_status`, case unknown. A fix whose patch cannot be built or applied (a merge commit, a pathspec that selects nothing) is recorded `unchecked`, and `report` lists the past fixes as caught, not caught, case unknown or not checkable. To sweep: select the fixes with git, record the query with `log`, run one check per commit newest first; each one not caught becomes a criterion. The project's rules are `[[rules]]` entries of the policy (`text`, `level` of `architecture`, `type`, `lint`, `test` or `doc`, `check`, `qualification`); `rules list` shows them, flags the doc-only ones, and `rules add "text" --level L --check VERIFIER` proposes one in the run, printing the entry to adopt with `revise-policy`. When a correction restates a doc-only rule, delivery waits for that rule at an enforced level with a current qualification (`rule:ID`: `rule_not_raised`, `rule_unqualified`) unless `criterion waive --rule ID --reason WHY [--expires YYYY-MM-DD]`. `criterion waive --verifier V --debt D` takes `--expires` too; a waiver that ends holds delivery again, and `report` lists the ones ending or ended.

## Budgets and deadlines

Add `budgets` and `deadlines` to the open input only when the user or task states the limits. Policy `[[budgets]]` apply to every run and cannot be redeclared. Use `schema coordinator-request` for the field shapes.

```json
"budgets":[{"id":"BUDGET_ID","unit":"attempts","limit":LIMIT}],"deadlines":[{"id":"DEADLINE_ID","governs":"new_launches","limit":{"measure":"elapsed","duration_ms":DURATION_MS}}]
```

Each reservation charges every applicable `attempts` budget. A retired attempt releases its charge. `budget_exhausted` and `deadline_expired` are final for that request: report the named budget or deadline and do not retry with a fresh request ID. A `pending` reservation or launch after a clock discontinuity stays pending until the clock passes its last recorded reading. An expiry before the backend start retires the attempt with `outcome: deadline_expired_before_start`. A `running_work` deadline stops the attempt at the next reconcile with the approved runner. `tokens` and `cost_micros` budgets are metered: report the usage you or the host observed, once per request ID, with no `expected_revision`. Name the attempt when the usage belongs to one, so its verifier's budgets count it:

```json
{"schema_version":1,"operation":"submit","run_id":"RUN_UUID","request_id":"REQUEST_UUID","input":{"kind":"report_usage","unit":"tokens","amount":AMOUNT,"attempt_id":"ATTEMPT_UUID"}}
```

The answer is `usage_recorded` with the `held_budget_ids` the reports have reached. Usage past a ceiling is still recorded and shows as `breached`. Once a ceiling is reached, reserve and launch answer `budget_exhausted` and `status` answers `budget_held`, which `continue` stops on. Raising the limit is a policy revision (`revise-policy`) that applies; name it in the report. Read the state with `scripts/haydn budget --run RUN_UUID`.

## Design experiments

Open an experiment only when an unresolved observation can change a design choice. You run each attempt yourself; Haydn records the protocol, admits attempts within its limits and compares what you report. The protocol needs an `attempts` ceiling or a `new_launches` deadline. Declare `scratch` paths for temporary writes or `read_only`. A `shared` effect is answered `experiment_not_admitted`: keep the question open. A control arm may declare its own `conditions`; alternatives use the protocol's. Use `schema coordinator-request` for every field.

```json
{"kind":"open_experiment","protocol":{"decision":"DECISION","question":"QUESTION","distinguishing_observation":"OBSERVATION","conditions":["CONDITION"],"arms":[{"id":"ARM_ID","role":"alternative","description":"ARM"},{"id":"CONTROL_ID","role":"control","description":"CONTROL","conditions":["CONTROL_CONDITION"]}],"effects":{"kind":"scratch","paths":["SCRATCH_PATH"]},"budgets":[{"id":"BUDGET_ID","unit":"attempts","limit":LIMIT}],"stop_condition":"STOP","cleanup":"CLEANUP"}}
{"kind":"admit_experiment_attempt","experiment_id":"EXPERIMENT_UUID","arm":"ARM_ID"}
{"kind":"record_experiment_attempt","experiment_id":"EXPERIMENT_UUID","attempt_id":"ATTEMPT_UUID","observation":{"outcome":"satisfied","observed":"WHAT_HAPPENED","conditions":["CONDITION"],"writes":["SCRATCH_PATH/FILE"],"effects":[{"id":"EFFECT_ID","description":"LIVE_EFFECT"}]}}
{"kind":"reconcile_experiment_effect","experiment_id":"EXPERIMENT_UUID","effect_id":"EFFECT_ID","outcome":{"outcome":"removed"}}
{"kind":"conclude_experiment","experiment_id":"EXPERIMENT_UUID","conclusion":{"finding":"FINDING","preferred_arm":"ARM_ID","basis":[{"source":"attempt","attempt_id":"ATTEMPT_UUID"}],"pending_criteria":["CRITERION"]}}
```

Send each input in a `submit` request. Run an attempt only after `experiment_attempt_admitted`. Outcomes are `satisfied`, `violated`, `setup_failure`, `stopped` or `inconclusive`; report a missing dependency as `setup_failure`, not as a violation. Record every observation, including those after `experiment_stopped`. A write outside the grant or a met stop condition stops further admissions. Reconcile every live effect before concluding. A `preferred_arm` needs a qualifying satisfied attempt or a finished attempt of a `reused_checks` verifier in the basis. Read the comparison with `scripts/haydn experiments --run RUN_UUID`. Integration stays `pending_approval`: apply a prototype only through the normal approval, review and verification.

## Competing arms

An arena is a design experiment whose arms are whole implementations, each an assignment with its own worktree. The `arena` commands send these inputs; use `schema coordinator-request` for every field and `haydn experiments --run RUN_UUID` for the comparison.

```json
{"kind":"open_arena","spec":{"decision":"DECISION","task":"TASK","arms":[{"id":"ARM_ID","description":"APPROACH"},{"id":"OTHER_ID","description":"APPROACH"}],"author_family":"FAMILY","judgment":[{"id":"ID","statement":"STATEMENT"}]}}
{"kind":"assign","target_ref":"refs/heads/TARGET","writes":["PATH"],"work_branch":"BRANCH","arm":{"experiment_id":"EXPERIMENT_UUID","arm":"ARM_ID"}}
{"kind":"report_arena_arm","experiment_id":"EXPERIMENT_UUID","arm":"ARM_ID","commit":"COMMIT"}
{"kind":"record_arena_judgment","experiment_id":"EXPERIMENT_UUID","judge":{"family":"FAMILY","session":"SESSION","evidence":"LOCATOR"},"scores":[{"label":"A","item":"criterion:ID","score":4,"reason":"WHY"}]}
{"kind":"decide_arena","experiment_id":"EXPERIMENT_UUID","arm":"ARM_ID","reason":"WHY"}
```

Two arms are the default; a third needs `third_arm_reason`, more need the user's words in `user_request`. The rubric is the run's recorded criteria, the reports its verifiers declare and up to four `judgment` items; it is fixed when the first arm reports, and `add_criterion` is refused until the arena decides or concludes. An arm's report snapshots the hard filter (every recorded criterion met on its own tree) and each report verifier's delta against the base. The judge scores every arm by neutral label on every item from 1 to 5, and its `family` must differ from `author_family`. `verdict` is `awaiting_arms`, `awaiting_judgment`, `choose`, `no_arm_passes`, `reframe`, `decided` or `abandoned`. A `decide_arena` that is not the top of every ranking needs a `reason`; the arena concludes its experiment and retires the other arms, and only the chosen arm's assignment integrates.

A judo arena (`arena open --judo CURRENT:ALT`) has exactly two arms: the implementation that exists and a simpler formulation of it. Both must meet every criterion before anything is judged; an arm that fails is out. `taste judge prepare` prints the request, the criteria, the taste rubric and both diffs in A/B and B/A order, never the trajectory; `taste judge record` sends `{"kind":"record_arena_pairwise","experiment_id":"EXPERIMENT_UUID","returned":{...},"standing":{...}}` (`schema coordinator-request` has every field). Orders that disagree are a tie and the current implementation stays. A judge that is not calibrated on this project's corpus (`taste calibrate`) is advisory: the alternative is adopted only when the simplicity delta, computed from the metric reports, is no worse on every measure and better on one. `decide_arena` is refused otherwise; the outcome becomes a corpus entry.

## Settle scope and review findings

Delivery stays pending while the candidate changes a path outside the run's scope (`candidate_outside_run_scope`) or a path whose owner is unclear (`ownership_unresolved`). Changes already in the working tree when the run opened belong to the user: pass their tree as `"existing_work":"EXISTING_TREE"` in `open` so Haydn keeps them apart. Record the scope check of a candidate, then follow `status`; it names the paths and the commands:

```json
{"kind":"reconcile_scope","subject":"SUBJECT_TREE"}
```

Revert the run's out-of-scope changes, or run `revise-scope`. Never revert or rewrite the user's existing work. `haydn scope-review --run R [--subject TREE]` groups the out-of-scope changes into a packet with the resolutions for each group, including its `revise-scope` command.

Each finding of an observed review is held as `finding:FINDING_ID` until it is settled. `scripts/haydn findings --run RUN_UUID` lists them with their criteria. Record a correction on a later candidate, checked by a successful attempt or a clean review of that candidate, or leave the finding unresolved. An attempt counts only when its verifier covers the finding's path and failed on the reviewed candidate:

```json
{"kind":"dispose_finding","finding_id":"FINDING_ID","criterion":"CRITERION_PATH","disposition":{"kind":"corrected","subject":"FIXED_TREE","verified_by":{"kind":"evaluation","evaluation_id":"EVALUATION_UUID"}}}
{"kind":"dispose_finding","finding_id":"FINDING_ID","criterion":"CRITERION_PATH","disposition":{"kind":"unresolved","reason":"REASON"}}
```

An unresolved finding keeps delivery pending. Refute or defer a finding with `dispose-finding`, which applies; the report names it. A later candidate that changes the finding's path again makes the disposition stale.

## Revise the selected run's paths

Use the same run when the allowed repository paths change. Inspect the current revision and run `revise-scope` with the complete requested scope and reason; it applies, and the report names the reason.

```sh
scripts/haydn revise-scope --run RUN_UUID --revision REVISION --request-id REQUEST_UUID \
  --scope REQUESTED_PATH --reason "OPERATOR_REASON"
```

Use `--all` for an explicitly requested whole-repository scope and `--store` for a non-default store. Inspect the result, including retired and reconciling attempts. Handoff reports the latest accepted scope revision. Active launch and delivery permissions remain governed by their own checks.

## Revise the selected run's task

Use the same run when the requested outcome or acceptance criteria change. Run `revise-task` with the complete new outcome, criteria and reason; it applies, and the report names a dropped or relaxed criterion with its reason.

```sh
scripts/haydn revise-task --run RUN_UUID --revision REVISION --request-id REQUEST_UUID \
  --outcome "REQUESTED_OUTCOME" --criterion "CRITERION" --reason "OPERATOR_REASON"
```

Repeat `--criterion` for each criterion. Reserved or approved attempts of an earlier task revision are held: a launch answers `revision_held`, delivery reports the `operator_decision_pending` blocker, and `status` names the operator's `decide` commands. Launched attempts keep their own revision. Policy delivery obligations stay in force.

```sh
scripts/haydn decide --run RUN_UUID --decision DECISION_UUID --digest DIGEST --option N \
  --request-id REQUEST_UUID
```

The digest binds the answer to the presentation `status` gave. A stale digest or a superseded decision is refused. When the decision's basis changed after it was presented, the answer is recorded against it and the decision is presented again. Option 1 keeps the held attempts under the current revision; option 2 retires them.

## Revise the selected run's policy

Use the same run when another policy tree is adopted. Run `revise-policy` with the policy ref and reason; it applies, and the report names any weakening.

A policy lives in the project's Haydn home, not in its repository (`scripts/haydn home` prints the directory). A run pins the home's last commit. What you write in the home afterwards is a proposal: it never binds a gate until `revise-policy --adopt-home` adopts it, which records the files as a new commit of the home. `--policy-ref REF::home=COMMIT` pins a commit of the home that already exists.

```sh
scripts/haydn revise-policy --run RUN_UUID --revision REVISION --request-id REQUEST_UUID \
  --policy-ref POLICY_REF --reason "OPERATOR_REASON"
```

The result lists added, removed and changed verifiers. Unstarted attempts of verifiers the new policy no longer binds are retired; launched ones are reconciled. Reserve again under the new policy.

A nested policy (`scopes/DIR/policy.toml` in the project's home) declares verifiers and a `[workflow]` for the directory `DIR`. It replaces an outer verifier of the same id only when it governs the whole scope; otherwise the verifier is listed in `policy_conflicts` and reserving it stays `pending` until the policy or the scope is revised. When the policy declares `[workflow]` stages, `status` adds a `workflow_step` to `select_verifier`: the next declared check without a successful receipt. Reserve it yourself; the workflow launches nothing.

## Propose a restriction

When the same error recurs, propose the restriction that would prevent it. A proposal is advisory: it never changes the run's policy. Adopt it with `revise-policy` on its candidate policy tree.

```sh
scripts/haydn propose-restriction --run RUN_UUID --revision REVISION --request-id REQUEST_UUID < proposal.json
```

```json
{"requirement":"TEXT","cause":"TEXT","consequence":"TEXT","owner":"PATH_OR_TEAM",
 "route":"HOW_TO_REPEAT_IT","mechanism":"regression_test",
 "instances":[{"run_id":"RUN_UUID","evidence":{"kind":"finding","finding_id":"FINDING_ID"},"cause":"confirmed"}],
 "demonstration":{"known_failure":"ATTEMPT_UUID","valid_control":"ATTEMPT_UUID"},
 "candidate_policy":"POLICY_REF"}
```

- `mechanism` is `owning_boundary`, `checker`, `regression_test`, `verifier_binding`, `guidance` or `command`.
- Each instance names a review finding or a failed attempt (`{"kind":"attempt","attempt_id":"ATTEMPT_UUID"}`) of this run or another run of the same repository, and whether its cause is `confirmed`, `unconfirmed` or `different`. Only confirmed instances count. They count once per run and candidate tree. Unconfirmed ones stay open; different ones are excluded.
- With one occurrence, the proposal needs a `route` that repeats the error. With none, it is refused: keep the correction in its task.
- Every mechanism except `guidance` and `command` needs a `demonstration`: an attempt of the check that failed on the known failure and an attempt of the same check that succeeded on another tree.
- `candidate_policy` names the policy tree to adopt. It must declare the demonstrated check. A `verifier_binding` proposal needs one.
- A `command` proposal names `"fact":{"fact":"TEXT","command":"TEXT","budget":N}` with 1 to 20 trials. Haydn asks a configured trial runner whether the model gets the fact wrong; it needs at least two wrong answers. Without a trial runner the proposal answers `pending` and the error stays a coverage gap. A command proposal sent through `coordinator` is rejected.

`scripts/haydn restrictions --run RUN_UUID` lists the run's proposals with their adoption (`advisory`, `adopted` with the policy request, or `outside_policy`) and the proposals of other runs of the repository, for reuse.

## Inspect configured case coverage

For an approved repository binding that already emits flat TAP 13, a `[verifications.case_report]` table in `policy.toml` can declare case names and verifier input paths. A verifier in `required_verifiers` without this table satisfies delivery on a clean exit; its check reads `command_succeeded_without_case_detail`, and the delivery `evidence` and receipt record `case_detail` `none` for it. A verifier that declares the table must report every required case passing, with at least one verifier input, or delivery stays pending with `case_evidence_pending` or `verifier_inputs_unavailable`. `discover` names each required verifier without the table in `warnings` with `severity` `info`, and a missing verifier input with `blocking`. Adding the table is a policy change (`revise-policy`).

```toml
[verifications.case_report]
format = "tap13"
required_cases = ["REQUIRED_CASE_NAME"]
verifier_inputs = ["VERIFIER_INPUT_PATH"]
```

Inspect the exact candidate tree and its recorded evidence without launching a command.

```json
{"schema_version":1,"operation":"inspect","run_id":"RUN_UUID","verification_subject":"CANDIDATE_TREE"}
```

Read each check's disposition alongside the process result and per-case report. Passing configured cases still need an applicable verifier and the rest of the workflow's evidence. Keep skipped, missing, contradictory, and changed-verifier cases visible.

## Compare paired metric receipts

An existing verifier that emits the versioned metric JSON report can declare the following object in its binding. Supply a stable provider identity and the repository inputs that configure or implement the meter.

```json
{"metric_report":{"schema_version":1,"provider":{"name":"PROVIDER_ID","version":"PROVIDER_VERSION","method":"METHOD_ID","configuration":"CONFIGURATION_ID"},"verifier_inputs":["VERIFIER_INPUT_PATH"]}}
```

For a discovered command, submit the same proposal ID, source, and binding for the exact baseline and candidate trees, and use the usual approval path for each attempt. Compare the metric reports the two receipts carry, read from each attempt's `inspect`. Cite both attempt IDs and the provider identity. Applicable declared metric bindings govern their scopes.

## Duplicate pairs

A verifier whose tool finds duplicated code declares `report = { format = "duplicates" }` and prints this JSON. Haydn detects nothing itself.

```json
{"schema_version":1,"tool":{"name":"TOOL","version":"VERSION"},"pairs":[{"id":"OPTIONAL_STABLE_ID","a":{"path":"src/x","start_line":3,"end_line":20},"b":{"path":"src/y","start_line":8,"end_line":25},"size":{"unit":"lines","value":18}}]}
```

`unit` is `lines` or `tokens`. A pair is the same pair on the base and candidate trees by its `id`, else by the tool, the two paths and the size, never by line numbers. A pair absent on the base is new; the gate fails only for a new pair with a region on added lines. Old pairs are listed and never block. Reports from different tools do not compare.

## Test strength

`mutants` keeps one history per project in Haydn's state, never in the repository. A survivor is keyed by path, the text of the mutated line and the operator, so it stays the same survivor when its line moves, and stays open across runs until it closes:

- `killed`: a later `mutants` fails the check on it.
- `equivalent`: a `haydn log --kind decision "SURVIVOR_ID why" --because "reason"` names its id.
- `deleted`: its region no longer exists on the candidate.

`mutants` and `haydn report` list the open survivors that touch the change. `[report.bars] mutation_survivors = N` makes more than N unwaived open survivors block delivery; `criterion waive` may waive one under verifier `mutants`. `[mutants] min_sites` (default 5) is the least number of killed plus survived sites that counts as evidence.

`[quality] adapters = ["glob"]` names the thin shell around the logic. Adapters are exempt from mutation and from coverage-derived bars, and a change to an adapter path needs a criterion proved by an application check (a verifier with `lever = { kind = "driver", ... }`); delivery names the missing one as `application_check`.

`criterion add --examples FILE --examples-format gherkin|csv|json --expect COLUMN` declares the acceptance examples a check reads. `mutants --examples CRITERION` changes each example's expected value in the copy the check reads; a row the check still passes on checks nothing, and is reported against the criterion.

When a graph node fails or retires with `--branch`, or an arena branch loses, Haydn saves `git bundle create` of the attempt's commits against its base in its state, linked from the node or arm (`graph show`, `experiments`). The repository's refs do not change. Restore with `git fetch BUNDLE HEAD:BRANCH`; Haydn does not run it.

## Verifier checkpoints

Arm a one-shot checkpoint for the next eligible launch of a selected verifier. Omit `verifier` to match any verifier in this run. Include a concrete reason when Haydn proposes the checkpoint.

```json
{"schema_version":1,"operation":"submit","run_id":"RUN_UUID","request_id":"REQUEST_UUID","expected_revision":"CURRENT_REVISION","input":{"kind":"arm_checkpoint","verifier":"VERIFIER_ID","reason":"CHECKPOINT_REASON"}}
```

A matching launch returns `checkpoint_held` and the current hold IDs. Show them with the attempt and its exact verifier. When arming returns `claimed_attempt_ids`, preserve those attempts for observation because their dispatch already passed the checkpoint boundary. `checkpoint` continues a named hold, allows one approved launch through it, or withdraws a checkpoint before it is reached.

```sh
scripts/haydn checkpoint --run RUN_UUID --hold HOLD_UUID --revision REVISION --request-id REQUEST_UUID step --attempt ATTEMPT_UUID
scripts/haydn checkpoint --run RUN_UUID --hold HOLD_UUID --revision REVISION --request-id REQUEST_UUID continue
scripts/haydn checkpoint --run RUN_UUID --hold HOLD_UUID --revision REVISION --request-id REQUEST_UUID withdraw
```

Arm a checkpoint on a transition instead with `"transition":"delivery"` or `"transition":"integration"` and no verifier. The first delivery of a subject that reaches a delivery checkpoint returns `transition_held` with the subject and hold IDs, and records nothing until the hold is continued. An integration checkpoint holds `integrate` the same way, at the boundary `integration`, and does not hold delivery.

## Parallel assignments

`assignment add --into BRANCH --branch WORK_BRANCH --writes PATH...` and `assignment retire --assignment ID REASON` do this without a request. A sibling worktree on an active assignment's work branch may edit that assignment's writes when the `worktree` gate is `error`, which otherwise denies every sibling, and `check` and `status` there find the run.

Split parallel work into assignments that declare the paths they write, inside the run's scope. An assignment is admitted only when its writes overlap no active assignment and every prerequisite assignment has integrated; otherwise `assignment_not_admitted` lists the overlaps and pending prerequisites, and nothing is recorded.

An assignment may also declare `--reads PATH...`: it is not admitted while an active assignment writes an overlapping path (`pending_writers` names them). `haydn graph` builds on this: its nodes declare reads and writes, dependencies between them are inferred, and a node fires only when every input slot holds a receipt. `haydn graph plan` reports work, span and whether fanning out pays; `graph next` returns what to launch; `graph done` finishes a node only when its receipts exist.

```json
{"schema_version":1,"operation":"submit","run_id":"RUN_UUID","request_id":"REQUEST_UUID","expected_revision":"CURRENT_REVISION","input":{"kind":"assign","target_ref":"refs/heads/BRANCH","writes":["src/parser"],"resources":[],"prerequisites":[]}}
```

`scripts/haydn integrate --run RUN_UUID --assignment ASSIGNMENT_UUID --commit COMMIT --request-id REQUEST_UUID` moves the target ref to the commit with a compare-and-swap. It returns `integrated`, or `integration_blocked` with a `blocker`:
- `revision_held`: the assignment belongs to an earlier task revision;
- `conflict`: the commit changes paths that another active assignment writes, and the conflict is recorded on both;
- `outside_writes`: the commit changes paths outside the assignment's writes;
- `target_moved`: the commit does not build on the target, or the target moved during the swap;
- `target_checked_out`: a worktree has the target checked out;
- `criteria_unmet`: the commit's tree (`subject`) has open findings, a pending task decision, or lacks a verifier or review the delivery policy requires. Each entry of `blockers` names the requirement; verify or review that subject as for delivery, then integrate again.

Rebase on the moved target and integrate again. When `status` reports `assignment_held`, retire the assignment with its reason and replan the work:

```json
{"schema_version":1,"operation":"submit","run_id":"RUN_UUID","request_id":"REQUEST_UUID","expected_revision":"CURRENT_REVISION","input":{"kind":"retire_assignment","assignment_id":"ASSIGNMENT_UUID","reason":"REASON"}}
```

`integration_held` means an integration checkpoint holds the swap; continue it with `checkpoint continue`.

`scripts/haydn pause --run RUN_UUID --request-id REQUEST_UUID --reason REASON` holds the whole run: `inspect` reports `next: "paused"`, reservations and proposals return `transition_held` at `admission`, launches return `checkpoint_held`, and delivery returns `transition_held`. The output lists held reservations and executions that are still active. `scripts/haydn cancel --run RUN_UUID --attempt ATTEMPT_UUID --request-id REQUEST_UUID` retires an unlaunched attempt, or asks the approved runner to stop a launched one; reconcile it as usual and its receipt reports `cancelled`. Continue a pause with the `continue` control above on the pause's hold ID.

Inspect the latest revision before proposing a new control. A step preserves the hold and only allows the selected attempt. Other matching holds and the verifier's own approval still apply. Continuing before an allowed step launches retires that attempt and its approval. Reserve and approve a new attempt if the verifier is still needed. Start a new launch request after the hold changes. Use the previous launch request ID to recover its original disposition.
