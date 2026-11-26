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


class PerformanceTests(unittest.TestCase):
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
            [BINARY, *argv], cwd=self.fixture.repo,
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


if __name__ == "__main__":
    unittest.main()
