use lofty::tag::ItemKey;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use stellar_graph::entity::{
    AttributeKind, EntityKind, RelationDirection, RelationKind, ValueKind,
};

#[derive(Debug, Clone, Serialize, Deserialize, automorph::Automorph, uniffi::Record)]
pub struct Rules {
    pub rule: Rule,
    pub entity_key_attributes: HashMap<EntityKind, Vec<AttributeKind>>,
    pub relation_key_attributes: HashMap<RelationKind, Vec<AttributeKind>>,
    pub song_entity: EntityKind,
}

#[derive(Debug, Clone, Serialize, Deserialize, automorph::Automorph, uniffi::Record)]
pub struct Rule {
    pub attributes: Vec<AttributeRule>,
    pub relations: Vec<RelationRule>,
}

#[derive(Debug, Clone, Serialize, Deserialize, automorph::Automorph, uniffi::Record)]
pub struct AttributeRule {
    pub attribute: AttributeKind,
    pub value: ValueKind,
    pub tag: TagKind,
}

#[derive(Debug, Clone, Serialize, Deserialize, automorph::Automorph, uniffi::Record)]
pub struct RelationRule {
    pub relation: RelationKind,
    pub other: EntityKind,
    pub direction: RelationDirection,
    pub relation_attributes: Vec<AttributeRule>,
    pub other_attributes: Vec<AttributeRule>,
    pub nested_relations: Vec<RelationRule>,
}

#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Hash,
    Serialize,
    Deserialize,
    automorph::Automorph,
    uniffi::Enum,
)]
pub enum TagKind {
    AlbumTitle,
    AlbumArtist,
    TrackArtist,
    TrackNumber,
    TrackTitle,
}

impl TagKind {
    pub fn to_lofty(&self) -> ItemKey {
        match self {
            TagKind::AlbumTitle => ItemKey::AlbumTitle,
            TagKind::AlbumArtist => ItemKey::AlbumArtist,
            TagKind::TrackArtist => ItemKey::TrackArtist,
            TagKind::TrackNumber => ItemKey::TrackNumber,
            TagKind::TrackTitle => ItemKey::TrackTitle,
        }
    }
}

impl Rules {
    pub fn entity_key_attributes(&self, entity: EntityKind) -> &[AttributeKind] {
        self.entity_key_attributes
            .get(&entity)
            .map(Vec::as_slice)
            .unwrap_or_default()
    }

    pub fn relation_key_attributes(&self, relation: RelationKind) -> &[AttributeKind] {
        self.relation_key_attributes
            .get(&relation)
            .map(Vec::as_slice)
            .unwrap_or_default()
    }
}
