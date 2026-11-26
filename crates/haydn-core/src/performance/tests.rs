use super::*;

fn protocol(extra: &str) -> Protocol {
    let text = format!(
        r#"{{"id":"latency","version":1,"outcome":"export latency","workload":{{"description":"replayed export requests","arrival":{{"kind":"independent"}}}},"correctness":"golden export comparison","latency_unit":"ms","conditions":["cache","fixtures"],"measures":[{{"id":"p95","statistic":{{"kind":"percentile","p":95}},"population":"succeeded"}}],"method":{{"source":"repository","description":"bench script"}}{extra}}}"#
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
    let mut comparison = Comparison {
        protocol,
        declared_ms: 0,
        measurements: Vec::new(),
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
