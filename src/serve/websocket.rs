//! WebSocket support for the Solilang MVC framework.
//!
//! This module provides WebSocket handling including:
//! - Connection management with unique IDs
//! - Channel/room support for targeted broadcasting
//! - Single handler pattern for all WebSocket events (connect, message, disconnect)

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use serde::{Deserialize, Serialize};
use tungstenite::Message;
use uuid::Uuid;

use crate::interpreter::value::{stringify_to_string, HashKey, HashPairs, Value};

use super::worker_io::HomeId;

/// Convert a handler-action payload to a wire string.
/// `Value::String` passes through; anything else is JSON-encoded so handlers
/// can return `{"broadcast": {...}}` without manually serializing.
fn action_payload_to_string(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => Some(s.clone().to_string()),
        other if soli_stdlib::bytes::contents(other).is_some() => {
            eprintln!("[WS] a broadcast is text: a Bytes goes to one client, with \"send\"");
            None
        }
        other => stringify_to_string(other).ok(),
    }
}

type ConnectionPresenceMap = HashMap<Uuid, Vec<(String, String)>>;

/// Presence by channel, then user: what one node holds.
pub type PresenceSnapshot = HashMap<String, HashMap<String, Vec<PresenceMeta>>>;

/// What this process knows of another node's presence, from the realtime
/// bus (see `serve::realtime::presence`).
struct RemoteNode {
    /// When the node was last heard from; a silent node is evicted.
    seen: web_time::Instant,
    channels: PresenceSnapshot,
    /// Its WebSocket connections at its last heartbeat.
    connections: usize,
}

/// A presence change to send to one channel's local sockets.
pub type ChannelDiff = (String, PresenceDiff);

/// Metadata for a single presence connection.
/// Each user can have multiple connections (tabs/devices), each with its own meta.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PresenceMeta {
    /// The connection ID this meta belongs to
    pub connection_id: Uuid,
    /// Unique reference for diff tracking (Phoenix-style)
    pub phx_ref: String,
    /// Presence state: "online", "away", "typing", or custom
    pub state: String,
    /// Unix timestamp when this connection joined
    pub online_at: u64,
    /// Additional user-provided fields (name, avatar, etc.)
    #[serde(flatten)]
    pub extra: HashMap<String, String>,
}

/// A user's presence in a channel, grouped by user_id.
/// Contains all metas (one per connection/device).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UserPresence {
    /// The user identifier (provided by the application)
    pub user_id: String,
    /// One meta entry per connection
    pub metas: Vec<PresenceMeta>,
}

/// Payload format for presence in messages (keyed by user_id).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UserPresencePayload {
    /// The metas for this user
    pub metas: Vec<PresenceMeta>,
}

/// Presence diff message sent to clients when presence changes.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PresenceDiff {
    /// Users who joined (keyed by user_id)
    pub joins: HashMap<String, UserPresencePayload>,
    /// Users who left (keyed by user_id)
    pub leaves: HashMap<String, UserPresencePayload>,
}

/// The queue a socket's writer task drains.
pub type WsSender = Arc<tokio::sync::mpsc::Sender<Result<Message, tungstenite::Error>>>;

/// How many messages, and how many bytes of them, may wait behind a full queue
/// before the connection is given up. Room for a burst a client that reads
/// absorbs in a moment; a bound on what one that does not read can cost.
const BACKLOG_MESSAGES: usize = 1024;
const BACKLOG_BYTES: usize = 8 * 1024 * 1024;

/// What waits for room in a connection's queue, in the order it was sent.
#[derive(Default)]
struct Backlog {
    waiting: std::collections::VecDeque<Message>,
    bytes: usize,
    mover: Mover,
}

/// Who moves `waiting` into the queue. As long as somebody does, every message
/// goes through `waiting`: one sent straight to the queue would overtake.
#[derive(Clone, Copy, Default, PartialEq)]
enum Mover {
    #[default]
    Nobody,
    /// The worker that runs a handler, once it polls its connections again: the
    /// writer task is one of them. See `worker_io`.
    Worker,
    /// A task, as the client makes room.
    Task,
}

/// How many messages wait for the worker before the thread that stands in for a
/// slow one is asked to send them.
const BURST: usize = 128;

/// The way out to one client. Sending never waits for it.
///
/// A message goes into the queue its writer task drains, or, when that is
/// full, into a bounded backlog behind it. A client that takes nothing for
/// `SOLI_WS_SLOW_CLIENT_SECS`, or lets the backlog fill up, is cut off
/// ([`Outbox::cut_off`]) rather than skipped: it would otherwise go on with a
/// hole in its stream and no way to know, where a closed socket reconnects and
/// starts from a fresh state.
#[derive(Clone)]
pub struct Outbox {
    sender: WsSender,
    backlog: Arc<std::sync::Mutex<Backlog>>,
    cut: Arc<tokio::sync::Notify>,
    home: HomeId,
}

impl Outbox {
    /// Called on the runtime of the writer task.
    fn new(sender: WsSender) -> Self {
        Self {
            sender,
            backlog: Arc::default(),
            cut: Arc::new(tokio::sync::Notify::new()),
            home: HomeId::here(),
        }
    }

    fn backlog(&self) -> std::sync::MutexGuard<'_, Backlog> {
        self.backlog.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Send `message`, after everything sent before it. Runs in the server's
    /// tokio runtime: a full queue is waited for by a task.
    pub(super) fn send(&self, message: Message) {
        use tokio::sync::mpsc::error::TrySendError;
        let mut backlog = self.backlog();
        if backlog.mover == Mover::Nobody && self.home.flushes(self) {
            backlog.mover = Mover::Worker;
        }
        let message = if backlog.mover != Mover::Nobody {
            message
        } else {
            match self.sender.try_send(Ok(message)) {
                Err(TrySendError::Full(Ok(message))) => message,
                // Taken, or the connection is closed.
                _ => return,
            }
        };
        let bytes = backlog.bytes.saturating_add(message.len());
        // One message always fits, whatever its size.
        let full = backlog.waiting.len() >= BACKLOG_MESSAGES
            || (bytes > BACKLOG_BYTES && !backlog.waiting.is_empty());
        if full {
            backlog.waiting.clear();
            backlog.bytes = 0;
            self.cut.notify_one();
            return;
        }
        backlog.bytes = bytes;
        backlog.waiting.push_back(message);
        match backlog.mover {
            Mover::Nobody => {
                backlog.mover = Mover::Task;
                tokio::spawn(self.clone().drain());
            }
            Mover::Worker if backlog.waiting.len() == BURST => self.home.flush_soon(),
            Mover::Worker | Mover::Task => {}
        }
    }

    /// What was left to the worker goes into the queue. Runs in a tokio
    /// runtime, as [`Outbox::send`] does.
    pub(super) fn flush(&self) {
        self.flush_locked(&mut self.backlog());
    }

    fn flush_locked(&self, backlog: &mut Backlog) {
        use tokio::sync::mpsc::error::TrySendError;
        if backlog.mover != Mover::Worker {
            return;
        }
        while let Some(message) = backlog.waiting.pop_front() {
            let size = message.len();
            match self.sender.try_send(Ok(message)) {
                // Taken, or the connection is closed.
                Ok(()) | Err(TrySendError::Closed(_) | TrySendError::Full(Err(_))) => {
                    backlog.bytes = backlog.bytes.saturating_sub(size);
                }
                Err(TrySendError::Full(Ok(message))) => {
                    backlog.waiting.push_front(message);
                    backlog.mover = Mover::Task;
                    tokio::spawn(self.clone().drain());
                    return;
                }
            }
        }
        backlog.mover = Mover::Nobody;
    }

    /// Move the backlog into the queue as room comes, until it is empty, the
    /// connection is closed, or no room came for too long.
    async fn drain(self) {
        let patience =
            std::time::Duration::from_secs(crate::serve::server_constants::ws_slow_client_secs());
        loop {
            let message = {
                let mut backlog = self.backlog();
                match backlog.waiting.pop_front() {
                    Some(message) => {
                        backlog.bytes = backlog.bytes.saturating_sub(message.len());
                        message
                    }
                    None => {
                        backlog.mover = Mover::Nobody;
                        return;
                    }
                }
            };
            match tokio::time::timeout(patience, self.sender.send(Ok(message))).await {
                Ok(Ok(())) => {}
                Ok(Err(_closed)) => break,
                Err(_no_room) => {
                    self.cut.notify_one();
                    break;
                }
            }
        }
        // The connection is over: `mover` stays set, so that nothing sent to it
        // from here on starts another wait.
        let mut backlog = self.backlog();
        backlog.waiting.clear();
        backlog.bytes = 0;
    }

    /// Send `message` if there is room for it now. False when there is not,
    /// and the message is dropped.
    fn offer(&self, message: Message) -> bool {
        let mut backlog = self.backlog();
        self.flush_locked(&mut backlog);
        backlog.mover == Mover::Nobody
            && !matches!(
                self.sender.try_send(Ok(message)),
                Err(tokio::sync::mpsc::error::TrySendError::Full(_))
            )
    }

    fn has_room(&self) -> bool {
        let mut backlog = self.backlog();
        self.flush_locked(&mut backlog);
        backlog.mover == Mover::Nobody && self.sender.capacity() > 0
    }

    /// Returns once this client has been given up as not reading. The task
    /// that owns the socket then closes it.
    pub async fn cut_off(&self) {
        self.cut.notified().await;
    }
}

/// A WebSocket connection with its way out.
#[derive(Clone)]
pub struct WebSocketConnection {
    /// Unique identifier for this connection
    pub id: Uuid,
    /// Where messages for this client go
    pub outbox: Outbox,
    /// Channels this connection is subscribed to
    pub channels: Vec<String>,
}

impl WebSocketConnection {
    /// Create a new WebSocket connection.
    pub fn new(sender: WsSender) -> Self {
        Self {
            id: Uuid::new_v4(),
            outbox: Outbox::new(sender),
            channels: Vec::new(),
        }
    }
}

/// Admission control for WebSocket connections: a global cap plus a per-IP cap.
///
/// The registry itself is an unbounded `HashMap`, and every live socket costs a
/// tokio task and a 32-slot channel, so without a cap a single peer can open
/// sockets until the process runs out of file descriptors or memory. A slot is
/// taken at upgrade time and released by dropping the returned guard, which
/// happens on every exit path of the connection task (handshake failure
/// included).
pub struct WsConnectionLimiter {
    per_ip: OnceLock<std::sync::Mutex<HashMap<String, usize>>>,
    total: AtomicU64,
}

/// RAII slot returned by [`WsConnectionLimiter::try_acquire`]. Releasing on
/// drop is what makes the counters correct across early returns and panics.
pub struct WsConnectionSlot {
    limiter: &'static WsConnectionLimiter,
    ip: String,
}

impl Drop for WsConnectionSlot {
    fn drop(&mut self) {
        self.limiter.release(&self.ip);
    }
}

/// Why a WebSocket upgrade was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WsAdmission {
    /// The server-wide connection cap is reached.
    ServerFull,
    /// This peer IP already holds its maximum number of sockets.
    PerIpFull,
}

impl WsConnectionLimiter {
    const fn new() -> Self {
        Self {
            per_ip: OnceLock::new(),
            total: AtomicU64::new(0),
        }
    }

    fn per_ip(&self) -> std::sync::MutexGuard<'_, HashMap<String, usize>> {
        let lock = self
            .per_ip
            .get_or_init(|| std::sync::Mutex::new(HashMap::new()));
        match lock.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    /// Take a connection slot for `ip`, or say why it was refused.
    pub fn try_acquire(&'static self, ip: &str) -> Result<WsConnectionSlot, WsAdmission> {
        let max_total = crate::serve::server_constants::ws_max_connections();
        let max_per_ip = crate::serve::server_constants::ws_max_connections_per_ip();

        // One lock covers both counters so the check and the increment cannot
        // interleave with another upgrade and overshoot the cap.
        let mut per_ip = self.per_ip();
        if max_total > 0 && self.total.load(Ordering::Relaxed) as usize >= max_total {
            return Err(WsAdmission::ServerFull);
        }
        let entry = per_ip.entry(ip.to_string()).or_insert(0);
        if max_per_ip > 0 && *entry >= max_per_ip {
            return Err(WsAdmission::PerIpFull);
        }
        *entry += 1;
        self.total.fetch_add(1, Ordering::Relaxed);
        Ok(WsConnectionSlot {
            limiter: self,
            ip: ip.to_string(),
        })
    }

    fn release(&self, ip: &str) {
        let mut per_ip = self.per_ip();
        if let Some(count) = per_ip.get_mut(ip) {
            *count = count.saturating_sub(1);
            // Drop the key at zero: the map would otherwise grow one entry per
            // distinct source address seen since boot.
            if *count == 0 {
                per_ip.remove(ip);
            }
        }
        // A saturating decrement rather than `fetch_sub`, so a bookkeeping
        // slip can never wrap the counter to u64::MAX and lock out every new
        // socket. Spelled as a compare-exchange loop: `fetch_update` is
        // deprecated from Rust 1.99, and its replacement `try_update` does
        // not exist on the toolchains before it.
        let mut current = self.total.load(Ordering::Relaxed);
        while let Err(actual) = self.total.compare_exchange_weak(
            current,
            current.saturating_sub(1),
            Ordering::Relaxed,
            Ordering::Relaxed,
        ) {
            current = actual;
        }
    }

    /// Live connection count (test/introspection helper).
    pub fn live_count(&self) -> u64 {
        self.total.load(Ordering::Relaxed)
    }
}

static WS_CONNECTION_LIMITER: WsConnectionLimiter = WsConnectionLimiter::new();

/// The process-wide WebSocket admission limiter.
pub fn ws_connection_limiter() -> &'static WsConnectionLimiter {
    &WS_CONNECTION_LIMITER
}

/// Token bucket bounding how fast one socket may submit frames to the realtime
/// workers. Without it a single connection can saturate the shared event queue
/// and starve every other socket (and, before the enqueue was made
/// non-blocking, park a tokio thread per frame).
pub struct WsRateLimiter {
    tokens: f64,
    capacity: f64,
    refill_per_sec: f64,
    last: web_time::Instant,
}

impl WsRateLimiter {
    /// Build a limiter from the configured rate/burst. A rate of `0` disables
    /// it (`allow` then always returns true).
    pub fn from_config() -> Self {
        let rate = crate::serve::server_constants::ws_max_messages_per_sec() as f64;
        let burst = crate::serve::server_constants::ws_message_burst().max(1) as f64;
        Self {
            tokens: burst,
            capacity: burst,
            refill_per_sec: rate,
            last: web_time::Instant::now(),
        }
    }

    /// Consume one token. `false` means the socket is over its budget.
    pub fn allow(&mut self) -> bool {
        self.allow_cost(1.0)
    }

    /// Consume `cost` tokens: a frame that costs the server a whole render
    /// is charged more than one that costs it a lookup.
    pub fn allow_cost(&mut self, cost: f64) -> bool {
        if self.refill_per_sec <= 0.0 {
            return true;
        }
        let now = web_time::Instant::now();
        let elapsed = now.duration_since(self.last).as_secs_f64();
        self.last = now;
        self.tokens = (self.tokens + elapsed * self.refill_per_sec).min(self.capacity);
        if self.tokens >= cost {
            self.tokens -= cost;
            true
        } else {
            false
        }
    }
}

/// Take one of the registry's locks, whoever panicked while holding it.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

type ConnectionPart = HashMap<Uuid, WebSocketConnection>;

/// How many parts the table of connections is split into, each behind a lock
/// of its own.
const CONNECTION_PARTS: usize = 64;

/// The connections by id, in parts. A broadcast to every socket copies as many
/// outboxes: the sockets that open and close meanwhile wait for one part of
/// that copy, not for the whole.
struct Connections(Box<[Mutex<ConnectionPart>]>);

impl Connections {
    fn new() -> Self {
        Self((0..CONNECTION_PARTS).map(|_| Mutex::default()).collect())
    }

    /// The part that has `id`, or would. Ids are random, first byte included.
    fn part_of(&self, id: &Uuid) -> MutexGuard<'_, ConnectionPart> {
        lock(&self.0[usize::from(id.as_bytes()[0]) % CONNECTION_PARTS])
    }

    /// Every part in turn. Drop one before asking for the next.
    fn parts(&self) -> impl Iterator<Item = MutexGuard<'_, ConnectionPart>> {
        self.0.iter().map(lock)
    }

    fn outbox(&self, id: &Uuid) -> Option<Outbox> {
        self.part_of(id).get(id).map(|conn| conn.outbox.clone())
    }
}

/// Registry for all active WebSocket connections.
///
/// Its locks are plain ones, although tokio's threads take them: what they
/// cover is short, all in memory, and never holds an `.await` (clippy refuses
/// that). An async mutex goes to the next in line, who has to be woken up
/// first: with sockets opening and closing on many threads, all of them
/// advanced one wake-up at a time, and the more threads the slower.
#[derive(Clone)]
pub struct WebSocketRegistry {
    /// All connections. Locked before `channels` whenever both are held.
    connections: Arc<Connections>,
    /// Channels mapping channel name to connection IDs
    channels: Arc<Mutex<HashMap<String, HashSet<Uuid>>>>,
    /// Presence tracking: channel -> user_id -> UserPresence
    room_presence: Arc<Mutex<HashMap<String, HashMap<String, UserPresence>>>>,
    /// Connection to presence mapping for cleanup: connection_id -> Vec<(channel, user_id)>
    /// Locked after `room_presence` whenever both are held.
    connection_presence: Arc<Mutex<ConnectionPresenceMap>>,
    /// Counter for generating unique phx_ref values
    ref_counter: Arc<AtomicU64>,
    /// Other nodes' presence, by node, when a realtime bus is configured.
    /// Locked after `room_presence` whenever both are held.
    remote_presence: Arc<Mutex<HashMap<String, RemoteNode>>>,
    /// Connections that missed a presence diff of a channel (their buffer
    /// was full when it was offered), and are owed that channel's whole
    /// state: see `offer_presence_diff`.
    presence_owed: Arc<Mutex<HashSet<(Uuid, String)>>>,
}

impl Default for WebSocketRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl WebSocketRegistry {
    /// Create a new empty registry.
    pub fn new() -> Self {
        Self {
            connections: Arc::new(Connections::new()),
            channels: Arc::default(),
            room_presence: Arc::default(),
            connection_presence: Arc::default(),
            ref_counter: Arc::new(AtomicU64::new(1)),
            remote_presence: Arc::default(),
            presence_owed: Arc::default(),
        }
    }

    /// Generate a unique phx_ref for presence tracking. Relaxed is enough:
    /// the counter only needs uniqueness, it doesn't order anything. The
    /// prefix is a random tag per process, so refs stay unique once presence
    /// spans instances, without sending the host name to browsers.
    fn next_ref(&self) -> String {
        format!(
            "{}.{}",
            node_tag(),
            self.ref_counter.fetch_add(1, Ordering::Relaxed)
        )
    }

    /// Register a new connection.
    pub async fn register(&self, connection: WebSocketConnection) {
        let id = connection.id;
        self.connections.part_of(&id).insert(id, connection);
    }

    /// Unregister a connection and clean up channel subscriptions.
    pub async fn unregister(&self, id: &Uuid) {
        let mut connections = self.connections.part_of(id);
        let Some(conn) = connections.remove(id) else {
            return;
        };
        if conn.channels.is_empty() {
            return;
        }
        // Remove from all channels
        let mut channels = lock(&self.channels);
        for channel in &conn.channels {
            if let Some(set) = channels.get_mut(channel) {
                set.remove(id);
                if set.is_empty() {
                    channels.remove(channel);
                }
            }
        }
    }

    /// Get a connection by ID.
    pub async fn get(&self, id: &Uuid) -> Option<WebSocketConnection> {
        self.connections.part_of(id).get(id).cloned()
    }

    /// Number of connections registered on this process.
    pub async fn connection_count(&self) -> usize {
        self.connections.parts().map(|part| part.len()).sum()
    }

    /// Ids of every connection registered on this process.
    pub async fn connection_ids(&self) -> Vec<Uuid> {
        let mut ids = Vec::new();
        for part in self.connections.parts() {
            ids.extend(part.keys());
        }
        ids
    }

    /// Get all connections in a channel.
    pub async fn get_channel_ids(&self, channel: &str) -> Vec<Uuid> {
        let channels = lock(&self.channels);
        if let Some(set) = channels.get(channel) {
            set.iter().cloned().collect()
        } else {
            Vec::new()
        }
    }

    /// The channel a connection most recently joined, if any.
    ///
    /// `channels` is pushed in join order (see `join_channel`), so the last
    /// element is the most-recently-joined room. Used by the `broadcast_room`
    /// handler action to fan a frame out to "the connection's most recently
    /// joined room" without the handler having to name the channel.
    pub async fn most_recent_channel(&self, connection_id: &Uuid) -> Option<String> {
        self.connections
            .part_of(connection_id)
            .get(connection_id)
            .and_then(|conn| conn.channels.last().cloned())
    }

    /// Join a connection to a channel.
    ///
    /// A connection that is no longer registered joins nothing: `unregister`
    /// cleans the channel map from the connection's own list, so an id added
    /// after it ran (a join racing the disconnect) would stay there for good.
    pub async fn join_channel(&self, connection_id: &Uuid, channel: &str) {
        let mut connections = self.connections.part_of(connection_id);
        let Some(conn) = connections.get_mut(connection_id) else {
            return;
        };
        if !conn.channels.iter().any(|joined| joined == channel) {
            conn.channels.push(channel.to_string());
        }

        let mut channels = lock(&self.channels);
        channels
            .entry(channel.to_string())
            .or_default()
            .insert(*connection_id);
    }

    /// Remove a connection from a channel.
    pub async fn leave_channel(&self, connection_id: &Uuid, channel: &str) {
        let mut connections = self.connections.part_of(connection_id);
        if let Some(conn) = connections.get_mut(connection_id) {
            conn.channels.retain(|c| c != channel);
        }

        let mut channels = lock(&self.channels);
        if let Some(set) = channels.get_mut(channel) {
            set.remove(connection_id);
            if set.is_empty() {
                channels.remove(channel);
            }
        }
    }

    // NOTE on the send paths below: none of them waits for a client. A
    // message is queued or set aside by `Outbox::send`, so one client that
    // stopped reading holds up neither the others of its room nor the task
    // that broadcasts. The outboxes are still cloned out (an `Arc` bump each)
    // rather than used under a lock that joins, leaves and broadcasts need.

    /// Send a message to a specific connection.
    #[allow(clippy::result_large_err)]
    pub async fn send_to(&self, id: &Uuid, message: &str) -> Result<(), tungstenite::Error> {
        if let Some(outbox) = self.connections.outbox(id) {
            if outbox.sender.is_closed() {
                return Err(tungstenite::Error::ConnectionClosed);
            }
            outbox.send(Message::text(message));
        }
        Ok(())
    }

    /// Send a binary frame to a specific connection, if it is still there.
    pub async fn send_binary(&self, id: &Uuid, bytes: Vec<u8>) {
        if let Some(outbox) = self.connections.outbox(id) {
            outbox.send(Message::Binary(bytes));
        }
    }

    /// Broadcast a message to all connections.
    pub async fn broadcast_all(&self, message: &str) {
        let mut outboxes = Vec::new();
        for part in self.connections.parts() {
            outboxes.extend(part.values().map(|conn| conn.outbox.clone()));
        }
        let msg = Message::text(message);
        for outbox in outboxes {
            outbox.send(msg.clone());
        }
    }

    /// Broadcast a message to all connections in a channel.
    pub async fn broadcast_to_channel(&self, channel: &str, message: &str) {
        let channel_ids = self.get_channel_ids(channel).await;
        let outboxes: Vec<_> = channel_ids
            .iter()
            .filter_map(|id| self.connections.outbox(id))
            .collect();
        let msg = Message::text(message);
        for outbox in outboxes {
            outbox.send(msg.clone());
        }
    }

    /// Offer a presence diff to a channel: [`broadcast_to_channel`]
    /// (Self::broadcast_to_channel) that sets nothing aside for a connection
    /// with a full queue, and remembers the ones that missed it. For the diffs
    /// that come from other nodes, which can be made up for. A diff says what
    /// changed; a client that did not get one has a
    /// list that stays wrong, since nothing later repeats it. It is owed the
    /// channel's whole state, sent by [`settle_presence_owed`]
    /// (Self::settle_presence_owed) once it reads again.
    pub async fn offer_presence_diff(&self, channel: &str, message: &str) {
        let channel_ids = self.get_channel_ids(channel).await;
        let outboxes: Vec<_> = channel_ids
            .into_iter()
            .filter_map(|id| Some((id, self.connections.outbox(&id)?)))
            .collect();
        let msg = Message::text(message);
        let mut missed = Vec::new();
        for (id, outbox) in outboxes {
            if !outbox.offer(msg.clone()) {
                missed.push(id);
            }
        }
        if !missed.is_empty() {
            let mut owed = lock(&self.presence_owed);
            for id in missed {
                owed.insert((id, channel.to_string()));
            }
        }
    }

    /// Send the whole presence of a channel to each connection that missed
    /// a diff of it, where its buffer now has room; the others stay owed.
    /// Cheap when nobody is.
    pub async fn settle_presence_owed(&self) {
        let owed: Vec<(Uuid, String)> = {
            let mut owed = lock(&self.presence_owed);
            if owed.is_empty() {
                return;
            }
            owed.drain().collect()
        };
        let mut still = Vec::new();
        for (id, channel) in owed {
            let outbox = self
                .connections
                .part_of(&id)
                .get(&id)
                .filter(|conn| conn.channels.contains(&channel))
                .map(|conn| conn.outbox.clone());
            // Gone, or no longer in the channel: nothing is owed.
            let Some(outbox) = outbox else {
                continue;
            };
            // No room yet: nothing is built for a connection that would
            // not take it.
            if !outbox.has_room() {
                still.push((id, channel));
                continue;
            }
            // Built and queued with presence held still: a diff applied in
            // between would otherwise reach the client first, and this
            // older state would then take it away again — for good, nothing
            // being owed any more. (Both locks: a remote update takes only
            // the second. `offer` never waits, so holding them is safe.)
            let full = {
                let room_presence = lock(&self.room_presence);
                let remote = lock(&self.remote_presence);
                let state = Self::build_presence_state(&Self::merged_channel(
                    &room_presence,
                    &remote,
                    &channel,
                ));
                !outbox.offer(Message::text(state))
            };
            if full {
                still.push((id, channel));
            }
        }
        if !still.is_empty() {
            lock(&self.presence_owed).extend(still);
        }
    }

    /// Close a specific connection.
    pub async fn close(&self, id: &Uuid, reason: &str) {
        if let Some(outbox) = self.connections.outbox(id) {
            let close_frame = tungstenite::protocol::CloseFrame {
                code: tungstenite::protocol::frame::coding::CloseCode::Normal,
                reason: std::borrow::Cow::Owned(reason.to_string()),
            };
            outbox.send(Message::Close(Some(close_frame)));
        }
    }

    // ========== Presence Methods ==========

    /// Track a connection's presence in a channel.
    /// Returns (is_new_user, PresenceMeta) - is_new_user is true if this is the first connection for this user.
    pub async fn track(
        &self,
        connection_id: &Uuid,
        channel: &str,
        user_id: &str,
        meta: HashMap<String, String>,
    ) -> (bool, PresenceMeta) {
        let phx_ref = self.next_ref();
        let online_at = web_time::SystemTime::now()
            .duration_since(web_time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);

        let presence_meta = PresenceMeta {
            connection_id: *connection_id,
            phx_ref,
            state: meta
                .get("state")
                .cloned()
                .unwrap_or_else(|| "online".to_string()),
            online_at,
            extra: meta,
        };

        let mut room_presence = lock(&self.room_presence);
        let remote_has_user = {
            let remote = lock(&self.remote_presence);
            remote_has(&remote, channel, user_id)
        };
        let channel_presence = room_presence.entry(channel.to_string()).or_default();

        let is_new_user = !channel_presence.contains_key(user_id) && !remote_has_user;

        let user_presence = channel_presence
            .entry(user_id.to_string())
            .or_insert_with(|| UserPresence {
                user_id: user_id.to_string(),
                metas: Vec::new(),
            });

        user_presence.metas.push(presence_meta.clone());

        // Track connection -> (channel, user_id) mapping for cleanup
        let mut conn_presence = lock(&self.connection_presence);
        conn_presence
            .entry(*connection_id)
            .or_default()
            .push((channel.to_string(), user_id.to_string()));

        (is_new_user, presence_meta)
    }

    /// Stop tracking presence for a connection in a channel.
    /// Returns Option<(was_last_connection, PresenceMeta)> if the connection was being tracked.
    pub async fn untrack(
        &self,
        connection_id: &Uuid,
        channel: &str,
    ) -> Option<(bool, PresenceMeta)> {
        let mut room_presence = lock(&self.room_presence);

        if let Some(channel_presence) = room_presence.get_mut(channel) {
            // Find which user this connection belongs to
            let mut found_user_id: Option<String> = None;
            let mut found_meta: Option<PresenceMeta> = None;

            for (user_id, user_presence) in channel_presence.iter_mut() {
                if let Some(pos) = user_presence
                    .metas
                    .iter()
                    .position(|m| m.connection_id == *connection_id)
                {
                    found_meta = Some(user_presence.metas.remove(pos));
                    found_user_id = Some(user_id.clone());
                    break;
                }
            }

            if let (Some(user_id), Some(meta)) = (found_user_id, found_meta) {
                let local_empty = channel_presence
                    .get(&user_id)
                    .map(|up| up.metas.is_empty())
                    .unwrap_or(true);

                // Remove user entry if no more connections
                if local_empty {
                    channel_presence.remove(&user_id);
                }
                // The last connection of the user anywhere, not only here.
                let was_last = local_empty && {
                    let remote = lock(&self.remote_presence);
                    !remote_has(&remote, channel, &user_id)
                };

                // Clean up empty channel
                if channel_presence.is_empty() {
                    room_presence.remove(channel);
                }

                // Remove from connection_presence mapping
                let mut conn_presence = lock(&self.connection_presence);
                if let Some(entries) = conn_presence.get_mut(connection_id) {
                    entries.retain(|(c, _)| c != channel);
                    if entries.is_empty() {
                        conn_presence.remove(connection_id);
                    }
                }

                return Some((was_last, meta));
            }
        }

        None
    }

    /// Untrack all presences for a connection (called on disconnect).
    /// Returns Vec<(channel, user_id, was_last, PresenceMeta)> for all tracked presences.
    pub async fn untrack_all(
        &self,
        connection_id: &Uuid,
    ) -> Vec<(String, String, bool, PresenceMeta)> {
        let mut results = Vec::new();

        // The (channel, user_id) pairs of this connection
        let tracked = lock(&self.connection_presence)
            .remove(connection_id)
            .unwrap_or_default();

        // Untrack each one
        for (channel, user_id) in tracked {
            let mut room_presence = lock(&self.room_presence);

            if let Some(channel_presence) = room_presence.get_mut(&channel) {
                if let Some(user_presence) = channel_presence.get_mut(&user_id) {
                    if let Some(pos) = user_presence
                        .metas
                        .iter()
                        .position(|m| m.connection_id == *connection_id)
                    {
                        let meta = user_presence.metas.remove(pos);
                        let local_empty = user_presence.metas.is_empty();

                        if local_empty {
                            channel_presence.remove(&user_id);
                        }
                        let was_last = local_empty && {
                            let remote = lock(&self.remote_presence);
                            !remote_has(&remote, &channel, &user_id)
                        };

                        if channel_presence.is_empty() {
                            room_presence.remove(&channel);
                        }

                        results.push((channel, user_id, was_last, meta));
                    }
                }
            }
        }

        results
    }

    /// Update presence state for a connection in a channel.
    /// Returns the updated PresenceMeta if found.
    pub async fn set_presence(
        &self,
        connection_id: &Uuid,
        channel: &str,
        state: &str,
    ) -> Option<PresenceMeta> {
        let mut room_presence = lock(&self.room_presence);

        if let Some(channel_presence) = room_presence.get_mut(channel) {
            for user_presence in channel_presence.values_mut() {
                if let Some(meta) = user_presence
                    .metas
                    .iter_mut()
                    .find(|m| m.connection_id == *connection_id)
                {
                    meta.state = state.to_string();
                    return Some(meta.clone());
                }
            }
        }

        None
    }

    /// Every user in a channel with their metas, this process's and (with a
    /// realtime bus) the other nodes', sorted by user id.
    fn merged_channel(
        room_presence: &HashMap<String, HashMap<String, UserPresence>>,
        remote: &HashMap<String, RemoteNode>,
        channel: &str,
    ) -> Vec<UserPresence> {
        let mut users: std::collections::BTreeMap<String, Vec<PresenceMeta>> =
            std::collections::BTreeMap::new();
        if let Some(local) = room_presence.get(channel) {
            for (user_id, presence) in local {
                users
                    .entry(user_id.clone())
                    .or_default()
                    .extend(presence.metas.iter().cloned());
            }
        }
        for node in remote.values() {
            if let Some(users_there) = node.channels.get(channel) {
                for (user_id, metas) in users_there {
                    users
                        .entry(user_id.clone())
                        .or_default()
                        .extend(metas.iter().cloned());
                }
            }
        }
        users
            .into_iter()
            .filter(|(_, metas)| !metas.is_empty())
            .map(|(user_id, metas)| UserPresence { user_id, metas })
            .collect()
    }

    /// Get all presences in a channel (grouped by user), across every node
    /// the realtime bus has heard from.
    pub async fn list_presence(&self, channel: &str) -> Vec<UserPresence> {
        let room_presence = lock(&self.room_presence);
        let remote = lock(&self.remote_presence);
        Self::merged_channel(&room_presence, &remote, channel)
    }

    /// Get presence for a specific user in a channel, across nodes.
    pub async fn get_user_presence(&self, channel: &str, user_id: &str) -> Option<UserPresence> {
        self.list_presence(channel)
            .await
            .into_iter()
            .find(|presence| presence.user_id == user_id)
    }

    /// Get unique user count in a channel (not connection count), across
    /// nodes.
    pub async fn presence_count(&self, channel: &str) -> usize {
        self.list_presence(channel).await.len()
    }

    /// This process's own presence: what it tells the other nodes.
    pub async fn local_presence_snapshot(&self) -> PresenceSnapshot {
        let room_presence = lock(&self.room_presence);
        room_presence
            .iter()
            .map(|(channel, users)| {
                let users = users
                    .iter()
                    .filter(|(_, presence)| !presence.metas.is_empty())
                    .map(|(user_id, presence)| (user_id.clone(), presence.metas.clone()))
                    .collect::<HashMap<_, _>>();
                (channel.clone(), users)
            })
            .filter(|(_, users)| !users.is_empty())
            .collect()
    }

    /// Another node tracked `meta` for `user_id` in `channel`. Returns the
    /// join diff for the local sockets when the user was nowhere before.
    pub async fn remote_join(
        &self,
        node: &str,
        channel: &str,
        user_id: &str,
        meta: PresenceMeta,
    ) -> Option<ChannelDiff> {
        let room_presence = lock(&self.room_presence);
        let mut remote = lock(&self.remote_presence);
        let was_present =
            local_has(&room_presence, channel, user_id) || remote_has(&remote, channel, user_id);
        let metas = touch(&mut remote, node)
            .channels
            .entry(channel.to_string())
            .or_default()
            .entry(user_id.to_string())
            .or_default();
        metas.retain(|m| m.phx_ref != meta.phx_ref);
        metas.push(meta.clone());
        (!was_present).then(|| (channel.to_string(), single_diff(user_id, meta, true)))
    }

    /// Another node changed a meta (`set_presence`). Returns the diff the
    /// local `set_presence` sends: the updated meta as a join.
    pub async fn remote_update(
        &self,
        node: &str,
        channel: &str,
        user_id: &str,
        meta: PresenceMeta,
    ) -> Option<ChannelDiff> {
        let mut remote = lock(&self.remote_presence);
        let metas = touch(&mut remote, node)
            .channels
            .entry(channel.to_string())
            .or_default()
            .entry(user_id.to_string())
            .or_default();
        metas.retain(|m| m.phx_ref != meta.phx_ref);
        metas.push(meta.clone());
        Some((channel.to_string(), single_diff(user_id, meta, true)))
    }

    /// Another node untracked the meta `phx_ref`. Returns the leave diff when
    /// that was the user's last meta anywhere.
    pub async fn remote_leave(
        &self,
        node: &str,
        channel: &str,
        user_id: &str,
        phx_ref: &str,
    ) -> Option<ChannelDiff> {
        let room_presence = lock(&self.room_presence);
        let mut remote = lock(&self.remote_presence);
        let entry = touch(&mut remote, node);
        let users = entry.channels.get_mut(channel)?;
        let metas = users.get_mut(user_id)?;
        let position = metas.iter().position(|m| m.phx_ref == phx_ref)?;
        let meta = metas.remove(position);
        if metas.is_empty() {
            users.remove(user_id);
        }
        if users.is_empty() {
            entry.channels.remove(channel);
        }
        let gone =
            !local_has(&room_presence, channel, user_id) && !remote_has(&remote, channel, user_id);
        gone.then(|| (channel.to_string(), single_diff(user_id, meta, false)))
    }

    /// Replace what is known of `node` with its full state (`Some`), or
    /// forget it (`None`), and return the diffs: a join for each user who was
    /// nowhere before, a leave for each user who is now nowhere.
    pub async fn replace_remote_node(
        &self,
        node: &str,
        state: Option<PresenceSnapshot>,
    ) -> Vec<ChannelDiff> {
        let room_presence = lock(&self.room_presence);
        let mut remote = lock(&self.remote_presence);
        let before: Vec<(String, String, Vec<PresenceMeta>)> = remote
            .get(node)
            .map(|n| flatten(&n.channels))
            .unwrap_or_default();
        let after: Vec<(String, String, Vec<PresenceMeta>)> =
            state.as_ref().map(flatten).unwrap_or_default();
        // Users this node brings that were nowhere before.
        let mut joins: Vec<(String, String, Vec<PresenceMeta>)> = after
            .iter()
            .filter(|(channel, user_id, _)| {
                !local_has(&room_presence, channel, user_id)
                    && !remote_has(&remote, channel, user_id)
            })
            .cloned()
            .collect();
        match state {
            Some(channels) => {
                touch(&mut remote, node).channels = channels;
            }
            None => {
                remote.remove(node);
            }
        }
        let mut leaves: Vec<(String, String, Vec<PresenceMeta>)> = before
            .into_iter()
            .filter(|(channel, user_id, _)| {
                !local_has(&room_presence, channel, user_id)
                    && !remote_has(&remote, channel, user_id)
            })
            .collect();
        let mut diffs: HashMap<String, PresenceDiff> = HashMap::new();
        for (channel, user_id, metas) in joins.drain(..) {
            diffs
                .entry(channel)
                .or_insert_with(empty_diff)
                .joins
                .insert(user_id, UserPresencePayload { metas });
        }
        for (channel, user_id, metas) in leaves.drain(..) {
            diffs
                .entry(channel)
                .or_insert_with(empty_diff)
                .leaves
                .insert(user_id, UserPresencePayload { metas });
        }
        let mut diffs: Vec<ChannelDiff> = diffs.into_iter().collect();
        diffs.sort_by(|a, b| a.0.cmp(&b.0));
        diffs
    }

    /// Forget every node not heard from for `ttl` before `now`, and return
    /// the leave diffs for their users who are now nowhere.
    pub async fn evict_silent_nodes(
        &self,
        now: web_time::Instant,
        ttl: std::time::Duration,
    ) -> Vec<ChannelDiff> {
        let silent: Vec<String> = {
            let remote = lock(&self.remote_presence);
            remote
                .iter()
                .filter(|(_, n)| now.saturating_duration_since(n.seen) >= ttl)
                .map(|(name, _)| name.clone())
                .collect()
        };
        let mut diffs = Vec::new();
        for node in silent {
            diffs.extend(self.replace_remote_node(&node, None).await);
        }
        diffs
    }

    /// Record `node`'s connection count from its heartbeat.
    pub async fn note_remote_connections(&self, node: &str, connections: usize) {
        let mut remote = lock(&self.remote_presence);
        touch(&mut remote, node).connections = connections;
    }

    /// Connections on this process plus those the other nodes reported at
    /// their last heartbeat.
    pub async fn cluster_connection_count(&self) -> usize {
        let local = self.connection_count().await;
        let remote = lock(&self.remote_presence);
        local + remote.values().map(|node| node.connections).sum::<usize>()
    }

    /// How many other nodes this process holds presence for.
    pub async fn remote_nodes(&self) -> usize {
        lock(&self.remote_presence).len()
    }

    /// Broadcast a message to all connections in a channel except one.
    pub async fn broadcast_to_channel_except(&self, channel: &str, message: &str, except: &Uuid) {
        let channel_ids = self.get_channel_ids(channel).await;
        let outboxes: Vec<_> = channel_ids
            .iter()
            .filter(|id| *id != except)
            .filter_map(|id| self.connections.outbox(id))
            .collect();
        let msg = Message::text(message);
        for outbox in outboxes {
            outbox.send(msg.clone());
        }
    }

    /// Build a presence_state message for a channel.
    pub fn build_presence_state(presences: &[UserPresence]) -> String {
        let mut state: HashMap<String, UserPresencePayload> = HashMap::new();
        for presence in presences {
            state.insert(
                presence.user_id.clone(),
                UserPresencePayload {
                    metas: presence.metas.clone(),
                },
            );
        }
        serde_json::json!({
            "event": "presence_state",
            "payload": state
        })
        .to_string()
    }

    /// Build a presence_diff message.
    pub fn build_presence_diff(diff: &PresenceDiff) -> String {
        serde_json::json!({
            "event": "presence_diff",
            "payload": diff
        })
        .to_string()
    }
}

/// This process's tag in `phx_ref`s: random, so two nodes never mint the
/// same ref and no host name reaches a browser.
pub fn node_tag() -> &'static str {
    static TAG: OnceLock<String> = OnceLock::new();
    TAG.get_or_init(|| Uuid::new_v4().simple().to_string()[..8].to_string())
}

fn local_has(
    room_presence: &HashMap<String, HashMap<String, UserPresence>>,
    channel: &str,
    user_id: &str,
) -> bool {
    room_presence
        .get(channel)
        .and_then(|users| users.get(user_id))
        .is_some_and(|presence| !presence.metas.is_empty())
}

fn remote_has(remote: &HashMap<String, RemoteNode>, channel: &str, user_id: &str) -> bool {
    remote.values().any(|node| {
        node.channels
            .get(channel)
            .and_then(|users| users.get(user_id))
            .is_some_and(|metas| !metas.is_empty())
    })
}

fn touch<'a>(remote: &'a mut HashMap<String, RemoteNode>, node: &str) -> &'a mut RemoteNode {
    let entry = remote
        .entry(node.to_string())
        .or_insert_with(|| RemoteNode {
            seen: web_time::Instant::now(),
            channels: HashMap::new(),
            connections: 0,
        });
    entry.seen = web_time::Instant::now();
    entry
}

fn flatten(channels: &PresenceSnapshot) -> Vec<(String, String, Vec<PresenceMeta>)> {
    channels
        .iter()
        .flat_map(|(channel, users)| {
            users
                .iter()
                .filter(|(_, metas)| !metas.is_empty())
                .map(move |(user_id, metas)| (channel.clone(), user_id.clone(), metas.clone()))
        })
        .collect()
}

fn empty_diff() -> PresenceDiff {
    PresenceDiff {
        joins: HashMap::new(),
        leaves: HashMap::new(),
    }
}

fn single_diff(user_id: &str, meta: PresenceMeta, join: bool) -> PresenceDiff {
    let mut diff = empty_diff();
    let side = if join {
        &mut diff.joins
    } else {
        &mut diff.leaves
    };
    side.insert(
        user_id.to_string(),
        UserPresencePayload { metas: vec![meta] },
    );
    diff
}

/// A WebSocket event passed to the handler.
#[derive(Clone)]
pub struct WebSocketEvent {
    /// Type of event: "connect", "message", or "disconnect"
    pub event_type: String,
    /// Connection ID that triggered this event
    pub connection_id: String,
    /// Message payload (only for "message" events)
    pub message: Option<String>,
    /// Channel name (for join/leave events)
    pub channel: Option<String>,
}

impl WebSocketEvent {
    /// Create a connect event.
    pub fn connect(id: &Uuid) -> Self {
        Self {
            event_type: "connect".to_string(),
            connection_id: id.to_string(),
            message: None,
            channel: None,
        }
    }

    /// Create a message event.
    pub fn message(id: &Uuid, msg: &str) -> Self {
        Self {
            event_type: "message".to_string(),
            connection_id: id.to_string(),
            message: Some(msg.to_string()),
            channel: None,
        }
    }

    /// Create a disconnect event.
    pub fn disconnect(id: &Uuid) -> Self {
        Self {
            event_type: "disconnect".to_string(),
            connection_id: id.to_string(),
            message: None,
            channel: None,
        }
    }

    /// Convert to a Value for the Soli interpreter.
    pub fn to_value(&self) -> Value {
        let mut result: HashPairs = HashPairs::default();
        result.insert(
            HashKey::String("type".into()),
            Value::String(self.event_type.clone().into()),
        );
        result.insert(
            HashKey::String("connection_id".into()),
            Value::String(self.connection_id.clone().into()),
        );

        if let Some(ref msg) = self.message {
            result.insert(
                HashKey::String("message".into()),
                Value::String(msg.clone().into()),
            );
        }

        if let Some(ref channel) = self.channel {
            result.insert(
                HashKey::String("channel".into()),
                Value::String(channel.clone().into()),
            );
        }

        Value::Hash(Rc::new(RefCell::new(result)))
    }
}

/// Actions that a WebSocket handler can return.
#[derive(Clone, Debug)]
pub struct WebSocketHandlerAction {
    /// Join a channel
    pub join: Option<String>,
    /// Leave a channel
    pub leave: Option<String>,
    /// Send a message to this client: a `Bytes` as a binary frame, anything
    /// else as a text one
    pub send: Option<Message>,
    /// Broadcast to all clients
    pub broadcast: Option<String>,
    /// Broadcast to a channel
    pub broadcast_room: Option<String>,
    /// Broadcast to an explicitly named channel: (channel, message).
    /// Unlike `broadcast_room` (the connection's most-recently-joined room),
    /// this addresses ANY channel in the registry — e.g. a per-user channel
    /// joined on a different socket path. Handler form:
    /// `{ "broadcast_channel": { "channel": "user:42", "message": <payload> } }`
    pub broadcast_channel: Option<(String, String)>,
    /// Close the connection
    pub close: Option<String>,
    /// Track presence: {channel, user_id, ...extra meta}
    pub track: Option<HashMap<String, String>>,
    /// Untrack presence from a channel
    pub untrack: Option<String>,
    /// Update presence state: {channel, state}
    pub set_presence: Option<HashMap<String, String>>,
}

impl Default for WebSocketHandlerAction {
    fn default() -> Self {
        Self::new()
    }
}

impl WebSocketHandlerAction {
    /// Create a new empty action.
    pub fn new() -> Self {
        Self {
            join: None,
            leave: None,
            send: None,
            broadcast: None,
            broadcast_room: None,
            broadcast_channel: None,
            close: None,
            track: None,
            untrack: None,
            set_presence: None,
        }
    }

    /// Parse actions from a handler return value.
    pub fn from_value(value: &Value) -> Self {
        let mut action = Self::new();

        if let Value::Hash(hash) = value {
            for (k, v) in hash.borrow().iter() {
                if let HashKey::String(key) = k {
                    match key.as_ref() {
                        "join" => {
                            if let Value::String(s) = v {
                                action.join = Some(s.clone().to_string());
                            }
                        }
                        "leave" => {
                            if let Value::String(s) = v {
                                action.leave = Some(s.clone().to_string());
                            }
                        }
                        "send" => {
                            action.send = match soli_stdlib::bytes::contents(v) {
                                Some(bytes) => Some(Message::Binary(bytes)),
                                None => action_payload_to_string(v).map(Message::Text),
                            };
                        }
                        "broadcast" => {
                            action.broadcast = action_payload_to_string(v);
                        }
                        "broadcast_room" => {
                            action.broadcast_room = action_payload_to_string(v);
                        }
                        "broadcast_channel" => {
                            // { "channel": "...", "message": <string|hash> }
                            if let Value::Hash(bc) = v {
                                let bc = bc.borrow();
                                let channel = bc.get(&HashKey::String("channel".into())).and_then(
                                    |c| match c {
                                        Value::String(s) => Some(s.to_string()),
                                        _ => None,
                                    },
                                );
                                let message = bc
                                    .get(&HashKey::String("message".into()))
                                    .and_then(action_payload_to_string);
                                if let (Some(channel), Some(message)) = (channel, message) {
                                    action.broadcast_channel = Some((channel, message));
                                }
                            }
                        }
                        "close" => {
                            if let Value::String(s) = v {
                                action.close = Some(s.clone().to_string());
                            }
                        }
                        "track" => {
                            // Parse track: { channel: "...", user_id: "...", ...extra }
                            if let Value::Hash(track_hash) = v {
                                let mut track_map = HashMap::new();
                                for (tk, tv) in track_hash.borrow().iter() {
                                    if let (HashKey::String(track_key), Value::String(track_val)) =
                                        (tk, tv)
                                    {
                                        track_map
                                            .insert(track_key.to_string(), track_val.to_string());
                                    }
                                }
                                if !track_map.is_empty() {
                                    action.track = Some(track_map);
                                }
                            }
                        }
                        "untrack" => {
                            // Parse untrack: "channel_name"
                            if let Value::String(s) = v {
                                action.untrack = Some(s.clone().to_string());
                            }
                        }
                        "set_presence" => {
                            // Parse set_presence: { channel: "...", state: "..." }
                            if let Value::Hash(presence_hash) = v {
                                let mut presence_map = HashMap::new();
                                for (pk, pv) in presence_hash.borrow().iter() {
                                    if let (HashKey::String(pkey), Value::String(pval)) = (pk, pv) {
                                        presence_map.insert(pkey.to_string(), pval.to_string());
                                    }
                                }
                                if !presence_map.is_empty() {
                                    action.set_presence = Some(presence_map);
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
        }

        action
    }
}

/// A WebSocket route with its handler reference.
#[derive(Clone)]
pub struct WebSocketRoute {
    pub path_pattern: String,
    /// Controller#action string for handler lookup in CONTROLLERS registry
    pub handler_name: String,
}

/// WebSocket routes declared by the application on this thread.
///
/// Per application: `/chat` in one app and `/chat` in another are different
/// endpoints, and this is what decides whose handler an upgrade reaches.
/// Written on the main thread at boot and read from tokio threads, which is
/// what the lock is for.
static WEBSOCKET_ROUTES: crate::serve::tenant::TenantValue<Vec<WebSocketRoute>> =
    crate::serve::tenant::TenantValue::new(Vec::new);

/// Register a WebSocket route.
/// Only stores path and handler_name (both thread-safe strings).
/// The actual handler Value is looked up from CONTROLLERS registry when events are processed.
pub fn register_websocket_route(path: &str, handler_name: &str) {
    WEBSOCKET_ROUTES.write(|routes| {
        routes.push(WebSocketRoute {
            path_pattern: path.to_string(),
            handler_name: handler_name.to_string(),
        });
    });
}

/// Get all WebSocket routes.
pub fn get_websocket_routes() -> Vec<WebSocketRoute> {
    WEBSOCKET_ROUTES.read(|routes| routes.clone())
}

/// Match a path against WebSocket routes, with what its `:name` and `*name`
/// segments captured. A route that is this very path wins over a pattern, as
/// among HTTP routes; between patterns, the first declared does.
pub fn match_websocket_route(path: &str) -> Option<(WebSocketRoute, HashMap<String, String>)> {
    use crate::interpreter::builtins::server::match_path;
    WEBSOCKET_ROUTES.read(|routes| {
        if let Some(route) = routes.iter().find(|route| route.path_pattern == path) {
            return Some((route.clone(), HashMap::new()));
        }
        routes
            .iter()
            .find_map(|route| Some((route.clone(), match_path(&route.path_pattern, path)?)))
    })
}

/// Clear all WebSocket routes.
pub fn clear_websocket_routes() {
    WEBSOCKET_ROUTES.write(|routes| routes.clear());
}

/// Take all WebSocket routes (consumes and returns them).
pub fn take_websocket_routes() -> Vec<WebSocketRoute> {
    WEBSOCKET_ROUTES.write(std::mem::take)
}

/// Restore WebSocket routes from a previous state.
pub fn restore_websocket_routes(routes: Vec<WebSocketRoute>) {
    WEBSOCKET_ROUTES.write(|ws_routes| *ws_routes = routes);
}

/// The WebSocket registry for the application on this thread.
///
/// Per application: it holds live sockets and the rooms they joined, and room
/// names are chosen by application code. Two co-hosted apps both using a room
/// called `"lobby"` would broadcast into each other's — and `ws_broadcast`
/// would reach sockets belonging to an application that never opened them.
static WS_REGISTRY: crate::serve::tenant::TenantValue<std::sync::Arc<WebSocketRegistry>> =
    crate::serve::tenant::TenantValue::new(|| std::sync::Arc::new(WebSocketRegistry::new()));

/// Get this application's WebSocket registry.
pub fn get_ws_registry() -> std::sync::Arc<WebSocketRegistry> {
    WS_REGISTRY.read(std::sync::Arc::clone)
}

// Global tokio runtime handle, initialized once during server startup.
// Used by WS builtins (ws_send, ws_broadcast, etc.) to spawn async tasks
// from non-tokio worker threads.
static WS_RUNTIME_HANDLE: OnceLock<tokio::runtime::Handle> = OnceLock::new();

/// Set the global tokio runtime handle. Called once during server initialization
/// from within the tokio runtime thread.
pub fn set_runtime_handle(handle: tokio::runtime::Handle) {
    let _ = WS_RUNTIME_HANDLE.set(handle);
}

/// Get the global tokio runtime handle. Panics if called before initialization.
pub fn get_runtime_handle() -> &'static tokio::runtime::Handle {
    WS_RUNTIME_HANDLE
        .get()
        .expect("WS runtime handle not initialized")
}

/// Get the global tokio runtime handle, or `None` if no server is running.
/// Lets broadcasters skip the WebSocket fan-out gracefully in non-server
/// contexts (scripts, tests) instead of panicking.
pub fn try_runtime_handle() -> Option<&'static tokio::runtime::Handle> {
    WS_RUNTIME_HANDLE.get()
}

/// Run `work` on the server's runtime and wait for it, so that two sends in a
/// row arrive in that order: tasks of their own would race each other. `work`
/// waits for the registry's locks, never for a client.
///
/// A thread that is running a task of the runtime must not block: there `work`
/// is a task, and only follows what that thread waits for. Does nothing when no
/// server runs in this process.
pub fn run_in_order<F>(work: F)
where
    F: std::future::Future<Output = ()> + Send + 'static,
{
    let Some(handle) = try_runtime_handle() else {
        return;
    };
    if tokio::runtime::Handle::try_current().is_ok() {
        handle.spawn(work);
    } else {
        handle.block_on(work);
    }
}

crate::request_local! {
    /// The connection whose WebSocket handler is running on this thread.
    /// Request state: a handler that yields must not leave it to whatever the
    /// worker runs next.
    static CURRENT_CONNECTION: std::cell::Cell<Option<Uuid>> =
        const { std::cell::Cell::new(None) };
}

/// The connection whose handler is running on this thread, if any. This is
/// what `ws_join` / `ws_leave` act on.
pub fn current_connection() -> Option<Uuid> {
    CURRENT_CONNECTION.with(|cell| cell.get())
}

/// Marks a connection as the current one for as long as it lives. Dropping it
/// puts back what was there before, on every exit path, so a handler that
/// raised cannot leave the next request on this worker thinking it runs
/// inside a socket handler.
pub struct CurrentConnectionGuard(Option<Uuid>);

impl CurrentConnectionGuard {
    pub fn enter(id: Uuid) -> Self {
        Self(CURRENT_CONNECTION.with(|cell| cell.replace(Some(id))))
    }
}

impl Drop for CurrentConnectionGuard {
    fn drop(&mut self) {
        CURRENT_CONNECTION.with(|cell| cell.set(self.0));
    }
}

/// Run `make(registry)` on the server runtime and wait for its answer, for
/// the synchronous builtins (`ws_count`, `ws_list_presence`…) that read the
/// async registry. `None` when no server runs in this process — a script, a
/// spec, the standalone job worker — or when the answer takes more than five
/// seconds.
///
/// Must not be called from a thread of the runtime itself: it blocks until a
/// runtime thread has run the task. The builtins run on interpreter worker
/// threads, which is why this is safe for them.
pub fn block_on_registry<T, F, Fut>(make: F) -> Option<T>
where
    F: FnOnce(Arc<WebSocketRegistry>) -> Fut,
    Fut: std::future::Future<Output = T> + Send + 'static,
    T: Send + 'static,
{
    let handle = try_runtime_handle()?;
    let future = make(get_ws_registry());
    let (tx, rx) = std::sync::mpsc::channel();
    handle.spawn(async move {
        let _ = tx.send(future.await);
    });
    rx.recv_timeout(std::time::Duration::from_secs(5)).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_presence_track_new_user() {
        let registry = WebSocketRegistry::new();
        let conn_id = Uuid::new_v4();
        let mut meta = HashMap::new();
        meta.insert("name".to_string(), "Alice".to_string());

        let (is_new, presence_meta) = registry
            .track(&conn_id, "room:lobby", "user_123", meta)
            .await;

        assert!(is_new, "First connection should be a new user");
        assert_eq!(presence_meta.state, "online");
        assert_eq!(presence_meta.extra.get("name"), Some(&"Alice".to_string()));

        // Verify presence is tracked
        let presences = registry.list_presence("room:lobby").await;
        assert_eq!(presences.len(), 1);
        assert_eq!(presences[0].user_id, "user_123");
        assert_eq!(presences[0].metas.len(), 1);
    }

    #[tokio::test]
    async fn test_presence_track_same_user_multiple_connections() {
        let registry = WebSocketRegistry::new();
        let conn_id1 = Uuid::new_v4();
        let conn_id2 = Uuid::new_v4();
        let meta = HashMap::new();

        // First connection
        let (is_new1, _) = registry
            .track(&conn_id1, "room:lobby", "user_123", meta.clone())
            .await;
        assert!(is_new1, "First connection should be new");

        // Second connection for same user (e.g., another tab)
        let (is_new2, _) = registry
            .track(&conn_id2, "room:lobby", "user_123", meta)
            .await;
        assert!(
            !is_new2,
            "Second connection for same user should NOT be new"
        );

        // Verify only one user but two metas
        let presences = registry.list_presence("room:lobby").await;
        assert_eq!(presences.len(), 1);
        assert_eq!(presences[0].metas.len(), 2);
    }

    #[tokio::test]
    async fn test_presence_untrack_not_last_connection() {
        let registry = WebSocketRegistry::new();
        let conn_id1 = Uuid::new_v4();
        let conn_id2 = Uuid::new_v4();
        let meta = HashMap::new();

        // Track two connections for same user
        registry
            .track(&conn_id1, "room:lobby", "user_123", meta.clone())
            .await;
        registry
            .track(&conn_id2, "room:lobby", "user_123", meta)
            .await;

        // Untrack first connection
        let result = registry.untrack(&conn_id1, "room:lobby").await;
        assert!(result.is_some());
        let (was_last, _) = result.unwrap();
        assert!(!was_last, "Should NOT be last connection");

        // User should still be present with one meta
        let presences = registry.list_presence("room:lobby").await;
        assert_eq!(presences.len(), 1);
        assert_eq!(presences[0].metas.len(), 1);
    }

    #[tokio::test]
    async fn test_presence_untrack_last_connection() {
        let registry = WebSocketRegistry::new();
        let conn_id = Uuid::new_v4();
        let meta = HashMap::new();

        registry
            .track(&conn_id, "room:lobby", "user_123", meta)
            .await;

        let result = registry.untrack(&conn_id, "room:lobby").await;
        assert!(result.is_some());
        let (was_last, _) = result.unwrap();
        assert!(was_last, "Should be last connection");

        // User should be gone
        let presences = registry.list_presence("room:lobby").await;
        assert_eq!(presences.len(), 0);
    }

    #[tokio::test]
    async fn test_presence_untrack_all() {
        let registry = WebSocketRegistry::new();
        let conn_id = Uuid::new_v4();
        let meta = HashMap::new();

        // Track in multiple channels
        registry
            .track(&conn_id, "room:lobby", "user_123", meta.clone())
            .await;
        registry
            .track(&conn_id, "room:general", "user_123", meta)
            .await;

        // Untrack all (simulating disconnect)
        let results = registry.untrack_all(&conn_id).await;
        assert_eq!(results.len(), 2);

        // All channels should be empty
        assert_eq!(registry.list_presence("room:lobby").await.len(), 0);
        assert_eq!(registry.list_presence("room:general").await.len(), 0);
    }

    #[tokio::test]
    async fn test_presence_set_state() {
        let registry = WebSocketRegistry::new();
        let conn_id = Uuid::new_v4();
        let meta = HashMap::new();

        registry
            .track(&conn_id, "room:lobby", "user_123", meta)
            .await;

        // Update state to typing
        let result = registry
            .set_presence(&conn_id, "room:lobby", "typing")
            .await;
        assert!(result.is_some());
        assert_eq!(result.unwrap().state, "typing");

        // Verify state was updated
        let presences = registry.list_presence("room:lobby").await;
        assert_eq!(presences[0].metas[0].state, "typing");
    }

    #[tokio::test]
    async fn test_presence_count() {
        let registry = WebSocketRegistry::new();
        let meta = HashMap::new();

        // Add 3 users, one with 2 connections
        registry
            .track(&Uuid::new_v4(), "room:lobby", "user_1", meta.clone())
            .await;
        registry
            .track(&Uuid::new_v4(), "room:lobby", "user_2", meta.clone())
            .await;
        registry
            .track(&Uuid::new_v4(), "room:lobby", "user_2", meta.clone())
            .await; // Same user, different connection
        registry
            .track(&Uuid::new_v4(), "room:lobby", "user_3", meta)
            .await;

        // Should count unique users, not connections
        let count = registry.presence_count("room:lobby").await;
        assert_eq!(count, 3);
    }

    #[tokio::test]
    async fn test_get_user_presence() {
        let registry = WebSocketRegistry::new();
        let conn_id = Uuid::new_v4();
        let mut meta = HashMap::new();
        meta.insert("name".to_string(), "Alice".to_string());

        registry
            .track(&conn_id, "room:lobby", "user_123", meta)
            .await;

        // Get existing user
        let presence = registry.get_user_presence("room:lobby", "user_123").await;
        assert!(presence.is_some());
        assert_eq!(presence.unwrap().user_id, "user_123");

        // Get non-existing user
        let no_presence = registry.get_user_presence("room:lobby", "user_999").await;
        assert!(no_presence.is_none());
    }

    #[tokio::test]
    async fn test_broadcast_to_channel_except() {
        let registry = WebSocketRegistry::new();

        // Create mock connections (we can't actually test message delivery without real WebSockets,
        // but we can verify the method runs without error)
        let conn_id1 = registered(&registry).await;
        let conn_id2 = registered(&registry).await;

        registry.join_channel(&conn_id1, "room:lobby").await;
        registry.join_channel(&conn_id2, "room:lobby").await;

        // This should not panic
        registry
            .broadcast_to_channel_except("room:lobby", "test message", &conn_id1)
            .await;
    }

    #[tokio::test]
    async fn test_build_presence_state() {
        let presences = vec![UserPresence {
            user_id: "user_123".to_string(),
            metas: vec![PresenceMeta {
                connection_id: Uuid::new_v4(),
                phx_ref: "1".to_string(),
                state: "online".to_string(),
                online_at: 1234567890,
                extra: HashMap::new(),
            }],
        }];

        let json = WebSocketRegistry::build_presence_state(&presences);
        assert!(json.contains("presence_state"));
        assert!(json.contains("user_123"));
    }

    #[tokio::test]
    async fn test_build_presence_diff() {
        let mut joins = HashMap::new();
        joins.insert(
            "user_123".to_string(),
            UserPresencePayload {
                metas: vec![PresenceMeta {
                    connection_id: Uuid::new_v4(),
                    phx_ref: "1".to_string(),
                    state: "online".to_string(),
                    online_at: 1234567890,
                    extra: HashMap::new(),
                }],
            },
        );

        let diff = PresenceDiff {
            joins,
            leaves: HashMap::new(),
        };

        let json = WebSocketRegistry::build_presence_diff(&diff);
        assert!(json.contains("presence_diff"));
        assert!(json.contains("joins"));
        assert!(json.contains("user_123"));
    }

    /// A registered connection whose receiver stays open for the test.
    async fn registered(registry: &WebSocketRegistry) -> Uuid {
        let (tx, rx) = tokio::sync::mpsc::channel(8);
        std::mem::forget(rx);
        let conn = WebSocketConnection::new(Arc::new(tx));
        let id = conn.id;
        registry.register(conn).await;
        id
    }

    #[tokio::test]
    async fn connection_count_and_ids_follow_register_and_unregister() {
        let registry = WebSocketRegistry::new();
        assert_eq!(registry.connection_count().await, 0);
        let first = registered(&registry).await;
        let second = registered(&registry).await;
        assert_eq!(registry.connection_count().await, 2);
        let mut ids = registry.connection_ids().await;
        ids.sort();
        let mut expected = vec![first, second];
        expected.sort();
        assert_eq!(ids, expected);
        registry.unregister(&first).await;
        assert_eq!(registry.connection_ids().await, vec![second]);
    }

    /// More sockets than the table has parts: a broadcast goes through all of
    /// them.
    #[tokio::test]
    async fn a_broadcast_to_all_reaches_every_socket() {
        let registry = WebSocketRegistry::new();
        let mut clients = Vec::new();
        for _ in 0..CONNECTION_PARTS * 3 {
            let (tx, rx) = tokio::sync::mpsc::channel(8);
            let socket = WebSocketConnection::new(Arc::new(tx));
            registry.register(socket).await;
            clients.push(rx);
        }
        assert_eq!(registry.connection_count().await, clients.len());

        registry.broadcast_all("hello").await;
        for client in &mut clients {
            assert_eq!(text(client.try_recv().ok()).as_deref(), Some("hello"));
        }
    }

    /// Sockets open, join, broadcast and close on several runtimes at once, as
    /// under `soli serve`, which has one per worker. Every order of the locks
    /// is taken against every other, and nothing is left behind.
    #[test]
    fn sockets_that_come_and_go_on_many_threads_leave_nothing() -> std::io::Result<()> {
        const RUNTIMES: usize = 8;
        const SOCKETS: usize = 200;
        let runtimes = (0..RUNTIMES)
            .map(|_| tokio::runtime::Builder::new_current_thread().build())
            .collect::<std::io::Result<Vec<_>>>()?;
        let registry = WebSocketRegistry::new();
        let come_and_go = || async {
            for _ in 0..SOCKETS {
                let id = registered(&registry).await;
                let user = id.to_string();
                registry.join_channel(&id, "lobby").await;
                registry.track(&id, "lobby", &user, HashMap::new()).await;
                registry.set_presence(&id, "lobby", "away").await;
                registry.offer_presence_diff("lobby", "diff").await;
                registry.settle_presence_owed().await;
                registry.broadcast_to_channel("lobby", "to the room").await;
                registry.broadcast_all("to all").await;
                assert!(registry.get_user_presence("lobby", &user).await.is_some());

                let left = registry.untrack_all(&id).await;
                assert_eq!(left.len(), 1);
                assert!(registry.untrack_all(&id).await.is_empty());
                registry.unregister(&id).await;
            }
        };
        std::thread::scope(|scope| {
            for runtime in &runtimes {
                scope.spawn(|| runtime.block_on(come_and_go()));
            }
        });

        assert!(registry.connections.parts().all(|part| part.is_empty()));
        assert!(lock(&registry.channels).is_empty());
        assert!(lock(&registry.room_presence).is_empty());
        assert!(lock(&registry.connection_presence).is_empty());
        Ok(())
    }

    #[test]
    fn the_current_connection_is_scoped_to_the_guard() {
        assert_eq!(current_connection(), None);
        let outer = Uuid::new_v4();
        let inner = Uuid::new_v4();
        {
            let _outer = CurrentConnectionGuard::enter(outer);
            assert_eq!(current_connection(), Some(outer));
            {
                let _inner = CurrentConnectionGuard::enter(inner);
                assert_eq!(current_connection(), Some(inner));
            }
            assert_eq!(current_connection(), Some(outer));
        }
        assert_eq!(current_connection(), None);
    }

    #[test]
    fn the_guard_clears_the_connection_when_the_handler_panics() {
        let result = std::panic::catch_unwind(|| {
            let _guard = CurrentConnectionGuard::enter(Uuid::new_v4());
            panic!("handler blew up");
        });
        assert!(result.is_err());
        assert_eq!(current_connection(), None);
    }

    #[test]
    fn registry_reads_answer_none_without_a_server_runtime() {
        // Unit tests never install the server's runtime handle.
        if try_runtime_handle().is_none() {
            assert_eq!(
                block_on_registry(|registry| async move { registry.connection_count().await }),
                None
            );
        }
    }

    /// A join that arrives after its connection is gone must not leave the
    /// id in the channel map: nothing would ever remove it.
    #[tokio::test]
    async fn test_join_after_unregister_leaves_nothing() {
        let registry = WebSocketRegistry::new();
        registry.join_channel(&Uuid::new_v4(), "room:ghost").await;
        assert!(registry.get_channel_ids("room:ghost").await.is_empty());
    }

    // ========== Room/Channel Tests ==========

    #[tokio::test]
    async fn test_join_channel() {
        let registry = WebSocketRegistry::new();
        let conn_id = registered(&registry).await;

        // Join a channel
        registry.join_channel(&conn_id, "room:lobby").await;

        // Verify connection is in channel
        let channel_ids = registry.get_channel_ids("room:lobby").await;
        assert_eq!(channel_ids.len(), 1);
        assert!(channel_ids.contains(&conn_id));
    }

    #[tokio::test]
    async fn test_join_multiple_channels() {
        let registry = WebSocketRegistry::new();
        let conn_id = registered(&registry).await;

        // Join multiple channels
        registry.join_channel(&conn_id, "room:lobby").await;
        registry.join_channel(&conn_id, "room:general").await;
        registry.join_channel(&conn_id, "room:private").await;

        // Verify connection is in all channels
        assert_eq!(registry.get_channel_ids("room:lobby").await.len(), 1);
        assert_eq!(registry.get_channel_ids("room:general").await.len(), 1);
        assert_eq!(registry.get_channel_ids("room:private").await.len(), 1);
    }

    #[test]
    fn test_handler_action_from_value_broadcast_channel() {
        let mut inner: HashPairs = HashPairs::default();
        inner.insert(
            HashKey::String("channel".into()),
            Value::String("user:42".to_string().into()),
        );
        inner.insert(
            HashKey::String("message".into()),
            Value::String(r#"{"kind":"rtc-signal"}"#.to_string().into()),
        );
        let mut outer: HashPairs = HashPairs::default();
        outer.insert(
            HashKey::String("broadcast_channel".into()),
            Value::Hash(Rc::new(RefCell::new(inner))),
        );
        let action = WebSocketHandlerAction::from_value(&Value::Hash(Rc::new(RefCell::new(outer))));
        assert_eq!(
            action.broadcast_channel,
            Some((
                "user:42".to_string(),
                r#"{"kind":"rtc-signal"}"#.to_string()
            ))
        );
    }

    #[tokio::test]
    async fn test_most_recent_channel_tracks_join_order() {
        let registry = WebSocketRegistry::new();
        let (tx, _rx) = tokio::sync::mpsc::channel(8);
        let conn = WebSocketConnection::new(Arc::new(tx));
        let conn_id = conn.id;
        registry.register(conn).await;

        // No rooms yet.
        assert_eq!(registry.most_recent_channel(&conn_id).await, None);

        // Most-recent follows join order (last wins).
        registry.join_channel(&conn_id, "gather:c1").await;
        assert_eq!(
            registry.most_recent_channel(&conn_id).await,
            Some("gather:c1".to_string())
        );
        registry.join_channel(&conn_id, "user:u1").await;
        assert_eq!(
            registry.most_recent_channel(&conn_id).await,
            Some("user:u1".to_string())
        );
    }

    #[tokio::test]
    async fn test_broadcast_room_reaches_peer_in_same_room() {
        // Regression: a bare `{ "broadcast_room": ... }` (move frame, no `join`)
        // must reach every OTHER connection in the room. The dispatch resolves
        // the target via most_recent_channel + broadcast_to_channel; this proves
        // a peer actually receives the frame.
        let registry = WebSocketRegistry::new();
        let (tx_a, _rx_a) = tokio::sync::mpsc::channel(8);
        let (tx_b, mut rx_b) = tokio::sync::mpsc::channel(8);
        let conn_a = WebSocketConnection::new(Arc::new(tx_a));
        let conn_b = WebSocketConnection::new(Arc::new(tx_b));
        let id_a = conn_a.id;
        let id_b = conn_b.id;
        registry.register(conn_a).await;
        registry.register(conn_b).await;
        registry.join_channel(&id_a, "gather:c1").await;
        registry.join_channel(&id_b, "gather:c1").await;

        // A sends a move frame: resolve A's room, then fan out to it.
        let room = registry.most_recent_channel(&id_a).await.unwrap();
        assert_eq!(room, "gather:c1");
        registry
            .broadcast_to_channel(&room, r#"{"kind":"gather-move","from":"a"}"#)
            .await;

        // B receives it.
        let got = rx_b.try_recv().expect("peer should receive the move frame");
        match got.unwrap() {
            Message::Text(t) => assert!(t.contains("gather-move")),
            other => panic!("unexpected frame: {other:?}"),
        }
    }

    /// A connection whose client stopped reading has a full buffer. What
    /// the server offers a channel of its own accord does not wait for it,
    /// and still reaches the others.
    #[tokio::test]
    async fn a_presence_diff_offered_does_not_wait_for_a_full_connection() {
        let registry = WebSocketRegistry::new();
        let (tx_stuck, _rx_stuck) = tokio::sync::mpsc::channel(1);
        let (tx_ok, mut rx_ok) = tokio::sync::mpsc::channel(8);
        let stuck = WebSocketConnection::new(Arc::new(tx_stuck));
        let reading = WebSocketConnection::new(Arc::new(tx_ok));
        let (id_stuck, id_ok) = (stuck.id, reading.id);
        registry.register(stuck).await;
        registry.register(reading).await;
        registry.join_channel(&id_stuck, "lobby").await;
        registry.join_channel(&id_ok, "lobby").await;

        let offers = async {
            for n in 0..5 {
                registry
                    .offer_presence_diff("lobby", &format!("diff {n}"))
                    .await;
            }
        };
        tokio::time::timeout(std::time::Duration::from_secs(2), offers)
            .await
            .expect("an offer waited for the connection that does not read");
        let mut got = 0;
        while rx_ok.try_recv().is_ok() {
            got += 1;
        }
        assert_eq!(got, 5, "the reading connection missed offers");
    }

    /// Two members of "lobby": one nobody reads from, with room for one
    /// message, and one with room for many.
    async fn a_stuck_and_a_reading_member() -> (
        WebSocketRegistry,
        Outbox,
        tokio::sync::mpsc::Receiver<Result<Message, tungstenite::Error>>,
        tokio::sync::mpsc::Receiver<Result<Message, tungstenite::Error>>,
    ) {
        let registry = WebSocketRegistry::new();
        let (tx_stuck, rx_stuck) = tokio::sync::mpsc::channel(1);
        let (tx_ok, rx_ok) = tokio::sync::mpsc::channel(4096);
        let stuck = WebSocketConnection::new(Arc::new(tx_stuck));
        let reading = WebSocketConnection::new(Arc::new(tx_ok));
        let (id_stuck, id_ok, outbox) = (stuck.id, reading.id, stuck.outbox.clone());
        registry.register(stuck).await;
        registry.register(reading).await;
        registry.join_channel(&id_stuck, "lobby").await;
        registry.join_channel(&id_ok, "lobby").await;
        (registry, outbox, rx_stuck, rx_ok)
    }

    fn text(message: Option<Result<Message, tungstenite::Error>>) -> Option<String> {
        message?.ok()?.into_text().ok().map(|t| t.to_string())
    }

    /// What a worker left for later goes before what is sent meanwhile, and
    /// what does not fit then waits as any other message.
    #[tokio::test]
    async fn messages_left_to_the_worker_keep_their_place() -> Result<(), Box<dyn std::error::Error>>
    {
        let (sender, mut queue) = tokio::sync::mpsc::channel(4);
        let outbox = Outbox::new(Arc::new(sender));
        outbox.backlog().mover = Mover::Worker;
        outbox.send(Message::text("0"));
        outbox.send(Message::text("1"));
        assert!(
            queue.try_recv().is_err(),
            "the worker has not sent them yet"
        );
        assert!(outbox.offer(Message::text("2")), "there is room for it");

        outbox.backlog().mover = Mover::Worker;
        for n in 3..10 {
            outbox.send(Message::text(n.to_string()));
        }
        assert!(!outbox.has_room());
        for n in 0..10 {
            let message = queue.recv().await;
            assert_eq!(message.transpose()?, Some(Message::text(n.to_string())));
        }
        while !outbox.has_room() {
            tokio::task::yield_now().await;
        }
        assert_eq!(outbox.backlog().bytes, 0);
        Ok(())
    }

    /// No kind of broadcast waits for a client that does not read, and that
    /// client is cut off once it has taken nothing for long enough (#1382).
    #[tokio::test(start_paused = true)]
    async fn a_client_that_stops_reading_is_cut_off_and_holds_nobody_up() {
        let (registry, outbox, _rx_stuck, mut rx_ok) = a_stuck_and_a_reading_member().await;
        let started = tokio::time::Instant::now();
        for n in 0..50 {
            registry
                .broadcast_to_channel("lobby", &format!("room {n}"))
                .await;
            registry.broadcast_all(&format!("all {n}")).await;
            registry
                .broadcast_to_channel_except("lobby", &format!("but {n}"), &Uuid::nil())
                .await;
        }
        assert_eq!(started.elapsed(), std::time::Duration::ZERO);
        for n in 0..50 {
            for kind in ["room", "all", "but"] {
                assert_eq!(text(rx_ok.try_recv().ok()), Some(format!("{kind} {n}")));
            }
        }
        let patience =
            std::time::Duration::from_secs(crate::serve::server_constants::ws_slow_client_secs());
        let cut = tokio::time::timeout(patience * 2, outbox.cut_off()).await;
        assert!(cut.is_ok(), "the client that does not read was kept");
        assert!(started.elapsed() >= patience, "it was given no time");
        assert!(outbox.backlog().waiting.is_empty());
    }

    /// A client that falls behind and catches up misses nothing.
    #[tokio::test(start_paused = true)]
    async fn a_slow_client_gets_every_message_in_order() {
        let (registry, outbox, mut rx, _rx_ok) = a_stuck_and_a_reading_member().await;
        for n in 0..20 {
            registry.broadcast_to_channel("lobby", &n.to_string()).await;
        }
        for n in 0..40 {
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            assert_eq!(text(rx.recv().await), Some(n.to_string()));
            // Sent while others wait: it goes behind them.
            if n < 20 {
                registry
                    .broadcast_to_channel("lobby", &(n + 20).to_string())
                    .await;
            }
        }
        let cut = tokio::time::timeout(std::time::Duration::from_secs(60), outbox.cut_off());
        assert!(cut.await.is_err(), "a client that reads was cut off");
        assert!(outbox.has_room());
    }

    /// What a client that does not read may keep in memory is bounded, in
    /// messages and in bytes: past it, it is cut off at once.
    #[tokio::test(start_paused = true)]
    async fn a_full_backlog_cuts_the_client_off_at_once() {
        let large = "x".repeat(BACKLOG_BYTES / 4);
        for (message, sent) in [("small", BACKLOG_MESSAGES + 3), (large.as_str(), 7)] {
            let (registry, outbox, _rx_stuck, _rx_ok) = a_stuck_and_a_reading_member().await;
            for _ in 0..sent {
                registry.broadcast_to_channel("lobby", message).await;
                assert!(outbox.backlog().bytes <= BACKLOG_BYTES);
            }
            let now = std::time::Duration::from_millis(1);
            let cut = tokio::time::timeout(now, outbox.cut_off()).await;
            assert!(cut.is_ok(), "{sent} messages were set aside");
        }
    }

    #[test]
    fn a_websocket_route_matches_its_parameters() {
        let id = crate::serve::tenant::register(std::env::temp_dir().join("ws-routes"));
        crate::serve::tenant::scoped(id, || {
            register_websocket_route("/ws/room/:room_id", "chat#room");
            register_websocket_route("/ws/room/lobby", "chat#lobby");
            let matched = |path: &str| {
                match_websocket_route(path).map(|(route, params)| (route.handler_name, params))
            };
            let seven = HashMap::from([("room_id".to_string(), "7".to_string())]);
            assert_eq!(
                matched("/ws/room/7"),
                Some(("chat#room".to_string(), seven))
            );
            assert_eq!(
                matched("/ws/room/lobby"),
                Some(("chat#lobby".to_string(), HashMap::new()))
            );
            assert_eq!(matched("/ws/room"), None);
            assert_eq!(matched("/ws/room/7/more"), None);
        });
    }

    /// A connection that missed a presence diff is sent the channel's whole
    /// state once it reads again — a diff is never repeated, so its list
    /// would otherwise stay wrong.
    #[tokio::test]
    async fn a_connection_that_missed_a_presence_diff_gets_the_state_later() {
        let registry = WebSocketRegistry::new();
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        let slow = WebSocketConnection::new(Arc::new(tx));
        let id = slow.id;
        registry.register(slow).await;
        registry.join_channel(&id, "lobby").await;

        // The first diff fills its buffer; the second is missed.
        registry.offer_presence_diff("lobby", "diff 1").await;
        registry.offer_presence_diff("lobby", "diff 2").await;
        // Still not reading: it stays owed, and nothing waits.
        registry.settle_presence_owed().await;
        assert_eq!(lock(&registry.presence_owed).len(), 1);

        // It reads again.
        match rx.try_recv().unwrap().unwrap() {
            Message::Text(text) => assert_eq!(text.as_str(), "diff 1"),
            other => panic!("unexpected frame: {other:?}"),
        }
        registry.settle_presence_owed().await;
        match rx.try_recv().expect("the state it was owed").unwrap() {
            Message::Text(text) => assert!(text.contains("presence_state"), "{text}"),
            other => panic!("unexpected frame: {other:?}"),
        }
        assert!(lock(&registry.presence_owed).is_empty());

        // A connection that left the channel, or is gone, is owed nothing.
        registry.offer_presence_diff("lobby", "diff 3").await;
        registry.offer_presence_diff("lobby", "diff 4").await;
        registry.unregister(&id).await;
        registry.settle_presence_owed().await;
        assert!(lock(&registry.presence_owed).is_empty());
    }

    #[tokio::test]
    async fn test_join_channel_idempotent() {
        let registry = WebSocketRegistry::new();
        let conn_id = registered(&registry).await;

        // Join same channel twice
        registry.join_channel(&conn_id, "room:lobby").await;
        registry.join_channel(&conn_id, "room:lobby").await;

        // Should only be in channel once
        let channel_ids = registry.get_channel_ids("room:lobby").await;
        assert_eq!(channel_ids.len(), 1);
    }

    #[tokio::test]
    async fn test_leave_channel() {
        let registry = WebSocketRegistry::new();
        let conn_id = registered(&registry).await;

        // Join then leave
        registry.join_channel(&conn_id, "room:lobby").await;
        registry.leave_channel(&conn_id, "room:lobby").await;

        // Should be empty
        let channel_ids = registry.get_channel_ids("room:lobby").await;
        assert_eq!(channel_ids.len(), 0);
    }

    #[tokio::test]
    async fn test_leave_channel_preserves_other_channels() {
        let registry = WebSocketRegistry::new();
        let conn_id = registered(&registry).await;

        // Join multiple channels
        registry.join_channel(&conn_id, "room:lobby").await;
        registry.join_channel(&conn_id, "room:general").await;

        // Leave one
        registry.leave_channel(&conn_id, "room:lobby").await;

        // Should still be in other channel
        assert_eq!(registry.get_channel_ids("room:lobby").await.len(), 0);
        assert_eq!(registry.get_channel_ids("room:general").await.len(), 1);
    }

    #[tokio::test]
    async fn test_multiple_connections_in_channel() {
        let registry = WebSocketRegistry::new();
        let conn_id1 = registered(&registry).await;
        let conn_id2 = registered(&registry).await;
        let conn_id3 = registered(&registry).await;

        // Three connections join same channel
        registry.join_channel(&conn_id1, "room:lobby").await;
        registry.join_channel(&conn_id2, "room:lobby").await;
        registry.join_channel(&conn_id3, "room:lobby").await;

        let channel_ids = registry.get_channel_ids("room:lobby").await;
        assert_eq!(channel_ids.len(), 3);
        assert!(channel_ids.contains(&conn_id1));
        assert!(channel_ids.contains(&conn_id2));
        assert!(channel_ids.contains(&conn_id3));
    }

    #[tokio::test]
    async fn test_leave_channel_one_of_many() {
        let registry = WebSocketRegistry::new();
        let conn_id1 = registered(&registry).await;
        let conn_id2 = registered(&registry).await;

        // Two connections join
        registry.join_channel(&conn_id1, "room:lobby").await;
        registry.join_channel(&conn_id2, "room:lobby").await;

        // One leaves
        registry.leave_channel(&conn_id1, "room:lobby").await;

        // Other should still be there
        let channel_ids = registry.get_channel_ids("room:lobby").await;
        assert_eq!(channel_ids.len(), 1);
        assert!(channel_ids.contains(&conn_id2));
        assert!(!channel_ids.contains(&conn_id1));
    }

    #[tokio::test]
    async fn test_get_channel_ids_empty_channel() {
        let registry = WebSocketRegistry::new();

        // Non-existent channel should return empty vec
        let channel_ids = registry.get_channel_ids("room:nonexistent").await;
        assert_eq!(channel_ids.len(), 0);
    }

    #[tokio::test]
    async fn test_channel_cleanup_on_last_leave() {
        let registry = WebSocketRegistry::new();
        let conn_id = registered(&registry).await;

        // Join and leave
        registry.join_channel(&conn_id, "room:lobby").await;
        registry.leave_channel(&conn_id, "room:lobby").await;

        // Channel should be cleaned up (empty)
        let channel_ids = registry.get_channel_ids("room:lobby").await;
        assert!(channel_ids.is_empty());
    }

    #[tokio::test]
    async fn test_broadcast_to_channel_membership() {
        let registry = WebSocketRegistry::new();
        let conn_id1 = registered(&registry).await;
        let conn_id2 = registered(&registry).await;
        let conn_id3 = registered(&registry).await;

        // conn1 and conn2 in lobby, conn3 in general
        registry.join_channel(&conn_id1, "room:lobby").await;
        registry.join_channel(&conn_id2, "room:lobby").await;
        registry.join_channel(&conn_id3, "room:general").await;

        // Verify channel membership
        let lobby_ids = registry.get_channel_ids("room:lobby").await;
        let general_ids = registry.get_channel_ids("room:general").await;

        assert_eq!(lobby_ids.len(), 2);
        assert!(lobby_ids.contains(&conn_id1));
        assert!(lobby_ids.contains(&conn_id2));
        assert!(!lobby_ids.contains(&conn_id3));

        assert_eq!(general_ids.len(), 1);
        assert!(general_ids.contains(&conn_id3));
    }

    #[tokio::test]
    async fn test_broadcast_to_channel_except_membership() {
        let registry = WebSocketRegistry::new();
        let conn_id1 = registered(&registry).await;
        let conn_id2 = registered(&registry).await;
        let conn_id3 = registered(&registry).await;

        // All join lobby
        registry.join_channel(&conn_id1, "room:lobby").await;
        registry.join_channel(&conn_id2, "room:lobby").await;
        registry.join_channel(&conn_id3, "room:lobby").await;

        // Verify all are members before broadcast
        let channel_ids = registry.get_channel_ids("room:lobby").await;
        assert_eq!(channel_ids.len(), 3);

        // broadcast_to_channel_except should work without panic
        // (actual message delivery requires real WebSocket connections)
        registry
            .broadcast_to_channel_except("room:lobby", r#"{"msg":"hello"}"#, &conn_id1)
            .await;
    }

    #[tokio::test]
    async fn test_handler_action_from_value_join() {
        let mut hash: HashPairs = HashPairs::default();
        hash.insert(
            HashKey::String("join".into()),
            Value::String("room:lobby".into()),
        );
        let value = Value::Hash(Rc::new(RefCell::new(hash)));

        let action = WebSocketHandlerAction::from_value(&value);
        assert_eq!(action.join, Some("room:lobby".to_string()));
        assert!(action.leave.is_none());
    }

    #[tokio::test]
    async fn test_handler_action_from_value_leave() {
        let mut hash: HashPairs = HashPairs::default();
        hash.insert(
            HashKey::String("leave".into()),
            Value::String("room:lobby".into()),
        );
        let value = Value::Hash(Rc::new(RefCell::new(hash)));

        let action = WebSocketHandlerAction::from_value(&value);
        assert_eq!(action.leave, Some("room:lobby".to_string()));
    }

    #[tokio::test]
    async fn test_handler_action_from_value_broadcast_room() {
        let mut hash: HashPairs = HashPairs::default();
        hash.insert(
            HashKey::String("broadcast_room".into()),
            Value::String(r#"{"msg":"hello"}"#.to_string().into()),
        );
        let value = Value::Hash(Rc::new(RefCell::new(hash)));

        let action = WebSocketHandlerAction::from_value(&value);
        assert_eq!(
            action.broadcast_room,
            Some(r#"{"msg":"hello"}"#.to_string())
        );
    }

    #[tokio::test]
    async fn test_handler_action_from_value_track() {
        let mut track_hash: HashPairs = HashPairs::default();
        track_hash.insert(
            HashKey::String("channel".into()),
            Value::String("room:lobby".into()),
        );
        track_hash.insert(
            HashKey::String("user_id".into()),
            Value::String("user_123".into()),
        );
        track_hash.insert(
            HashKey::String("name".into()),
            Value::String("Alice".into()),
        );

        let mut hash: HashPairs = HashPairs::default();
        hash.insert(
            HashKey::String("track".into()),
            Value::Hash(Rc::new(RefCell::new(track_hash))),
        );
        let value = Value::Hash(Rc::new(RefCell::new(hash)));

        let action = WebSocketHandlerAction::from_value(&value);
        assert!(action.track.is_some());
        let track = action.track.unwrap();
        assert_eq!(track.get("channel"), Some(&"room:lobby".to_string()));
        assert_eq!(track.get("user_id"), Some(&"user_123".to_string()));
        assert_eq!(track.get("name"), Some(&"Alice".to_string()));
    }

    #[tokio::test]
    async fn test_handler_action_from_value_multiple_actions() {
        let mut hash: HashPairs = HashPairs::default();
        hash.insert(
            HashKey::String("join".into()),
            Value::String("room:lobby".into()),
        );
        hash.insert(
            HashKey::String("send".into()),
            Value::String("Welcome!".into()),
        );
        let value = Value::Hash(Rc::new(RefCell::new(hash)));

        let action = WebSocketHandlerAction::from_value(&value);
        assert_eq!(action.join, Some("room:lobby".to_string()));
        assert_eq!(action.send, Some(Message::text("Welcome!")));
    }

    #[test]
    fn a_bytes_is_sent_as_a_binary_frame_and_never_broadcast() -> Result<(), String> {
        soli_stdlib::bytes::register_bytes_class(
            &mut crate::interpreter::environment::Environment::new(),
        );
        let sent = vec![0, 159, 255];
        let mut hash = HashPairs::default();
        for action in ["send", "broadcast", "broadcast_room"] {
            hash.insert(
                HashKey::String(action.into()),
                soli_stdlib::bytes::from_slice(&sent)?,
            );
        }
        let action = WebSocketHandlerAction::from_value(&Value::Hash(Rc::new(RefCell::new(hash))));
        assert_eq!(action.send, Some(Message::Binary(sent)));
        assert_eq!(action.broadcast, None);
        assert_eq!(action.broadcast_room, None);
        Ok(())
    }
}

#[cfg(test)]
mod ws_limit_tests {
    use super::*;

    /// A fresh limiter with its own counters, so these tests never touch the
    /// process-wide one other tests and the server share.
    fn limiter() -> &'static WsConnectionLimiter {
        Box::leak(Box::new(WsConnectionLimiter::new()))
    }

    #[test]
    fn per_ip_cap_holds_and_slots_are_returned_on_drop() {
        // The default per-IP cap is 64; take them all from one address.
        let limiter = limiter();
        let max = crate::serve::server_constants::ws_max_connections_per_ip();
        let slots: Vec<_> = (0..max)
            .map(|i| {
                limiter
                    .try_acquire("203.0.113.7")
                    .unwrap_or_else(|_| panic!("slot {i} should be admitted"))
            })
            .collect();
        assert_eq!(limiter.live_count() as usize, max);

        assert_eq!(
            limiter.try_acquire("203.0.113.7").err(),
            Some(WsAdmission::PerIpFull),
            "the cap must refuse the next socket from the same IP"
        );
        // A different peer is unaffected by one address filling its quota.
        let other = limiter.try_acquire("198.51.100.4");
        assert!(other.is_ok(), "a different IP must still be admitted");

        drop(slots);
        drop(other);
        assert_eq!(
            limiter.live_count(),
            0,
            "every slot must be released when its guard drops"
        );
        // And the address is admitted again once it has hung up.
        assert!(limiter.try_acquire("203.0.113.7").is_ok());
    }

    #[test]
    fn releasing_more_than_acquired_cannot_wrap_the_counter() {
        // A bookkeeping slip must not underflow to u64::MAX, which would lock
        // out every future connection.
        let limiter = limiter();
        limiter.release("203.0.113.9");
        assert_eq!(limiter.live_count(), 0);
        assert!(limiter.try_acquire("203.0.113.9").is_ok());
    }

    #[test]
    fn rate_limiter_allows_a_burst_then_throttles() {
        let burst = crate::serve::server_constants::ws_message_burst();
        let mut limiter = WsRateLimiter::from_config();
        for i in 0..burst {
            assert!(limiter.allow(), "frame {i} of the burst must pass");
        }
        assert!(
            !limiter.allow(),
            "a flood past the burst allowance must be refused"
        );
    }

    #[test]
    fn rate_limiter_refills_over_time() {
        let mut limiter = WsRateLimiter::from_config();
        while limiter.allow() {}
        // Hand-wind the clock rather than sleeping: one second of refill at the
        // configured rate must hand back at least one token.
        limiter.last = web_time::Instant::now() - std::time::Duration::from_secs(1);
        assert!(limiter.allow(), "tokens must refill as time passes");
    }
}
