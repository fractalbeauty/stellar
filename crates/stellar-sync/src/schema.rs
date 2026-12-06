use crate::{
    connection::{Message, MessageSink, MessageStream, PeerConnection, open_message_stream},
    peers::PeersSchemaPort,
    protocol::StreamHeader,
};
use anyhow::Context;
use automerge::{AutoCommit, ROOT, sync::SyncDoc};
use automorph::Automorph;
use futures::{SinkExt as _, StreamExt};
use pin_project_lite::pin_project;
use serde::{Deserialize, Serialize};
use std::{
    any::Any,
    collections::HashMap,
    path::{Path, PathBuf},
    pin::Pin,
    sync::Arc,
    time::Duration,
};
use stellar_graph::{
    entity::{AttributeKind, AuthorId, EntityKind, RelationDirection, RelationKind, ValueKind},
    schema::{AttributeSchema, EntitySchema, GraphSchema, RelationSchema},
};
use stellar_import::rules::{AttributeRule, RelationRule, Rule, Rules, TagKind};
use stellar_resources::audio::{AUDIO_RESOURCE_ENTITY, audio_resource_schema};
use tokio::{
    sync::{mpsc, oneshot, watch},
    time::Sleep,
};
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone, Serialize, Deserialize, automorph::Automorph, uniffi::Record)]
pub struct Schema {
    pub graph: GraphSchema,
    pub import_rules: Rules,
}

/// Handle to the schema store task.
#[derive(Debug, Clone)]
pub struct SchemaStoreTask {
    schema_rx: watch::Receiver<Option<Schema>>,
    message_tx: mpsc::UnboundedSender<SchemaStoreMessage>,
}

impl SchemaStoreTask {
    /// `data_dir` is the directory the schema file should be persisted to.
    pub fn spawn(
        cancellation_token: CancellationToken,
        data_dir: impl AsRef<Path>,
        author: AuthorId,
    ) -> Result<Self, anyhow::Error> {
        let store_path = data_dir.as_ref().join("schema_v3");

        let (schema_tx, schema_rx) = watch::channel(None);
        let (message_tx, message_rx) = mpsc::unbounded_channel();

        tokio::spawn({
            async move {
                let mut store = SchemaStore { store_path };

                let result = store
                    .run(author, schema_tx, message_rx, cancellation_token)
                    .await;

                if let Err(error) = result {
                    tracing::error!("SchemaStore task errored: {error}");
                } else {
                    tracing::debug!("SchemaStore task finished");
                }
            }
        });

        Ok(Self {
            schema_rx,
            message_tx,
        })
    }

    pub async fn modify<F, R>(&self, operation: F) -> Result<R, anyhow::Error>
    where
        F: FnOnce(&mut Schema) -> R + Send + 'static,
        R: Send + 'static,
    {
        let operation = wrap_modify_closure(operation);

        let (result_tx, result_rx) = oneshot::channel();

        self.message_tx
            .send(SchemaStoreMessage::Modify {
                operation,
                result_tx,
            })
            .map_err(|e| anyhow::anyhow!("Failed to send SchemaStoreMessage::Modify: {e:?}"))?;

        let result_any = result_rx
            .await
            .context("Failed to get SchemaStoreMessage::Modify result")?
            .ok_or_else(|| anyhow::anyhow!("SchemaStoreMessage::Modify failed"))?;

        let result = result_any
            .downcast::<R>()
            .map_err(|_| anyhow::anyhow!("Failed to downcast SchemaStoreMessage::Modify result"))?;
        Ok(*result)
    }

    pub fn watch_schema(&self) -> watch::Receiver<Option<Schema>> {
        self.schema_rx.clone()
    }

    pub async fn fork_doc_for_sync(&self) -> Result<AutoCommit, anyhow::Error> {
        let (result_tx, result_rx) = oneshot::channel();

        self.message_tx
            .send(SchemaStoreMessage::ForkDocForSync { result_tx })
            .map_err(|_| anyhow::anyhow!("Failed to send SchemaStoreMessage::ForkDocForSync"))?;

        let result = result_rx
            .await
            .context("Failed to get SchemaStoreMessage::ForkDocForSync result")?
            .context("SchemaStoreMessage::ForkDocForSync failed")?;

        Ok(result)
    }

    pub async fn merge_doc_for_sync(&self, doc: AutoCommit) -> Result<(), anyhow::Error> {
        let (result_tx, result_rx) = oneshot::channel();

        self.message_tx
            .send(SchemaStoreMessage::MergeDocForSync {
                doc: Box::new(doc),
                result_tx,
            })
            .map_err(|_| anyhow::anyhow!("Failed to send SchemaStoreMessage::MergeDocForSync"))?;

        result_rx
            .await
            .context("Failed to get SchemaStoreMessage::MergeDocForSync result")?
            .context("SchemaStoreMessage::MergeDocForSync failed")?;

        Ok(())
    }

    pub async fn replace_doc_for_convert(&self, doc_bytes: Vec<u8>) -> Result<(), anyhow::Error> {
        let (result_tx, result_rx) = oneshot::channel();

        self.message_tx
            .send(SchemaStoreMessage::ReplaceDocForConvert {
                doc_bytes,
                result_tx,
            })
            .map_err(|_| {
                anyhow::anyhow!("Failed to send SchemaStoreMessage::ReplaceDocForConvert")
            })?;

        result_rx
            .await
            .context("Failed to get SchemaStoreMessage::ReplaceDocForConvert result")?
            .context("SchemaStoreMessage::ReplaceDocForConvert failed")?;

        Ok(())
    }
}

fn wrap_modify_closure<F, R>(
    operation: F,
) -> Box<dyn FnOnce(&mut Schema) -> Box<dyn Any + Send> + Send>
where
    F: FnOnce(&mut Schema) -> R + Send + 'static,
    R: Send + 'static,
{
    Box::new(move |schema| -> Box<dyn Any + Send> {
        let result = operation(schema);
        Box::new(result)
    })
}

/// Owned state for the schema store.
struct SchemaStore {
    store_path: PathBuf,
}

impl SchemaStore {
    async fn run(
        &mut self,
        author: AuthorId,
        schema_tx: watch::Sender<Option<Schema>>,
        mut message_rx: mpsc::UnboundedReceiver<SchemaStoreMessage>,
        cancellation_token: CancellationToken,
    ) -> Result<(), anyhow::Error> {
        tracing::debug!("SchemaStore starting");

        let mut doc = match tokio::fs::try_exists(&self.store_path).await {
            Ok(true) => {
                tracing::debug!("Schema store path exists, reading existing doc");

                let doc_bytes = tokio::fs::read(&self.store_path)
                    .await
                    .context("Failed to read schema store path")?;
                AutoCommit::load(&doc_bytes)
                    .context("Schema store was read but failed to load")?
                    .with_actor(author.as_slice().into())
            }
            _ => {
                tracing::debug!(
                    "Schema store file does not exist or is inaccessible, creating new doc"
                );

                let mut doc = AutoCommit::new().with_actor(author.as_slice().into());

                let initial_schema = default_schema();
                initial_schema
                    .save(&mut doc, &ROOT, "schema")
                    .context("Failed to save initial schema to doc")?;

                self.save_doc(&mut doc).await?;

                doc
            }
        };

        {
            let schema =
                Schema::load(&doc, &ROOT, "schema").context("Failed to load schema from doc")?;

            schema_tx.send_replace(Some(schema));
        }

        let batch = None;
        tokio::pin!(batch);

        loop {
            tokio::select! {
                result = message_rx.recv() => {
                    match result {
                        Some(message) => {
                            if let Err(e) = self.handle_message(author, &schema_tx, &mut doc, &mut batch, message).await {
                                tracing::error!("SchemaStore failed to handle message: {e:#}");
                            }
                        },
                        None => {
                            tracing::debug!("SchemaStore message rx closed");
                        },
                    }
                }

                _ = SchemaEditBatch::save_timeout(&mut batch) => {
                    tracing::debug!("SchemaEditBatch timed out, applying changes");
                    if let Err(e) = self.handle_batch_save_timeout(&mut doc, &mut batch, &schema_tx).await {
                        tracing::error!("SchemaStore failed to handle batch save timeout: {e:#}");
                    }
                }

                _ = cancellation_token.cancelled() => {
                    tracing::debug!("SchemaStore task cancelled");
                    break;
                }
            }
        }

        Ok(())
    }

    async fn handle_message(
        &mut self,
        author: AuthorId,
        schema_tx: &watch::Sender<Option<Schema>>,
        doc: &mut AutoCommit,
        batch: &mut Pin<&mut Option<SchemaEditBatch>>,
        message: SchemaStoreMessage,
    ) -> Result<(), anyhow::Error> {
        match message {
            SchemaStoreMessage::Modify {
                operation,
                result_tx,
            } => {
                match batch.as_mut().as_pin_mut() {
                    Some(batch) => {
                        let projection = batch.project();

                        let result = operation(projection.schema);
                        let _ = result_tx.send(Some(result));

                        tracing::debug!("SchemaStore applied SchemaStoreMessage::Modify")
                    }
                    None => {
                        let mut schema = match Schema::load(doc, &ROOT, "schema")
                            .context("Failed to load schema from doc")
                        {
                            Ok(schema) => schema,
                            Err(e) => {
                                let _ = result_tx.send(None);
                                return Err(e);
                            }
                        };

                        let result = operation(&mut schema);
                        let _ = result_tx.send(Some(result));

                        batch.set(Some(SchemaEditBatch {
                            schema,
                            save_timeout: tokio::time::sleep(Duration::from_secs(1)),
                        }));

                        tracing::debug!(
                            "SchemaStore started SchemaEditBatch and applied SchemaStoreMessage::Modify"
                        );
                    }
                }

                Ok(())
            }
            SchemaStoreMessage::ForkDocForSync { result_tx } => {
                let _ = result_tx.send(Ok(doc.fork()));
                Ok(())
            }
            SchemaStoreMessage::MergeDocForSync {
                doc: mut incoming_doc,
                result_tx,
            } => {
                match doc.merge(&mut incoming_doc) {
                    Ok(_) => {}
                    Err(e) => {
                        let _ = result_tx.send(Err(anyhow::anyhow!("Failed to merge doc: {e:?}")));
                        return Ok(());
                    }
                }

                let schema = match Schema::load(doc, &ROOT, "schema")
                    .context("Failed to load schema from doc")
                {
                    Ok(schema) => schema,
                    Err(e) => {
                        let _ = result_tx.send(Err(anyhow::anyhow!(
                            "Failed to load doc after merge: {e:?}"
                        )));
                        return Err(e);
                    }
                };

                schema_tx.send_replace(Some(schema));

                self.save_doc(doc).await?;

                // TODO: sync?

                let _ = result_tx.send(Ok(()));
                Ok(())
            }
            SchemaStoreMessage::ReplaceDocForConvert {
                doc_bytes: incoming_doc_bytes,
                result_tx,
            } => {
                let incoming_doc = AutoCommit::load(&incoming_doc_bytes)
                    .context("Failed to load schema from bytes")?
                    .with_actor(author.as_slice().into());

                // TODO: check if this races with Modify in a bad way
                *doc = incoming_doc;

                let schema = match Schema::load(doc, &ROOT, "schema")
                    .context("Failed to load schema from doc")
                {
                    Ok(schema) => schema,
                    Err(e) => {
                        let _ = result_tx.send(Err(anyhow::anyhow!(
                            "Failed to load doc after replace: {e:?}"
                        )));
                        return Err(e);
                    }
                };

                schema_tx.send_replace(Some(schema));

                self.save_doc(doc).await?;

                // TODO: sync?

                let _ = result_tx.send(Ok(()));
                Ok(())
            }
        }
    }

    async fn handle_batch_save_timeout(
        &mut self,
        doc: &mut AutoCommit,
        batch: &mut Pin<&mut Option<SchemaEditBatch>>,
        schema_tx: &watch::Sender<Option<Schema>>,
    ) -> Result<(), anyhow::Error> {
        match batch.as_mut().as_pin_mut() {
            Some(batch) => {
                let projection = batch.project();

                projection
                    .schema
                    .save(doc, &ROOT, "schema")
                    .context("Failed to save schema to doc")?;

                schema_tx.send_replace(Some(projection.schema.clone()));

                self.save_doc(doc).await?;

                // TODO: sync
            }
            None => {
                tracing::error!("SchemaStore handle_batch_save_timeout called but batch is None");
            }
        }

        batch.set(None);

        Ok(())
    }

    async fn save_doc(&mut self, doc: &mut AutoCommit) -> Result<(), anyhow::Error> {
        let doc_bytes = doc.save();
        tokio::fs::write(&self.store_path, doc_bytes)
            .await
            .context("Failed to write schema store path")?;
        tracing::debug!("SchemaStore saved doc to file");
        Ok(())
    }
}

enum SchemaStoreMessage {
    Modify {
        operation: Box<dyn FnOnce(&mut Schema) -> Box<dyn Any + Send> + Send>,
        result_tx: oneshot::Sender<Option<Box<dyn Any + Send>>>,
    },
    ForkDocForSync {
        result_tx: oneshot::Sender<Result<AutoCommit, anyhow::Error>>,
    },
    MergeDocForSync {
        doc: Box<AutoCommit>,
        result_tx: oneshot::Sender<Result<(), anyhow::Error>>,
    },
    ReplaceDocForConvert {
        doc_bytes: Vec<u8>,
        result_tx: oneshot::Sender<Result<(), anyhow::Error>>,
    },
}

pin_project! {
    struct SchemaEditBatch {
        schema: Schema,
        #[pin]
        save_timeout: Sleep,
    }
}

impl SchemaEditBatch {
    async fn save_timeout(batch: &mut Pin<&mut Option<Self>>) {
        if let Some(batch) = batch.as_mut().as_pin_mut() {
            let projection = batch.project();
            projection.save_timeout.await;
        } else {
            std::future::pending::<()>().await;
        }
    }
}

/// Handle for a peer schema sync client task
pub struct PeerSchemaClientTask {}

impl PeerSchemaClientTask {
    pub fn spawn(schema: Arc<dyn PeersSchemaPort>, connection: Arc<dyn PeerConnection>) -> Self {
        tokio::spawn({
            async move {
                let result = Self::run(schema, connection).await;

                if let Err(error) = result {
                    tracing::error!("Peer schema client task errored: {error}");
                } else {
                    tracing::debug!("Peer schema client task finished");
                }
            }
        });

        Self {}
    }

    async fn run(
        schema: Arc<dyn PeersSchemaPort>,
        connection: Arc<dyn PeerConnection>,
    ) -> Result<(), anyhow::Error> {
        tracing::debug!("PeerSchemaClient starting");

        let (mut tx, mut rx) = open_message_stream::<
            SchemaSyncClientMessage,
            SchemaSyncServerMessage,
        >(connection.as_ref(), StreamHeader::SchemaSync)
        .await?;

        let mut doc = schema.fork_doc().await?;
        let mut sync_doc = doc.sync();

        let mut state = automerge::sync::State::new();

        loop {
            let (client_message, client_done) = match sync_doc.generate_sync_message(&mut state) {
                Some(sync_message) => (
                    SchemaSyncClientMessage::Message(sync_message.encode()),
                    false,
                ),
                None => (SchemaSyncClientMessage::Done, true),
            };

            tx.send(client_message).await?;

            let server_message = rx
                .next()
                .await
                .ok_or_else(|| anyhow::anyhow!("SchemaSyncServerMessage stream closed"))??;

            let server_done = match server_message {
                SchemaSyncServerMessage::Message(encoded) => {
                    let sync_message = automerge::sync::Message::decode(&encoded)?;

                    sync_doc.receive_sync_message(&mut state, sync_message)?;

                    false
                }
                SchemaSyncServerMessage::Done => true,
            };

            if client_done && server_done {
                break;
            }
        }

        drop(sync_doc);
        schema.merge_doc(doc).await?;

        tracing::debug!("PeerSchemaClient finished");

        Ok(())
    }
}

/// Handle for a peer schema sync server task
pub struct PeerSchemaServerTask {}

impl PeerSchemaServerTask {
    pub fn spawn(
        schema: Arc<dyn PeersSchemaPort>,
        tx: MessageSink<SchemaSyncServerMessage>,
        rx: MessageStream<SchemaSyncClientMessage>,
    ) -> Self {
        tokio::spawn({
            async move {
                let result = Self::run(schema, tx, rx).await;

                if let Err(error) = result {
                    tracing::error!("Peer schema server task errored: {error}");
                } else {
                    tracing::debug!("Peer schema server task finished");
                }
            }
        });

        Self {}
    }

    async fn run(
        schema: Arc<dyn PeersSchemaPort>,
        mut tx: MessageSink<SchemaSyncServerMessage>,
        mut rx: MessageStream<SchemaSyncClientMessage>,
    ) -> Result<(), anyhow::Error> {
        tracing::debug!("PeerSchemaServer starting");

        let mut doc = schema.fork_doc().await?;
        let mut sync_doc = doc.sync();

        let mut state = automerge::sync::State::new();

        loop {
            let client_message = rx
                .next()
                .await
                .ok_or_else(|| anyhow::anyhow!("SchemaSyncClientMessage stream closed"))??;

            let client_done = match client_message {
                SchemaSyncClientMessage::Message(encoded) => {
                    let sync_message = automerge::sync::Message::decode(&encoded)?;

                    sync_doc.receive_sync_message(&mut state, sync_message)?;

                    false
                }
                SchemaSyncClientMessage::Done => true,
            };

            let (server_message, server_done) = match sync_doc.generate_sync_message(&mut state) {
                Some(sync_message) => (
                    SchemaSyncServerMessage::Message(sync_message.encode()),
                    false,
                ),
                None => (SchemaSyncServerMessage::Done, true),
            };

            tx.send(server_message).await?;

            if client_done && server_done {
                break;
            }
        }

        drop(sync_doc);
        schema.merge_doc(doc).await?;

        tracing::debug!("PeerSchemaServer finished");

        Ok(())
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub enum SchemaSyncClientMessage {
    Message(Vec<u8>),
    Done,
}

impl Message for SchemaSyncClientMessage {}

#[derive(Debug, Serialize, Deserialize)]
pub enum SchemaSyncServerMessage {
    Message(Vec<u8>),
    Done,
}

impl Message for SchemaSyncServerMessage {}

/// Creates a new schema with the default configuration.
pub fn default_schema() -> Schema {
    let song = EntityKind::random();
    let song_title = AttributeKind::random();
    let song_schema = EntitySchema {
        name: "Song".to_string(),
        attributes: HashMap::from([(
            song_title,
            AttributeSchema {
                name: "Title".to_string(),
                value: ValueKind::Text,
            },
        )]),
    };

    let album = EntityKind::random();
    let album_title = AttributeKind::random();
    let album_schema = EntitySchema {
        name: "Album".to_string(),
        attributes: HashMap::from([(
            album_title,
            AttributeSchema {
                name: "Title".to_string(),
                value: ValueKind::Text,
            },
        )]),
    };

    let artist = EntityKind::random();
    let artist_name = AttributeKind::random();
    let artist_schema = EntitySchema {
        name: "Artist".to_string(),
        attributes: HashMap::from([(
            artist_name,
            AttributeSchema {
                name: "Name".to_string(),
                value: ValueKind::Text,
            },
        )]),
    };

    let album_song = RelationKind::random();
    let album_track_number = AttributeKind::random();
    let album_song_schema = RelationSchema {
        name: "Track".to_string(),
        source: album,
        target: song,
        attributes: HashMap::from([(
            album_track_number,
            AttributeSchema {
                name: "Track Number".to_string(),
                value: ValueKind::Number,
            },
        )]),
    };

    let album_artist = RelationKind::random();
    let album_artist_schema = RelationSchema {
        name: "Album Artist".to_string(),
        source: album,
        target: artist,
        attributes: HashMap::new(),
    };

    let song_artist = RelationKind::random();
    let song_artist_schema = RelationSchema {
        name: "Song Artist".to_string(),
        source: song,
        target: artist,
        attributes: HashMap::new(),
    };

    let song_audio_resource = RelationKind::random();
    let song_audio_resource_schema = RelationSchema {
        name: "Song Audio Resource".to_string(),
        source: song,
        target: AUDIO_RESOURCE_ENTITY,
        attributes: HashMap::new(),
    };

    let graph = GraphSchema {
        entities: HashMap::from([
            (song, song_schema),
            (album, album_schema),
            (artist, artist_schema),
            (AUDIO_RESOURCE_ENTITY, audio_resource_schema()),
        ]),
        relations: HashMap::from([
            (album_song, album_song_schema),
            (album_artist, album_artist_schema),
            (song_artist, song_artist_schema),
            (song_audio_resource, song_audio_resource_schema),
        ]),
    };

    let import_rules = Rules {
        rule: Rule {
            attributes: vec![AttributeRule {
                attribute: song_title,
                value: ValueKind::Text,
                tag: TagKind::TrackTitle,
            }],
            relations: vec![
                RelationRule {
                    relation: album_song,
                    other: album,
                    direction: RelationDirection::Incoming,
                    relation_attributes: vec![AttributeRule {
                        attribute: album_track_number,
                        value: ValueKind::Number,
                        tag: TagKind::TrackNumber,
                    }],
                    other_attributes: vec![AttributeRule {
                        attribute: album_title,
                        value: ValueKind::Text,
                        tag: TagKind::AlbumTitle,
                    }],
                    nested_relations: vec![RelationRule {
                        relation: album_artist,
                        other: artist,
                        direction: RelationDirection::Outgoing,
                        relation_attributes: vec![],
                        other_attributes: vec![AttributeRule {
                            attribute: artist_name,
                            value: ValueKind::Text,
                            tag: TagKind::AlbumArtist,
                        }],
                        nested_relations: vec![],
                    }],
                },
                RelationRule {
                    relation: song_artist,
                    other: artist,
                    direction: RelationDirection::Outgoing,
                    relation_attributes: vec![],
                    other_attributes: vec![AttributeRule {
                        attribute: artist_name,
                        value: ValueKind::Text,
                        tag: TagKind::TrackArtist,
                    }],
                    nested_relations: vec![],
                },
            ],
        },
        entity_key_attributes: HashMap::from([
            (album, vec![album_title]),
            (artist, vec![artist_name]),
        ]),
        relation_key_attributes: HashMap::new(),
        song_entity: song,
    };

    Schema {
        graph,
        import_rules,
    }
}

mod test {
    use crate::schema::SchemaStoreTask;
    use std::collections::HashMap;
    use stellar_graph::{
        entity::{AuthorId, EntityKind},
        schema::EntitySchema,
    };
    use tokio_util::sync::CancellationToken;

    #[tokio::test]
    async fn modify() {
        tracing_subscriber::fmt::init();

        let cancellation_token = CancellationToken::new();
        let dir = testdir::testdir!();
        tracing::debug!(?dir, "testdir");
        let task =
            SchemaStoreTask::spawn(cancellation_token, dir, AuthorId::from_slice(&[0u8; 32]))
                .unwrap();

        let mut watch_schema = task.watch_schema();
        assert!(watch_schema.borrow().is_none());

        watch_schema.changed().await.unwrap();
        assert!(watch_schema.borrow().is_some());
        let initial_num_entities = 4;
        assert_eq!(
            watch_schema.borrow().as_ref().unwrap().graph.entities.len(),
            initial_num_entities
        );

        let entity_kind = EntityKind::random();
        task.modify(move |schema| {
            schema.graph.entities.insert(
                entity_kind,
                EntitySchema {
                    name: "entity".to_string(),
                    attributes: HashMap::new(),
                },
            );
        })
        .await
        .unwrap();

        watch_schema.changed().await.unwrap();
        assert!(watch_schema.borrow().is_some());
        assert!(
            watch_schema
                .borrow()
                .as_ref()
                .unwrap()
                .graph
                .entities
                .contains_key(&entity_kind)
        );
    }

    #[tokio::test]
    async fn modify_batches_operations() {
        tracing_subscriber::fmt::init();

        let cancellation_token = CancellationToken::new();
        let dir = testdir::testdir!();
        tracing::debug!(?dir, "testdir");
        let task =
            SchemaStoreTask::spawn(cancellation_token, dir, AuthorId::from_slice(&[0u8; 32]))
                .unwrap();

        let mut watch_schema = task.watch_schema();
        assert!(watch_schema.borrow().is_none());

        watch_schema.changed().await.unwrap();
        assert!(watch_schema.borrow().is_some());
        let initial_num_entities = 4;
        assert_eq!(
            watch_schema.borrow().as_ref().unwrap().graph.entities.len(),
            initial_num_entities
        );

        task.modify(move |schema| {
            schema.graph.entities.insert(
                EntityKind::random(),
                EntitySchema {
                    name: "entity1".to_string(),
                    attributes: HashMap::new(),
                },
            );
        })
        .await
        .unwrap();
        task.modify(move |schema| {
            schema.graph.entities.insert(
                EntityKind::random(),
                EntitySchema {
                    name: "entity2".to_string(),
                    attributes: HashMap::new(),
                },
            );
        })
        .await
        .unwrap();

        watch_schema.changed().await.unwrap();
        assert!(watch_schema.borrow().is_some());
        assert_eq!(
            watch_schema.borrow().as_ref().unwrap().graph.entities.len(),
            initial_num_entities + 2
        );
    }
}
