//! `worker_io` on wasm32, where one request is served per invocation: there
//! is no connection to read, no worker, and no [`Lane`] that could exist.

use std::sync::Arc;

use tokio::sync::oneshot;

use super::websocket::Outbox;
use super::{RequestData, WorkerResponse, WsMailbox};

pub(super) enum Lane {}

pub(super) fn current() -> Option<Arc<Lane>> {
    None
}

pub(super) fn answer(to: oneshot::Sender<WorkerResponse>, answer: WorkerResponse) {
    // ignored: the client is gone
    let _ = to.send(answer);
}

#[derive(Clone, Copy)]
pub(super) struct HomeId;

impl HomeId {
    pub(super) fn here() -> Self {
        Self
    }

    pub(super) fn flushes(self, _outbox: &Outbox) -> bool {
        false
    }

    pub(super) fn flush_soon(self) {}
}

#[derive(Clone, Default)]
pub(super) struct Lanes;

impl Lanes {
    pub(super) fn are_used(&self) -> bool {
        false
    }

    pub(super) fn keep(&self, data: RequestData) -> Option<RequestData> {
        Some(data)
    }

    pub(super) fn keep_socket(&self, socket: Arc<WsMailbox>) -> Option<Arc<WsMailbox>> {
        Some(socket)
    }

    pub(super) fn wake_one(&self) {}

    pub(super) fn wake_one_for_sockets(&self) {}

    pub(super) fn queue_stats(&self) -> (usize, usize) {
        (0, 0)
    }
}
