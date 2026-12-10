use crate::{
    atomic_float::AtomicF64,
    backend::{Backend, BackendEvent, CpalBackendTask},
    ports::{PlayerPeersPort, PlayerResourcesPort, RelatedAudioResource},
    queue::{Queue, QueueEntryRequest, QueueItemRequest},
};
use anyhow::Context;
use std::{
    path::PathBuf,
    sync::{Arc, atomic::Ordering},
};
use stellar_graph::entity::{AuthorId, EntityId, RelationDirection, RelationKind};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use tracing::{debug, error};

/// Foreign trait for receiving player events.
#[uniffi::export(with_foreign)]
pub trait PlayerEventHandler: Send + Sync {
    fn on_state_change(&self, state: PlayerState);
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct PlayerState {
    current: Option<EntityId>,
    // duration: ,
    // queue: ,
}

/// Handle to the player task.
pub struct PlayerTask {
    cancellation_token: CancellationToken,
    message_tx: mpsc::UnboundedSender<PlayerMessage>,
    progress_seconds: Arc<AtomicF64>,
}

/// Messages to the player task.
#[derive(Debug)]
enum PlayerMessage {
    Play { entity: EntityId },
    QueueFront { entity: EntityId },
    QueueBack { entity: EntityId },
    SkipNext,
    SkipPrevious,
    Pause,
    Unpause,
}

impl PlayerTask {
    pub fn spawn(
        cancellation_token: CancellationToken,
        resources_port: Arc<dyn PlayerResourcesPort>,
        peers_port: Arc<dyn PlayerPeersPort>,
        event_handler: Arc<dyn PlayerEventHandler>,
    ) -> Result<Self, anyhow::Error> {
        let (event_tx, event_rx) = mpsc::unbounded_channel();

        let progress_seconds = Arc::new(AtomicF64::new(0.0));

        let backend = CpalBackendTask::spawn(
            cancellation_token.child_token(),
            event_tx,
            progress_seconds.clone(),
        )
        .context("Failed to start playback backend")?;

        Ok(Self::spawn_with_backend(
            cancellation_token,
            Arc::new(backend),
            event_rx,
            resources_port,
            peers_port,
            event_handler,
            progress_seconds,
        ))
    }

    fn spawn_with_backend(
        cancellation_token: CancellationToken,
        backend: Arc<dyn Backend>,
        backend_event_rx: mpsc::UnboundedReceiver<BackendEvent>,
        resources_port: Arc<dyn PlayerResourcesPort>,
        peers_port: Arc<dyn PlayerPeersPort>,
        event_handler: Arc<dyn PlayerEventHandler>,
        progress_seconds: Arc<AtomicF64>,
    ) -> Self {
        let (message_tx, message_rx) = mpsc::unbounded_channel();

        tokio::spawn({
            let cancellation_token = cancellation_token.clone();
            async move {
                debug!("Player task starting");

                let mut player = Player {
                    backend,
                    resources_port,
                    peers_port,
                    event_handler,
                    message_rx,
                    backend_event_rx,
                    queue: Queue::new(),
                    backend_current_item: None,
                    backend_next_item: None,
                };

                player.run(cancellation_token).await;

                debug!("Player task finished");
            }
        });

        Self {
            cancellation_token,
            message_tx,
            progress_seconds,
        }
    }

    pub fn cancel(&self) {
        debug!("Cancelling player task");
        self.cancellation_token.cancel();
    }

    /// Plays the audio related to `entity`, replacing anything that is currently playing.
    pub fn play(&self, entity: EntityId) -> Result<(), anyhow::Error> {
        self.message_tx
            .send(PlayerMessage::Play { entity })
            .map_err(|_| anyhow::anyhow!("Failed to send, player task has been dropped"))?;

        Ok(())
    }

    /// Queues the audio related to `entity` at the front of the queue.
    pub fn queue_front(&self, entity: EntityId) -> Result<(), anyhow::Error> {
        self.message_tx
            .send(PlayerMessage::QueueFront { entity })
            .map_err(|_| anyhow::anyhow!("Failed to send, player task has been dropped"))?;

        Ok(())
    }

    /// Queues the audio related to `entity` at the back of the queue.
    pub fn queue_back(&self, entity: EntityId) -> Result<(), anyhow::Error> {
        self.message_tx
            .send(PlayerMessage::QueueBack { entity })
            .map_err(|_| anyhow::anyhow!("Failed to send, player task has been dropped"))?;

        Ok(())
    }

    pub fn skip_next(&self) -> Result<(), anyhow::Error> {
        self.message_tx
            .send(PlayerMessage::SkipNext)
            .map_err(|_| anyhow::anyhow!("Failed to send, player task has been dropped"))?;

        Ok(())
    }

    pub fn skip_previous(&self) -> Result<(), anyhow::Error> {
        self.message_tx
            .send(PlayerMessage::SkipPrevious)
            .map_err(|_| anyhow::anyhow!("Failed to send, player task has been dropped"))?;

        Ok(())
    }

    pub fn pause(&self) -> Result<(), anyhow::Error> {
        self.message_tx
            .send(PlayerMessage::Pause)
            .map_err(|_| anyhow::anyhow!("Failed to send, player task has been dropped"))?;

        Ok(())
    }

    pub fn unpause(&self) -> Result<(), anyhow::Error> {
        self.message_tx
            .send(PlayerMessage::Unpause)
            .map_err(|_| anyhow::anyhow!("Failed to send, player task has been dropped"))?;

        Ok(())
    }

    pub fn progress_seconds(&self) -> f64 {
        self.progress_seconds.load(Ordering::Relaxed)
    }
}

/// Owned state for the player task
struct Player {
    backend: Arc<dyn Backend>,
    resources_port: Arc<dyn PlayerResourcesPort>,
    peers_port: Arc<dyn PlayerPeersPort>,
    event_handler: Arc<dyn PlayerEventHandler>,
    message_rx: mpsc::UnboundedReceiver<PlayerMessage>,
    backend_event_rx: mpsc::UnboundedReceiver<BackendEvent>,

    queue: Queue,

    backend_current_item: Option<u32>,
    backend_next_item: Option<u32>,
}

impl Player {
    async fn run(&mut self, cancellation_token: CancellationToken) {
        loop {
            tokio::select! {
                Some(message) = self.message_rx.recv() => {
                    tokio::select! {
                        result = self.handle_message(message) => {
                            if let Err(error) = result {
                                error!(?error, "Failed to handle message");
                            }
                        }
                        _ = cancellation_token.cancelled() => {
                            debug!("Cancelled");
                            break;
                        }
                    }
                }

                Some(backend_event) = self.backend_event_rx.recv() => {
                    tokio::select! {
                        result = self.handle_backend_event(backend_event) => {
                            if let Err(error) = result {
                                error!(?error, "Failed to handle backend event");
                            }
                        }
                        _ = cancellation_token.cancelled() => {
                            debug!("Cancelled");
                            break;
                        }
                    }
                }

                _ = cancellation_token.cancelled() => {
                    debug!("Cancelled");
                    break;
                }
            }
        }
    }

    async fn handle_message(&mut self, message: PlayerMessage) -> Result<(), anyhow::Error> {
        tracing::debug!("Received PlayerMessage: {message:?}");

        match message {
            PlayerMessage::Play { entity } => {
                self.queue
                    .play(QueueEntryRequest::Item(QueueItemRequest { entity }))?;

                self.update_backend().await?;
                self.handle_state_change();

                Ok(())
            }
            PlayerMessage::QueueFront { entity } => {
                self.queue
                    .queue_front(QueueEntryRequest::Item(QueueItemRequest { entity }));

                self.update_backend().await?;
                self.handle_state_change();

                Ok(())
            }
            PlayerMessage::QueueBack { entity } => {
                self.queue
                    .queue_back(QueueEntryRequest::Item(QueueItemRequest { entity }));

                self.update_backend().await?;
                self.handle_state_change();

                Ok(())
            }
            PlayerMessage::SkipNext => {
                self.queue.skip_next();

                self.update_backend().await?;
                self.handle_state_change();

                Ok(())
            }
            PlayerMessage::SkipPrevious => {
                self.queue.skip_previous();

                self.update_backend().await?;
                self.handle_state_change();

                Ok(())
            }
            PlayerMessage::Pause => {
                self.backend.pause()?;

                self.handle_state_change();

                Ok(())
            }
            PlayerMessage::Unpause => {
                self.backend.unpause()?;

                self.handle_state_change();

                Ok(())
            }
        }
    }

    async fn handle_backend_event(&mut self, event: BackendEvent) -> Result<(), anyhow::Error> {
        tracing::debug!("Received BackendEvent: {event:?}");

        match event {
            BackendEvent::Finished => {
                // Advance the queue
                self.queue.skip_next();

                // The backend already started playing the next item automatically
                self.backend_current_item = self.backend_next_item;

                self.update_backend().await?;
                self.handle_state_change();

                Ok(())
            }
        }
    }

    // TODO: if we skip forward, we should reuse next_item instead of replacing both current and next with new streams
    async fn update_backend(&mut self) -> Result<(), anyhow::Error> {
        if let current_item = self.queue.current_item()
            && current_item.map(|item| item.id) != self.backend_current_item
            && let Some(current_item) = current_item
        {
            tracing::debug!("Backend current item does not match queue current item, updating");

            let path = self.resolve_entity_audio(current_item.entity).await?;

            self.backend.play(path)?;

            self.backend_current_item = Some(current_item.id);
        }

        if let next_item = self.queue.next_item()
            && next_item.map(|item| item.id) != self.backend_next_item
            && let Some(next_item) = next_item
        {
            tracing::debug!("Backend next item does not match queue next item, updating");

            let path = self.resolve_entity_audio(next_item.entity).await?;

            self.backend.play_next(path)?;

            self.backend_next_item = Some(next_item.id);
        }

        Ok(())
    }

    async fn resolve_entity_audio(&self, entity: EntityId) -> Result<PathBuf, anyhow::Error> {
        let related_audio_resources = self.resources_port.list_related_audio_resources(entity)?;

        let source = choose_audio_resource(
            self.resources_port.local_author_id(),
            &related_audio_resources,
        )
        .ok_or_else(|| anyhow::anyhow!("No audio available for {entity:?}"))?;

        let path = match source {
            ChooseAudioResourceOutput::Local { path } => path,

            // TODO: first check if device is connected and handshaked
            ChooseAudioResourceOutput::Remote {
                device,
                audio_resource,
                relation,
                direction,
            } => self
                .peers_port
                .download_audio_resource(device, audio_resource, entity, relation, direction)
                .await
                .with_context(|| format!("Failed to download audio for {entity:?}"))?,
        };

        Ok(path)
    }

    fn handle_state_change(&self) {
        self.event_handler.on_state_change(PlayerState {
            current: self.queue.current_item().map(|item| item.entity),
        });
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum ChooseAudioResourceOutput {
    Local {
        path: PathBuf,
    },
    Remote {
        device: AuthorId,
        audio_resource: EntityId,
        relation: RelationKind,
        direction: RelationDirection,
    },
}

/// Chooses where to play an entity from, given the audio resources related to it:
///
/// 1. Returns the first local file if one exists
/// 2. Returns the first remote file if one exists
///
/// Returns `None` if there are no audio resources.
pub fn choose_audio_resource(
    local_author_id: AuthorId,
    related_audio_resources: &[RelatedAudioResource],
) -> Option<ChooseAudioResourceOutput> {
    if let Some(local_audio_resource) = related_audio_resources
        .iter()
        .find(|related| related.audio_resource.location.device == local_author_id)
    {
        return Some(ChooseAudioResourceOutput::Local {
            path: local_audio_resource.audio_resource.location.path.clone(),
        });
    }

    related_audio_resources
        .first()
        .map(|remote_audio_resource| ChooseAudioResourceOutput::Remote {
            device: remote_audio_resource.audio_resource.location.device,
            audio_resource: remote_audio_resource.entity,
            relation: remote_audio_resource.relation,
            direction: remote_audio_resource.relation_direction,
        })
}

#[cfg(test)]
mod test {
    use super::{Backend, PlayerTask};
    use crate::{
        atomic_float::AtomicF64,
        player::{PlayerEventHandler, PlayerState},
        ports::{PlayerPeersPort, PlayerResourcesPort, RelatedAudioResource},
    };
    use async_trait::async_trait;
    use std::{
        collections::HashMap,
        path::PathBuf,
        sync::{Arc, Mutex},
        time::Duration,
    };
    use stellar_graph::entity::{
        AuthorId, EntityId, EntityKind, RelationDirection, RelationKind, Timestamp, Version,
    };
    use stellar_resources::audio::{AUDIO_RESOURCE_ENTITY, AudioResource, AudioResourceLocation};
    use tokio::sync::mpsc;
    use tokio_util::sync::CancellationToken;

    fn local_device() -> AuthorId {
        AuthorId::from_bytes([1u8; 32])
    }
    fn remote_device() -> AuthorId {
        AuthorId::from_bytes([2u8; 32])
    }

    struct FakeBackend {
        played_tx: mpsc::UnboundedSender<PathBuf>,
    }

    impl Backend for FakeBackend {
        fn play(&self, path: PathBuf) -> Result<(), anyhow::Error> {
            self.played_tx.send(path)?;
            Ok(())
        }

        fn play_next(&self, _path: PathBuf) -> Result<(), anyhow::Error> {
            unimplemented!()
        }

        fn pause(&self) -> Result<(), anyhow::Error> {
            unimplemented!()
        }

        fn unpause(&self) -> Result<(), anyhow::Error> {
            unimplemented!()
        }
    }

    struct FakeResources {
        related: HashMap<EntityId, Vec<RelatedAudioResource>>,
    }

    impl PlayerResourcesPort for FakeResources {
        fn local_author_id(&self) -> AuthorId {
            local_device()
        }

        fn list_related_audio_resources(
            &self,
            entity: EntityId,
        ) -> Result<Vec<RelatedAudioResource>, anyhow::Error> {
            Ok(self.related.get(&entity).cloned().unwrap_or_default())
        }
    }

    #[derive(Debug, PartialEq)]
    struct Download {
        device: AuthorId,
        audio_resource: EntityId,
        parent: EntityId,
        relation: RelationKind,
        relation_direction: RelationDirection,
    }

    struct FakePeers {
        downloaded_path: PathBuf,
        downloads: Mutex<Vec<Download>>,
    }

    #[async_trait]
    impl PlayerPeersPort for FakePeers {
        async fn download_audio_resource(
            &self,
            device: AuthorId,
            audio_resource: EntityId,
            parent: EntityId,
            relation: RelationKind,
            relation_direction: RelationDirection,
        ) -> Result<PathBuf, anyhow::Error> {
            self.downloads.lock().unwrap().push(Download {
                device,
                audio_resource,
                parent,
                relation,
                relation_direction,
            });
            Ok(self.downloaded_path.clone())
        }
    }

    struct TestPlayerEventHandler;

    impl PlayerEventHandler for TestPlayerEventHandler {
        fn on_state_change(&self, _state: PlayerState) {}
    }

    fn make_related_audio_resource(device: AuthorId, path: &str) -> RelatedAudioResource {
        let version = Version::new(Timestamp::new(0), device);

        RelatedAudioResource {
            entity: EntityId::random(AUDIO_RESOURCE_ENTITY),
            audio_resource: AudioResource {
                location: AudioResourceLocation {
                    device,
                    path: PathBuf::from(path),
                },
                size: 0,
                duration: 0.0,
                hash: None,
                codec: None,
                bitrate: None,
                sample_rate: None,
                bit_depth: None,
                channels: None,

                location_version: version,
                size_version: version,
                duration_version: version,
                hash_version: None,
                codec_version: None,
                bitrate_version: None,
                sample_rate_version: None,
                bit_depth_version: None,
                channels_version: None,
            },
            relation: RelationKind::random(),
            relation_direction: RelationDirection::Outgoing,
        }
    }

    struct Test {
        player: PlayerTask,
        peers: Arc<FakePeers>,
        played_rx: mpsc::UnboundedReceiver<PathBuf>,
    }

    fn spawn(related: HashMap<EntityId, Vec<RelatedAudioResource>>) -> Test {
        let (played_tx, played_rx) = mpsc::unbounded_channel();
        let peers = Arc::new(FakePeers {
            downloaded_path: PathBuf::from("/cache/downloaded.mp3"),
            downloads: Mutex::new(Vec::new()),
        });

        let (_, backend_event_rx) = mpsc::unbounded_channel();

        let player = PlayerTask::spawn_with_backend(
            CancellationToken::new(),
            Arc::new(FakeBackend { played_tx }),
            backend_event_rx,
            Arc::new(FakeResources { related }),
            peers.clone(),
            Arc::new(TestPlayerEventHandler),
            Arc::new(AtomicF64::new(0.0)),
        );

        Test {
            player,
            peers,
            played_rx,
        }
    }

    async fn wait_for_played(played_rx: &mut mpsc::UnboundedReceiver<PathBuf>) -> PathBuf {
        tokio::time::timeout(Duration::from_secs(10), played_rx.recv())
            .await
            .expect("Timed out waiting for playback")
            .expect("Backend dropped")
    }

    #[tokio::test]
    async fn plays_local_resource_without_downloading() {
        let entity = EntityId::random(EntityKind::random());
        let local = make_related_audio_resource(local_device(), "/music/local.mp3");
        let remote = make_related_audio_resource(remote_device(), "/music/remote.mp3");
        let mut test = spawn(HashMap::from([(entity, vec![remote, local])]));

        test.player.play(entity).unwrap();

        assert_eq!(
            wait_for_played(&mut test.played_rx).await,
            PathBuf::from("/music/local.mp3")
        );
        assert!(test.peers.downloads.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn downloads_remote_resource_then_plays() {
        let entity = EntityId::random(EntityKind::random());
        let remote = make_related_audio_resource(remote_device(), "/music/remote.mp3");
        let expected = Download {
            device: remote_device(),
            audio_resource: remote.entity,
            parent: entity,
            relation: remote.relation,
            relation_direction: remote.relation_direction,
        };
        let mut test = spawn(HashMap::from([(entity, vec![remote])]));

        test.player.play(entity).unwrap();

        assert_eq!(
            wait_for_played(&mut test.played_rx).await,
            PathBuf::from("/cache/downloaded.mp3")
        );
        assert_eq!(*test.peers.downloads.lock().unwrap(), vec![expected]);
    }

    #[tokio::test]
    async fn plays_after_missing() {
        let missing = EntityId::random(EntityKind::random());
        let entity = EntityId::random(EntityKind::random());
        let local = make_related_audio_resource(local_device(), "/music/local.mp3");
        let mut test = spawn(HashMap::from([(entity, vec![local])]));

        test.player.play(missing).unwrap();
        test.player.play(entity).unwrap();

        assert_eq!(
            wait_for_played(&mut test.played_rx).await,
            PathBuf::from("/music/local.mp3")
        );
    }
}
