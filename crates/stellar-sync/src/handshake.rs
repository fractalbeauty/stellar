use anyhow::Context;
use automerge::{AutoCommit, ROOT};
use automorph::Automorph;
use futures::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    connection::{Message, MessageSink, MessageStream, PeerConnection, open_message_stream},
    peers::{PeersLibraryIdPort, PeersSchemaPort},
    protocol::StreamHeader,
    schema::Schema,
};
use std::sync::Arc;

/// Handle for a peer handshake client task
pub struct PeerHandshakeClientTask {}

impl PeerHandshakeClientTask {
    pub fn spawn(
        library_id: Arc<dyn PeersLibraryIdPort>,
        schema: Arc<dyn PeersSchemaPort>,
        connection: Arc<dyn PeerConnection>,
    ) -> Self {
        tokio::spawn({
            async move {
                let result = Self::run(library_id, schema, connection).await;

                if let Err(error) = result {
                    tracing::error!("Peer handshake client task errored: {error}");
                } else {
                    tracing::debug!("Peer handshake client task finished");
                }
            }
        });

        Self {}
    }

    async fn run(
        library_id: Arc<dyn PeersLibraryIdPort>,
        schema: Arc<dyn PeersSchemaPort>,
        connection: Arc<dyn PeerConnection>,
    ) -> Result<(), anyhow::Error> {
        tracing::debug!("PeerHandshakeClient starting");

        let (mut tx, mut rx) =
            open_message_stream::<HandshakeClientMessage, HandshakeServerMessage>(
                connection.as_ref(),
                StreamHeader::Handshake,
            )
            .await?;

        let client_library_id = library_id.library_id().await;

        tx.send(HandshakeClientMessage::Handshake {
            library_id: client_library_id,
        })
        .await
        .context("Failed to send HandshakeClientMessage")?;

        let Some(server_message) = rx.next().await else {
            anyhow::bail!("HandshakeServerMessage stream closed");
        };
        let server_message = server_message.context("Failed to receive")?;

        let HandshakeServerMessage::Handshake {
            library_id: server_library_id,
            schema: server_schema,
        } = server_message;

        let client_schema = if server_library_id != client_library_id
            && let Some(server_schema) = server_schema
        {
            // Decode schema
            let doc = AutoCommit::load(&server_schema).context("Failed to load schema")?;
            let server_schema =
                Schema::load(&doc, &ROOT, "schema").context("Failed to load schema from doc")?;

            // Notify core
            library_id
                .notify_new_library(server_library_id, server_schema)
                .await;

            // Also send the client's schema if the library IDs are not the same
            let mut doc = schema.fork_doc().await.context("Failed to fork doc")?;
            Some(doc.save())
        } else {
            None
        };

        tx.send(HandshakeClientMessage::Followup {
            schema: client_schema,
        })
        .await?;

        tracing::debug!("PeerHandshakeClient finished");

        Ok(())
    }
}

/// Handle for a peer handshake server task
pub struct PeerHandshakeServerTask {}

impl PeerHandshakeServerTask {
    pub fn spawn(
        library_id: Arc<dyn PeersLibraryIdPort>,
        schema: Arc<dyn PeersSchemaPort>,
        tx: MessageSink<HandshakeServerMessage>,
        rx: MessageStream<HandshakeClientMessage>,
    ) -> Self {
        tokio::spawn({
            async move {
                let result = Self::run(library_id, schema, tx, rx).await;

                if let Err(error) = result {
                    tracing::error!("Peer handshake server task errored: {error}");
                } else {
                    tracing::debug!("Peer handshake server task finished");
                }
            }
        });

        Self {}
    }

    async fn run(
        library_id: Arc<dyn PeersLibraryIdPort>,
        schema: Arc<dyn PeersSchemaPort>,
        mut tx: MessageSink<HandshakeServerMessage>,
        mut rx: MessageStream<HandshakeClientMessage>,
    ) -> Result<(), anyhow::Error> {
        tracing::debug!("PeerHandshakeServer starting");

        let client_message = rx
            .next()
            .await
            .ok_or_else(|| anyhow::anyhow!("ResourceClientMessage stream closed"))??;
        let client_library_id = match client_message {
            HandshakeClientMessage::Handshake { library_id } => library_id,
            HandshakeClientMessage::Followup { .. } => anyhow::bail!("Unexpected message"),
        };

        let server_library_id = library_id.library_id().await;

        // Send the server's schema if the library IDs are not the same
        let server_schema = if client_library_id != server_library_id {
            let mut doc = schema.fork_doc().await.context("Failed to fork doc")?;
            Some(doc.save())
        } else {
            None
        };

        tx.send(HandshakeServerMessage::Handshake {
            library_id: server_library_id,
            schema: server_schema,
        })
        .await?;

        let client_followup_message = rx
            .next()
            .await
            .ok_or_else(|| anyhow::anyhow!("ResourceClientMessage stream closed"))??;
        let client_schema = match client_followup_message {
            HandshakeClientMessage::Handshake { .. } => anyhow::bail!("Unexpected message"),
            HandshakeClientMessage::Followup { schema } => schema,
        };

        if client_library_id != server_library_id
            && let Some(client_schema) = client_schema
        {
            // Decode schema
            let doc = AutoCommit::load(&client_schema).context("Failed to load schema")?;
            let server_schema =
                Schema::load(&doc, &ROOT, "schema").context("Failed to load schema from doc")?;

            // Notify core
            library_id
                .notify_new_library(client_library_id, server_schema)
                .await;
        }

        tracing::debug!("PeerHandshakeServer finished");

        Ok(())
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub enum HandshakeClientMessage {
    Handshake {
        library_id: Uuid,
    },
    Followup {
        /// Sent when the library IDs are not the same
        schema: Option<Vec<u8>>,
    },
}

impl Message for HandshakeClientMessage {}

#[derive(Debug, Serialize, Deserialize)]
pub enum HandshakeServerMessage {
    Handshake {
        library_id: Uuid,
        /// Sent when the library IDs are not the same
        schema: Option<Vec<u8>>,
    },
}

impl Message for HandshakeServerMessage {}
