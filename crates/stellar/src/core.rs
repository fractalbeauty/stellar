use crate::error::{CoreError, core_error};
use anyhow::Context;
use directories_next::ProjectDirs;
use std::collections::HashMap;
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use std::unimplemented;
use stellar_graph::database::Database;
use stellar_graph::entity::{
    AttributeKind, AuthorId, EntityId, EntityKind, RelationDirection, RelationId, RelationKind,
    Timestamp, Value, ValueKind, Version,
};
use stellar_graph::query::exec::SlotValue;
use stellar_graph::query::plan::TableQuery;
use stellar_graph::query::subscribe::{TableQueryChangeHandler, TableQuerySubscription};
use stellar_graph::schema::{AttributeSchema, EntitySchema, GraphSchema, RelationSchema};
use stellar_import::import::{ImportEventHandler, ImportTask};
use stellar_import::ports::{ImportDatabaseAdapter, ImportSchemaPort};
use stellar_import::rules::Rules;
use stellar_log::LogGuard;
use stellar_player::player::{PlayerEventHandler, PlayerTask};
use stellar_player::ports::{PlayerPeersPort, PlayerResourcesAdapter};
use stellar_sync::devices::DevicesState;
use stellar_sync::peers::{
    PeersDatabaseAdapter, PeersLibraryIdPort, PeersSchemaAdapter, PeersTask,
};
use stellar_sync::resources::PeersResourcesAdapter;
use stellar_sync::schema::{Schema, SchemaStoreTask, default_schema};
use stellar_sync::{EndpointId, PublicKey, SecretKey, devices::DevicesTask};
use tokio::sync::{oneshot, watch};
use tokio_util::sync::CancellationToken;
use tracing::{debug, error};
use uuid::Uuid;

#[derive(uniffi::Object)]
pub struct Core {
    runtime_handle: tokio::runtime::Handle,

    cancellation_token: CancellationToken,
    library_id_store: Arc<LibraryIdStore>,
    database: Database,
    schema: SchemaStoreTask,
    peers: PeersTask,
    player: Option<PlayerTask>,
    devices: DevicesTask,

    endpoint_id: EndpointId,
    author: AuthorId,

    schema_change_handler: Arc<dyn SchemaChangeHandler>,

    #[allow(unused)]
    log_guard: Option<LogGuard>,
}

#[uniffi::export]
impl Core {
    #[uniffi::constructor]
    pub async fn spawn(
        profile: String,
        devices_change_handler: Arc<dyn DevicesChangeHandler>,
        schema_change_handler: Arc<dyn SchemaChangeHandler>,
        player_event_handler: Arc<dyn PlayerEventHandler>,
        convert_notification_handler: Arc<dyn ConvertNotificationHandler>,
    ) -> Result<Arc<Self>, CoreError> {
        let _ = rustls::crypto::ring::default_provider().install_default();

        let log_guard = stellar_log::init(None)?;

        let (core_tx, core_rx) = oneshot::channel();

        std::thread::spawn({
            move || {
                let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
                    run_core_thread(
                        profile,
                        log_guard,
                        core_tx,
                        devices_change_handler,
                        schema_change_handler,
                        player_event_handler,
                        convert_notification_handler,
                    )
                }));

                match result {
                    Ok(Ok(_)) => {}
                    Ok(Err(error)) => {
                        error!("Core thread exited with error: {error:?}");
                    }
                    Err(error) => {
                        error!("Panic in core thread: {error:?}");

                        if let Some(string) = error.downcast_ref::<std::string::String>() {
                            error!("Panic info: {string}");
                        }
                        if let Some(str) = error.downcast_ref::<&'static str>() {
                            error!("Panic info: {str}");
                        }
                    }
                }

                debug!("Core thread exited");
            }
        });

        let core = async_std::future::timeout(Duration::from_secs(10), core_rx)
            .await
            .map_err(|_elapsed| core_error!("Timed out waiting for core to initialize"))?
            .map_err(|_dropped| core_error!("Core failed to initialize, sender dropped"))?;

        Ok(Arc::new(core))
    }

    pub async fn cancel(&self) {
        debug!("Cancelling core");
        self.cancellation_token.cancel();
    }

    pub fn endpoint_id(&self) -> EndpointId {
        self.endpoint_id
    }

    /// Plays the audio related to an entity, downloading it from another device if needed.
    pub fn play(&self, entity: EntityId) -> Result<(), CoreError> {
        let player = self
            .player
            .as_ref()
            .ok_or_else(|| core_error!("Playback is unavailable"))?;

        player.play(entity)?;
        Ok(())
    }

    pub fn pause(&self) -> Result<(), CoreError> {
        let player = self
            .player
            .as_ref()
            .ok_or_else(|| core_error!("Playback is unavailable"))?;

        player.pause()?;
        Ok(())
    }

    pub fn unpause(&self) -> Result<(), CoreError> {
        let player = self
            .player
            .as_ref()
            .ok_or_else(|| core_error!("Playback is unavailable"))?;

        player.unpause()?;
        Ok(())
    }

    pub fn queue_front(&self, entity: EntityId) -> Result<(), CoreError> {
        let player = self
            .player
            .as_ref()
            .ok_or_else(|| core_error!("Playback is unavailable"))?;

        player.queue_front(entity)?;
        Ok(())
    }

    pub fn queue_back(&self, entity: EntityId) -> Result<(), CoreError> {
        let player = self
            .player
            .as_ref()
            .ok_or_else(|| core_error!("Playback is unavailable"))?;

        player.queue_back(entity)?;
        Ok(())
    }

    pub fn skip_next(&self) -> Result<(), CoreError> {
        let player = self
            .player
            .as_ref()
            .ok_or_else(|| core_error!("Playback is unavailable"))?;

        player.skip_next()?;
        Ok(())
    }

    pub fn skip_previous(&self) -> Result<(), CoreError> {
        let player = self
            .player
            .as_ref()
            .ok_or_else(|| core_error!("Playback is unavailable"))?;

        player.skip_previous()?;
        Ok(())
    }

    pub fn player_progress_seconds(&self) -> Result<f64, CoreError> {
        let player = self
            .player
            .as_ref()
            .ok_or_else(|| core_error!("Playback is unavailable"))?;

        Ok(player.progress_seconds())
    }

    pub async fn start_device_code_flow(&self) -> Result<String, CoreError> {
        let rx = self.devices.start_device_code_flow()?;

        let verification_uri_complete = async_std::future::timeout(Duration::from_secs(10), rx)
            .await
            .map_err(|_elapsed| core_error!("Timed out waiting for device code flow to start"))?
            .map_err(|_dropped| core_error!("Device code flow failed to start, sender dropped"))?;

        Ok(verification_uri_complete)
    }

    pub fn revoke_auth_session(&self, session: Uuid) -> Result<(), CoreError> {
        self.devices.revoke_auth_session(session)?;
        Ok(())
    }

    pub fn add_device(&self, endpoint_id: String, name: Option<String>) -> Result<(), CoreError> {
        let endpoint_id = endpoint_id
            .parse::<EndpointId>()
            .map_err(|_| core_error!("Failed to parse endpoint ID"))?;

        self.devices.add_device(endpoint_id, name)?;

        Ok(())
    }

    /// Gets all non-deleted entities.
    pub fn get_entities(&self) -> Result<HashMap<EntityId, CoreEntity>, CoreError> {
        let entities = self.database.get_entities()?;
        Ok(entities
            .into_iter()
            .filter_map(|(entity, data)| {
                if data.metadata.deleted {
                    return None;
                }

                Some((
                    entity,
                    CoreEntity {
                        // TODO
                        kind: entity.kind(),
                        attributes: data
                            .attributes
                            .into_iter()
                            .map(|(attribute, value)| {
                                (attribute, CoreAttribute { value: value.value })
                            })
                            .collect(),
                    },
                ))
            })
            .collect())
    }

    /// Creates an entity of the given kind, returning its ID.
    pub fn create_entity(&self, kind: EntityKind) -> Result<EntityId, CoreError> {
        let entity = self.database.create_entity(kind, self.version_now())?;
        Ok(entity)
    }

    /// Sets an entity's attribute for an entity to a value.
    pub fn set_entity_attribute(
        &self,
        entity: EntityId,
        attribute: AttributeKind,
        value: Value,
    ) -> Result<(), CoreError> {
        self.database
            .set_entity_attribute(entity, attribute, value, self.version_now())?;
        Ok(())
    }

    /// Deletes an entity.
    pub fn delete_entity(&self, entity: EntityId) -> Result<(), CoreError> {
        self.database.delete_entity(entity, self.version_now())?;
        Ok(())
    }

    /// Gets all non-deleted relations.
    pub fn get_relations(&self) -> Result<HashMap<RelationId, CoreRelation>, CoreError> {
        let relations = self.database.get_relations()?;
        Ok(relations
            .into_iter()
            .filter_map(|(relation, data)| {
                if data.metadata.deleted {
                    return None;
                }

                Some((
                    relation,
                    CoreRelation {
                        // TODO
                        kind: relation.kind(),
                        source: data.metadata.source,
                        target: data.metadata.target,
                        attributes: data
                            .attributes
                            .into_iter()
                            .map(|(attribute, value)| {
                                (attribute, CoreAttribute { value: value.value })
                            })
                            .collect(),
                    },
                ))
            })
            .collect())
    }

    /// Creates a relation of the given kind, returning its ID.
    pub fn create_relation(
        &self,
        kind: RelationKind,
        source: EntityId,
        target: EntityId,
    ) -> Result<RelationId, CoreError> {
        let relation = self
            .database
            .create_relation(kind, source, target, self.version_now())?;
        Ok(relation)
    }

    /// Sets a relation's attribute for a relation to a value.
    pub fn set_relation_attribute(
        &self,
        relation: RelationId,
        attribute: AttributeKind,
        value: Value,
    ) -> Result<(), CoreError> {
        self.database
            .set_relation_attribute(relation, attribute, value, self.version_now())?;
        Ok(())
    }

    /// Deletes a relation.
    pub fn delete_relation(&self, relation: RelationId) -> Result<(), CoreError> {
        self.database
            .delete_relation(relation, self.version_now())?;
        Ok(())
    }

    /// Creates an entity in the schema, returning its ID.
    pub async fn create_schema_entity(&self, name: String) -> Result<EntityKind, CoreError> {
        let (schema, entity_kind) = self
            .schema
            .modify(move |schema| -> Result<_, anyhow::Error> {
                let entity_kind = EntityKind::random();
                schema.graph.entities.insert(
                    entity_kind,
                    EntitySchema {
                        name,
                        attributes: HashMap::new(),
                    },
                );

                Ok((schema.clone(), entity_kind))
            })
            .await?
            .context("Failed to modify schema")?;
        self.schema_change_handler.on_change(schema);
        Ok(entity_kind)
    }

    /// Deletes an entity in the schema.
    pub async fn delete_schema_entity(&self, entity: EntityKind) -> Result<(), CoreError> {
        let schema = self
            .schema
            .modify(move |schema| {
                let removed = schema.graph.entities.remove(&entity);
                if removed.is_none() {
                    anyhow::bail!("Entity kind does not exist");
                }

                Ok(schema.clone())
            })
            .await?
            .context("Failed to modify schema")?;
        self.schema_change_handler.on_change(schema);
        Ok(())
    }

    /// Updates an entity in the schema.
    pub async fn update_schema_entity(
        &self,
        entity: EntityKind,
        name: String,
    ) -> Result<(), CoreError> {
        let schema = self
            .schema
            .modify(move |schema| {
                let Some(entity_schema) = schema.graph.entities.get_mut(&entity) else {
                    anyhow::bail!("Entity kind does not exist");
                };

                entity_schema.name = name;

                Ok(schema.clone())
            })
            .await?
            .context("Failed to modify schema")?;
        self.schema_change_handler.on_change(schema);
        Ok(())
    }

    /// Creates an attribute for an entity in the schema.
    pub async fn create_schema_entity_attribute(
        &self,
        entity: EntityKind,
        name: String,
        value: ValueKind,
    ) -> Result<AttributeKind, CoreError> {
        let (schema, attribute_kind) = self
            .schema
            .modify(move |schema| {
                let Some(entity_schema) = schema.graph.entities.get_mut(&entity) else {
                    anyhow::bail!("Entity kind does not exist");
                };

                let attribute_kind = AttributeKind::random();
                entity_schema
                    .attributes
                    .insert(attribute_kind, AttributeSchema { name, value });

                Ok((schema.clone(), attribute_kind))
            })
            .await?
            .context("Failed to modify schema")?;
        self.schema_change_handler.on_change(schema);
        Ok(attribute_kind)
    }

    /// Deletes an attribute for an entity in the schema.
    pub async fn delete_schema_entity_attribute(
        &self,
        entity: EntityKind,
        attribute: AttributeKind,
    ) -> Result<(), CoreError> {
        let schema = self
            .schema
            .modify(move |schema| {
                let Some(entity_schema) = schema.graph.entities.get_mut(&entity) else {
                    anyhow::bail!("Entity kind does not exist");
                };

                let removed = entity_schema.attributes.remove(&attribute);
                if removed.is_none() {
                    anyhow::bail!("Attribute kind does not exist");
                }

                Ok(schema.clone())
            })
            .await?
            .context("Failed to modify schema")?;
        self.schema_change_handler.on_change(schema);
        Ok(())
    }

    /// Updates an attribute for an entity in the schema.
    pub async fn update_schema_entity_attribute(
        &self,
        entity: EntityKind,
        attribute: AttributeKind,
        name: Option<String>,
        value: Option<ValueKind>,
    ) -> Result<(), CoreError> {
        let schema = self
            .schema
            .modify(move |schema| {
                let Some(entity_schema) = schema.graph.entities.get_mut(&entity) else {
                    anyhow::bail!("Entity kind does not exist");
                };

                let Some(attribute_schema) = entity_schema.attributes.get_mut(&attribute) else {
                    anyhow::bail!("Attribute kind does not exist");
                };

                if let Some(name) = name {
                    attribute_schema.name = name;
                }
                if let Some(value) = value {
                    attribute_schema.value = value;
                }

                Ok(schema.clone())
            })
            .await?
            .context("Failed to modify schema")?;
        self.schema_change_handler.on_change(schema);
        Ok(())
    }

    /// Creates a relation in the schema, returning its ID.
    pub async fn create_schema_relation(
        &self,
        name: String,
        source: EntityKind,
        target: EntityKind,
    ) -> Result<RelationKind, CoreError> {
        let (schema, relation_kind) = self
            .schema
            .modify(move |schema| -> Result<_, anyhow::Error> {
                let relation_kind = RelationKind::random();
                schema.graph.relations.insert(
                    relation_kind,
                    RelationSchema {
                        name,
                        source,
                        target,
                        attributes: HashMap::new(),
                    },
                );

                Ok((schema.clone(), relation_kind))
            })
            .await?
            .context("Failed to modify schema")?;
        self.schema_change_handler.on_change(schema);
        Ok(relation_kind)
    }

    /// Deletes a relation in the schema.
    pub async fn delete_schema_relation(&self, relation: RelationKind) -> Result<(), CoreError> {
        let schema = self
            .schema
            .modify(move |schema| {
                let removed = schema.graph.relations.remove(&relation);
                if removed.is_none() {
                    anyhow::bail!("Relation kind does not exist");
                }

                Ok(schema.clone())
            })
            .await?
            .context("Failed to modify schema")?;
        self.schema_change_handler.on_change(schema);
        Ok(())
    }

    /// Updates a relation in the schema.
    pub async fn update_schema_relation(
        &self,
        relation: RelationKind,
        name: String,
    ) -> Result<(), CoreError> {
        let schema = self
            .schema
            .modify(move |schema| {
                let Some(relation_schema) = schema.graph.relations.get_mut(&relation) else {
                    anyhow::bail!("Relation kind does not exist");
                };

                relation_schema.name = name;

                Ok(schema.clone())
            })
            .await?
            .context("Failed to modify schema")?;
        self.schema_change_handler.on_change(schema);
        Ok(())
    }

    /// Creates an attribute for a relation in the schema.
    pub async fn create_schema_relation_attribute(
        &self,
        relation: RelationKind,
        name: String,
        value: ValueKind,
    ) -> Result<AttributeKind, CoreError> {
        let (schema, attribute_kind) = self
            .schema
            .modify(move |schema| {
                let Some(relation_schema) = schema.graph.relations.get_mut(&relation) else {
                    anyhow::bail!("Relation kind does not exist");
                };

                let attribute_kind = AttributeKind::random();
                relation_schema
                    .attributes
                    .insert(AttributeKind::random(), AttributeSchema { name, value });

                Ok((schema.clone(), attribute_kind))
            })
            .await?
            .context("Failed to modify schema")?;
        self.schema_change_handler.on_change(schema);
        Ok(attribute_kind)
    }

    /// Deletes an attribute for a relation in the schema.
    pub async fn delete_schema_relation_attribute(
        &self,
        relation: RelationKind,
        attribute: AttributeKind,
    ) -> Result<(), CoreError> {
        let schema = self
            .schema
            .modify(move |schema| {
                let Some(relation_schema) = schema.graph.relations.get_mut(&relation) else {
                    anyhow::bail!("Relation kind does not exist");
                };

                let removed = relation_schema.attributes.remove(&attribute);
                if removed.is_none() {
                    anyhow::bail!("Attribute kind does not exist");
                }

                Ok(schema.clone())
            })
            .await?
            .context("Failed to modify schema")?;
        self.schema_change_handler.on_change(schema);
        Ok(())
    }

    /// Updates an attribute for a relation in the schema.
    pub async fn update_schema_relation_attribute(
        &self,
        relation: RelationKind,
        attribute: AttributeKind,
        name: Option<String>,
        value: Option<ValueKind>,
    ) -> Result<(), CoreError> {
        let schema = self
            .schema
            .modify(move |schema| {
                let Some(relation_schema) = schema.graph.relations.get_mut(&relation) else {
                    anyhow::bail!("Relation kind does not exist");
                };

                let Some(attribute_schema) = relation_schema.attributes.get_mut(&attribute) else {
                    anyhow::bail!("Attribute kind does not exist");
                };

                if let Some(name) = name {
                    attribute_schema.name = name;
                }
                if let Some(value) = value {
                    attribute_schema.value = value;
                }

                Ok(schema.clone())
            })
            .await?
            .context("Failed to modify schema")?;
        self.schema_change_handler.on_change(schema);
        Ok(())
    }

    /// Resets the schema to a new default schema.
    ///
    /// This will break existing entities!
    pub async fn dangerously_reset_schema(&self) -> Result<(), CoreError> {
        let schema = self
            .schema
            .modify(move |schema| {
                *schema = default_schema();

                schema.clone()
            })
            .await?;
        self.schema_change_handler.on_change(schema);
        Ok(())
    }

    pub fn start_import(
        &self,
        roots: Vec<String>,
        event_handler: Arc<dyn ImportEventHandler>,
    ) -> Result<CoreImportTask, CoreError> {
        let _guard = self.runtime_handle.enter();

        let mut full_schema_rx = self.schema.watch_schema();
        let (schema_tx, schema_rx) = watch::channel(None);

        let cancellation_token = self.cancellation_token.child_token();

        tokio::spawn({
            let cancellation_token = cancellation_token.clone();
            async move {
                loop {
                    tokio::select! {
                        Ok(_) = full_schema_rx.changed() => {
                            let Some(ref full_schema) = *full_schema_rx.borrow() else {
                                continue;
                            };
                            let graph = full_schema.graph.clone();
                            let import_rules = full_schema.import_rules.clone();
                            if let Err(_) = schema_tx.send(Some((graph, import_rules))) {
                                tracing::debug!("Import schema forwarder receivers dropped");
                                break;
                            }
                            tracing::debug!("Import schema forwarder sent");
                        }

                        _ = cancellation_token.cancelled() => {
                            tracing::debug!("Import schema forwarder cancelled");
                            break;
                        }
                    }
                }

                tracing::debug!("Import schema forwarder finished");
            }
        });

        let import_task = ImportTask::spawn(
            self.cancellation_token.child_token(),
            ImportDatabaseAdapter::new(self.database.clone()),
            Arc::new(CoreImportSchemaAdapter {
                watch_rx: schema_rx,
            }),
            event_handler,
            roots.into_iter().map(Into::into).collect(),
            self.author,
        )?;

        Ok(CoreImportTask { inner: import_task })
    }

    pub fn table_query(&self, query: TableQuery) -> Result<Vec<Vec<Option<SlotValue>>>, CoreError> {
        Ok(self.database.table_query(&query)?)
    }

    pub fn subscribe_table_query(
        &self,
        query: TableQuery,
        handler: Arc<dyn TableQueryChangeHandler>,
    ) -> Result<CoreTableQuerySubscription, CoreError> {
        let _guard = self.runtime_handle.enter();

        let inner = self.database.subscribe_table_query(query, handler);

        Ok(CoreTableQuerySubscription { inner })
    }

    /// Convert the local library to match a remote library.
    ///
    /// This will
    /// 1. Replace the local schema with the remote schema
    /// 2. Notify the app of the schema change
    /// 3. Replace the local library ID with the remote library ID
    /// 4. Disconnect from all peers to resolve mismatched libraries and detect newly mismatched libraries
    ///
    /// The caller should
    /// 1. Call TODO to convert local entities, relations, and attributes to the remote kinds
    /// 2. Afterwards, modify the updated local schema to merge in additions from the original local schema
    pub async fn convert_library(
        &self,
        convert_notification: ConvertNotification,
    ) -> Result<(), CoreError> {
        self.schema
            .replace_doc_for_convert(convert_notification.doc_bytes)
            .await?;

        self.schema_change_handler
            .on_change(convert_notification.schema);

        self.library_id_store.set(convert_notification.library_id)?;

        self.peers.reconnect_all_for_convert().await?;

        Ok(())
    }
}

#[derive(uniffi::Record)]
pub struct CreateSchemaEntityResult {
    schema: GraphSchema,
    entity_kind: EntityKind,
}

impl Core {
    fn version_now(&self) -> Version {
        Version::new(Timestamp::now(), self.author)
    }
}

// Stub debug implementation
impl std::fmt::Debug for Core {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Core").finish()
    }
}

#[derive(uniffi::Record)]
pub struct CoreEntity {
    pub kind: EntityKind,
    pub attributes: HashMap<AttributeKind, CoreAttribute>,
}

#[derive(uniffi::Record)]
pub struct CoreRelation {
    pub kind: RelationKind,
    pub source: EntityId,
    pub target: EntityId,
    pub attributes: HashMap<AttributeKind, CoreAttribute>,
}

#[derive(uniffi::Record)]
pub struct CoreAttribute {
    pub value: Value,
    // version: CoreVersion,
}

/// Foreign trait for receiving devices change events.
#[uniffi::export(with_foreign)]
pub trait DevicesChangeHandler: Send + Sync {
    fn on_change(&self, devices_state: DevicesState);
}

/// Foreign trait for receiving schema change events.
#[uniffi::export(with_foreign)]
pub trait SchemaChangeHandler: Send + Sync {
    fn on_change(&self, schema: Schema);
}

/// Foreign trait for receiving convert notification events.
#[uniffi::export(with_foreign)]
pub trait ConvertNotificationHandler: Send + Sync {
    fn on_convert_notification(&self, notification: ConvertNotification);
}

#[derive(Debug, uniffi::Record)]
pub struct ConvertNotification {
    pub endpoint_id: EndpointId,
    pub library_id: Uuid,
    pub schema: Schema,
    pub doc_bytes: Vec<u8>,
}

fn run_core_thread(
    profile: String,
    log_guard: Option<LogGuard>,
    core_tx: oneshot::Sender<Core>,
    devices_change_handler: Arc<dyn DevicesChangeHandler>,
    schema_change_handler: Arc<dyn SchemaChangeHandler>,
    player_event_handler: Arc<dyn PlayerEventHandler>,
    convert_notification_handler: Arc<dyn ConvertNotificationHandler>,
) -> Result<(), anyhow::Error> {
    debug!(
        "Core thread started (debug_assertions={})",
        cfg!(debug_assertions)
    );

    let builder = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("Should build runtime");

    builder.block_on(async move {
        debug!("Core runtime started");

        let Some(project_dirs) = ProjectDirs::from("", "", "Stellar") else {
            unimplemented!("ProjectDirs returned None");
        };

        let data_dir = {
            let mut data_dir = project_dirs.data_local_dir().to_path_buf();
            data_dir.push(&profile);
            data_dir
        };
        std::fs::create_dir_all(&data_dir).context("Failed to create data dir")?;

        let cache_dir = {
            let mut cache_dir = project_dirs.cache_dir().to_path_buf();
            cache_dir.push(&profile);
            cache_dir
        };
        std::fs::create_dir_all(&cache_dir).context("Failed to create cache dir")?;

        let key_path = data_dir.join("secret_key");
        let secret_key = if key_path.exists() {
            let key_bytes = std::fs::read(&key_path).context("Failed to read secret key file")?;
            SecretKey::from_bytes(
                key_bytes
                    .as_slice()
                    .try_into()
                    .context("Failed to parse secret key file")?,
            )
        } else {
            let new_key = SecretKey::generate();
            std::fs::write(&key_path, new_key.to_bytes())
                .context("Failed to write secret key file")?;
            new_key
        };
        let public_key = secret_key.public();
        let endpoint_id = EndpointId::from(public_key);
        let author = AuthorId::from_slice(public_key.as_bytes());

        let library_id_store = LibraryIdStore::load(&data_dir)?;

        let peers_library_id = Arc::new(CorePeersLibraryIdAdapter {
            library_id_store: library_id_store.clone(),
            convert_notification_handler,
        });

        let database = Database::open(&data_dir).context("Failed to open database")?;

        let cancellation_token = CancellationToken::new();

        let schema = SchemaStoreTask::spawn(cancellation_token.child_token(), &data_dir, author)?;

        // Spawn task to forward schema changes to provided SchemaChangeHandler
        tokio::task::spawn({
            let schema_change_handler = schema_change_handler.clone();
            let mut schema_rx = schema.watch_schema();
            async move {
                loop {
                    match schema_rx.changed().await {
                        Ok(()) => {
                            let schema = schema_rx.borrow();
                            if let Some(schema) = schema.as_ref() {
                                schema_change_handler.on_change(schema.clone());
                            }
                        }
                        Err(_) => {
                            tracing::debug!("SchemaChangeHandler task exiting");
                            break;
                        }
                    }
                }
            }
        });

        let (endpoint_id_tx, endpoint_id_rx) = tokio::sync::watch::channel(None);
        let (devices_tx, devices_rx) = tokio::sync::watch::channel(Vec::new());

        let resources_cache_dir = cache_dir.join("resources");

        let peers = PeersTask::spawn(
            cancellation_token.child_token(),
            peers_library_id,
            PeersDatabaseAdapter::new(database.clone()),
            PeersSchemaAdapter::new(schema.clone()),
            PeersResourcesAdapter::new(database.clone(), author, resources_cache_dir),
            devices_rx,
            secret_key,
        );
        let _ = endpoint_id_tx.send(Some(peers.endpoint_id()));

        let player = match PlayerTask::spawn(
            cancellation_token.child_token(),
            PlayerResourcesAdapter::new(database.clone(), author),
            Arc::new(CorePlayerPeersAdapter {
                peers: peers.clone(),
            }),
            player_event_handler,
        ) {
            Ok(player) => Some(player),
            Err(error) => {
                error!(?error, "Failed to start player, playback is unavailable");
                None
            }
        };

        let devices = DevicesTask::spawn(
            cancellation_token.child_token(),
            data_dir,
            endpoint_id_rx,
            devices_tx,
        );

        // Spawn task to forward devices state changes to provided DevicesChangeHandler
        tokio::task::spawn({
            let devices_change_handler = devices_change_handler.clone();
            let mut state_rx = devices.watch_state();
            async move {
                loop {
                    match state_rx.changed().await {
                        Ok(()) => {
                            let state = state_rx.borrow();
                            if let Some(state) = state.as_ref() {
                                devices_change_handler.on_change(state.clone());
                            }
                        }
                        Err(_) => {
                            tracing::debug!("SchemaChangeHandler task exiting");
                            break;
                        }
                    }
                }
            }
        });

        let core = Core {
            runtime_handle: tokio::runtime::Handle::current(),
            cancellation_token: cancellation_token.clone(),
            library_id_store,
            database,
            schema,
            peers,
            player,
            devices,
            endpoint_id,
            author,
            schema_change_handler,
            log_guard,
        };
        core_tx.send(core).expect("Should send core");

        cancellation_token.cancelled().await;

        debug!("Core runtime finishing");

        Ok::<(), anyhow::Error>(())
    })
}

struct LibraryIdStore {
    library_id: std::sync::Mutex<Uuid>,
    library_id_path: PathBuf,
}

impl LibraryIdStore {
    fn load(data_dir: &Path) -> Result<Arc<Self>, anyhow::Error> {
        let library_id_path = data_dir.join("library_id");
        let library_id = if library_id_path.exists() {
            let library_id_bytes =
                std::fs::read(&library_id_path).context("Failed to read library_id file")?;
            Uuid::from_bytes(
                library_id_bytes
                    .as_slice()
                    .try_into()
                    .context("Failed to parse library_id file")?,
            )
        } else {
            let new_library_id = Uuid::new_v4();
            std::fs::write(&library_id_path, new_library_id.into_bytes())
                .context("Failed to write library_id file")?;
            new_library_id
        };

        Ok(Arc::new(Self {
            library_id: std::sync::Mutex::new(library_id),
            library_id_path,
        }))
    }

    fn get(&self) -> Uuid {
        let library_id = self.library_id.lock().unwrap();
        *library_id
    }

    fn set(&self, new_library_id: Uuid) -> Result<(), anyhow::Error> {
        std::fs::write(&self.library_id_path, new_library_id.into_bytes())
            .context("Failed to write library_id file")?;
        let mut library_id = self.library_id.lock().unwrap();
        *library_id = new_library_id;
        Ok(())
    }
}

struct CorePeersLibraryIdAdapter {
    library_id_store: Arc<LibraryIdStore>,
    convert_notification_handler: Arc<dyn ConvertNotificationHandler>,
}

#[async_trait::async_trait]
impl PeersLibraryIdPort for CorePeersLibraryIdAdapter {
    async fn library_id(&self) -> Uuid {
        self.library_id_store.get()
    }

    async fn notify_new_library(
        &self,
        endpoint_id: EndpointId,
        library_id: Uuid,
        schema: Schema,
        doc_bytes: Vec<u8>,
    ) {
        self.convert_notification_handler
            .on_convert_notification(ConvertNotification {
                endpoint_id,
                library_id,
                schema,
                doc_bytes,
            });
    }
}

/// Downloads audio through [`PeersTask`].
struct CorePlayerPeersAdapter {
    peers: PeersTask,
}

#[async_trait::async_trait]
impl PlayerPeersPort for CorePlayerPeersAdapter {
    async fn download_audio_resource(
        &self,
        device: AuthorId,
        audio_resource: EntityId,
        parent: EntityId,
        relation: RelationKind,
        relation_direction: RelationDirection,
    ) -> Result<std::path::PathBuf, anyhow::Error> {
        let public_key = PublicKey::from_bytes(device.as_slice())
            .context("Author is not a valid endpoint public key")?;
        let endpoint_id = EndpointId::from(public_key);

        self.peers
            .download_audio_resource(
                endpoint_id,
                audio_resource,
                parent,
                relation,
                relation_direction,
            )
            .await
    }
}

struct CoreImportSchemaAdapter {
    watch_rx: watch::Receiver<Option<(GraphSchema, Rules)>>,
}

impl ImportSchemaPort for CoreImportSchemaAdapter {
    fn watch_schema(&self) -> watch::Receiver<Option<(GraphSchema, Rules)>> {
        self.watch_rx.clone()
    }
}

#[derive(uniffi::Object)]
pub struct CoreImportTask {
    pub inner: ImportTask,
}

#[uniffi::export]
impl CoreImportTask {
    pub fn cancel(&self) -> Result<(), CoreError> {
        self.inner.cancel();
        Ok(())
    }

    pub fn import(&self) -> Result<(), CoreError> {
        self.inner.import();
        Ok(())
    }
}

#[derive(uniffi::Object)]
pub struct CoreTableQuerySubscription {
    pub inner: TableQuerySubscription,
}

#[uniffi::export]
impl CoreTableQuerySubscription {
    pub fn rows(&self) -> Vec<Vec<Option<SlotValue>>> {
        self.inner.rows()
    }

    pub fn cancel(&self) -> Result<(), CoreError> {
        self.inner.cancel();
        Ok(())
    }
}
