use crate::connection::Message;
use serde::{Deserialize, Serialize};

#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub enum StreamHeader {
    Handshake,
    Sync,
    Difference,
    SchemaSync,
    Incremental,
    Resource,
}

impl Message for StreamHeader {}
