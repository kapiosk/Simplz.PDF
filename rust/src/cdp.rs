//! Minimal Chrome DevTools Protocol client over one websocket.
//!
//! Commands get an id and resolve when the matching response arrives. Events
//! are routed by session id to whoever subscribed to that session (one page
//! each). Uses "flat" sessions, so every page shares this one connection.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{anyhow, bail, Result};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::Message;

#[derive(Debug)]
pub struct Event {
    pub method: String,
    pub params: Value,
}

type Reply = Result<Value, String>;

pub struct Connection {
    next_id: AtomicU64,
    outbox: mpsc::UnboundedSender<Message>,
    pending: Mutex<HashMap<u64, oneshot::Sender<Reply>>>,
    sessions: Mutex<HashMap<String, mpsc::UnboundedSender<Event>>>,
    alive: AtomicBool,
}

impl Connection {
    pub async fn connect(ws_url: &str) -> Result<Arc<Self>> {
        // PDFs and full-page screenshots come back base64 in one message.
        let mut config = WebSocketConfig::default();
        config.max_message_size = Some(1 << 30);
        config.max_frame_size = Some(1 << 30);
        let (ws, _) = tokio_tungstenite::connect_async_with_config(ws_url, Some(config), true).await?;
        let (mut sink, mut stream) = ws.split();
        let (outbox, mut rx) = mpsc::unbounded_channel::<Message>();

        let conn = Arc::new(Self {
            next_id: AtomicU64::new(1),
            outbox,
            pending: Mutex::new(HashMap::new()),
            sessions: Mutex::new(HashMap::new()),
            alive: AtomicBool::new(true),
        });

        tokio::spawn(async move {
            while let Some(msg) = rx.recv().await {
                if sink.send(msg).await.is_err() {
                    break;
                }
            }
        });

        let reader = conn.clone();
        tokio::spawn(async move {
            while let Some(Ok(msg)) = stream.next().await {
                match msg {
                    Message::Text(text) => reader.dispatch(text.as_str()),
                    Message::Binary(bin) => {
                        if let Ok(text) = std::str::from_utf8(&bin) {
                            reader.dispatch(text)
                        }
                    }
                    Message::Close(_) => break,
                    _ => {}
                }
            }
            reader.shut_down();
        });

        Ok(conn)
    }

    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Acquire)
    }

    fn dispatch(&self, text: &str) {
        let Ok(mut msg) = serde_json::from_str::<Value>(text) else {
            tracing::warn!("unparseable CDP message");
            return;
        };
        if let Some(id) = msg.get("id").and_then(Value::as_u64) {
            let Some(tx) = self.pending.lock().unwrap().remove(&id) else { return };
            let reply = match msg.get_mut("error") {
                Some(err) => Err(err.get("message").and_then(Value::as_str).unwrap_or("CDP error").to_string()),
                None => Ok(msg.get_mut("result").map(Value::take).unwrap_or(Value::Null)),
            };
            let _ = tx.send(reply);
        } else if let (Some(method), Some(session)) = (
            msg.get("method").and_then(Value::as_str),
            msg.get("sessionId").and_then(Value::as_str),
        ) {
            let sessions = self.sessions.lock().unwrap();
            if let Some(tx) = sessions.get(session) {
                let params = msg.get("params").cloned().unwrap_or(Value::Null);
                let _ = tx.send(Event { method: method.to_string(), params });
            }
        }
    }

    fn shut_down(&self) {
        self.alive.store(false, Ordering::Release);
        for (_, tx) in self.pending.lock().unwrap().drain() {
            let _ = tx.send(Err("browser connection closed".into()));
        }
        self.sessions.lock().unwrap().clear();
    }

    /// Sends a command, to the browser (session None) or to a page session.
    pub async fn send(&self, method: &str, params: Value, session: Option<&str>) -> Result<Value> {
        if !self.is_alive() {
            bail!("browser connection closed");
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(id, tx);
        // The reader marks the connection dead before failing what is pending;
        // re-checking here means a command registered after that never hangs.
        if !self.is_alive() {
            self.pending.lock().unwrap().remove(&id);
            bail!("browser connection closed");
        }

        let mut msg = json!({ "id": id, "method": method, "params": params });
        if let Some(s) = session {
            msg["sessionId"] = Value::String(s.to_string());
        }
        if self.outbox.send(Message::Text(msg.to_string().into())).is_err() {
            self.pending.lock().unwrap().remove(&id);
            bail!("browser connection closed");
        }
        match rx.await {
            Ok(Ok(v)) => Ok(v),
            Ok(Err(e)) => Err(anyhow!("{method}: {e}")),
            Err(_) => Err(anyhow!("browser connection closed")),
        }
    }

    pub fn subscribe(&self, session: &str) -> mpsc::UnboundedReceiver<Event> {
        let (tx, rx) = mpsc::unbounded_channel();
        self.sessions.lock().unwrap().insert(session.to_string(), tx);
        rx
    }

    pub fn unsubscribe(&self, session: &str) {
        self.sessions.lock().unwrap().remove(session);
    }
}
