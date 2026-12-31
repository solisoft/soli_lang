//! Worker Pool Management
//!
//! This module provides worker pool management structures including:
//! - Hot reload version counters (shared between file watcher and workers)
//! - A single shared request queue drained by all workers

use crossbeam_channel as channel;
use std::sync::atomic::AtomicU64;
use std::sync::Arc;

use std::time::Duration;

use super::worker_io::Lanes;
use super::ws_mailbox::Turns;
use super::{WebSocketEventData, WsMailbox};
use tokio::sync::oneshot;
use tokio::time::Instant;

pub(crate) struct QueuedRequest {
    pub(super) data: super::RequestData,
    pub(super) admission: Option<(Instant, oneshot::Sender<()>)>,
}

/// Hot reload version counters - shared between file watcher and workers.
/// Workers periodically check if versions changed and reload accordingly.
pub(crate) struct HotReloadVersions {
    /// Bumped (after the per-kind counters, with Release ordering) whenever
    /// ANY of the counters below changes. Workers check this one counter
    /// per loop tick and only scan the individual versions when it moved,
    /// instead of eight Acquire loads per tick.
    pub generation: AtomicU64,
    /// Incremented when controllers change
    pub controllers: AtomicU64,
    /// Incremented when middleware changes
    pub middleware: AtomicU64,
    /// Incremented when views change
    pub views: AtomicU64,
    /// Incremented when static files (CSS, JS) change
    pub static_files: AtomicU64,
    /// Incremented when routes.sl changes
    pub routes: AtomicU64,
    /// Incremented when view helpers change
    pub helpers: AtomicU64,
    /// Incremented when models change
    pub models: AtomicU64,
    /// Incremented when app/jobs/*_job.sl files change
    pub jobs: AtomicU64,
    /// Incremented when a `config/locales/*.yml` file changes. Each worker
    /// reloads the translations for its own application (the store is per
    /// tenant, so the watcher thread cannot do it for them).
    pub locales: AtomicU64,
}

impl HotReloadVersions {
    pub(crate) fn new() -> Self {
        Self {
            generation: AtomicU64::new(0),
            controllers: AtomicU64::new(0),
            middleware: AtomicU64::new(0),
            views: AtomicU64::new(0),
            static_files: AtomicU64::new(0),
            routes: AtomicU64::new(0),
            helpers: AtomicU64::new(0),
            models: AtomicU64::new(0),
            jobs: AtomicU64::new(0),
            locales: AtomicU64::new(0),
        }
    }
}

/// A single shared request queue drained by every worker.
///
/// crossbeam's bounded channel is multi-producer / multi-consumer: each worker
/// clones the same receiver and competes to pull the next request. Whichever
/// worker is free grabs it, so a request is never stranded behind a worker
/// parked in a slow handler while siblings sit idle.
///
/// This replaces an earlier per-worker design (one private channel per worker,
/// round-robin sends across them). That design avoided receiver contention but
/// caused head-of-line blocking: a request was committed to worker
/// `counter % N` at enqueue time regardless of whether that worker was busy, so
/// it could wait seconds in a busy worker's private queue even when other
/// workers were idle. The in-handler access-log timer only starts once a worker
/// dequeues, so that queue wait was invisible in the logs (fast "Nms" line, slow
/// wall-clock). A single shared queue removes the stranding entirely; receiver
/// contention on crossbeam's bounded MPMC is negligible at our request rates.
pub(crate) struct WorkerQueues {
    sender: channel::Sender<QueuedRequest>,
    receiver: channel::Receiver<QueuedRequest>,
    lanes: Lanes,
}

impl WorkerQueues {
    pub(crate) fn new(num_workers: usize, capacity_per_worker: usize) -> Self {
        // Keep the same total backpressure capacity as the old per-worker
        // queues (num_workers * capacity_per_worker), just in one shared buffer.
        let (sender, receiver) = channel::bounded(num_workers * capacity_per_worker);
        Self {
            sender,
            receiver,
            lanes: Lanes::default(),
        }
    }

    /// `count` workers read connections of their own. They run the events of
    /// `sockets` too, when there are some for them. See `worker_io`.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn with_lanes(
        mut self,
        count: usize,
        sockets: Option<&channel::Receiver<Arc<WsMailbox>>>,
    ) -> Self {
        self.lanes = Lanes::start(count, &self.receiver, sockets);
        self
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn lanes(&self) -> &Lanes {
        &self.lanes
    }

    /// Get a sender into the shared queue. Cloning a crossbeam `Sender` is cheap.
    pub(crate) fn get_sender(&self, timeout: Option<Duration>) -> WorkerSender {
        WorkerSender {
            sender: self.sender.clone(),
            timeout,
            lanes: self.lanes.clone(),
        }
    }

    /// Where the WebSockets wait for a worker: `shared`, or the worker that
    /// reads them.
    pub(super) fn ws_turns(&self, shared: channel::Sender<Arc<WsMailbox>>) -> WsTurns {
        WsTurns {
            shared,
            lanes: self.lanes.clone(),
        }
    }

    /// Get a receiver for a worker. Every worker shares the one queue, so the
    /// returned receivers are clones of the same channel end; `worker_id` is
    /// accepted for call-site symmetry but does not select a private queue.
    pub(crate) fn get_receiver(&self, _worker_id: usize) -> channel::Receiver<QueuedRequest> {
        self.receiver.clone()
    }
}

/// A sender into the shared worker queue.
#[derive(Clone)]
pub(crate) struct WorkerSender {
    pub(super) timeout: Option<Duration>,
    sender: channel::Sender<QueuedRequest>,
    pub(super) lanes: Lanes,
}

impl WorkerSender {
    pub(super) fn queue_stats(&self) -> (usize, usize) {
        // With a limit on the wait, every request goes through this queue.
        let (waiting, room) = match self.timeout {
            Some(_) => (0, 0),
            None => self.lanes.queue_stats(),
        };
        (
            waiting + self.sender.len(),
            room + self.sender.capacity().expect("bounded worker queue"),
        )
    }

    /// Non-blocking try_send - returns the data back if the queue is full.
    /// Used from async context to avoid blocking tokio worker threads.
    #[allow(clippy::result_large_err)]
    pub(crate) fn try_send(
        &self,
        data: QueuedRequest,
    ) -> Result<(), channel::TrySendError<QueuedRequest>> {
        self.sender.try_send(data)?;
        self.lanes.wake_one();
        Ok(())
    }
}

/// Where a WebSocket with events waits for a worker.
#[derive(Clone)]
pub(crate) struct WsTurns {
    shared: channel::Sender<Arc<WsMailbox>>,
    lanes: Lanes,
}

impl Turns<WebSocketEventData> for WsTurns {
    fn try_send(
        &self,
        socket: Arc<WsMailbox>,
    ) -> Result<(), channel::TrySendError<Arc<WsMailbox>>> {
        let Some(socket) = self.lanes.keep_socket(socket) else {
            return Ok(());
        };
        self.shared.try_send(socket)?;
        self.lanes.wake_one_for_sockets();
        Ok(())
    }
}
