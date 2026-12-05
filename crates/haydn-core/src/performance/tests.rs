use super::*;

fn protocol(extra: &str) -> Protocol {
    let text = format!(
        r#"{{"id":"latency","version":1,"outcome":"export latency","workload":{{"description":"replayed export requests","arrival":{{"kind":"independent"}}}},"correctness":"golden export comparison","latency_unit":"ms","conditions":["cache","fixtures"],"measures":[{{"id":"p95","statistic":{{"kind":"percentile","p":95}},"population":"succeeded"}}],"method":{{"source":"repository","description":"bench script"}},"tuning":{{"baseline":"release profile, warm cache","candidate":"release profile, warm cache"}}{extra}}}"#
    );
    let protocol: Protocol = serde_json::from_str(&text).unwrap();
    protocol.validate().unwrap();
    protocol
}

fn set(id: &str, variant: &str, role: Role, phase: Phase) -> MeasurementSet {
    MeasurementSet {
        id: id.into(),
        variant: variant.into(),
        role,
        phase,
        protocol_version: 1,
        subject: format!("tree-{variant}"),
        started_ms: 1,
        finished_ms: 2,
        conditions: [("cache", "cold"), ("fixtures", "v1")]
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .into(),
        counts: Counts {
            intended: Some(100),
            submitted: 100,
            succeeded: 100,
            failed: 0,
            timed_out: 0,
        },
        counters: BTreeMap::new(),
        latencies: Latencies {
            succeeded: vec![100; 100],
            failed: Vec::new(),
        },
        correctness: Correctness {
            status: Checked::Verified,
            evidence: "golden files match".into(),
        },
        obligations: Vec::new(),
        estimates: Vec::new(),
        tuned_on: Vec::new(),
        series: BTreeMap::new(),
        executed_by: ExecutedBy::Agent,
        execution: None,
    }
}

fn baseline() -> MeasurementSet {
    set("base", "main", Role::Baseline, Phase::Exploratory)
}

fn estimate(against: &str, low_bp: u64, high_bp: u64) -> Estimate {
    Estimate {
        measure: "p95".into(),
        against: against.into(),
        low_bp,
        high_bp,
        method: "bootstrap".into(),
    }
}

/// Validate, record and assess the sets in order.
fn assessed(protocol: Protocol, sets: Vec<MeasurementSet>) -> ComparisonReport {
    assessed_with(protocol, sets, None)
}

fn assessed_with(
    protocol: Protocol,
    sets: Vec<MeasurementSet>,
    limiter: Option<Limiter>,
) -> ComparisonReport {
    let mut comparison = Comparison {
        protocol,
        declared_ms: 0,
        measurements: Vec::new(),
        limiter,
    };
    for set in &sets {
        set.validate(&comparison.protocol, &comparison.measurements)
            .unwrap();
        comparison.measurements.push(Recording {
            id: set.id.clone(),
            variant: set.variant.clone(),
            role: set.role,
            phase: set.phase,
            digest: String::new(),
            size: 0,
            recorded_ms: 0,
            tuned_on: set.tuned_on.clone(),
            executed_by: set.executed_by,
            attempt_id: None,
            round: set.execution.as_ref().map(|execution| execution.round),
        });
    }
    let loaded: Vec<Loaded> = comparison
        .measurements
        .iter()
        .zip(sets)
        .map(|(recording, set)| Loaded {
            recording,
            availability: Availability::Available,
            set: Some(set),
        })
        .collect();
    assess(&comparison, &loaded)
}

fn json<T: Serialize>(value: &T) -> String {
    serde_json::to_string(value).unwrap()
}

fn measurement<'a>(report: &'a ComparisonReport, id: &str) -> &'a MeasurementReport {
    report
        .measurements
        .iter()
        .find(|measurement| measurement.recording.id == id)
        .unwrap()
}

#[test]
fn faster_successes_do_not_hide_timeouts() {
    let protocol = protocol(
        r#","criteria":[{"kind":"outcome_rate","id":"timeouts","outcome":"timed_out","at_most_bp":100}],"objective":{"kind":"speed","measure":"p95"}"#,
    );
    let mut before = baseline();
    before.counts = Counts {
        intended: Some(1000),
        submitted: 1000,
        succeeded: 1000,
        failed: 0,
        timed_out: 0,
    };
    before.latencies.succeeded = vec![100; 1000];
    let mut after = set("fast", "fast", Role::Candidate, Phase::Exploratory);
    after.counts = Counts {
        intended: Some(1000),
        submitted: 1000,
        succeeded: 800,
        failed: 0,
        timed_out: 200,
    };
    after.latencies.succeeded = vec![60; 800];
    let report = assessed(protocol, vec![before, after]);
    let base = json(&measurement(&report, "base").measures);
    assert!(
        base.contains(r#""population":"succeeded","count":1000"#),
        "{base}"
    );
    assert!(base.contains(r#""value":100"#), "{base}");
    let fast = measurement(&report, "fast");
    let measures = json(&fast.measures);
    assert!(measures.contains(r#""population":"succeeded","count":800,"excluded_timed_out":200"#));
    assert!(measures.contains(r#""value":60"#), "{measures}");
    let criteria = json(&fast.criteria);
    assert!(criteria.contains(r#""status":"failed""#), "{criteria}");
    assert!(criteria.contains(r#""rate_bp":2000"#), "{criteria}");
    assert!(fast.decision == Some(Decision::Failed));
}

#[test]
fn omitted_submissions_leave_the_population_unknown() {
    let rate = r#","criteria":[{"kind":"outcome_rate","id":"failures","outcome":"failed","at_most_bp":100}],"objective":{"kind":"speed","measure":"p95"}"#;
    let mut cut = set("cut", "cand", Role::Candidate, Phase::Exploratory);
    cut.counts.submitted = 70;
    cut.counts.succeeded = 70;
    cut.latencies.succeeded = vec![50; 70];
    let report = assessed(protocol(rate), vec![baseline(), cut]);
    let cut = measurement(&report, "cut");
    let population = json(&cut.population);
    assert!(
        population.contains(r#""unsubmitted":30,"status":"unknown","arrival":{"kind":"withheld"}"#)
    );
    assert!(json(&cut.criteria).contains(r#""reason":"population_unknown""#));
    assert!(cut.decision == Some(Decision::Pending));

    let mut loop_protocol = protocol(rate);
    loop_protocol.workload.arrival = Arrival::WaitingClients { clients: 8 };
    let mut looped = set("loop", "cand", Role::Candidate, Phase::Exploratory);
    looped.counts.intended = None;
    let report = assessed(loop_protocol, vec![baseline(), looped]);
    let looped = measurement(&report, "loop");
    let population = json(&looped.population);
    assert!(
        population.contains(r#""status":"known","arrival":{"kind":"waiting_clients","clients":8}"#)
    );
    assert!(looped.decision == Some(Decision::Met));
}

#[test]
fn a_different_setup_keeps_criteria_pending() {
    let protocol = protocol(
        r#","criteria":[{"kind":"outcome_rate","id":"failures","outcome":"failed","at_most_bp":100}],"objective":{"kind":"speed","measure":"p95"}"#,
    );
    let mut warm = set("warm", "cache", Role::Candidate, Phase::Exploratory);
    warm.conditions.insert("cache".into(), "warm".into());
    let fair = set("fair", "cache", Role::Candidate, Phase::Exploratory);
    let report = assessed(protocol, vec![baseline(), warm, fair]);
    let warm = measurement(&report, "warm");
    assert!(json(&warm.setup).contains(
        r#"{"kind":"differs","differences":[{"condition":"cache","baseline":"cold","candidate":"warm"}]}"#
    ));
    assert!(json(&warm.criteria).contains(r#""reason":"setup_differs""#));
    let fair = measurement(&report, "fair");
    assert_eq!(json(&fair.setup), r#"{"kind":"comparable"}"#);
    assert!(fair.decision == Some(Decision::Met));
}

#[test]
fn an_interval_across_the_limit_stays_pending() {
    let protocol = protocol(
        r#","criteria":[{"kind":"change","id":"regression","measure":"p95","at_most_bp":10500},{"kind":"count","id":"calls","counter":"db_calls","at_most":3}],"objective":{"kind":"maintenance"}"#,
    );
    let mut spans = set("spans", "a", Role::Candidate, Phase::Exploratory);
    spans.estimates = vec![estimate("base", 9800, 10700)];
    spans.counters.insert("db_calls".into(), 3);
    let mut within = set("within", "b", Role::Candidate, Phase::Exploratory);
    within.estimates = vec![estimate("base", 9800, 10500)];
    within.counters.insert("db_calls".into(), 4);
    let report = assessed(protocol, vec![baseline(), spans, within]);
    let spans = measurement(&report, "spans");
    let criteria = json(&spans.criteria);
    assert!(criteria.contains(r#""status":"pending","observed":{"kind":"interval","low_bp":9800,"high_bp":10700},"reason":"interval_spans_limit""#), "{criteria}");
    assert!(criteria.contains(r#""criterion":"calls","required":true,"status":"met""#));
    assert!(spans.decision == Some(Decision::Pending));
    let within = measurement(&report, "within");
    let criteria = json(&within.criteria);
    assert!(criteria.contains(r#""criterion":"regression","required":true,"status":"met""#));
    assert!(criteria.contains(r#""status":"failed","observed":{"kind":"count","value":4}"#));
}

#[test]
fn equivalent_variants_prefer_fewer_obligations() {
    let maintenance =
        r#","objective":{"kind":"maintenance"},"equivalence":{"measure":"p95","within_bp":300}"#;
    let plain = set("plain", "plain", Role::Candidate, Phase::Exploratory);
    let mut cached = set("cached", "cached", Role::Candidate, Phase::Exploratory);
    cached.obligations = vec!["invalidate on export edits".into()];
    cached.estimates = vec![estimate("plain", 9800, 10100)];
    let report = assessed(protocol(maintenance), vec![plain.clone(), cached.clone()]);
    assert!(json(&report.preferences).contains(
        r#""resolution":{"kind":"preferred","variant":"plain","basis":"fewer_obligations"}"#
    ));

    let mut uncertain = cached.clone();
    uncertain.estimates = vec![estimate("plain", 9000, 10100)];
    let report = assessed(protocol(maintenance), vec![plain.clone(), uncertain]);
    assert!(json(&report.preferences).contains(r#""resolution":{"kind":"unresolved"}"#));

    let speed = r#","objective":{"kind":"speed","measure":"p95"}"#;
    let mut faster = cached;
    faster.estimates = vec![estimate("plain", 8000, 9000)];
    let report = assessed(protocol(speed), vec![plain, faster]);
    assert!(
        json(&report.preferences)
            .contains(r#""resolution":{"kind":"preferred","variant":"cached","basis":"faster"}"#)
    );
}

fn confirmation(rule: &str) -> String {
    format!(
        r#","criteria":[{{"kind":"change","id":"faster","measure":"p95","at_most_bp":9500}}],"objective":{{"kind":"speed","measure":"p95"}},"confirmation":{{"max_confirmations":2,"on_rejection":"{rule}","sampling":"fresh fixtures","stop_rule":"stop after the budget","multiple_comparisons":"one confirmation per variant"}}"#
    )
}

fn explore(id: &str, value: u64) -> MeasurementSet {
    let mut set = set(id, id, Role::Candidate, Phase::Exploratory);
    set.latencies.succeeded = vec![value; 100];
    set.estimates = vec![estimate("base", 9000, 9400)];
    set
}

fn confirm(id: &str, variant: &str, base: &str, low: u64, high: u64) -> MeasurementSet {
    let mut set = set(id, variant, Role::Candidate, Phase::Confirmation);
    set.estimates = vec![estimate(base, low, high)];
    set
}

fn fresh_base() -> MeasurementSet {
    set("base2", "main", Role::Baseline, Phase::Confirmation)
}

#[test]
fn a_confirmation_decides_the_claim() {
    let sets = vec![
        baseline(),
        explore("quick", 60),
        explore("steady", 80),
        fresh_base(),
        confirm("c1", "quick", "base2", 9800, 10200),
    ];
    let report = assessed(protocol(&confirmation("close")), sets);
    let selection = json(&report.selection);
    assert!(
        selection.contains(
            r#""ranking":[{"variant":"quick","measurement":"quick","value":60},{"variant":"steady""#
        ),
        "{selection}"
    );
    assert!(selection.contains(r#""outcome":"rejected""#));
    assert!(selection.contains(r#""investigation":"closed""#));
    assert!(selection.contains(r#""target":"failed""#), "{selection}");
    assert!(selection.contains(r#""claim":{"kind":"best_observed","variant":"quick""#));

    let mut rough = protocol(&confirmation("close"));
    rough.rough_estimate = true;
    let report = assessed(rough, vec![baseline(), explore("quick", 60)]);
    let selection = json(&report.selection);
    assert!(
        selection
            .contains(r#""remaining_confirmations":2,"eligible":"quick","investigation":"open""#)
    );
    assert!(selection.contains(r#""target":"open","claim":{"kind":"rough_estimate","variant":"quick","measurement":"quick","value":60}"#));
}

#[test]
fn an_exhausted_budget_closes_before_confirmation() {
    let sets = vec![
        baseline(),
        explore("quick", 60),
        fresh_base(),
        confirm("c1", "quick", "base2", 9800, 10200),
        confirm("c2", "quick", "base2", 9300, 9600),
        confirm("c3", "quick", "base2", 9000, 9200),
    ];
    let report = assessed(protocol(&confirmation("repeat")), sets);
    let selection = json(&report.selection);
    assert!(selection.contains(r#""outcome":"rejected"},{"measurement":"c2","variant":"quick","outcome":"inconclusive"},{"measurement":"c3","variant":"quick","outcome":"ineligible"}"#), "{selection}");
    assert!(selection.contains(r#""remaining_confirmations":0,"investigation":"closed""#));
    assert!(selection.contains(r#""target":"failed""#));
}

#[test]
fn the_declared_rule_governs_a_second_confirmation() {
    let sets = |second: &str| {
        vec![
            baseline(),
            explore("quick", 60),
            explore("steady", 80),
            fresh_base(),
            confirm("c1", "quick", "base2", 9800, 10200),
            confirm("c2", second, "base2", 9000, 9200),
        ]
    };
    let promoted =
        json(&assessed(protocol(&confirmation("promote_next")), sets("steady")).selection);
    assert!(
        promoted.contains(r#"{"measurement":"c2","variant":"steady","outcome":"confirmed"}"#),
        "{promoted}"
    );
    assert!(promoted.contains(
        r#""target":"met","claim":{"kind":"confirmed","variant":"steady","measurement":"c2"}"#
    ));
    let not_repeated =
        json(&assessed(protocol(&confirmation("promote_next")), sets("quick")).selection);
    assert!(
        not_repeated.contains(r#""variant":"quick","outcome":"ineligible""#),
        "{not_repeated}"
    );
    assert!(not_repeated.contains(r#""eligible":"steady""#));
    assert!(not_repeated.contains(r#""target":"open""#));
    let repeated = json(&assessed(protocol(&confirmation("repeat")), sets("quick")).selection);
    assert!(
        repeated.contains(r#""variant":"quick","outcome":"confirmed""#),
        "{repeated}"
    );
    let closed = json(&assessed(protocol(&confirmation("close")), sets("steady")).selection);
    assert!(
        closed.contains(r#""variant":"steady","outcome":"ineligible""#),
        "{closed}"
    );
    assert!(closed.contains(r#""investigation":"closed""#));
}

#[test]
fn tuning_on_confirmation_data_needs_a_fresh_confirmation() {
    let mut retuned = explore("quick2", 55);
    retuned.variant = "quick".into();
    retuned.tuned_on = vec!["c1".into()];
    let sets = vec![
        baseline(),
        explore("quick", 60),
        fresh_base(),
        confirm("c1", "quick", "base2", 9800, 10200),
        retuned,
    ];
    let report = assessed(protocol(&confirmation("repeat")), sets);
    let selection = json(&report.selection);
    assert!(
        selection.contains(r#""outcome":"not_fresh""#),
        "{selection}"
    );
    assert!(selection.contains(r#""needs_fresh_confirmation":["quick"]"#));
    assert!(selection.contains(r#""eligible":"quick","investigation":"open""#));
    assert!(selection.contains(r#""target":"open""#));
}

#[test]
fn protocols_and_sets_are_checked() {
    let mut bad = protocol(r#","objective":{"kind":"maintenance"}"#);
    bad.objective = Objective::Speed {
        measure: "p99".into(),
    };
    assert!(bad.validate().is_err());
    let protocol = protocol(r#","objective":{"kind":"maintenance"}"#);
    let mut over = baseline();
    over.counts.timed_out = 1;
    assert!(over.validate(&protocol, &[]).is_err());
    let mut samples = baseline();
    samples.latencies.succeeded.pop();
    assert!(samples.validate(&protocol, &[]).is_err());
    let mut unknown = baseline();
    unknown.estimates = vec![estimate("nothing", 1, 2)];
    assert!(unknown.validate(&protocol, &[]).is_err());
}

#[test]
fn nearest_rank_statistics() {
    let sorted: Vec<u64> = (1..=20).collect();
    assert_eq!(
        assess::statistic(Statistic::Percentile { p: 95 }, &sorted),
        Some(19)
    );
    assert_eq!(
        assess::statistic(Statistic::Percentile { p: 1 }, &sorted),
        Some(1)
    );
    assert_eq!(assess::statistic(Statistic::Mean, &[1, 2]), Some(1));
    assert_eq!(assess::statistic(Statistic::Max, &[]), None);
}

fn limiter() -> Limiter {
    Limiter {
        statement: "the export is bound by one lock in the writer".into(),
        evidence: Evidence::Artifact {
            digest: "sha256:0".into(),
        },
    }
}

const ROUGH: &str = r#","rough_estimate":true,"objective":{"kind":"speed","measure":"p95"}"#;

fn candidate_against_base(low_bp: u64, high_bp: u64) -> MeasurementSet {
    let mut after = set("cand", "cand", Role::Candidate, Phase::Exploratory);
    after.estimates.push(estimate("base", low_bp, high_bp));
    after
}

fn codes(report: &ComparisonReport) -> Vec<ReasonCode> {
    report
        .verdict
        .reasons
        .iter()
        .map(|reason| reason.code)
        .collect()
}

#[test]
fn the_amdahl_bound_is_one_over_the_unchanged_share() {
    assert_eq!(max_speedup_bp(5_000), Some(20_000));
    assert_eq!(max_speedup_bp(9_000), Some(100_000));
    assert_eq!(max_speedup_bp(1_000), Some(11_111));
    assert_eq!(max_speedup_bp(10_000), None);
    // Halving a path of which half is touched is as far as it goes.
    assert!(!past_bound(5_000, 5_000));
    assert!(past_bound(5_000, 4_999));
    assert!(!past_bound(10_000, 1));
}

#[test]
fn the_sides_alternate_baseline_first() {
    let turns = schedule(3);
    let order: Vec<(u32, Role)> = turns.iter().map(|turn| (turn.round, turn.role)).collect();
    assert_eq!(
        order,
        [
            (1, Role::Baseline),
            (1, Role::Candidate),
            (2, Role::Baseline),
            (2, Role::Candidate),
            (3, Role::Baseline),
            (3, Role::Candidate),
        ]
    );
    assert_eq!(
        schedule(DEFAULT_SAMPLES).len(),
        2 * DEFAULT_SAMPLES as usize
    );
    assert!(schedule(0).is_empty());
}

#[test]
fn a_claimed_difference_without_a_limiter_is_inconclusive() {
    let sets = || vec![baseline(), candidate_against_base(7_000, 8_000)];
    let report = assessed(protocol(ROUGH), sets());
    assert_eq!(report.verdict.result, VerdictKind::Inconclusive);
    assert_eq!(codes(&report), [ReasonCode::NoLimiter]);
    assert_eq!(report.verdict.reasons[0].text, "no limiter recorded");
    // The interval is still shown beside the verdict.
    assert!(json(&report.verdict.observed).contains(r#""direction":"faster""#));
    let report = assessed_with(protocol(ROUGH), sets(), Some(limiter()));
    assert_eq!(report.verdict.result, VerdictKind::Faster);
    assert!(report.verdict.reasons.is_empty());
}

#[test]
fn a_slower_candidate_needs_a_limiter_too() {
    let sets = || vec![baseline(), candidate_against_base(11_000, 12_000)];
    let report = assessed(protocol(ROUGH), sets());
    assert_eq!(codes(&report), [ReasonCode::NoLimiter]);
    let report = assessed_with(protocol(ROUGH), sets(), Some(limiter()));
    assert_eq!(report.verdict.result, VerdictKind::Slower);
}

#[test]
fn no_difference_needs_no_limiter() {
    let report = assessed(
        protocol(ROUGH),
        vec![baseline(), candidate_against_base(9_800, 10_200)],
    );
    assert_eq!(report.verdict.result, VerdictKind::NoMeasurableDifference);
}

#[test]
fn an_improvement_past_the_amdahl_bound_measured_something_else() {
    let extra = r#","rough_estimate":true,"changed_share_bp":1000,"objective":{"kind":"speed","measure":"p95"}"#;
    let sets = |low, high| vec![baseline(), candidate_against_base(low, high)];
    // A tenth of the path can give at most 11.11% less time: ratio 9000.
    let report = assessed_with(protocol(extra), sets(5_000, 6_000), Some(limiter()));
    assert_eq!(report.verdict.result, VerdictKind::Inconclusive);
    assert_eq!(codes(&report), [ReasonCode::PastAmdahlBound]);
    assert_eq!(
        report.verdict.reasons[0].text,
        "exceeds the possible speedup: this measured something other than the work"
    );
    assert_eq!(
        report
            .speedup_bound
            .as_ref()
            .and_then(|bound| bound.max_speedup_bp),
        Some(11_111)
    );
    let within = assessed_with(protocol(extra), sets(8_600, 8_900), Some(limiter()));
    assert!(
        matches!(within.verdict.result, VerdictKind::Inconclusive),
        "an interval wholly past the bound measured something else"
    );
    let within = assessed_with(protocol(extra), sets(9_100, 9_400), Some(limiter()));
    assert_eq!(within.verdict.result, VerdictKind::Faster);
}

#[test]
fn every_reason_that_applies_is_reported() {
    let extra = r#","changed_share_bp":1000,"objective":{"kind":"speed","measure":"p95"}"#;
    let mut after = candidate_against_base(5_000, 6_000);
    after.counts.intended = None;
    let report = assessed(protocol(extra), vec![baseline(), after]);
    assert_eq!(report.verdict.result, VerdictKind::Inconclusive);
    assert_eq!(
        codes(&report),
        [
            ReasonCode::NoLimiter,
            ReasonCode::PastAmdahlBound,
            ReasonCode::MissingCounts,
            ReasonCode::AgentExecuted,
        ]
    );
}

#[test]
fn work_counts_are_required_where_a_criterion_counts_them() {
    let extra = r#","rough_estimate":true,"criteria":[{"kind":"count","id":"calls","counter":"calls","at_most":10}],"objective":{"kind":"speed","measure":"p95"}"#;
    let report = assessed_with(
        protocol(extra),
        vec![baseline(), candidate_against_base(7_000, 8_000)],
        Some(limiter()),
    );
    assert_eq!(codes(&report), [ReasonCode::MissingCounts]);
}

#[test]
fn a_set_the_agent_ran_is_not_enough_unless_the_estimate_is_rough() {
    let extra = r#","objective":{"kind":"speed","measure":"p95"}"#;
    let sets = || vec![baseline(), candidate_against_base(7_000, 8_000)];
    let report = assessed_with(protocol(extra), sets(), Some(limiter()));
    assert_eq!(codes(&report), [ReasonCode::AgentExecuted]);
    assert_eq!(
        report.verdict.reasons[0].text,
        "agent-executed sets where Haydn-executed sets are required"
    );
    let rough = assessed_with(protocol(ROUGH), sets(), Some(limiter()));
    assert_eq!(rough.verdict.result, VerdictKind::Faster);
}

fn machine(start_milli: u64, end_milli: u64, cores: u32) -> Machine {
    Machine {
        start: Load {
            load_milli: start_milli,
            cores,
        },
        end: Load {
            load_milli: end_milli,
            cores,
        },
        runner: "container:test".into(),
        container: "c1".into(),
    }
}

/// Five alternated pairs Haydn ran; the candidate takes `after` where the
/// baseline takes 100, on a machine loaded as `loads` says per pair.
fn ran(after: u64, loads: [u64; 5]) -> Vec<MeasurementSet> {
    let mut sets = Vec::new();
    for (index, load) in loads.into_iter().enumerate() {
        let round = index as u32 + 1;
        for (role, latency, name) in [(Role::Baseline, 100, "b"), (Role::Candidate, after, "c")] {
            let mut one = set(
                &format!("{name}{round}"),
                if role == Role::Baseline {
                    "main"
                } else {
                    "cand"
                },
                role,
                Phase::Exploratory,
            );
            one.latencies.succeeded = vec![latency; 100];
            one.executed_by = ExecutedBy::Haydn;
            one.execution = Some(Execution {
                round,
                attempt_id: format!("attempt-{name}{round}"),
                machine: machine(load, load, 4),
            });
            sets.push(one);
        }
    }
    sets
}

#[test]
fn alternated_pairs_give_the_interval_and_the_verdict() {
    // Load 1.0 on 4 cores is 2500 basis points: quiet.
    let report = assessed_with(
        protocol(r#","objective":{"kind":"speed","measure":"p95"}"#),
        ran(50, [1_000; 5]),
        Some(limiter()),
    );
    assert_eq!(
        report.verdict.result,
        VerdictKind::Faster,
        "{:?}",
        codes(&report)
    );
    let observed = json(&report.verdict.observed);
    assert!(
        observed.contains(r#""low_bp":5000,"high_bp":5000"#),
        "{observed}"
    );
    assert!(
        observed.contains(r#""kind":"pairs","pairs":5"#),
        "{observed}"
    );
    let machine = measurement(&report, "c1").machine.as_ref().unwrap();
    assert!(!machine.noisy);
    assert_eq!(machine.start_load_per_core_bp, 2_500);
}

/// Alternated rounds `rounds` of a baseline on `subject` taking `before`
/// and a candidate taking `after`, both run with `cache`, named by `tag`.
fn ran_against(
    tag: &str,
    (subject, cache): (&str, &str),
    rounds: std::ops::RangeInclusive<u32>,
    before: u64,
    after: u64,
) -> Vec<MeasurementSet> {
    let mut sets = Vec::new();
    for round in rounds {
        for (role, latency, name) in [(Role::Baseline, before, "b"), (Role::Candidate, after, "c")]
        {
            let mut one = set(
                &format!("{tag}{name}{round}"),
                if role == Role::Baseline {
                    "main"
                } else {
                    "cand"
                },
                role,
                Phase::Exploratory,
            );
            if role == Role::Baseline {
                one.subject = subject.into();
            }
            one.conditions.insert("cache".into(), cache.into());
            one.latencies.succeeded = vec![latency; 100];
            one.executed_by = ExecutedBy::Haydn;
            one.execution = Some(Execution {
                round,
                attempt_id: format!("attempt-{tag}{name}{round}"),
                machine: machine(1_000, 1_000, 4),
            });
            sets.push(one);
        }
    }
    sets
}

#[test]
fn a_candidate_is_compared_only_with_the_base_it_was_paired_with() {
    // The first climb step halves the base; the second beats its parent,
    // which already took 50, by 10%.
    let mut sets = ran_against("a", ("tree-root", "cold"), 1..=5, 100, 50);
    sets.extend(ran_against("b", ("tree-parent", "warm"), 6..=10, 50, 45));
    let report = assessed_with(
        protocol(r#","objective":{"kind":"speed","measure":"p95"}"#),
        sets,
        Some(limiter()),
    );
    let observed = json(&report.verdict.observed);
    assert!(
        observed.contains(r#""low_bp":9000,"high_bp":9000"#),
        "{observed}"
    );
    assert!(
        observed.contains(r#""kind":"pairs","pairs":5"#),
        "{observed}"
    );
    // Each candidate's setup is judged against its own base, not the latest.
    for id in ["ac1", "bc6"] {
        let setup = json(&measurement(&report, id).setup);
        assert_eq!(setup, r#"{"kind":"comparable"}"#, "{id}");
    }
}

#[test]
fn a_loaded_machine_labels_the_set_and_noise_alone_is_inconclusive() {
    // Load 3.0 on 4 cores is 7500 basis points, over the default 5000.
    let report = assessed_with(
        protocol(r#","objective":{"kind":"speed","measure":"p95"}"#),
        ran(50, [3_000; 5]),
        Some(limiter()),
    );
    assert!(measurement(&report, "b1").machine.as_ref().unwrap().noisy);
    assert_eq!(report.verdict.result, VerdictKind::Inconclusive);
    assert_eq!(codes(&report), [ReasonCode::NoisySetsOnly]);
    // One quiet pair is enough to leave the verdict to the measurement,
    // and the noisy sets are labelled without widening the interval.
    let report = assessed_with(
        protocol(r#","objective":{"kind":"speed","measure":"p95"}"#),
        ran(50, [3_000, 3_000, 3_000, 3_000, 1_000]),
        Some(limiter()),
    );
    assert_eq!(report.verdict.result, VerdictKind::Faster);
    assert!(measurement(&report, "c1").machine.as_ref().unwrap().noisy);
    assert!(!measurement(&report, "c5").machine.as_ref().unwrap().noisy);
    assert!(json(&report.verdict.observed).contains(r#""low_bp":5000,"high_bp":5000"#));
}

#[test]
fn the_noise_limit_is_the_protocols() {
    let report = assessed_with(
        protocol(r#","noisy_load_per_core_bp":9000,"objective":{"kind":"speed","measure":"p95"}"#),
        ran(50, [3_000; 5]),
        Some(limiter()),
    );
    assert!(!measurement(&report, "b1").machine.as_ref().unwrap().noisy);
}

#[test]
fn too_few_pairs_give_no_interval() {
    let sets: Vec<MeasurementSet> = ran(50, [1_000; 5]).into_iter().take(6).collect();
    let report = assessed_with(
        protocol(r#","objective":{"kind":"speed","measure":"p95"}"#),
        sets,
        Some(limiter()),
    );
    assert_eq!(codes(&report), [ReasonCode::NoEstimate]);
}

#[test]
fn a_measurement_the_agent_published_beside_haydns_is_refused_as_evidence() {
    let mut sets = ran(50, [1_000; 5]);
    sets.push(set("extra", "cand", Role::Candidate, Phase::Exploratory));
    let report = assessed_with(
        protocol(r#","objective":{"kind":"speed","measure":"p95"}"#),
        sets,
        Some(limiter()),
    );
    assert_eq!(codes(&report), [ReasonCode::AgentExecuted]);
}

#[test]
fn the_report_says_whether_relevance_was_measured() {
    let report = assessed(
        protocol(ROUGH),
        vec![baseline(), candidate_against_base(9_000, 9_500)],
    );
    assert!(matches!(report.relevance, Relevance::NotMeasured { .. }));
    assert!(json(&report.relevance).contains("relevance was not measured"));

    let extra = r#","rough_estimate":true,"end_to_end":{"micro":"parse","end_to_end":"request"},"objective":{"kind":"speed","measure":"p95"},"measures":[{"id":"p95","statistic":{"kind":"percentile","p":95},"population":"succeeded"},{"id":"parse","statistic":{"kind":"mean"},"population":"succeeded","series":"parse"},{"id":"request","statistic":{"kind":"mean"},"population":"succeeded","series":"request"}]"#;
    let text = protocol(ROUGH);
    let mut with_series = serde_json::to_value(&text).unwrap();
    let extras: serde_json::Value = serde_json::from_str(&format!("{{{}}}", &extra[1..])).unwrap();
    for (key, value) in extras.as_object().unwrap() {
        with_series[key] = value.clone();
    }
    let protocol: Protocol = serde_json::from_value(with_series).unwrap();
    protocol.validate().unwrap();
    let mut before = baseline();
    before.series.insert("parse".into(), vec![40; 10]);
    before.series.insert("request".into(), vec![200; 10]);
    let mut after = candidate_against_base(9_000, 9_500);
    after.series.insert("parse".into(), vec![20; 10]);
    after.series.insert("request".into(), vec![180; 10]);
    let report = assessed(protocol, vec![before, after]);
    match report.relevance {
        Relevance::Measured {
            micro_share_of_path_bp,
            micro_change_share_of_path_bp,
            ..
        } => {
            // Parsing is 40 of the 200 ms path, and the change saves 20 of it.
            assert_eq!(micro_share_of_path_bp, 2_000);
            assert_eq!(micro_change_share_of_path_bp, 1_000);
        }
        other => panic!("{}", json(&other)),
    }
}

#[test]
fn a_protocol_states_each_sides_tuning_and_equal_unless_it_is_compared() {
    let bare = r#"{"id":"latency","version":1,"outcome":"o","workload":{"description":"w","arrival":{"kind":"independent"}},"correctness":"c","latency_unit":"ms","conditions":[],"method":{"source":"repository","description":"m"},"objective":{"kind":"maintenance"}"#;
    let parse = |tuning: &str| -> Result<()> {
        let protocol: Protocol = serde_json::from_str(&format!("{bare}{tuning}}}"))?;
        protocol.validate()
    };
    assert!(parse("").unwrap_err().to_string().contains("tuning"));
    assert!(parse(r#","tuning":{"baseline":"a","candidate":"a"}"#).is_ok());
    assert!(
        parse(r#","tuning":{"baseline":"a","candidate":"b"}"#)
            .unwrap_err()
            .to_string()
            .contains("configured differently")
    );
    assert!(
        parse(r#","tuning":{"baseline":"a","candidate":"b","configuration_compared":true}"#)
            .is_ok()
    );
    assert!(parse(r#","tuning":{"baseline":" ","candidate":" "}"#).is_err());
}

#[test]
fn a_verifier_cannot_print_what_haydn_sets() {
    let protocol = protocol(ROUGH);
    let identity = || Identity {
        id: "b1".into(),
        variant: "main".into(),
        role: Role::Baseline,
        phase: Phase::Exploratory,
        subject: "tree".into(),
        started_ms: 1,
        finished_ms: 2,
        execution: Execution {
            round: 1,
            attempt_id: "a1".into(),
            machine: machine(0, 0, 1),
        },
    };
    let mut printed = serde_json::to_value(baseline()).unwrap();
    for field in [
        "id",
        "variant",
        "role",
        "phase",
        "protocol_version",
        "subject",
        "started_ms",
        "finished_ms",
        "executed_by",
        "execution",
    ] {
        printed.as_object_mut().unwrap().remove(field);
    }
    let text = printed.to_string();
    let built = executed_set(&protocol, &text, false, identity()).unwrap();
    assert_eq!(built.executed_by, ExecutedBy::Haydn);
    assert_eq!(built.id, "b1");
    assert_eq!(built.execution.unwrap().attempt_id, "a1");
    printed["executed_by"] = "agent".into();
    let error = executed_set(&protocol, &printed.to_string(), false, identity())
        .err()
        .unwrap();
    assert!(error.to_string().contains("which Haydn sets"));
    assert!(executed_set(&protocol, &text, true, identity()).is_err());
    assert!(executed_set(&protocol, "not json", false, identity()).is_err());
}
