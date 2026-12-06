use crate::entity::{AttributeKind, EntityKind, RelationKind, ValueKind};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Clone, Default, Serialize, Deserialize, automorph::Automorph, uniffi::Record)]
pub struct GraphSchema {
    pub entities: HashMap<EntityKind, EntitySchema>,
    pub relations: HashMap<RelationKind, RelationSchema>,
}

#[derive(Debug, Clone, Serialize, Deserialize, automorph::Automorph, uniffi::Record)]
pub struct EntitySchema {
    pub name: String,
    pub attributes: HashMap<AttributeKind, AttributeSchema>,
}

#[derive(Debug, Clone, Serialize, Deserialize, automorph::Automorph, uniffi::Record)]
pub struct RelationSchema {
    pub name: String,
    pub source: EntityKind,
    pub target: EntityKind,
    pub attributes: HashMap<AttributeKind, AttributeSchema>,
}

#[derive(Debug, Clone, Serialize, Deserialize, automorph::Automorph, uniffi::Record)]
pub struct AttributeSchema {
    pub name: String,
    pub value: ValueKind,
}
