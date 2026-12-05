import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

from conformance import BINARY, Fixture, opening, schema_errors


RATE = {"kind": "outcome_rate", "id": "timeouts", "outcome": "timed_out", "at_most_bp": 100}
SPEED = {"kind": "speed", "measure": "p95"}


def protocol(id, **extra):
    return {
        "id": id, "version": 1, "outcome": "export latency",
        "workload": {"description": "replayed export requests", "arrival": {"kind": "independent"}},
        "correctness": "golden export comparison", "latency_unit": "ms",
        "conditions": ["cache", "fixtures"],
        "measures": [{"id": "p95", "statistic": {"kind": "percentile", "p": 95}, "population": "succeeded"}],
        "method": {"source": "repository", "description": "bench script"},
        "tuning": {"baseline": "release profile, warm cache", "candidate": "release profile, warm cache"},
        "objective": {"kind": "maintenance"}, **extra,
    }


def measured(id, variant, role="candidate", phase="exploratory", latency=100, **extra):
    return {
        "id": id, "variant": variant, "role": role, "phase": phase, "protocol_version": 1,
        "subject": f"tree-{variant}", "started_ms": 1, "finished_ms": 2,
        "conditions": {"cache": "cold", "fixtures": "v1"},
        "counts": {"intended": 100, "submitted": 100, "succeeded": 100, "failed": 0, "timed_out": 0},
        "latencies": {"succeeded": [latency] * 100},
        "correctness": {"status": "verified", "evidence": "golden files match"}, **extra,
    }


def baseline(id="base", phase="exploratory"):
    return measured(id, "main", role="baseline", phase=phase)


def estimate(against, low_bp, high_bp):
    return {"measure": "p95", "against": against, "low_bp": low_bp, "high_bp": high_bp, "method": "bootstrap"}


class Base(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory(dir=Path.home(), prefix="haydn-performance-")
        self.addCleanup(folder.cleanup)
        self.fixture = Fixture(Path(folder.name))
        self.clock = 1_000
        tree = self.fixture.tree({"src/lib.rs": "pub fn export() {}\n"})
        self.run = self.cli("coordinator", "--store", self.fixture.store,
                            payload=opening(tree))["run_id"]

    def at(self, *argv, payload=None, check=True):
        self.clock += 1_000
        return subprocess.run(
            [BINARY, "--full", *argv], cwd=self.fixture.repo,
            input=None if payload is None else json.dumps(payload),
            text=True, capture_output=True, check=check, timeout=90,
            env={**os.environ, "HAYDN_TEST_CLOCK": str(self.clock)},
        )

    def cli(self, *argv, payload=None):
        return json.loads(self.at(*argv, payload=payload).stdout)

    def checked(self, name, output):
        schema = json.loads(self.fixture.cli("schema", name).stdout)
        self.assertEqual(schema_errors(output, schema), [], name)
        self.assertNotEqual(schema_errors({}, schema), [], name)
        return output

    def refused(self, text, *argv, payload=None):
        result = self.at(*argv, payload=payload, check=False)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(text, result.stderr)

    def scope(self):
        return ("--store", self.fixture.store, "--run", self.run)

    def declare(self, body):
        return self.checked("performance-protocol-output", self.cli(
            "performance", "protocol", *self.scope(), payload=body))

    def record(self, comparison, body):
        return self.checked("performance-record-output", self.cli(
            "performance", "record", *self.scope(), "--comparison", comparison, payload=body))

    def report(self, comparison):
        [found] = self.checked("performance-report-output", self.cli(
            "performance", "report", *self.scope(), "--comparison", comparison))["comparisons"]
        return found

    def compared(self, body, sets):
        self.declare(body)
        for item in sets:
            self.record(body["id"], item)
        return self.report(body["id"])

    def measurement(self, report, id):
        [found] = [item for item in report["measurements"] if item["recording"]["id"] == id]
        return found

    def criterion(self, measurement, id):
        [found] = [item for item in measurement["criteria"] if item["criterion"] == id]
        return found


class PerformanceTests(Base):
    def test_a_protocol_is_declared_before_its_measurements(self):
        body = protocol("latency", criteria=[RATE], objective=SPEED)
        self.refused("not declared", "performance", "record", *self.scope(), "--comparison", "latency",
                     payload=baseline())
        declared = self.declare(body)
        self.assertEqual((declared["comparison"], declared["declared_ms"], declared["replayed"]),
                         ("latency", self.clock, False))
        self.assertTrue(self.declare(body)["replayed"])
        self.refused("declare a new comparison id", "performance", "protocol", *self.scope(),
                     payload={**body, "outcome": "another outcome"})
        self.refused("protocol version", "performance", "record", *self.scope(), "--comparison", "latency",
                     payload={**baseline(), "protocol_version": 2})
        self.refused("unknown field", "performance", "protocol", *self.scope(),
                     payload={**body, "id": "other", "extra": 1})

        recorded = self.record("latency", baseline())
        self.assertEqual((recorded["recording"]["recorded_ms"], recorded["replayed"]), (self.clock, False))
        self.assertTrue(self.record("latency", baseline())["replayed"])
        self.refused("record a new measurement id", "performance", "record", *self.scope(),
                     "--comparison", "latency", payload=measured("base", "main", role="baseline", latency=90))
        self.refused("is not declared", "performance", "report", *self.scope(), "--comparison", "missing")

    def test_faster_successes_do_not_hide_timeouts(self):
        before = baseline()
        before["counts"].update(intended=1000, submitted=1000, succeeded=1000)
        before["latencies"]["succeeded"] = [100] * 1000
        fast = measured("fast", "fast")
        fast["counts"].update(intended=1000, submitted=1000, succeeded=800, timed_out=200)
        fast["latencies"]["succeeded"] = [60] * 800
        report = self.compared(protocol("latency", criteria=[RATE], objective=SPEED), [before, fast])
        [base_p95] = self.measurement(report, "base")["measures"]
        self.assertEqual((base_p95["population"], base_p95["count"], base_p95["value"]), ("succeeded", 1000, 100))
        fast = self.measurement(report, "fast")
        [p95] = fast["measures"]
        self.assertEqual((p95["population"], p95["count"], p95["excluded_timed_out"], p95["value"]),
                         ("succeeded", 800, 200, 60))
        timeouts = self.criterion(fast, "timeouts")
        self.assertEqual((timeouts["status"], timeouts["observed"]["rate_bp"]), ("failed", 2000))
        self.assertEqual(fast["decision"], "failed")

    def test_omitted_submissions_leave_the_population_unknown(self):
        cut = measured("cut", "cut", latency=50)
        cut["counts"].update(submitted=70, succeeded=70)
        cut["latencies"]["succeeded"] = [50] * 70
        report = self.compared(protocol("latency", criteria=[RATE], objective=SPEED), [baseline(), cut])
        cut = self.measurement(report, "cut")
        self.assertEqual((cut["population"]["unsubmitted"], cut["population"]["status"]), (30, "unknown"))
        self.assertEqual(cut["population"]["arrival"], {"kind": "withheld"})
        self.assertEqual(self.criterion(cut, "timeouts")["reason"], "population_unknown")
        self.assertEqual(cut["decision"], "pending")

    def test_fixed_waiting_clients_report_their_narrower_scope(self):
        body = protocol("clients", criteria=[RATE], objective=SPEED)
        body["workload"]["arrival"] = {"kind": "waiting_clients", "clients": 8}
        looped = measured("loop", "cand", latency=50)
        del looped["counts"]["intended"]
        looped = self.measurement(self.compared(body, [baseline(), looped]), "loop")
        self.assertEqual((looped["population"]["status"], looped["population"]["arrival"]),
                         ("known", {"kind": "waiting_clients", "clients": 8}))
        self.assertEqual(looped["decision"], "met")

    def test_a_different_setup_keeps_criteria_pending(self):
        warm = measured("warm", "cache")
        warm["conditions"]["cache"] = "warm"
        report = self.compared(protocol("latency", criteria=[RATE], objective=SPEED),
                               [baseline(), warm, measured("fair", "cache")])
        warm = self.measurement(report, "warm")
        self.assertEqual(warm["setup"], {"kind": "differs", "differences": [
            {"condition": "cache", "baseline": "cold", "candidate": "warm"}]})
        self.assertEqual(self.criterion(warm, "timeouts")["reason"], "setup_differs")
        fair = self.measurement(report, "fair")
        self.assertEqual((fair["setup"], fair["decision"]), ({"kind": "comparable"}, "met"))

    def test_an_interval_across_the_limit_stays_pending(self):
        change = {"kind": "change", "id": "regression", "measure": "p95", "at_most_bp": 10500}
        report = self.compared(protocol("latency", criteria=[change]), [
            baseline(),
            measured("spans", "a", estimates=[estimate("base", 9800, 10700)]),
            measured("within", "b", estimates=[estimate("base", 9800, 10500)]),
        ])
        spans = self.criterion(self.measurement(report, "spans"), "regression")
        self.assertEqual((spans["status"], spans["reason"]), ("pending", "interval_spans_limit"))
        self.assertEqual(spans["observed"], {"kind": "interval", "low_bp": 9800, "high_bp": 10700})
        self.assertEqual(self.measurement(report, "within")["decision"], "met")

    def test_equivalent_variants_prefer_fewer_obligations(self):
        equivalence = {"measure": "p95", "within_bp": 300}
        report = self.compared(protocol("latency", equivalence=equivalence), [
            measured("plain", "plain"),
            measured("cached", "cached", obligations=["invalidate on export edits"],
                     estimates=[estimate("plain", 9800, 10100)]),
        ])
        [preference] = report["preferences"]
        self.assertEqual(preference["resolution"],
                         {"kind": "preferred", "variant": "plain", "basis": "fewer_obligations"})

    def confirmation(self, id, rule):
        change = {"kind": "change", "id": "faster", "measure": "p95", "at_most_bp": 9500}
        return protocol(id, criteria=[change], objective=SPEED, confirmation={
            "max_confirmations": 2, "on_rejection": rule, "sampling": "fresh fixtures",
            "stop_rule": "stop after the budget", "multiple_comparisons": "one confirmation per variant",
        })

    def explored(self, id, latency):
        return measured(id, id, latency=latency, estimates=[estimate("base", 9000, 9400)])

    def confirmed(self, id, variant, low, high):
        return measured(id, variant, phase="confirmation", estimates=[estimate("base2", low, high)])

    def test_the_declared_rule_governs_confirmation(self):
        explored = [baseline(), self.explored("quick", 60), self.explored("steady", 80),
                    baseline("base2", "confirmation"), self.confirmed("c1", "quick", 9800, 10200)]
        promoted = self.compared(self.confirmation("promote", "promote_next"),
                                 [*explored, self.confirmed("c2", "steady", 9000, 9200)])["selection"]
        self.assertEqual([item["variant"] for item in promoted["ranking"]], ["quick", "steady"])
        self.assertEqual([item["outcome"] for item in promoted["confirmations"]], ["rejected", "confirmed"])
        self.assertEqual((promoted["target"], promoted["claim"]["kind"]), ("met", "confirmed"))

        closed = self.compared(self.confirmation("close", "close"),
                               [*explored, self.confirmed("c2", "steady", 9000, 9200)])["selection"]
        self.assertEqual([item["outcome"] for item in closed["confirmations"]], ["rejected", "ineligible"])
        self.assertEqual((closed["investigation"], closed["target"]), ("closed", "failed"))
        self.assertEqual(closed["claim"]["kind"], "best_observed")

        retuned = {**self.explored("quick2", 55), "variant": "quick", "tuned_on": ["c1"]}
        fresh = self.compared(self.confirmation("fresh", "repeat"), [*explored, retuned])["selection"]
        self.assertEqual(fresh["needs_fresh_confirmation"], ["quick"])
        self.assertEqual(fresh["target"], "open")

    def test_an_exhausted_budget_closes_before_confirmation(self):
        selection = self.compared(self.confirmation("budget", "repeat"), [
            baseline(), self.explored("quick", 60), baseline("base2", "confirmation"),
            self.confirmed("c1", "quick", 9800, 10200), self.confirmed("c2", "quick", 9300, 9600),
            self.confirmed("c3", "quick", 9000, 9200),
        ])["selection"]
        self.assertEqual([item["outcome"] for item in selection["confirmations"]],
                         ["rejected", "inconclusive", "ineligible"])
        self.assertEqual((selection["remaining_confirmations"], selection["investigation"], selection["target"]),
                         (0, "closed", "failed"))

    def test_a_rough_estimate_is_labelled_and_leaves_the_target_open(self):
        body = {**self.confirmation("rough", "close"), "rough_estimate": True}
        selection = self.compared(body, [baseline(), self.explored("quick", 60)])["selection"]
        self.assertEqual((selection["remaining_confirmations"], selection["eligible"], selection["target"]),
                         (2, "quick", "open"))
        self.assertEqual(selection["claim"],
                         {"kind": "rough_estimate", "variant": "quick", "measurement": "quick", "value": 60})

    def test_unreadable_payloads_keep_criteria_pending(self):
        report = self.compared(protocol("latency", criteria=[RATE], objective=SPEED),
                               [baseline(), measured("fair", "cache")])
        recording = self.measurement(report, "fair")["recording"]
        shown = self.checked("artifact-show-output", self.cli(
            "artifact", "show", "--store", self.fixture.store, "--digest", recording["digest"]))
        self.assertEqual(shown["availability"], "available")
        self.assertEqual([item["role"] for item in shown["references"]], ["measurement"])
        self.assertEqual(json.loads(shown["content"])["id"], "fair")

        hex_digest = recording["digest"].removeprefix("sha256:")
        payload = Path(f"{self.fixture.store}.artifacts") / "sha256" / hex_digest[:2] / hex_digest
        payload.write_bytes(b"tampered")
        corrupt = self.measurement(self.report("latency"), "fair")
        self.assertEqual((corrupt["availability"], corrupt["decision"]), ("corrupt", "pending"))
        self.assertEqual(self.criterion(corrupt, "timeouts")["reason"], "payload_unavailable")
        payload.unlink()
        self.assertEqual(self.measurement(self.report("latency"), "fair")["availability"], "missing")

        whole = self.checked("performance-report-output", self.cli("performance", "report", *self.scope()))
        self.assertEqual([item["protocol"]["id"] for item in whole["comparisons"]], ["latency"])


ROUGH = {"rough_estimate": True, "objective": SPEED}


class VerdictTests(Base):
    """The verdict, the limiter, the bound and the gate need no runner: the
    sets here are the agent's, which a rough estimate accepts."""

    def verdict(self, body, sets, limiter=None):
        self.declare(body)
        for item in sets:
            self.record(body["id"], item)
        if limiter:
            self.limit(body["id"], limiter)
        return self.report(body["id"])["verdict"]

    def limit(self, comparison, limiter):
        return self.checked("performance-limiter-output", self.cli(
            "performance", "limiter", *self.scope(), "--comparison", comparison, payload=limiter))

    def profiled(self):
        """The digest of a stored artifact, standing for a profiling run's output."""
        self.declare(protocol("profile", **ROUGH))
        return self.record("profile", baseline("profiled"))["recording"]["digest"]

    def candidate(self, low_bp, high_bp, id="fast"):
        return measured(id, "fast", estimates=[estimate("base", low_bp, high_bp)])

    def test_a_protocol_states_each_sides_tuning(self):
        body = protocol("latency", **ROUGH)
        del body["tuning"]
        self.refused("tuning", "performance", "protocol", *self.scope(), payload=body)
        self.refused("configured differently", "performance", "protocol", *self.scope(), payload={
            **body, "tuning": {"baseline": "release", "candidate": "debug"}})
        self.declare({**body, "tuning": {"baseline": "release", "candidate": "debug",
                                         "configuration_compared": True}})

    def test_a_claimed_difference_without_a_limiter_is_inconclusive(self):
        body = protocol("latency", **ROUGH)
        verdict = self.verdict(body, [baseline(), self.candidate(7000, 8000)])
        self.assertEqual(verdict["result"], "inconclusive")
        self.assertEqual([(item["code"], item["text"]) for item in verdict["reasons"]],
                         [("no_limiter", "no limiter recorded")])
        self.assertEqual(verdict["observed"]["direction"], "faster")

    def test_a_limiter_with_its_evidence_lets_the_difference_stand(self):
        digest = self.profiled()
        body = protocol("latency", **ROUGH)
        self.declare(body)
        for item in (baseline(), self.candidate(7000, 8000)):
            self.record("latency", item)
        limiter = {"statement": "the export is bound by one lock in the writer",
                   "evidence": {"kind": "artifact", "digest": digest}}
        recorded = self.limit("latency", limiter)
        self.assertFalse(recorded["replayed"])
        self.assertTrue(self.limit("latency", limiter)["replayed"])
        report = self.report("latency")
        self.assertEqual(report["verdict"]["result"], "faster")
        self.assertEqual(report["limiter"]["statement"], limiter["statement"])
        self.refused("no stored artifact", "performance", "limiter", *self.scope(),
                     "--comparison", "latency", payload={**limiter, "evidence": {
                         "kind": "artifact", "digest": "sha256:" + "0" * 64}})
        self.refused("no attempt", "performance", "limiter", *self.scope(),
                     "--comparison", "latency", payload={**limiter, "evidence": {
                         "kind": "attempt", "attempt_id": "missing"}})
        self.refused("unknown field", "performance", "limiter", *self.scope(),
                     "--comparison", "latency", payload={**limiter, "extra": 1})

    def test_slower_needs_a_limiter_and_no_difference_does_not(self):
        digest = self.profiled()
        slower = self.verdict(protocol("slow", **ROUGH), [baseline(), self.candidate(11000, 12000)])
        self.assertEqual([item["code"] for item in slower["reasons"]], ["no_limiter"])
        self.limit("slow", {"statement": "the cache is cold on every request",
                            "evidence": {"kind": "artifact", "digest": digest}})
        self.assertEqual(self.report("slow")["verdict"]["result"], "slower")
        same = self.verdict(protocol("same", **ROUGH), [baseline(), self.candidate(9800, 10200)])
        self.assertEqual(same["result"], "no_measurable_difference")

    def test_an_improvement_past_the_amdahl_bound_is_inconclusive(self):
        digest = self.profiled()
        limiter = {"statement": "the export is bound by one lock in the writer",
                   "evidence": {"kind": "artifact", "digest": digest}}
        body = protocol("bound", changed_share_bp=1000, **ROUGH)
        verdict = self.verdict(body, [baseline(), self.candidate(5000, 6000)], limiter)
        self.assertEqual(verdict["result"], "inconclusive")
        self.assertEqual([(item["code"], item["text"]) for item in verdict["reasons"]], [(
            "past_amdahl_bound",
            "exceeds the possible speedup: this measured something other than the work")])
        report = self.report("bound")
        # A tenth of the path can give at most 1 / 0.9 of the speed.
        self.assertEqual(report["speedup_bound"], {"changed_share_bp": 1000, "max_speedup_bp": 11111})
        within = self.verdict(protocol("inside", changed_share_bp=1000, **ROUGH),
                              [baseline(), self.candidate(9100, 9400)], limiter)
        self.assertEqual(within["result"], "faster")

    def test_missing_counts_and_agent_sets_are_reasons_to_hold_the_verdict(self):
        digest = self.profiled()
        limiter = {"statement": "x", "evidence": {"kind": "artifact", "digest": digest}}
        cut = self.candidate(7000, 8000)
        del cut["counts"]["intended"]
        verdict = self.verdict(protocol("counts", **ROUGH), [baseline(), cut], limiter)
        self.assertEqual([item["code"] for item in verdict["reasons"]], ["missing_counts"])
        strict = self.verdict(protocol("strict", objective=SPEED),
                              [baseline(), self.candidate(7000, 8000)], limiter)
        self.assertEqual(strict["result"], "inconclusive")
        self.assertEqual([item["text"] for item in strict["reasons"]],
                         ["agent-executed sets where Haydn-executed sets are required"])

    def test_the_report_says_whether_relevance_was_measured(self):
        report = self.compared(protocol("latency", **ROUGH), [baseline(), self.candidate(7000, 8000)])
        self.assertEqual(report["relevance"]["kind"], "not_measured")
        self.assertIn("relevance was not measured", report["relevance"]["note"])
        paths = {"measures": [
            {"id": "p95", "statistic": {"kind": "percentile", "p": 95}, "population": "succeeded"},
            {"id": "parse", "statistic": {"kind": "mean"}, "population": "succeeded", "series": "parse"},
            {"id": "request", "statistic": {"kind": "mean"}, "population": "succeeded", "series": "request"},
        ], "end_to_end": {"micro": "parse", "end_to_end": "request"}}
        before = {**baseline(), "series": {"parse": [40] * 10, "request": [200] * 10}}
        after = {**self.candidate(7000, 8000), "series": {"parse": [20] * 10, "request": [180] * 10}}
        report = self.compared(protocol("path", **paths, **ROUGH), [before, after])
        self.assertEqual(
            {key: report["relevance"][key] for key in
             ("kind", "micro_share_of_path_bp", "micro_change_share_of_path_bp")},
            {"kind": "measured", "micro_share_of_path_bp": 2000, "micro_change_share_of_path_bp": 1000})

    def test_a_set_the_agent_publishes_cannot_claim_to_be_haydns(self):
        self.declare(protocol("latency", objective=SPEED))
        self.refused("cannot claim to be run by Haydn", "performance", "record", *self.scope(),
                     "--comparison", "latency", payload={**baseline(), "executed_by": "haydn"})
        recorded = self.record("latency", {**baseline(), "executed_by": "agent"})
        self.assertEqual(recorded["recording"]["executed_by"], "agent")
        self.assertEqual(self.report("latency")["measurements"][0]["executed_by"], "agent")

    def test_a_confirmation_is_always_against_the_runs_baseline(self):
        self.declare(protocol("latency", objective=SPEED, measuring={"verifier": "bench", "samples": 5}))
        self.refused("drop --base or use --phase exploratory", "performance", "run", *self.scope(),
                     "--comparison", "latency", "--phase", "confirmation", "--base", "tree-parent")

    def criteria(self):
        status = json.loads(self.at("status", "--store", self.fixture.store, "--run", self.run).stdout)
        return {item["id"]: item["state"] for item in status["criteria"]}

    def test_delivery_that_relies_on_a_comparison_refuses_agent_sets(self):
        self.declare(protocol("agent", objective=SPEED))
        self.declare(protocol("rough", **ROUGH))
        missing = json.loads(self.at(
            "criterion", "add", "--store", self.fixture.store, "--run", self.run,
            "--id", "C0", "--comparison", "missing", "faster").stdout)
        self.assertEqual(missing["disposition"], "rejected", missing)
        self.assertIn("is not declared", missing["reason"])
        for name in ("agent", "rough"):
            added = json.loads(self.at(
                "criterion", "add", "--store", self.fixture.store, "--run", self.run,
                "--id", name, "--comparison", name, "the export is faster").stdout)
            self.assertEqual(added["disposition"], "criterion_recorded", added)
        self.assertEqual(self.criteria(), {"agent": "comparison_unmeasured", "rough": "comparison_unmeasured"})
        for name in ("agent", "rough"):
            self.record(name, baseline(f"{name}-base"))
            self.record(name, self.candidate(7000, 8000, f"{name}-fast") | {
                "estimates": [estimate(f"{name}-base", 7000, 8000)]})
        self.assertEqual(self.criteria(), {"agent": "comparison_agent_executed", "rough": "met"})


@unittest.skipUnless(
    os.environ.get("HAYDN_TEST_RUNNER"),
    "requires a container runner (HAYDN_TEST_RUNNER): `performance run` measures through the runner `check` uses")
class RunTests(unittest.TestCase):
    """Haydn runs the measuring verifier on both trees, alternating the sides."""

    BENCH = (
        "set -eu\n"
        "n=$(cat src/work.txt)\n"
        "lat=$(awk -v n=\"$n\" 'BEGIN { for (i = 0; i < 10; i++) printf \"%s%d\", (i ? \",\" : \"\"), n }')\n"
        "printf '{\"conditions\":{\"cache\":\"cold\",\"fixtures\":\"v1\"},"
        "\"counts\":{\"intended\":10,\"submitted\":10,\"succeeded\":10,\"failed\":0,\"timed_out\":0},"
        "\"latencies\":{\"succeeded\":[%s]},"
        "\"correctness\":{\"status\":\"verified\",\"evidence\":\"the output matched\"}}\\n' \"$lat\"\n"
    )
    PROFILE = "set -eu\necho 'hot path: the lock in the writer'\n"
    POLICY = (
        "schema_version = 1\n"
        '[delivery]\ntarget_ref = "refs/haydn-test/target"\nrequired_verifiers = []\nindependent_review = false\n'
        + "".join(
            f'[[verifications]]\nid = "{name}"\nstage = "verify"\n'
            f'argv = ["/bin/sh", "{name}.sh"]\ncriterion = "CONTRIBUTING.md"\n'
            for name in ("bench", "profile"))
    )

    def setUp(self):
        folder = tempfile.TemporaryDirectory(dir=Path.home(), prefix="haydn-measure-")
        self.addCleanup(folder.cleanup)
        self.folder = Path(folder.name)
        self.fixture = Fixture(folder.name)
        runner = json.loads(os.environ["HAYDN_TEST_RUNNER"])
        options = dict(zip(runner[::2], runner[1::2]))
        config = self.folder / "config" / "haydn" / "config.toml"
        config.parent.mkdir(parents=True)
        config.write_text(
            "[runner]\n"
            f'docker_bin = "{options["--container-client"]}"\n'
            f'docker_socket = "{options["--container-socket"]}"\n'
            f'image = "{options["--runner-image"]}"\n'
            '[automation]\napproval = "automatic"\ndelivery = "manual"\n', encoding="utf-8")
        self.env = {**os.environ, "XDG_CONFIG_HOME": str(self.folder / "config")}
        git = self.fixture.git
        git("symbolic-ref", "HEAD", "refs/heads/main")
        self.fixture.tree({
            ".haydn.toml": self.POLICY, "CONTRIBUTING.md": "Measure before delivery.\n",
            "bench.sh": self.BENCH, "profile.sh": self.PROFILE, "src/work.txt": "100\n",
        })
        commit = git("commit-tree", git("write-tree"), "-m", "baseline")
        git("update-ref", "HEAD", commit)
        git("update-ref", "refs/haydn-test/target", commit)
        git("switch", "-q", "-c", "task/measure")
        self.run_id = self.json("start", "--store", self.fixture.store)["run_id"]
        # The candidate halves the work.
        (self.fixture.repo / "src/work.txt").write_text("50\n", encoding="utf-8")

    def cli(self, *argv, payload=None, env=None, check=True):
        done = self.fixture.cli(*argv, payload=payload and json.dumps(payload), check=False,
                                env={**self.env, **(env or {})})
        if check and done.returncode:
            self.fail(f"{argv[:3]} exited {done.returncode}: {done.stderr}\n{done.stdout[:2000]}")
        return done

    def json(self, *argv, **extra):
        return json.loads(self.cli(*argv, **extra).stdout)

    def declare(self, id, **extra):
        body = protocol(id, measuring={"verifier": "bench", "samples": 5}, objective=SPEED,
                        criteria=[], **extra)
        self.cli("performance", "protocol", "--store", self.fixture.store,
                 "--run", self.run_id, payload=body)

    def measure(self, id, env=None):
        done = self.cli("performance", "run", "--store", self.fixture.store, "--run", self.run_id,
                        "--comparison", id, "--variant", "halved", env=env, check=False)
        self.assertEqual(done.returncode, 0, done.stderr + done.stdout[:3000])
        return json.loads(done.stdout)

    def test_haydn_alternates_the_sides_and_records_each_set_with_its_machine(self):
        self.declare("work")
        ran = self.measure("work", env={"HAYDN_TEST_LOAD": "0.2", "HAYDN_TEST_CORES": "4"})
        self.assertEqual([(item["round"], item["role"]) for item in ran["executed"]],
                         [(round, role) for round in range(1, 6) for role in ("baseline", "candidate")])
        report = ran["report"]
        self.assertEqual([item["recording"]["id"] for item in report["measurements"]],
                         [f"h{round}-{name}" for round in range(1, 6) for name in ("base", "cand")])
        starts = [item["recording"]["recorded_ms"] for item in report["measurements"]]
        self.assertEqual(starts, sorted(starts))
        for item in report["measurements"]:
            self.assertEqual(item["executed_by"], "haydn")
            machine = item["machine"]
            self.assertEqual((machine["start"]["cores"], machine["start"]["load_milli"]), (4, 200))
            self.assertTrue(machine["runner"] and machine["container"], machine)
            self.assertFalse(machine["noisy"])
        self.assertEqual(len({item["attempt_id"] for item in ran["executed"]}), 10)
        # Halving the work is faster, but nothing says what limits it yet.
        self.assertEqual(report["verdict"]["result"], "inconclusive")
        self.assertEqual([item["code"] for item in report["verdict"]["reasons"]], ["no_limiter"])
        self.assertEqual(report["verdict"]["observed"]["direction"], "faster")

        # The limiter's evidence is a separate profiling run, not a measuring one.
        measuring = ran["executed"][0]["attempt_id"]
        limiter = {"statement": "the writer's lock bounds the export",
                   "evidence": {"kind": "attempt", "attempt_id": measuring}}
        done = self.cli("performance", "limiter", "--store", self.fixture.store, "--run", self.run_id,
                        "--comparison", "work", payload=limiter, check=False)
        self.assertNotEqual(done.returncode, 0)
        self.assertIn("profiling run apart", done.stderr)
        profile = self.json("check", "--store", self.fixture.store, "profile")["attempt"]["attempt_id"]
        limiter["evidence"]["attempt_id"] = profile
        self.cli("performance", "limiter", "--store", self.fixture.store, "--run", self.run_id,
                 "--comparison", "work", payload=limiter)
        again = self.json("performance", "report", "--store", self.fixture.store,
                          "--run", self.run_id, "--comparison", "work")["comparisons"][0]
        self.assertEqual(again["verdict"]["result"], "faster", again["verdict"])

        # Another run continues the rounds, and the gate relies on Haydn's sets.
        self.cli("criterion", "add", "--store", self.fixture.store, "--run", self.run_id,
                 "--id", "work", "--comparison", "work", "the export does half the work")
        states = {item["id"]: item["state"] for item in self.json(
            "status", "--store", self.fixture.store, "--run", self.run_id)["criteria"]}
        self.assertEqual(states["work"], "met")

    def test_a_base_replaces_the_baseline_and_is_never_pooled_with_another(self):
        self.declare("climb")
        self.measure("climb")
        # The next step of a climb compares with its parent, not the baseline.
        git = self.fixture.git
        work = self.fixture.repo / "src/work.txt"
        trees = {}
        for name, latency in (("parent", "75"), ("child", "70")):
            work.write_text(f"{latency}\n", encoding="utf-8")
            git("add", "src/work.txt")
            trees[name] = git("write-tree")
        done = self.cli("performance", "run", "--store", self.fixture.store, "--run", self.run_id,
                        "--comparison", "climb", "--variant", "child", "--subject", trees["child"],
                        "--base", trees["parent"], check=False)
        self.assertEqual(done.returncode, 0, done.stderr + done.stdout[:3000])
        ran = json.loads(done.stdout)
        self.assertEqual([item["tree"] for item in ran["executed"] if item["role"] == "baseline"],
                         [trees["parent"]] * 5)
        self.assertEqual(len(ran["report"]["measurements"]), 20)
        # Only the 5 pairs against the parent decide: 70 / 75, not 70 / 100 or 50 / 100.
        observed = ran["report"]["verdict"]["observed"]
        self.assertEqual((observed["low_bp"], observed["high_bp"], observed["source"]["pairs"]),
                         (9333, 9333, 5))

    def test_a_loaded_machine_labels_the_sets_noisy(self):
        self.declare("loaded")
        ran = self.measure("loaded", env={"HAYDN_TEST_LOAD": "3.0", "HAYDN_TEST_CORES": "2"})
        self.assertTrue(all(item["noisy"] for item in ran["executed"]))
        report = ran["report"]
        self.assertTrue(all(item["machine"]["noisy"] for item in report["measurements"]))
        self.assertEqual(report["verdict"]["result"], "inconclusive")
        self.assertIn("noisy_sets_only", [item["code"] for item in report["verdict"]["reasons"]])

    def test_an_agent_published_set_is_refused_by_the_gate_beside_haydns(self):
        self.declare("mixed")
        self.measure("mixed")
        self.cli("criterion", "add", "--store", self.fixture.store, "--run", self.run_id,
                 "--id", "mixed", "--comparison", "mixed", "the export is faster")
        self.cli("performance", "record", "--store", self.fixture.store, "--run", self.run_id,
                 "--comparison", "mixed", payload=measured("by-hand", "hand"))
        states = {item["id"]: item["state"] for item in self.json(
            "status", "--store", self.fixture.store, "--run", self.run_id)["criteria"]}
        self.assertEqual(states["mixed"], "comparison_agent_executed")


if __name__ == "__main__":
    unittest.main()
