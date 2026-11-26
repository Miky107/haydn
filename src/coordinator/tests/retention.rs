use super::*;
use crate::coordinator::{Pruning, prune_artifacts, show_request};

const DAY: u64 = 24 * 60 * 60 * 1000;

fn pruned(world: &World, payloads: &Payloads, at: u64) -> crate::artifacts::PruneReport {
    world.set_clock(at);
    prune_artifacts(Pruning {
        store: &world.store,
        artifacts: payloads,
        clock: &world.clock,
    })
    .unwrap()
}

fn shared(world: &World, payloads: &Payloads, runs: &[&str]) -> String {
    let bytes = b"shared evidence";
    let digest = crate::artifacts::digest(bytes);
    payloads.put(&digest, bytes).unwrap();
    let tx = world.store.begin().unwrap();
    let record = ArtifactRecord {
        digest: digest.clone(),
        size: 15,
        media_type: "text/plain".into(),
        producer: "test".into(),
        published_ms: 1_000,
    };
    for run in runs {
        let reference = ArtifactReference {
            run_id: (*run).into(),
            role: Role::Stdout,
            attempt_id: None,
            preview_id: None,
            digest: digest.clone(),
        };
        tx.save_artifact(&record, &reference).unwrap();
    }
    tx.commit().unwrap();
    digest
}

#[test]
fn retention_reclaims_only_what_no_live_run_holds_once_it_elapses() {
    let policy = format!("{POLICY_TEXT}\n[retention]\nartifact_days = 2\n");
    let world = World::with_policy(
        Backend {
            keeps: true,
            ..Backend::default()
        },
        &policy,
    );
    let (run, attempt) = world.approved_attempt();
    finish(&world, &run, &attempt);
    let live = "unarchived";
    let payloads = Payloads::default();
    let held = shared(&world, &payloads, &[&run, live]);
    world.set_clock(5_000);
    let runtime = Runtime::new("memory");
    let archived =
        archive_run(archival(&world, &payloads, Some(&runtime)), &Confirm, &run).unwrap();
    let record = archived.artifacts[0].digest.clone();

    let early = pruned(&world, &payloads, 5_000 + 2 * DAY - 1);
    assert!(early.expired.is_empty() && early.retired_requests.is_empty());

    let report = pruned(&world, &payloads, 5_000 + 2 * DAY);
    let expired: Vec<_> = report.expired.iter().map(|e| e.digest.as_str()).collect();
    assert!(expired.contains(&record.as_str()) && !expired.contains(&held.as_str()));
    assert!(report.expired.iter().all(|e| e.retention_ms == 2 * DAY));
    assert!(report.retired_requests.iter().all(|r| r.run_id == run));
    assert!(
        report
            .retired_requests
            .iter()
            .any(|r| r.request_id == "reserve")
    );
    let view = show_artifact(&world.store, &payloads, &record).unwrap();
    assert_eq!(view.availability, Availability::Expired);
    assert_eq!(view.expired_ms, Some(5_000 + 2 * DAY));
    let kept = show_artifact(&world.store, &payloads, &held).unwrap();
    assert_eq!(kept.availability, Availability::Available);

    let Err(retired) = show_request(&world.store, "reserve") else {
        panic!("a retired request was shown");
    };
    assert!(retired.to_string().contains("retired with archived run"));
    let late = world.reserve(&run, "reserve", "unit");
    assert!(shown(&late).contains("retired with archived run"));

    let again = pruned(&world, &payloads, 5_000 + 9 * DAY);
    assert!(again.expired.is_empty() && again.retired_requests.is_empty());
}

#[test]
fn an_unreferenced_payload_expires_by_the_default_retention() {
    let world = World::new(Backend::default());
    let run = world.opened(Vec::new(), Vec::new());
    let payloads = Payloads::default();
    let digest = shared(&world, &payloads, &[&run]);
    world.store.0.borrow_mut().references.clear();

    assert!(
        pruned(&world, &payloads, 1_000 + 30 * DAY - 1)
            .expired
            .is_empty()
    );
    let report = pruned(&world, &payloads, 1_000 + 30 * DAY);
    assert_eq!(report.expired.len(), 1);
    assert_eq!(report.expired[0].retention_ms, 30 * DAY);
    assert!(payloads.get(&digest, 64).unwrap().is_none());
}
