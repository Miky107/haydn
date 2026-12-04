//! What a run is told once (ADR 0079).

use super::*;
use crate::coordinator::resume::told_once;

#[test]
fn a_framing_is_told_once_per_run() {
    let world = World::new(Backend::default());
    let run = world.opened(Vec::new(), Vec::new());
    let state = world.state(&run);
    let tx = world.store.begin().unwrap();
    let said =
        |text: Option<&str>| told_once(tx.as_ref(), &state, text.map(str::to_owned), 1).unwrap();
    assert_eq!(said(None), None, "nothing to say");
    assert_eq!(said(Some("frame")).as_deref(), Some("frame"));
    assert_eq!(said(Some("frame")), None, "not again");
}
