//! WebSocket client implementation for OCPP Charge Points

use crate::{
    error::TransportResult,
    pending::PendingCallMap,
    server::{malformed_call_result, reply_to_undecodable_frame},
    websocket::client::connect,
    ConnectionState, MessageHandler, TransportConfig, TransportEvent,
};
use futures_util::{SinkExt, StreamExt};
use ocpp_messages::Message;
use ocpp_types::{recover_inbound_call_error, OcppError, OcppResult};
use tokio_tungstenite::tungstenite::Message as WsMessage;

use std::sync::Arc;
use tokio::sync::{mpsc, RwLock};
use tokio::task::JoinHandle;
use tracing::{debug, error, info, warn};
use uuid::Uuid;

/// WebSocket client for OCPP Charge Points
pub struct WebSocketClient {
    /// Connection ID
    connection_id: Uuid,
    /// Current connection state
    state: Arc<RwLock<ConnectionState>>,
    /// Configuration
    config: TransportConfig,
    /// Message handler
    message_handler: Arc<dyn MessageHandler>,
    /// Message sender channel
    message_tx: Arc<RwLock<Option<mpsc::UnboundedSender<Message>>>>,
    /// In-flight CALL correlation map
    pending_calls: Arc<PendingCallMap>,
    /// Task handles
    task_handles: Arc<RwLock<Vec<JoinHandle<()>>>>,
}

impl WebSocketClient {
    /// Create a new WebSocket client
    pub async fn new(
        url: String,
        config: TransportConfig,
        message_handler: Arc<dyn MessageHandler>,
    ) -> TransportResult<Self> {
        info!("Creating WebSocket client for URL: {}", url);

        let connection_id = Uuid::new_v4();
        let state = Arc::new(RwLock::new(ConnectionState::Connecting));
        let message_tx = Arc::new(RwLock::new(None));
        let pending_calls = Arc::new(PendingCallMap::new());
        let task_handles = Arc::new(RwLock::new(Vec::new()));

        let client = Self {
            connection_id,
            state: state.clone(),
            config: config.clone(),
            message_handler: message_handler.clone(),
            message_tx: message_tx.clone(),
            pending_calls: pending_calls.clone(),
            task_handles: task_handles.clone(),
        };

        // Connect to WebSocket server
        client.connect_internal(url).await?;

        Ok(client)
    }

    /// Internal connection method
    async fn connect_internal(&self, url: String) -> TransportResult<()> {
        info!("Connecting to WebSocket server: {}", url);

        // Update state to connecting
        *self.state.write().await = ConnectionState::Connecting;

        // Connect to the WebSocket server
        let ws_connection = connect(&url, &self.config.sub_protocols, &self.config).await?;

        // Update state to connected
        *self.state.write().await = ConnectionState::Connected;

        // Create message channel
        let (tx, mut rx) = mpsc::unbounded_channel::<Message>();
        *self.message_tx.write().await = Some(tx);

        // Send connection event
        let ocpp_version = ws_connection
            .connection_info()
            .sub_protocol
            .as_deref()
            .and_then(ocpp_types::OcppVersion::from_subprotocol);
        let event = TransportEvent::Connected {
            connection_id: self.connection_id,
            remote_addr: url.clone(),
            charge_point_id: None,
            ocpp_version,
        };
        self.message_handler.handle_event(event).await;

        // Split the WebSocket into independent sink and stream halves.
        // This is the key architectural fix: the old design shared a single
        // Mutex<WebSocketConnection> between a send task and a recv task.
        // Holding the mutex across `receive_message().await` blocked the send
        // task, causing all post-boot-sequence outgoing CALLs to time out.
        // With a split design, a single task uses `tokio::select!` to
        // interleave sends and receives without any shared mutex.
        let (mut ws_sink, mut ws_stream) = ws_connection.into_inner().split();

        let message_handler = self.message_handler.clone();
        let connection_id = self.connection_id;
        let state = self.state.clone();
        let pending_calls = self.pending_calls.clone();

        // Single combined task: interleaves outbound sends (from the mpsc
        // channel) and inbound receives (from the WebSocket stream) via
        // `tokio::select!`.  No shared mutex is needed because only this task
        // touches the sink or the stream.
        let combined_task = tokio::spawn(async move {
            'run: loop {
                tokio::select! {
                    // ── Outbound branch ──────────────────────────────────
                    msg = rx.recv() => {
                        match msg {
                            Some(message) => {
                                match serde_json::to_string(&message) {
                                    Ok(json) => {
                                        if let Err(e) = ws_sink.send(WsMessage::Text(json.into())).await {
                                            error!("Failed to send WS frame: {}", e);
                                            break 'run;
                                        }
                                    }
                                    Err(e) => error!("Failed to serialize OCPP message: {}", e),
                                }
                            }
                            None => break 'run, // channel closed → disconnect
                        }
                    }
                    // ── Inbound branch ───────────────────────────────────
                    frame = ws_stream.next() => {
                        match frame {
                            Some(Ok(WsMessage::Text(text))) => {
                                match serde_json::from_str::<Message>(&text) {
                                    Ok(message) => {
                                        match &message {
                                            Message::CallResult(r) => {
                                                if !pending_calls.resolve(
                                                    &r.unique_id,
                                                    r.payload.clone(),
                                                ) {
                                                    warn!(
                                                        "CALLRESULT for unknown unique_id '{}'",
                                                        r.unique_id
                                                    );
                                                }
                                            }
                                            Message::CallError(e) => {
                                                if !pending_calls
                                                    .reject(&e.unique_id, OcppError::from(e))
                                                {
                                                    warn!(
                                                        "CALLERROR for unknown unique_id '{}'",
                                                        e.unique_id
                                                    );
                                                }
                                            }
                                            Message::Call(_) => {
                                                match message_handler
                                                    .handle_message(message.clone())
                                                    .await
                                                {
                                                    Ok(Some(response)) => {
                                                        match serde_json::to_string(&response) {
                                                            Ok(resp_json) => {
                                                                if let Err(e) = ws_sink
                                                                    .send(WsMessage::Text(resp_json.into()))
                                                                    .await
                                                                {
                                                                    error!(
                                                                        "Failed to send CALL response: {}",
                                                                        e
                                                                    );
                                                                    break 'run;
                                                                }
                                                            }
                                                            Err(e) => error!(
                                                                "Failed to serialize response: {}",
                                                                e
                                                            ),
                                                        }
                                                    }
                                                    Ok(None) => {}
                                                    Err(e) => error!("Handler error: {}", e),
                                                }
                                            }
                                            other => warn!(
                                                "Ignoring {:?} frame",
                                                other.message_type()
                                            ),
                                        }
                                        message_handler
                                            .handle_event(TransportEvent::MessageReceived {
                                                connection_id,
                                                message,
                                            })
                                            .await;
                                    }
                                    Err(e) => {
                                        // A CALLERROR carrying an out-of-spec
                                        // `error_code` (untrusted peer input) fails
                                        // the strict whole-frame decode but still
                                        // carries a `unique_id`. Resolve the
                                        // correlated pending CALL promptly — an
                                        // unknown code maps to `ProtocolViolation`,
                                        // faithful to the reference's
                                        // `CallError.to_exception` /
                                        // `UnknownCallErrorCodeError` — instead of
                                        // dropping the frame and letting `call()`
                                        // hang to its timeout (#381).
                                        if let Some((unique_id, err)) =
                                            recover_inbound_call_error(&text)
                                        {
                                            if !pending_calls.reject(&unique_id, err) {
                                                warn!(
                                                    "CALLERROR (unrecognized error_code) for unknown unique_id '{}'",
                                                    unique_id
                                                );
                                            }
                                        } else if let Some((unique_id, err)) =
                                            malformed_call_result(&text)
                                        {
                                            warn!("Malformed CALLRESULT: {}", e);
                                            pending_calls.reject(&unique_id, err);
                                        } else if let Some(reply) =
                                            reply_to_undecodable_frame(&text, ocpp_version)
                                        {
                                            warn!(
                                                "Malformed OCPP frame; answering with a CALLERROR: {}",
                                                e
                                            );
                                            if let Ok(reply) = serde_json::to_string(&reply) {
                                                if ws_sink
                                                    .send(WsMessage::Text(reply.into()))
                                                    .await
                                                    .is_err()
                                                {
                                                    break 'run;
                                                }
                                            }
                                        } else {
                                            error!("Failed to parse WS text frame: {}", e);
                                        }
                                    }
                                }
                            }
                            Some(Ok(WsMessage::Ping(data))) => {
                                if let Err(e) = ws_sink.send(WsMessage::Pong(data)).await {
                                    error!("Failed to send Pong: {}", e);
                                    break 'run;
                                }
                            }
                            Some(Ok(WsMessage::Close(_))) | None => break 'run,
                            Some(Ok(_)) => {} // binary, pong, etc. — ignore
                            Some(Err(e)) => {
                                error!("WebSocket error: {}", e);
                                break 'run;
                            }
                        }
                    }
                }
            }

            // Clean up on exit
            pending_calls.cancel_all();
            *state.write().await = ConnectionState::Closed;
            message_handler
                .handle_event(TransportEvent::Disconnected {
                    connection_id,
                    reason: "Connection closed".to_string(),
                })
                .await;
        });

        let mut handles = self.task_handles.write().await;
        handles.push(combined_task);

        Ok(())
    }

    /// Disconnect from Central System
    pub async fn disconnect(&self) -> TransportResult<()> {
        info!("Disconnecting from WebSocket server");

        *self.state.write().await = ConnectionState::Closing;

        // Cancel in-flight calls before dropping the tasks that would resolve them
        self.pending_calls.cancel_all();

        // Cancel all tasks
        let mut handles = self.task_handles.write().await;
        for handle in handles.drain(..) {
            handle.abort();
        }

        *self.state.write().await = ConnectionState::Closed;

        Ok(())
    }

    /// Return a reference-counted handle to the in-flight call map.
    ///
    /// Register a `unique_id` here *before* sending the CALL frame so the
    /// matching CALLRESULT/CALLERROR can be correlated back by the recv loop.
    pub fn pending_calls(&self) -> Arc<PendingCallMap> {
        self.pending_calls.clone()
    }

    /// Get connection state (async)
    pub async fn state_async(&self) -> ConnectionState {
        *self.state.read().await
    }

    /// Check if connected
    pub async fn is_connected(&self) -> bool {
        matches!(*self.state.read().await, ConnectionState::Connected)
    }
}

impl WebSocketClient {
    /// Queue a frame for the connection's send task.
    ///
    /// Fails with [`OcppError::Transport`] when the client is not connected or
    /// the send task has stopped.
    pub async fn send_message(&self, message: Message) -> OcppResult<()> {
        debug!("Sending message: {}", message.unique_id());

        let tx = self.message_tx.read().await;
        if let Some(sender) = tx.as_ref() {
            sender.send(message).map_err(|_| OcppError::Transport {
                message: "Failed to send message: channel closed".to_string(),
            })?;
            Ok(())
        } else {
            Err(OcppError::Transport {
                message: "Not connected".to_string(),
            })
        }
    }

    /// Close the connection: [`disconnect`](Self::disconnect) with the error
    /// mapped to an [`OcppError`].
    pub async fn close(&self) -> OcppResult<()> {
        self.disconnect().await.map_err(|e| OcppError::Transport {
            message: format!("Failed to close connection: {}", e),
        })
    }

    /// The id of this connection, as carried by its `TransportEvent`s.
    pub fn connection_id(&self) -> Uuid {
        self.connection_id
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MessageHandler;
    use std::sync::Arc;

    // Mock message handler for testing
    struct MockMessageHandler;

    #[async_trait::async_trait]
    impl MessageHandler for MockMessageHandler {
        async fn handle_message(&self, _message: Message) -> OcppResult<Option<Message>> {
            Ok(None)
        }

        async fn handle_event(&self, _event: TransportEvent) {
            // Do nothing
        }
    }

    #[tokio::test]
    async fn test_websocket_client_creation() {
        let config = TransportConfig::default();
        let handler = Arc::new(MockMessageHandler);

        // This will fail in tests since we don't have an actual server
        // but it tests the creation logic
        let result =
            WebSocketClient::new("ws://localhost:8080/ocpp/test".to_string(), config, handler)
                .await;

        // We expect this to fail in tests due to no server
        assert!(result.is_err());
    }
}
