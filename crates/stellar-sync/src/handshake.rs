use anyhow::Context;
use automerge::{AutoCommit, ROOT};
use automorph::Automorph;
use futures::{SinkExt, StreamExt, channel::oneshot};
use iroh::EndpointId;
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
pub struct PeerHandshakeClientTask {
    result_rx: oneshot::Receiver<bool>,
}

impl PeerHandshakeClientTask {
    pub fn spawn(
        library_id: Arc<dyn PeersLibraryIdPort>,
        schema: Arc<dyn PeersSchemaPort>,
        connection: Arc<dyn PeerConnection>,
        server_endpoint_id: EndpointId,
    ) -> Self {
        let (result_tx, result_rx) = oneshot::channel();

        tokio::spawn({
            async move {
                tracing::debug!("Peer handshake client task starting");

                let result = Self::run(library_id, schema, connection, server_endpoint_id).await;

                match result {
                    Ok(result) => {
                        tracing::debug!("Peer handshake client task finished, result={result}");
                        let _ = result_tx.send(result);
                    }
                    Err(error) => {
                        tracing::error!("Peer handshake client task errored: {error}");
                    }
                }
            }
        });

        Self { result_rx }
    }

    /// Waits for the handshake to finish and returns whether the handshake succeeded (the library IDs are the same).
    pub async fn result(self) -> Result<bool, anyhow::Error> {
        self.result_rx
            .await
            .context("Peer handshake client task did not receive result")
    }

    /// Returns whether the handshake succeeded (the library IDs are the same)
    async fn run(
        library_id: Arc<dyn PeersLibraryIdPort>,
        schema: Arc<dyn PeersSchemaPort>,
        connection: Arc<dyn PeerConnection>,
        server_endpoint_id: EndpointId,
    ) -> Result<bool, anyhow::Error> {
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

        let client_schema = if server_library_id != client_library_id {
            let Some(server_schema_bytes) = server_schema else {
                anyhow::bail!("Expected server to send schema");
            };

            // Decode schema
            let doc = AutoCommit::load(&server_schema_bytes)
                .context("Failed to load schema from bytes")?;
            let server_schema =
                Schema::load(&doc, &ROOT, "schema").context("Failed to load schema from doc")?;

            // Notify core
            library_id
                .notify_new_library(
                    server_endpoint_id,
                    server_library_id,
                    server_schema,
                    server_schema_bytes,
                )
                .await;

            // Also send the client's schema if the library IDs are not the same
            let mut doc = schema.fork_doc().await.context("Failed to fork doc")?;
            Some(doc.save())
        } else {
            None
        };
        let success = client_schema.is_none();

        tx.send(HandshakeClientMessage::Followup {
            schema: client_schema,
        })
        .await?;

        Ok(success)
    }
}

/// Handle for a peer handshake server task
pub struct PeerHandshakeServerTask {
    result_rx: oneshot::Receiver<bool>,
}

impl PeerHandshakeServerTask {
    pub fn spawn(
        library_id: Arc<dyn PeersLibraryIdPort>,
        schema: Arc<dyn PeersSchemaPort>,
        tx: MessageSink<HandshakeServerMessage>,
        rx: MessageStream<HandshakeClientMessage>,
        client_endpoint_id: EndpointId,
    ) -> Self {
        let (result_tx, result_rx) = oneshot::channel();

        tokio::spawn({
            async move {
                tracing::debug!("Peer handshake server task starting");

                let result = Self::run(library_id, schema, tx, rx, client_endpoint_id).await;

                match result {
                    Ok(result) => {
                        tracing::debug!("Peer handshake server task finished, result={result}");
                        let _ = result_tx.send(result);
                    }
                    Err(error) => {
                        tracing::error!("Peer handshake server task errored: {error}");
                    }
                }
            }
        });

        Self { result_rx }
    }

    /// Waits for the handshake to finish and returns whether the handshake succeeded (the library IDs are the same).
    pub async fn result(self) -> Result<bool, anyhow::Error> {
        self.result_rx
            .await
            .context("Peer handshake server task did not receive result")
    }

    /// Returns whether the handshake succeeded (the library IDs are the same)
    async fn run(
        library_id: Arc<dyn PeersLibraryIdPort>,
        schema: Arc<dyn PeersSchemaPort>,
        mut tx: MessageSink<HandshakeServerMessage>,
        mut rx: MessageStream<HandshakeClientMessage>,
        client_endpoint_id: EndpointId,
    ) -> Result<bool, anyhow::Error> {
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

        if client_library_id != server_library_id {
            let Some(client_schema_bytes) = client_schema else {
                anyhow::bail!("Expected client to send schema");
            };

            // Decode schema
            let doc = AutoCommit::load(&client_schema_bytes)
                .context("Failed to load schema from bytes")?;
            let client_schema =
                Schema::load(&doc, &ROOT, "schema").context("Failed to load schema from doc")?;

            // Notify core
            library_id
                .notify_new_library(
                    client_endpoint_id,
                    client_library_id,
                    client_schema,
                    client_schema_bytes,
                )
                .await;

            Ok(false)
        } else {
            Ok(true)
        }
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
