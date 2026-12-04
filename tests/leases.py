"""Leases on fired nodes and integration slots (ADR 0097). The clock is pinned per invocation
through HAYDN_TEST_CLOCK, so nothing here sleeps."""

import json
import os
import unittest
import uuid

from run_graph import GraphCase, TARGET

T0 = 1_800_000_000_000
MIN = 60_000
CONFLICT = 3


class LeaseCase(GraphCase):
    def at(self, minutes, *argv, check=False, **flags):
        """Run `haydn graph ARGV` with the clock `minutes` after T0."""
        env = {**os.environ, "HAYDN_TEST_CLOCK": str(T0 + int(minutes * MIN))}
        head = argv[:2] if argv[0] == "slot" else argv[:1]
        result = self.fixture.cli("graph", *head, "--store", self.fixture.store, "--run", self.run,
                                  *argv[len(head):], check=False, env=env)
        if check:
            self.assertEqual(result.returncode, 0, result.stderr)
        self.last = result
        return json.loads(result.stdout) if result.stdout.strip() else {"stderr": result.stderr}

    def edit_as(self, agent, minutes):
        self.calls += 1
        payload = {"session_id": self.session, "cwd": self.repo, "hook_event_name": "PostToolUse",
                   "tool_use_id": f"call-{self.calls}", "tool_name": "Edit", "agent_id": agent,
                   "tool_input": {"file_path": f"{self.repo}/src/lib.rs", "old_string": "x", "new_string": "y"}}
        env = {**os.environ, "HAYDN_TEST_CLOCK": str(T0 + int(minutes * MIN))}
        self.fixture.cli("hook", "post-tool-use", "--store", self.fixture.store,
                         payload=json.dumps(payload), env=env)

    def lease(self, node, minutes):
        return self.at(minutes, "show", check=True)["nodes"][
            next(i for i, n in enumerate(self.at(minutes, "show")["nodes"]) if n["id"] == node)]["lease"]

    def revision(self):
        return self.at(0, "show")["revision"]

    def state(self, node):
        return next(n for n in self.at(0, "show")["nodes"] if n["id"] == node)["state"]

    def fire_at(self, minutes, node, agent, *flags):
        return self.at(minutes, "fire", node, "--agent", agent, *flags)


class LiveLeaseTests(LeaseCase):
    def test_fire_grants_a_lease_and_a_live_one_blocks_another_fire(self):
        self.open_run()
        self.add("research", "look", node_id="n1")
        fired = self.fire_at(0, "n1", "a1")
        self.assertEqual(fired["state"], "fired", fired)
        lease = self.lease("n1", 1)
        self.assertEqual((lease["owner"], lease["standing"]), ("a1", "live"))
        self.assertEqual(lease["expires_at_ms"] - lease["granted_ms"], 30 * MIN)

        refused = self.fire_at(10, "n1", "a2")
        self.assertEqual(refused["disposition"], "graph_refused", refused)
        self.assertIn("already fired, by a1", refused["reason"])
        # The same owner again is a no-op and writes nothing.
        before = self.revision()
        again = self.fire_at(10, "n1", "a1")
        self.assertEqual(again["disposition"], "unchanged", again)
        self.assertEqual(self.revision(), before)

    def test_ttl_flag_and_policy_set_the_lease_length(self):
        self.open_run('[graph]\nlease_ttl = "10m"\n')
        self.add("research", "look", node_id="n1")
        self.add("research", "look more", node_id="n2")
        self.fire_at(0, "n1", "a1")
        self.fire_at(0, "n2", "a1", "--ttl", "2h")
        self.assertEqual(self.lease("n1", 0)["expires_at_ms"], T0 + 10 * MIN)
        self.assertEqual(self.lease("n2", 0)["expires_at_ms"], T0 + 120 * MIN)
        bad = self.fixture.cli("graph", "fire", "n1", "--agent", "x", "--ttl", "soon",
                               "--store", self.fixture.store, "--run", self.run, check=False)
        self.assertEqual(bad.returncode, 1, bad.stderr)

    def test_the_owners_event_renews_the_lease_and_another_agents_does_not(self):
        self.open_run()
        self.add("research", "one", node_id="n1")
        self.add("research", "two", node_id="n2")
        self.fire_at(0, "n1", "a1")
        self.fire_at(0, "n2", "a2")
        self.edit_as("a1", 25)
        self.edit_as("a1", 26)
        # a1's edits renew n1 (to 26 + 30 = 56 minutes) and say nothing for n2.
        n1, n2 = self.lease("n1", 40), self.lease("n2", 40)
        self.assertEqual((n1["standing"], n1["expires_at_ms"]), ("live", T0 + 56 * MIN), n1)
        self.assertEqual((n2["standing"], n2["expires_at_ms"]), ("in_grace", T0 + 30 * MIN), n2)
        self.assertEqual(n2["label"], "lease expired, in grace")

    def test_heartbeat_renews_only_for_the_owner(self):
        self.open_run()
        self.add("research", "one", node_id="n1")
        self.fire_at(0, "n1", "a1")
        beat = self.at(20, "heartbeat", "n1", "--agent", "a1", check=True)
        self.assertEqual(beat["expires_at_ms"], T0 + 50 * MIN, beat)
        before = self.revision()
        self.at(25, "heartbeat", "n1", "--agent", "a2")
        self.assertEqual(self.last.returncode, 1, self.last.stderr)
        self.assertEqual(self.lease("n1", 25)["expires_at_ms"], T0 + 50 * MIN)
        self.assertEqual(self.revision(), before, "a renewal is not a new run revision")


class SessionTests(LeaseCase):
    """A session bound by `graph fire --agent` renews with no --agent anywhere."""

    def shell(self, session, command, minutes, agent=None):
        self.calls += 1
        payload = {"session_id": session, "cwd": self.repo, "hook_event_name": "PreToolUse",
                   "tool_use_id": f"call-{self.calls}", "tool_name": "Bash",
                   "tool_input": {"command": command}}
        if agent:
            payload["agent_id"] = agent
        env = {**os.environ, "HAYDN_TEST_CLOCK": str(T0 + int(minutes * MIN))}
        self.fixture.cli("hook", "pre-tool-use", "--store", self.fixture.store,
                         payload=json.dumps(payload), env=env)

    def test_a_check_in_the_owners_session_renews_and_one_in_another_session_does_not(self):
        self.open_run()
        self.add("research", "one", node_id="n1")
        self.add("research", "two", node_id="n2")
        mine, other = self.session, "other-" + self.session
        self.shell(mine, "scripts/haydn graph fire n1 --agent a1", 0)
        self.fire_at(0, "n1", "a1")
        self.fire_at(0, "n2", "a2")
        # The owner's session runs a check, with no --agent anywhere.
        self.shell(mine, "scripts/haydn check unit", 25)
        # A session that never fired anything renews nothing.
        self.shell(other, "scripts/haydn check unit", 26)
        n1, n2 = self.lease("n1", 40), self.lease("n2", 40)
        self.assertEqual((n1["standing"], n1["expires_at_ms"]), ("live", T0 + 55 * MIN), n1)
        self.assertEqual((n2["standing"], n2["expires_at_ms"]), ("in_grace", T0 + 30 * MIN), n2)

    def test_an_event_that_names_an_agent_renews_only_that_agents_leases(self):
        self.open_run()
        self.add("research", "one", node_id="n1")
        self.add("research", "two", node_id="n2")
        self.shell(self.session, "scripts/haydn graph fire n1 --agent a1", 0)
        self.shell(self.session, "scripts/haydn graph fire n2 --agent a2", 0)
        self.fire_at(0, "n1", "a1")
        self.fire_at(0, "n2", "a2")
        # The session is bound to both: an event naming a2 renews a2 alone.
        self.shell(self.session, "scripts/haydn log note", 20, agent="a2")
        self.assertEqual(self.lease("n1", 40)["standing"], "in_grace")
        self.assertEqual(self.lease("n2", 40)["standing"], "live")
        # One that names neither renews both.
        self.shell(self.session, "scripts/haydn check unit", 45)
        self.assertEqual((self.lease("n1", 50)["standing"], self.lease("n2", 50)["standing"]),
                         ("live", "live"))

    def test_continue_shows_each_nodes_lease_state(self):
        self.open_run()
        self.add("research", "one", node_id="n1")
        self.fire_at(0, "n1", "a1")
        env = {**os.environ, "HAYDN_TEST_CLOCK": str(T0 + 100 * MIN)}
        result = self.fixture.cli("continue", "--store", self.fixture.store, "--request-id", "c1",
                                  check=False, env=env)
        self.assertEqual(result.returncode, 0, result.stderr)
        [line] = json.loads(result.stdout)["resume"]["leases"]
        self.assertEqual((line["subject"], line["lease"]["label"]), ("node:n1", "orphaned: reclaimable"))

    def test_recall_shows_the_same_lease_state_with_full(self):
        self.open_run()
        self.add("research", "one", node_id="n1")
        self.fire_at(0, "n1", "a1")
        env = {**os.environ, "HAYDN_TEST_CLOCK": str(T0 + 100 * MIN)}
        result = self.fixture.cli("recall", "--full", "--store", self.fixture.store,
                                  "--repo", self.fixture.repo, check=False, env=env)
        self.assertEqual(result.returncode, 0, result.stderr)
        report = json.loads(result.stdout)
        [thread] = [thread for group in report["contexts"] for thread in group["threads"]
                    if thread["run"] == self.run]
        [line] = thread["detail"]["leases"]
        self.assertEqual((line["subject"], line["lease"]["label"]), ("node:n1", "orphaned: reclaimable"))


class ReclaimTests(LeaseCase):
    def test_grace_then_reclaim_returns_the_node_and_records_the_recovery(self):
        self.open_run()
        self.add("research", "look", node_id="n1")
        old = self.folder / "old-worktree"
        self.fixture.git("worktree", "add", "-q", str(old), "-b", "old/n1")
        (old / "notes.txt").write_text("half done\n")
        self.fire_at(0, "n1", "a1", "--worktree", str(old))
        self.edit_as("a1", 5)

        # Expired in grace, and not yet reclaimable, up to 90 minutes after the last event.
        listed = self.at(36, "next", check=True)
        [note] = listed["leases"]
        self.assertEqual((note["subject"], note["label"]), ("node:n1", "lease expired, in grace"))
        refused = self.at(36, "reclaim", "n1")
        self.assertEqual(refused["disposition"], "graph_refused", refused)
        self.assertIn("in grace", refused["reason"])
        self.assertEqual(self.at(95, "reclaim", "n1")["disposition"], "graph_refused")
        self.assertEqual(self.state("n1"), "fired")

        # Past it: orphaned, reported by `next`, and reclaimable.
        [note] = self.at(96, "next", check=True)["leases"]
        self.assertEqual(note["label"], "orphaned: reclaimable")
        done = self.at(96, "reclaim", "n1", check=True)
        self.assertEqual(done["disposition"], "graph_changed", done)
        [recovered] = done["recovered"]
        self.assertEqual(recovered["previous_owner"], "a1")
        self.assertEqual(recovered["worktree"], str(old))
        self.assertEqual(recovered["worktree_head"], self.fixture.git("-C", str(old), "rev-parse", "HEAD"))
        self.assertEqual(recovered["last_event"]["via"], "edit")
        self.assertEqual(self.state("n1"), "enabled")
        # Nothing was deleted: the previous worktree and its work are still there.
        self.assertEqual((old / "notes.txt").read_text(), "half done\n")
        # The recovery is in the journal, and another agent may take the node.
        self.assertEqual(self.fire_at(97, "n1", "a2")["state"], "fired")

    def test_a_fire_never_steals_in_grace_or_orphaned(self):
        self.open_run()
        self.add("research", "look", node_id="n1")
        self.fire_at(0, "n1", "a1")
        for minutes in (10, 45, 200):
            self.assertEqual(self.fire_at(minutes, "n1", "a2")["disposition"], "graph_refused")
        self.assertIn("graph reclaim n1", self.fire_at(200, "n1", "a2")["reason"])

    def test_dry_run_changes_nothing_and_all_sweeps_only_orphans(self):
        self.open_run()
        self.add("research", "one", node_id="n1")
        self.add("research", "two", node_id="n2")
        self.fire_at(0, "n1", "a1", "--ttl", "1m")
        self.fire_at(0, "n2", "a2")
        before = self.revision()
        plan = self.at(100, "reclaim", "--all", "--dry-run", check=True)
        self.assertEqual([r["subject"] for r in plan["would_reclaim"]], ["node:n1", "node:n2"])
        self.assertEqual(plan["dry_run"], True)
        self.assertEqual(self.revision(), before)
        self.assertEqual((self.state("n1"), self.state("n2")), ("fired", "fired"))
        swept = self.at(40, "reclaim", "--all", "--dry-run", check=True)
        self.assertEqual([r["subject"] for r in swept["would_reclaim"]], ["node:n1"])
        self.assertEqual([r["subject"] for r in swept["not_reclaimable"]], ["node:n2"])
        self.at(40, "reclaim", "--all", check=True)
        self.assertEqual((self.state("n1"), self.state("n2")), ("enabled", "fired"))


class GuardTests(LeaseCase):
    def test_a_stale_revision_writes_nothing_and_exits_with_the_conflict_code(self):
        self.open_run()
        self.add("research", "look", node_id="n1")
        revision = self.revision()
        self.add("research", "another", node_id="n2")
        stale = self.at(0, "fire", "n1", "--agent", "a1", "--if-revision", revision)
        self.assertEqual(self.last.returncode, CONFLICT, self.last.stderr)
        self.assertEqual(stale["disposition"], "stale", stale)
        self.assertEqual(self.state("n1"), "enabled")
        # Losing a race is not a failure: another failure exits 1.
        broken = self.fixture.cli("graph", "show", "--store", self.fixture.store, "--run", "no-such-run",
                                  check=False)
        self.assertEqual(broken.returncode, 1)
        # The current revision goes through.
        current = self.revision()
        fired = self.at(0, "fire", "n1", "--agent", "a1", "--if-revision", current)
        self.assertEqual((self.last.returncode, fired["state"]), (0, "fired"), fired)

    def test_leaving_out_agent_is_no_way_around_the_fence(self):
        self.open_run()
        self.add("custom", "work", "--output", "entry:work-done", node_id="n1")
        self.add("research", "other", node_id="n2")
        self.fire_at(0, "n1", "a1")
        self.fire_at(0, "n2", "a2")
        self.log("finished", tag="work-done")
        for verb, extra in (("done", ()), ("fail", ("gave up",)), ("retire", ("no longer needed",))):
            refused = self.at(1, verb, "n1", *extra)
            self.assertEqual(refused["disposition"], "graph_refused", (verb, refused))
            self.assertIn("held by a1", refused["reason"])
            self.assertEqual(self.last.returncode, 0)
        self.assertEqual(self.state("n1"), "fired")
        # In grace it is still fenced; a slot too.
        self.assertEqual(self.at(40, "done", "n1")["disposition"], "graph_refused")
        self.at(0, "slot", "take", TARGET, "--agent", "i1", check=True)
        released = self.at(1, "slot", "release", TARGET)
        self.assertEqual(released["disposition"], "graph_refused", released)
        # Past grace the node is orphaned: only reclaim takes it, with or without --agent.
        for verb, extra in (("done", ()), ("fail", ("gave up",)), ("retire", ("no longer needed",))):
            refused = self.at(100, verb, "n1", *extra)
            self.assertEqual(refused["disposition"], "graph_refused", (verb, refused))
            self.assertIn("graph reclaim n1", refused["reason"])
            other = self.at(100, verb, "n1", *extra, "--agent", "a2")
            self.assertEqual(other["disposition"], "graph_refused", (verb, other))
        self.assertEqual(self.at(100, "slot", "release", TARGET)["disposition"], "graph_refused")
        self.assertIn(f"graph reclaim slot:{TARGET}", self.at(100, "slot", "release", TARGET)["reason"])
        self.assertEqual(self.state("n1"), "fired")
        # After reclaim the node has no lease, and behaves as a node that never had one.
        self.at(100, "reclaim", "n1", check=True)
        self.assertEqual(self.at(101, "done", "n1", check=True)["state"], "done")
        # The owner passes.
        self.assertEqual(self.at(1, "slot", "release", TARGET, "--agent", "i1", check=True)["disposition"],
                         "graph_changed")

    def test_a_done_by_an_agent_that_is_not_the_owner_is_refused(self):
        self.open_run()
        self.add("custom", "work", "--output", "entry:work-done", node_id="n1")
        self.fire_at(0, "n1", "a1")
        self.log("finished", tag="work-done")
        refused = self.at(1, "done", "n1", "--agent", "a2")
        self.assertEqual(refused["disposition"], "graph_refused", refused)
        self.assertIn("held by a1", refused["reason"])
        self.assertEqual(self.state("n1"), "fired")
        failed = self.at(1, "fail", "n1", "--agent", "a2", "gave up")
        self.assertEqual(failed["disposition"], "graph_refused", failed)
        self.assertEqual(self.at(1, "done", "n1", "--agent", "a1", check=True)["state"], "done")


class SlotTests(LeaseCase):
    def integrate(self, assignment, commit, agent=None, check=False):
        argv = ["integrate", "--store", self.fixture.store, "--run", self.run, "--assignment", assignment,
                "--commit", commit, "--request-id", str(uuid.uuid4())]
        if agent:
            argv += ["--agent", agent]
        result = self.fixture.cli(*argv, check=False)
        return json.loads(result.stdout)

    def assign(self, branch, path):
        reply = json.loads(self.fixture.cli(
            "assignment", "add", "--store", self.fixture.store, "--run", self.run,
            "--into", TARGET, "--branch", branch, "--writes", path).stdout)
        self.assertEqual(reply["disposition"], "assignment_admitted", reply)
        return reply["assignment_id"]

    def test_two_integrators_contend_for_the_slot_and_one_waits(self):
        self.open_run()
        first = self.assign("slice/a", "test.sh")
        second = self.assign("slice/b", "src")
        take = self.at(0, "slot", "take", TARGET, "--agent", "i1", check=True)
        self.assertEqual(take["disposition"], "graph_changed", take)
        waits = self.at(1, "slot", "take", TARGET, "--agent", "i2")
        self.assertEqual(waits["disposition"], "graph_refused", waits)
        self.assertIn("held by i1", waits["reason"])
        shown = self.at(1, "slot", "show", check=True)
        self.assertEqual(shown["integrators"], ["i1"])
        self.assertEqual(shown["slots"][0]["lease"]["owner"], "i1")

        # i2 may not integrate while i1 holds the slot; i1 may.
        commit_a = self.commit_of(self.fixture.tree({"test.sh": "true\n# a\n"}), TARGET)
        commit_b = self.commit_of(self.fixture.tree({"src/lib.rs": "fn b() {}\n"}), commit_a)
        blocked = self.integrate(second, commit_b, agent="i2")
        self.assertEqual(blocked["disposition"], "integration_blocked", blocked)
        self.assertEqual(blocked["blocker"]["kind"], "slot_held", blocked)
        self.assertEqual(blocked["blocker"]["owner"], "i1")
        self.assertEqual(self.integrate(first, commit_a, agent="i1")["disposition"], "integrated")

        # i1 releases (only its own); i2 takes it and then integrates.
        refused = self.at(2, "slot", "release", TARGET, "--agent", "i2")
        self.assertEqual(refused["disposition"], "graph_refused", refused)
        self.at(3, "slot", "release", TARGET, "--agent", "i1", check=True)
        self.assertEqual(self.at(4, "slot", "take", TARGET, "--agent", "i2", check=True)["disposition"],
                         "graph_changed")
        self.assertEqual(self.integrate(second, commit_b, agent="i2")["disposition"], "integrated")

    def test_an_expired_slot_is_reclaimed_like_a_node(self):
        self.open_run()
        self.at(0, "slot", "take", TARGET, "--agent", "i1", check=True)
        self.assertEqual(self.at(60, "slot", "take", TARGET, "--agent", "i2")["disposition"], "graph_refused")
        self.assertEqual(self.at(60, "reclaim", f"slot:{TARGET}")["disposition"], "graph_refused")
        done = self.at(100, "reclaim", f"slot:{TARGET}", check=True)
        self.assertEqual(done["recovered"][0]["previous_owner"], "i1")
        self.assertEqual(self.at(101, "slot", "take", TARGET, "--agent", "i2", check=True)["disposition"],
                         "graph_changed")

    def test_a_lone_integrator_needs_no_slot_and_several_need_one(self):
        self.open_run()
        first = self.assign("slice/a", "test.sh")
        self.add("integrate", "land it", node_id="land")
        commit = self.commit_of(self.fixture.tree({"test.sh": "true\n# a\n"}), TARGET)
        # With no integrator recorded, the slot is taken implicitly.
        self.assertEqual(self.integrate(first, commit)["disposition"], "integrated")
        second = self.assign("slice/b", "src")
        # Two integrators are recorded once a second one takes a slot.
        self.at(0, "slot", "take", TARGET, "--agent", "i1", check=True)
        self.at(0, "slot", "release", TARGET, "--agent", "i1", check=True)
        self.at(0, "slot", "take", TARGET, "--agent", "i2", check=True)
        self.at(0, "slot", "release", TARGET, "--agent", "i2", check=True)
        commit_b = self.commit_of(self.fixture.tree({"src/lib.rs": "fn b() {}\n"}), commit)
        needs = self.integrate(second, commit_b, agent="i3")
        self.assertEqual(needs["blocker"]["kind"], "slot_required", needs)


if __name__ == "__main__":
    unittest.main()
