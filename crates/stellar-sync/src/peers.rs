use crate::{
    connection::{
        FramedRecvStream, FramedSendStream, IrohPeerConnection, Message, MessageSink,
        MessageStream, PeerConnection,
    },
    devices::Device,
    graph::{
        DifferenceClientMessage, DifferenceServerMessage, IncrementalMessage,
        PeerDifferenceServerTask, PeerIncrementalServerTask, PeerSyncClientTask,
        PeerSyncServerTask, SyncManager, SyncServerMessage,
    },
    handshake::{
        HandshakeClientMessage, HandshakeServerMessage, PeerHandshakeClientTask,
        PeerHandshakeServerTask,
    },
    protocol::StreamHeader,
    resources::{
        PeerResourceClientTask, PeerResourceServerTask, PeersResourcesPort, ResourceClientMessage,
        ResourceServerMessage,
    },
    schema::{
        PeerSchemaClientTask, PeerSchemaServerTask, Schema, SchemaStoreTask,
        SchemaSyncClientMessage, SchemaSyncServerMessage,
    },
};
use anyhow::Context;
use async_trait::async_trait;
use automerge::AutoCommit;
use futures::{FutureExt as _, StreamExt as _};
use iroh::{Endpoint, EndpointId, SecretKey, endpoint::Connection};
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{Arc, Mutex as SyncMutex},
    time::Duration,
};
use stellar_graph::{
    database::Database,
    entity::{AttributeKind, EntityId, RelationDirection, RelationId, RelationKind},
    store::{
        EntityAttributeValue, EntityData, EntityMetadataValue, RelationAttributeValue,
        RelationData, RelationMetadataValue, StoreChange,
    },
};
use tokio::sync::{mpsc, oneshot, watch};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

/// Handle to the peers task
#[derive(Debug, Clone)]
pub struct PeersTask {
    cancellation_token: CancellationToken,
    endpoint_id: EndpointId,
    peers_message_tx: mpsc::UnboundedSender<PeersMessage>,
}

impl PeersTask {
    pub fn spawn(
        cancellation_token: CancellationToken,
        library_id: Arc<dyn PeersLibraryIdPort>,
        database: Arc<dyn PeersDatabasePort>,
        schema: Arc<dyn PeersSchemaPort>,
        resources: Arc<dyn PeersResourcesPort>,
        devices_rx: watch::Receiver<Vec<Device>>,
        secret_key: SecretKey,
    ) -> Self {
        let endpoint_id = secret_key.public();

        let (peers_message_tx, peers_message_rx) = mpsc::unbounded_channel();

        tokio::spawn({
            let cancellation_token = cancellation_token.clone();
            async move {
                let mut peers = Peers {
                    peer_tasks: HashMap::new(),
                };

                let result = peers
                    .run(
                        devices_rx,
                        cancellation_token,
                        library_id,
                        database,
                        schema,
                        resources,
                        peers_message_rx,
                        secret_key,
                    )
                    .await;

                if let Err(error) = result {
                    tracing::error!("Peers task errored: {error}");
                } else {
                    tracing::debug!("Peers task finished");
                }
            }
        });

        Self {
            cancellation_token,
            endpoint_id,
            peers_message_tx,
        }
    }

    pub fn cancel(&self) {
        self.cancellation_token.cancel();
    }

    pub fn endpoint_id(&self) -> EndpointId {
        self.endpoint_id
    }

    /// Downloads an audio resource from a peer and creates a new local audio resource related to
    /// `parent` via `relation`. `relation_direction` is from the audio resource to the parent.
    /// Returns the local path after downloading.
    pub async fn download_audio_resource(
        &self,
        endpoint_id: EndpointId,
        audio_resource: EntityId,
        parent: EntityId,
        relation: RelationKind,
        relation_direction: RelationDirection,
    ) -> Result<PathBuf, anyhow::Error> {
        let (result_tx, result_rx) = oneshot::channel();

        self.peers_message_tx
            .send(PeersMessage::DownloadAudioResource {
                endpoint_id,
                audio_resource,
                parent,
                relation,
                relation_direction,
                result_tx,
            })
            .map_err(|_| anyhow::anyhow!("Failed to send PeersMessage::DownloadAudioResource"))?;

        result_rx
            .await
            .context("Failed to get PeersMessage::DownloadAudioResource result")?
    }

    pub async fn reconnect_all_for_convert(&self) -> Result<(), anyhow::Error> {
        let (result_tx, result_rx) = oneshot::channel();

        self.peers_message_tx
            .send(PeersMessage::ReconnectAllForConvert { result_tx })
            .map_err(|_| anyhow::anyhow!("Failed to send PeersMessage::ReconnectAllForConvert"))?;

        result_rx
            .await
            .context("Failed to get PeersMessage::ReconnectAllForConvert result")?
    }
}

/// Messages sent from a `PeersTask` handle to the `Peers` task.
enum PeersMessage {
    DownloadAudioResource {
        endpoint_id: EndpointId,
        audio_resource: EntityId,
        parent: EntityId,
        relation: RelationKind,
        relation_direction: RelationDirection,
        result_tx: oneshot::Sender<Result<PathBuf, anyhow::Error>>,
    },
    ReconnectAllForConvert {
        result_tx: oneshot::Sender<Result<(), anyhow::Error>>,
    },
}

/// Messages sent from the `Peers` task to a specific `Peer` task.
enum PeerMessage {
    DownloadAudioResource {
        audio_resource: EntityId,
        parent: EntityId,
        relation: RelationKind,
        relation_direction: RelationDirection,
        result_tx: oneshot::Sender<Result<PathBuf, anyhow::Error>>,
    },
}

/// Owned state for the peers task
#[derive(Debug)]
struct Peers {
    peer_tasks: HashMap<EndpointId, PeerTask>,
}

impl Peers {
    async fn run(
        &mut self,
        mut devices_rx: watch::Receiver<Vec<Device>>,
        cancellation_token: CancellationToken,
        library_id: Arc<dyn PeersLibraryIdPort>,
        database: Arc<dyn PeersDatabasePort>,
        schema: Arc<dyn PeersSchemaPort>,
        resources: Arc<dyn PeersResourcesPort>,
        mut peers_message_rx: mpsc::UnboundedReceiver<PeersMessage>,
        secret_key: SecretKey,
    ) -> Result<(), anyhow::Error> {
        tracing::debug!(
            endpoint_id = ?secret_key.public(), "Peers starting");

        let sync_manager = SyncManager::new();

        let endpoint = Endpoint::builder(iroh::endpoint::presets::N0)
            .secret_key(secret_key)
            .alpns(vec![ALPN.to_vec()])
            .bind()
            .await?;

        let (connection_tx, mut connection_rx) =
            tokio::sync::mpsc::unbounded_channel::<(PeerSide, Connection)>();
        let (peer_exited_tx, mut peer_exited_rx) =
            tokio::sync::mpsc::unbounded_channel::<ConnectionId>();

        let mut next_connection_id = 1;

        loop {
            tokio::select! {
                // TODO: check if endpoint is allowed to connect, or prompt user to add device
                Some(incoming) = endpoint.accept() => {
                    tokio::task::spawn({
                        let connection_tx = connection_tx.clone();
                        async move {
                            let connection = match incoming.await {
                                Ok(connection) => connection,
                                Err(error) => {
                                    tracing::error!("Failed to accept incoming connection: {error}");
                                    return;
                                }
                            };

                            tracing::debug!("Accepted incoming connection from endpoint {}", connection.remote_id());

                            let _ = connection_tx.send((PeerSide::Incoming, connection));
                        }
                    });
                }

                _ = devices_rx.changed() => {
                    let devices = devices_rx.borrow().clone();
                    let device_endpoint_ids: Vec<EndpointId> = devices.iter().map(|device| device.endpoint_id).collect();

                    // Disconnect peers that are no longer in the devices list
                    for (endpoint_id, peer_task) in &self.peer_tasks {
                        if !device_endpoint_ids.contains(endpoint_id) {
                            tracing::debug!("Endpoint {} is connected but not in devices list, cancelling", endpoint_id);

                            peer_task.cancel();
                        }
                    }

                    // Connect to peers that are in the devices list but not connected
                    for device in &devices {
                        let remote_id = device.endpoint_id;

                        // Don't attempt to connect to ourselves
                        if remote_id == endpoint.id() {
                            continue;
                        }

                        if !self.peer_tasks.contains_key(&remote_id) {
                            tracing::debug!("Endpoint {} is in the devices list but not connected, connecting", remote_id);

                            tokio::task::spawn({
                                let endpoint = endpoint.clone();
                                let connection_tx = connection_tx.clone();
                                async move {
                                    let connection = match endpoint.connect(remote_id, ALPN).await {
                                        Ok(connection) => connection,
                                        Err(error) => {
                                            tracing::error!("Failed to connect to peer {}: {error}", remote_id);
                                            return;
                                        }
                                    };

                                    tracing::debug!("Opened connection to endpoint {}", remote_id);

                                    let _ = connection_tx.send((PeerSide::Outgoing, connection));
                                }
                            });
                        }
                    }
                }

                // Spawn peer tasks for new connections
                Some((side, connection)) = connection_rx.recv() => {
                    let connection_id = ConnectionId {
                        id: next_connection_id,
                        endpoint_id: connection.remote_id(),
                    };
                    next_connection_id += 1;

                    if self.peer_tasks.contains_key(&connection_id.endpoint_id) {
                        tracing::debug!("Already connected to endpoint {}, cancelling existing connection", connection_id.endpoint_id);
                        self.peer_tasks.get(&connection_id.endpoint_id).unwrap().cancel();
                    }

                    let peer = PeerTask::spawn(side, cancellation_token.child_token(), library_id.clone(), database.clone(),schema.clone(), resources.clone(), sync_manager.clone(), peer_exited_tx.clone(), connection_id, connection);
                    self.peer_tasks.insert(peer.endpoint_id(), peer);
                }

                Some(peers_message) = peers_message_rx.recv() => {
                    match peers_message {
                        PeersMessage::DownloadAudioResource { endpoint_id, audio_resource, parent, relation, relation_direction, result_tx } => {
                            match self.peer_tasks.get(&endpoint_id) {
                                Some(peer_task) => {
                                    let _ = peer_task.message_tx.send(PeerMessage::DownloadAudioResource { audio_resource, parent, relation, relation_direction, result_tx });
                                }
                                None => {
                                    let _ = result_tx.send(Err(anyhow::anyhow!("No connected peer for endpoint {endpoint_id}")));
                                }
                            }
                        }
                        PeersMessage::ReconnectAllForConvert { result_tx } => {
                            for (remote_id, peer_task) in &self.peer_tasks {
                                tracing::debug!("Disconnecting from {remote_id} for library conversion");
                                peer_task.cancel();
                            }

                            // TODO: wait for shutdown properly?
                            tokio::time::sleep(Duration::from_secs(3)).await;

                            // TODO: un-copy-paste this from devices_rx.changed()
                            let devices = devices_rx.borrow().clone();
                            for device in &devices {
                                let remote_id = device.endpoint_id;

                                // Don't attempt to connect to ourselves
                                if remote_id == endpoint.id() {
                                    continue;
                                }

                                tracing::debug!("Reconnecting to {remote_id} for library conversion");

                                tokio::task::spawn({
                                    let endpoint = endpoint.clone();
                                    let connection_tx = connection_tx.clone();
                                    async move {
                                        let connection = match endpoint.connect(remote_id, ALPN).await {
                                            Ok(connection) => connection,
                                            Err(error) => {
                                                tracing::error!("Failed to connect to peer {}: {error}", remote_id);
                                                return;
                                            }
                                        };

                                        tracing::debug!("Opened connection to endpoint {}", remote_id);

                                        let _ = connection_tx.send((PeerSide::Outgoing, connection));
                                    }
                                });
                            }

                            let _ = result_tx.send(Ok(()));
                        }
                    }
                }

                // Remove exited peer tasks
                Some(connection_id) = peer_exited_rx.recv() => {
                    if self.peer_tasks.get(&connection_id.endpoint_id).is_some_and(|peer_task| peer_task.connection_id == connection_id) {
                        tracing::debug!("Received peer exited for {:?}, removing from peer tasks", connection_id);
                        self.peer_tasks.remove(&connection_id.endpoint_id);
                    } else if self.peer_tasks.contains_key(&connection_id.endpoint_id) {
                        tracing::warn!("Received peer exited for {:?} but connection ID does not match, ignoring", connection_id);
                    } else {
                        tracing::warn!("Received peer exited for {:?} but no matching peer task found", connection_id);
                    }
                }

                _ = cancellation_token.cancelled() => {
                    tracing::debug!("Peers task cancelled");

                    let endpoint = endpoint.clone();
                    tokio::spawn(async move {
                        endpoint.close().await;
                    });
                }

                _ = endpoint.closed() => {
                    tracing::debug!("Endpoint closed");
                    break;
                }
            }
        }

        Ok(())
    }
}

/// Handle for a peer task
#[derive(Debug)]
struct PeerTask {
    cancellation_token: CancellationToken,
    connection_id: ConnectionId,
    message_tx: mpsc::UnboundedSender<PeerMessage>,
}

impl PeerTask {
    pub fn spawn(
        side: PeerSide,
        cancellation_token: CancellationToken,
        library_id: Arc<dyn PeersLibraryIdPort>,
        database: Arc<dyn PeersDatabasePort>,
        schema: Arc<dyn PeersSchemaPort>,
        resources: Arc<dyn PeersResourcesPort>,
        sync_manager: SyncManager,
        peer_exited_tx: mpsc::UnboundedSender<ConnectionId>,
        connection_id: ConnectionId,
        connection: Connection,
    ) -> Self {
        let (message_tx, message_rx) = mpsc::unbounded_channel();

        tokio::spawn({
            let cancellation_token = cancellation_token.clone();
            async move {
                let mut peer = Peer {};

                let connection: Arc<dyn PeerConnection> = IrohPeerConnection::new(connection);

                let result = peer
                    .run(
                        side,
                        cancellation_token,
                        library_id,
                        database,
                        schema,
                        resources,
                        sync_manager,
                        message_rx,
                        connection_id,
                        connection,
                    )
                    .await;

                if let Err(error) = result {
                    tracing::error!("Peer task errored: {error}");
                } else {
                    tracing::debug!("Peer task finished");
                }

                let _ = peer_exited_tx.send(connection_id);
            }
        });

        Self {
            cancellation_token,
            connection_id,
            message_tx,
        }
    }

    pub fn endpoint_id(&self) -> EndpointId {
        self.connection_id.endpoint_id
    }

    pub fn cancel(&self) {
        self.cancellation_token.cancel();
    }
}

/// Mutable state for a peer task
struct Peer {}

impl Peer {
    async fn run(
        &mut self,
        side: PeerSide,
        cancellation_token: CancellationToken,
        library_id: Arc<dyn PeersLibraryIdPort>,
        database: Arc<dyn PeersDatabasePort>,
        schema: Arc<dyn PeersSchemaPort>,
        resources: Arc<dyn PeersResourcesPort>,
        sync_manager: SyncManager,
        mut message_rx: mpsc::UnboundedReceiver<PeerMessage>,
        connection_id: ConnectionId,
        connection: Arc<dyn PeerConnection>,
    ) -> Result<(), anyhow::Error> {
        tracing::debug!("Peer starting");

        // Start handshake if we're the outgoing side
        let mut handshake_result = None;
        if side == PeerSide::Outgoing {
            let client = PeerHandshakeClientTask::spawn(
                library_id.clone(),
                schema.clone(),
                connection.clone(),
                connection_id.endpoint_id,
            );
            handshake_result = Some(client.result().boxed());
        }

        let mut queued_streams = Vec::new();

        // Loop until handshake finishes
        loop {
            tokio::select! {
                _ = cancellation_token.cancelled() => {
                    tracing::debug!("Peer task cancelled");
                    connection.close(1, b"close");
                }

                _ = connection.closed() => {
                    tracing::debug!("Connection closed");
                    break;
                }

                result = async { handshake_result.as_mut().unwrap().await }, if handshake_result.is_some() => {
                    handshake_result = None;
                    if result.is_ok_and(|result| result) {
                        tracing::debug!("Handshake succeeded, will connect");
                        break;
                    } else {
                        tracing::debug!("Handshake failed, will not connect")
                    }
                }

                Some(message) = message_rx.recv() => {
                    match message {
                        PeerMessage::DownloadAudioResource { result_tx, .. } => {
                            let _ = result_tx.send(Err(anyhow::anyhow!("Handshake not finished")));
                        }
                    }
                }

                result = connection.accept_bi() => {
                    match result {
                        Ok((tx, mut rx)) => {
                            let Some(stream_header_result) = rx.next().await else {
                                tracing::error!("Stream closed before stream header was read");
                                continue;
                            };
                            let stream_header_bytes = stream_header_result.context("Error reading stream header")?;
                            let stream_header = StreamHeader::decode(&stream_header_bytes).context("Error decoding stream header")?;

                            match stream_header {
                                StreamHeader::Handshake => {
                                    let tx = MessageSink::<HandshakeServerMessage>::new(tx);
                                    let rx = MessageStream::<HandshakeClientMessage>::new(rx);
                                    let server = PeerHandshakeServerTask::spawn(
                                        library_id.clone(),
                                        schema.clone(),
                                        tx,
                                        rx,
                                        connection_id.endpoint_id,
                                    );
                                    handshake_result = Some(server.result().boxed());
                                }
                                _ => {
                                    // TODO: maybe there is a better way to do this. i think the problem is that the client finishes its handshake
                                    // before the server exits the handshake loop, so the client opens the initial sync streams but the server
                                    // hasn't received the handshake result yet so the connections get accepted here instead of in the main loop.
                                    tracing::debug!("Queueing invalid stream during handshake: {stream_header:?}");
                                    queued_streams.push((stream_header, tx, rx));
                                }
                            }
                        }
                        Err(e) => {
                            tracing::error!("Error accepting stream: {e:?}");
                        }
                    }
                }
            }
        }

        // Subscribe to incremental changes immediately after connecting. Incremental sync only
        // starts after the full sync finishes, but the full sync snapshots the graph when it
        // starts, so we need to subscribe to incremental changes before that to not miss changes
        // that happen during the sync.
        let incremental_changes = Arc::new(SyncMutex::new(Some(database.subscribe_local())));

        // Start syncing if we're the outgoing side
        if side == PeerSide::Outgoing {
            let incremental_changes = incremental_changes
                .lock()
                .unwrap()
                .take()
                .ok_or_else(|| anyhow::anyhow!("Incremental subscription already consumed"))?;
            PeerSyncClientTask::spawn(
                database.clone(),
                sync_manager.clone(),
                connection.clone(),
                incremental_changes,
            );
            PeerSchemaClientTask::spawn(schema.clone(), connection.clone());
        }

        // Handle queued streams
        for (stream_header, tx, rx) in queued_streams {
            tokio::spawn({
                let database = database.clone();
                let schema = schema.clone();
                let resources = resources.clone();
                let sync_manager = sync_manager.clone();
                let connection = connection.clone();
                let incremental_changes = incremental_changes.clone();
                async move {
                    if let Err(error) = Self::handle_stream_with_header(
                        database,
                        schema,
                        resources,
                        sync_manager,
                        connection,
                        incremental_changes,
                        stream_header,
                        tx,
                        rx,
                    ) {
                        tracing::error!("Failed to handle stream: {error}");
                    }
                }
            });
        }

        loop {
            tokio::select! {
                _ = cancellation_token.cancelled() => {
                    tracing::debug!("Peer task cancelled");
                    connection.close(1, b"close");
                }

                _ = connection.closed() => {
                    tracing::debug!("Connection closed");
                    break;
                }

                Some(message) = message_rx.recv() => {
                    match message {
                        PeerMessage::DownloadAudioResource { audio_resource, parent, relation, relation_direction, result_tx } => {
                            PeerResourceClientTask::spawn(
                                database.clone(),
                                resources.clone(),
                                connection.clone(),
                                audio_resource,
                                parent,
                                relation,
                                relation_direction,
                                result_tx,
                            );
                        }
                    }
                }

                // TODO: move to another task, so it doesn't block the Peer loop
                // the task will probably need have clones of everything to hand out
                result = connection.accept_bi() => {
                    match result {
                        Ok((tx, rx)) => {
                            tokio::spawn({
                                let database = database.clone();
                                let schema = schema.clone();
                                let resources = resources.clone();
                                let sync_manager = sync_manager.clone();
                                let connection = connection.clone();
                                let incremental_changes = incremental_changes.clone();
                                async move {
                                    if let Err(error) = Self::handle_stream(database, schema, resources, sync_manager, connection, incremental_changes, tx, rx).await {
                                        tracing::error!("Failed to handle stream: {error}");
                                    }
                                }
                            });
                        }
                        Err(e) => {
                            tracing::error!("Error accepting stream: {e:?}");
                        }
                    }
                }
            }
        }

        Ok(())
    }

    async fn handle_stream(
        database: Arc<dyn PeersDatabasePort>,
        schema: Arc<dyn PeersSchemaPort>,
        resources: Arc<dyn PeersResourcesPort>,
        sync_manager: SyncManager,
        connection: Arc<dyn PeerConnection>,
        incremental_changes: Arc<SyncMutex<Option<mpsc::UnboundedReceiver<StoreChange>>>>,
        tx: FramedSendStream,
        mut rx: FramedRecvStream,
    ) -> Result<(), anyhow::Error> {
        let Some(stream_header_result) = rx.next().await else {
            anyhow::bail!("Stream closed before stream header was read");
        };
        let stream_header_bytes = stream_header_result.context("Error reading stream header")?;
        let stream_header =
            StreamHeader::decode(&stream_header_bytes).context("Error decoding stream header")?;

        Self::handle_stream_with_header(
            database,
            schema,
            resources,
            sync_manager,
            connection,
            incremental_changes,
            stream_header,
            tx,
            rx,
        )
    }

    fn handle_stream_with_header(
        database: Arc<dyn PeersDatabasePort>,
        schema: Arc<dyn PeersSchemaPort>,
        resources: Arc<dyn PeersResourcesPort>,
        sync_manager: SyncManager,
        connection: Arc<dyn PeerConnection>,
        incremental_changes: Arc<SyncMutex<Option<mpsc::UnboundedReceiver<StoreChange>>>>,
        stream_header: StreamHeader,
        tx: FramedSendStream,
        rx: FramedRecvStream,
    ) -> Result<(), anyhow::Error> {
        match stream_header {
            StreamHeader::Handshake => {
                tracing::error!("Received invalid stream after handshake: {stream_header:?}");
            }
            StreamHeader::Sync => {
                let tx = MessageSink::<SyncServerMessage>::new(tx);
                PeerSyncServerTask::spawn(database.clone(), sync_manager.clone(), tx);
            }
            StreamHeader::Difference => {
                let tx = MessageSink::<DifferenceServerMessage>::new(tx);
                let rx = MessageStream::<DifferenceClientMessage>::new(rx);
                let incremental_changes = incremental_changes.lock().unwrap().take().ok_or_else(|| {
                    anyhow::anyhow!("Incremental subscription already consumed but accepted a second Difference stream")
                })?;
                PeerDifferenceServerTask::spawn(
                    database.clone(),
                    connection.clone(),
                    tx,
                    rx,
                    incremental_changes,
                );
            }
            StreamHeader::SchemaSync => {
                let tx = MessageSink::<SchemaSyncServerMessage>::new(tx);
                let rx = MessageStream::<SchemaSyncClientMessage>::new(rx);
                PeerSchemaServerTask::spawn(schema.clone(), tx, rx);
            }
            StreamHeader::Incremental => {
                let rx = MessageStream::<IncrementalMessage>::new(rx);
                PeerIncrementalServerTask::spawn(database.clone(), rx);
            }
            StreamHeader::Resource => {
                let tx = MessageSink::<ResourceServerMessage>::new(tx);
                let rx = MessageStream::<ResourceClientMessage>::new(rx);
                PeerResourceServerTask::spawn(resources.clone(), tx, rx);
            }
        }

        Ok(())
    }
}

pub trait PeersDatabasePort: Send + Sync {
    /// Subscribes to local changes.
    fn subscribe_local(&self) -> mpsc::UnboundedReceiver<StoreChange>;

    fn get_entities(&self) -> Result<HashMap<EntityId, EntityData>, anyhow::Error>;

    fn get_entities_by_id(
        &self,
        entities: HashSet<EntityId>,
    ) -> Result<HashMap<EntityId, EntityData>, anyhow::Error>;

    fn upsert_entities(&self, entities: HashMap<EntityId, EntityData>)
    -> Result<(), anyhow::Error>;

    /// Applies an entity metadata change received from a peer.
    fn apply_remote_entity_metadata(
        &self,
        entity: EntityId,
        value: EntityMetadataValue,
    ) -> Result<(), anyhow::Error>;

    /// Applies an entity attribute change received from a peer.
    fn apply_remote_entity_attribute(
        &self,
        entity: EntityId,
        attribute: AttributeKind,
        value: EntityAttributeValue,
    ) -> Result<(), anyhow::Error>;

    fn get_relations(&self) -> Result<HashMap<RelationId, RelationData>, anyhow::Error>;

    fn get_relations_by_id(
        &self,
        relations: HashSet<RelationId>,
    ) -> Result<HashMap<RelationId, RelationData>, anyhow::Error>;

    fn upsert_relations(
        &self,
        relations: HashMap<RelationId, RelationData>,
    ) -> Result<(), anyhow::Error>;

    /// Applies a relation metadata change received from a peer.
    fn apply_remote_relation_metadata(
        &self,
        relation: RelationId,
        value: RelationMetadataValue,
    ) -> Result<(), anyhow::Error>;

    /// Applies a relation attribute change received from a peer.
    fn apply_remote_relation_attribute(
        &self,
        relation: RelationId,
        attribute: AttributeKind,
        value: RelationAttributeValue,
    ) -> Result<(), anyhow::Error>;
}

pub struct PeersDatabaseAdapter {
    database: Database,
}

impl PeersDatabaseAdapter {
    pub fn new(database: Database) -> Arc<Self> {
        Arc::new(Self { database })
    }
}

impl PeersDatabasePort for PeersDatabaseAdapter {
    fn subscribe_local(&self) -> mpsc::UnboundedReceiver<StoreChange> {
        self.database.subscribe_local()
    }

    fn get_entities(&self) -> Result<HashMap<EntityId, EntityData>, anyhow::Error> {
        self.database.get_entities()
    }

    fn get_entities_by_id(
        &self,
        entities: HashSet<EntityId>,
    ) -> Result<HashMap<EntityId, EntityData>, anyhow::Error> {
        // TODO: optimize this
        let mut all_entities = self.get_entities()?;
        Ok(entities
            .into_iter()
            .filter_map(|entity| all_entities.remove(&entity).map(|data| (entity, data)))
            .collect())
    }

    fn upsert_entities(
        &self,
        entities: HashMap<EntityId, EntityData>,
    ) -> Result<(), anyhow::Error> {
        // TODO: batch this somewhere (maybe a level above this; inside peer, outside database)
        for (entity, data) in entities {
            self.database.apply_remote_entity(entity, data)?;
        }
        Ok(())
    }

    fn apply_remote_entity_metadata(
        &self,
        entity: EntityId,
        value: EntityMetadataValue,
    ) -> Result<(), anyhow::Error> {
        self.database.apply_remote_entity_metadata(entity, value)
    }

    fn apply_remote_entity_attribute(
        &self,
        entity: EntityId,
        attribute: AttributeKind,
        value: EntityAttributeValue,
    ) -> Result<(), anyhow::Error> {
        self.database
            .apply_remote_entity_attribute(entity, attribute, value)
    }

    fn get_relations(&self) -> Result<HashMap<RelationId, RelationData>, anyhow::Error> {
        self.database.get_relations()
    }

    fn get_relations_by_id(
        &self,
        relations: HashSet<RelationId>,
    ) -> Result<HashMap<RelationId, RelationData>, anyhow::Error> {
        // TODO: optimize this
        let mut all_relations = self.get_relations()?;
        Ok(relations
            .into_iter()
            .filter_map(|relation| all_relations.remove(&relation).map(|data| (relation, data)))
            .collect())
    }

    fn upsert_relations(
        &self,
        relations: HashMap<RelationId, RelationData>,
    ) -> Result<(), anyhow::Error> {
        // TODO: batch this somewhere (maybe a level above this; inside peer, outside database)
        for (relation, data) in relations {
            self.database.apply_remote_relation(relation, data)?;
        }
        Ok(())
    }

    fn apply_remote_relation_metadata(
        &self,
        relation: RelationId,
        value: RelationMetadataValue,
    ) -> Result<(), anyhow::Error> {
        self.database
            .apply_remote_relation_metadata(relation, value)
    }

    fn apply_remote_relation_attribute(
        &self,
        relation: RelationId,
        attribute: AttributeKind,
        value: RelationAttributeValue,
    ) -> Result<(), anyhow::Error> {
        self.database
            .apply_remote_relation_attribute(relation, attribute, value)
    }
}

#[async_trait]
pub trait PeersSchemaPort: Send + Sync {
    fn watch_schema(&self) -> watch::Receiver<Option<Schema>>;

    async fn fork_doc(&self) -> Result<AutoCommit, anyhow::Error>;

    async fn merge_doc(&self, doc: AutoCommit) -> Result<(), anyhow::Error>;
}

pub struct PeersSchemaAdapter {
    schema: SchemaStoreTask,
}

impl PeersSchemaAdapter {
    pub fn new(schema: SchemaStoreTask) -> Arc<Self> {
        Arc::new(Self { schema })
    }
}

#[async_trait]
impl PeersSchemaPort for PeersSchemaAdapter {
    fn watch_schema(&self) -> watch::Receiver<Option<Schema>> {
        self.schema.watch_schema()
    }

    async fn fork_doc(&self) -> Result<AutoCommit, anyhow::Error> {
        self.schema.fork_doc_for_sync().await
    }

    async fn merge_doc(&self, doc: AutoCommit) -> Result<(), anyhow::Error> {
        self.schema.merge_doc_for_sync(doc).await
    }
}

#[async_trait]
pub trait PeersLibraryIdPort: Send + Sync {
    async fn library_id(&self) -> Uuid;

    async fn notify_new_library(
        &self,
        endpoint_id: EndpointId,
        library_id: Uuid,
        schema: Schema,
        doc_bytes: Vec<u8>,
    );
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PeerSide {
    Incoming,
    Outgoing,
}

/// Connection ID used to distinguish between multiple connections to the same endpoint ID.
///
/// Also carries the endpoint ID for convenience.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct ConnectionId {
    id: u32,
    endpoint_id: EndpointId,
}

const ALPN: &[u8] = b"stellar-sync/1";
