use super::*;
use crate::playbook::{How, Layer, Record};

fn record(file: &str, digest: char, how: How) -> Record {
    Record {
        layer: Layer::Repository,
        file: file.into(),
        digest: format!("sha256:{}", digest.to_string().repeat(64)),
        extends: vec!["bugfix".into()],
        how,
    }
}

fn used(world: &World, run: &str, playbook: Record) -> Response {
    world.send(
        Request::Submit {
            schema_version: 1,
            run_id: Some(run.into()),
            request_id: world.ids.new_id(),
            expected_revision: Some(world.revision(run)),
            input: Input::UsePlaybook { playbook },
        },
        None,
    )
}

#[test]
fn a_run_keeps_each_playbook_it_applies_with_the_digest_it_read() {
    let world = World::new(Backend::default());
    let run = world.opened(Vec::new(), Vec::new());
    let first = used(
        &world,
        &run,
        record(".agents/playbooks/a.md", 'a', How::Selected),
    );
    assert!(
        matches!(first.disposition, Disposition::PlaybookRecorded { .. }),
        "{}",
        shown(&first)
    );
    used(
        &world,
        &run,
        record(".agents/playbooks/b.md", 'b', How::Chosen),
    );
    // Reading the same file again supersedes the digest the run recorded.
    used(
        &world,
        &run,
        record(".agents/playbooks/a.md", 'c', How::Chosen),
    );
    let kept = world.state(&run).playbooks;
    assert_eq!(
        kept.iter()
            .map(|p| (p.file.as_str(), p.digest.as_bytes()[7], p.how))
            .collect::<Vec<_>>(),
        [
            (".agents/playbooks/b.md", b'b', How::Chosen),
            (".agents/playbooks/a.md", b'c', How::Chosen)
        ]
    );
    let text = super::super::playbook::report_text(&world.state(&run));
    assert!(
        text.contains("`.agents/playbooks/a.md` (repository, chosen) sha256:cccc"),
        "{text}"
    );
}

#[test]
fn a_playbook_record_with_a_malformed_digest_is_rejected() {
    let world = World::new(Backend::default());
    let run = world.opened(Vec::new(), Vec::new());
    let mut bad = record("a.md", 'a', How::Chosen);
    bad.digest = "sha256:short".into();
    let response = used(&world, &run, bad);
    assert!(
        matches!(response.disposition, Disposition::Rejected(_)),
        "{}",
        shown(&response)
    );
    assert!(world.state(&run).playbooks.is_empty());
}
