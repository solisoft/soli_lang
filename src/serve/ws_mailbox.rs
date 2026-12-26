//! One socket's events, handled one at a time and in the order they came.
//!
//! The realtime workers share one queue. When it held the events themselves,
//! two messages of one socket ran on two workers at once, and the replies left
//! in whichever order the handlers finished. The queue now holds *turns*: a
//! socket's events wait in its own mailbox, and the mailbox is in the shared
//! queue at most once, so one worker at a time has the socket. Any free worker
//! takes the next turn: a slow handler holds up its own socket and no other,
//! which pinning sockets to workers would not give.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard};

use crossbeam_channel::{Sender, TrySendError};

/// How many messages of one socket, and how many bytes of them, may wait for
/// their turn. Past either, the socket is not read until there is room.
const WAITING_MESSAGES: usize = 64;
const WAITING_BYTES: usize = 1024 * 1024;

/// Events a worker handles before it gives the other sockets their turn.
const TURN: usize = 16;

/// Where a socket with events waits for a worker.
pub(super) trait Turns<T> {
    /// Put the socket behind the others. Never waits for room.
    fn try_send(&self, socket: Arc<Mailbox<T>>) -> Result<(), TrySendError<Arc<Mailbox<T>>>>;
}

impl<T> Turns<T> for Sender<Arc<Mailbox<T>>> {
    fn try_send(&self, socket: Arc<Mailbox<T>>) -> Result<(), TrySendError<Arc<Mailbox<T>>>> {
        Sender::try_send(self, socket)
    }
}

pub(super) struct Mailbox<T>(Mutex<State<T>>);

struct State<T> {
    waiting: VecDeque<(T, usize)>,
    bytes: usize,
    /// In the shared queue, or with a worker.
    scheduled: bool,
}

impl<T> Mailbox<T> {
    pub(super) fn new() -> Arc<Self> {
        Arc::new(Self(Mutex::new(State {
            waiting: VecDeque::new(),
            bytes: 0,
            scheduled: false,
        })))
    }

    fn state(&self) -> MutexGuard<'_, State<T>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Put `event` behind the socket's others, and the socket in `turns` when
    /// it is not there. `size` is a message's payload; `None` is the opening or
    /// the end of the connection, which waits for no room: the application
    /// hears of a disconnect however far behind it is.
    pub(super) fn try_post(
        self: &Arc<Self>,
        event: T,
        size: Option<usize>,
        turns: &impl Turns<T>,
    ) -> Result<(), TrySendError<T>> {
        let mut state = self.state();
        let bytes = state.bytes.saturating_add(size.unwrap_or(0));
        // One message always fits, whatever its size.
        let full = state.waiting.len() >= WAITING_MESSAGES
            || (bytes > WAITING_BYTES && !state.waiting.is_empty());
        if full && size.is_some() {
            return Err(TrySendError::Full(event));
        }
        if !state.scheduled {
            // The worker that takes it waits for this lock, then finds `event`.
            match turns.try_send(self.clone()) {
                Ok(()) => state.scheduled = true,
                Err(TrySendError::Full(_)) => return Err(TrySendError::Full(event)),
                Err(TrySendError::Disconnected(_)) => {
                    return Err(TrySendError::Disconnected(event))
                }
            }
        }
        state.bytes = bytes;
        state.waiting.push_back((event, size.unwrap_or(0)));
        Ok(())
    }

    /// The next event, or none and the turn is over.
    fn next(&self) -> Option<T> {
        let mut state = self.state();
        let Some((event, size)) = state.waiting.pop_front() else {
            state.scheduled = false;
            return None;
        };
        state.bytes -= size;
        Some(event)
    }

    /// Take the socket's turn. Returns how many events were handled.
    pub(super) fn run(
        self: &Arc<Self>,
        turns: &impl Turns<T>,
        mut handle: impl FnMut(&T),
    ) -> usize {
        let _on_panic = LetGo(self);
        let mut handled = 0;
        while let Some(event) = self.next() {
            handle(&event);
            handled += 1;
            // With no room at the back of the queue the turn goes on: a worker
            // that waited for some could be the one that has to make it.
            if handled % TURN == 0 && turns.try_send(self.clone()).is_ok() {
                break;
            }
        }
        handled
    }
}

/// A worker that panics does not keep the socket: its next event asks for a
/// turn again.
struct LetGo<'a, T>(&'a Mailbox<T>);

impl<T> Drop for LetGo<'_, T> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.0.state().scheduled = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossbeam_channel::bounded;

    #[test]
    fn a_socket_is_in_the_queue_once_and_keeps_its_order() {
        let (turns, queue) = bounded(8);
        let mailbox = Mailbox::new();
        for n in 0..5 {
            assert!(mailbox.try_post(n, Some(1), &turns).is_ok());
        }
        assert_eq!(queue.len(), 1);

        let mut seen = Vec::new();
        for turn in queue.try_iter() {
            // What arrives during the turn is handled in it.
            turn.run(&turns, |n| {
                seen.push(*n);
                if *n == 0 {
                    assert!(mailbox.try_post(5, Some(1), &turns).is_ok());
                }
            });
        }
        assert_eq!(seen, [0, 1, 2, 3, 4, 5]);

        assert!(mailbox.try_post(6, Some(1), &turns).is_ok());
        assert_eq!(queue.len(), 1, "a finished turn can be asked for again");
    }

    #[test]
    fn many_workers_keep_the_order_of_every_socket() {
        const SOCKETS: usize = 20;
        const EVENTS: usize = 500;
        let (turns, queue) = bounded::<Arc<Mailbox<(usize, usize)>>>(4);
        let seen: Vec<Mutex<Vec<usize>>> = (0..SOCKETS).map(|_| Mutex::default()).collect();
        let left = std::sync::atomic::AtomicUsize::new(SOCKETS * EVENTS);
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    while left.load(std::sync::atomic::Ordering::Acquire) > 0 {
                        let Ok(turn) = queue.try_recv() else {
                            std::thread::yield_now();
                            continue;
                        };
                        turn.run(&turns, |(socket, n)| {
                            let mut seen = seen[*socket].lock().unwrap_or_else(|e| e.into_inner());
                            seen.push(*n);
                            left.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
                        });
                    }
                });
            }
            for socket in 0..SOCKETS {
                let turns = &turns;
                scope.spawn(move || {
                    let mailbox = Mailbox::new();
                    for n in 0..EVENTS {
                        while mailbox.try_post((socket, n), Some(1), turns).is_err() {
                            std::thread::yield_now();
                        }
                    }
                });
            }
        });
        for one in seen {
            let one = one.into_inner().unwrap_or_else(|e| e.into_inner());
            assert_eq!(one, (0..EVENTS).collect::<Vec<_>>());
        }
    }

    #[test]
    fn a_full_mailbox_refuses_messages_but_not_the_end_of_the_connection() {
        let (turns, queue) = bounded(1);
        let mailbox = Mailbox::new();
        // Larger than all the room there is, and alone: it fits.
        assert!(mailbox
            .try_post("big", Some(WAITING_BYTES * 2), &turns)
            .is_ok());
        let refused = mailbox.try_post("next", Some(1), &turns);
        assert!(matches!(refused, Err(TrySendError::Full("next"))));
        assert!(mailbox.try_post("disconnect", None, &turns).is_ok());

        let mut seen = Vec::new();
        for turn in queue.try_iter() {
            turn.run(&turns, |event| seen.push(*event));
        }
        assert_eq!(seen, ["big", "disconnect"]);
        assert!(mailbox.try_post("later", Some(1), &turns).is_ok());
    }

    #[test]
    fn a_busy_socket_gives_the_others_their_turn() {
        let (turns, queue) = bounded(2);
        let busy = Mailbox::new();
        for n in 0..TURN + 1 {
            assert!(busy.try_post(n, Some(1), &turns).is_ok());
        }
        assert_eq!(queue.recv().map(|turn| turn.run(&turns, |_| {})), Ok(TURN));
        assert_eq!(queue.recv().map(|turn| turn.run(&turns, |_| {})), Ok(1));
        assert!(queue.is_empty());
    }

    #[test]
    fn a_panic_does_not_keep_the_socket() {
        let (turns, queue) = bounded(2);
        let mailbox = Mailbox::new();
        assert!(mailbox.try_post(1, Some(1), &turns).is_ok());
        assert!(mailbox.try_post(2, Some(1), &turns).is_ok());
        let turn = queue.recv();
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            turn.map(|turn| turn.run(&turns, |_| panic!("the handler's")))
        }));
        assert!(panicked.is_err());

        assert!(mailbox.try_post(3, Some(1), &turns).is_ok());
        let mut seen = Vec::new();
        for turn in queue.try_iter() {
            turn.run(&turns, |n| seen.push(*n));
        }
        assert_eq!(seen, [2, 3]);
    }
}
