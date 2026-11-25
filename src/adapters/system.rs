//! System sources the core receives through ports: random identifiers.

use uuid::Uuid;

use crate::coordinator::ports::Ids;

/// Random version-4 UUIDs.
pub struct RandomIds;

impl Ids for RandomIds {
    fn new_id(&self) -> String {
        Uuid::new_v4().to_string()
    }
}
