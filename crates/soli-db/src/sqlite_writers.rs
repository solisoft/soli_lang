//! SQLite writes that share a commit.
//!
//! SQLite has one writer at a time, and on a disk the commit is most of what an
//! insert holds the lock for: 10 µs alone, 4 µs as one of four in the same
//! transaction. When several threads are writing, those that come next therefore
//! wait here instead of at SQLite's lock, and the first that is done runs all of
//! theirs in one transaction.
//!
//! Nothing changes for the caller. [`Writers::write`] returns once the write is
//! committed, or refused. A statement SQLite refuses leaves the others of its
//! group alone, and a group that cannot be committed is run again one write at
//! a time, so that each gets the answer it would have had by itself. Two
//! threads that write go straight to SQLite: with so few there is no group to
//! make, and waiting here would only cost them time.

use super::pool::{Manager, Pool, Pooled};
use std::any::Any;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

/// How many threads write by themselves while there is no crowd.
const ALONE: usize = 2;
/// A third writer makes a crowd, which is over when this many writes in a row
/// found fewer. In a crowd one thread writes and all the others make a group:
/// a second one that writes by itself takes a commit from each of them.
const CROWD: usize = 64;
/// The most writes one transaction takes.
const GROUP: usize = if cfg!(test) { 4 } else { 64 };
/// How many groups a thread commits for others before one of them takes over:
/// its own request is waiting for its answer.
const ROUNDS: usize = if cfg!(test) { 2 } else { 8 };

/// The writers of one database.
#[derive(Default)]
pub(crate) struct Writers {
    queue: Mutex<Queue>,
}

#[derive(Default)]
struct Queue {
    /// The threads that are writing. While somebody waits there is one at least,
    /// and it looks here when it is done.
    writing: usize,
    /// Whether one of them writes for those who wait.
    led: bool,
    waiting: Vec<Arc<Ticket>>,
    /// How many writes the last crowd still counts for.
    crowd: usize,
}

/// What a waiting thread is told.
const WAIT: u8 = 0;
const DONE: u8 = 1;
const LEAD: u8 = 2;

/// A write that waits for its turn.
struct Ticket {
    job: *const (dyn Job + 'static),
    told: AtomicU8,
    thread: std::thread::Thread,
}

// SAFETY: `job` is `Sync`, and only read through `Ticket::job`, whose caller
// upholds that its owner is still waiting.
unsafe impl Send for Ticket {}
unsafe impl Sync for Ticket {}

impl Ticket {
    fn new(job: &dyn Job) -> Self {
        let job: *const (dyn Job + '_) = job;
        Self {
            // SAFETY: only the lifetime changes. `Ticket::job` says when the
            // pointer may be read.
            job: unsafe { std::mem::transmute::<*const (dyn Job + '_), *const dyn Job>(job) },
            told: AtomicU8::new(WAIT),
            thread: std::thread::current(),
        }
    }

    /// The write itself.
    ///
    /// # Safety
    ///
    /// Before [`Ticket::tell`] only: the thread that owns the write stays in
    /// [`Ticket::wait`], and the write on its stack, until then.
    unsafe fn job(&self) -> &dyn Job {
        &*self.job
    }

    fn wait(&self) -> u8 {
        loop {
            match self.told.load(Ordering::Acquire) {
                WAIT => std::thread::park(),
                told => return told,
            }
        }
    }

    fn tell(&self, what: u8) {
        self.told.store(what, Ordering::Release);
        self.thread.unpark();
    }
}

/// The connection of a pool whose manager opens SQLite databases.
pub(crate) trait Database: Manager<Conn = rusqlite::Connection> {}
impl<M: Manager<Conn = rusqlite::Connection>> Database for M {}

/// A write, whatever it answers. It may run more than once: a run whose
/// transaction is rolled back never happened.
trait Job: Sync {
    /// False when it panicked, which leaves its transaction in doubt.
    fn run(&self, conn: &mut rusqlite::Connection) -> bool;
    fn refuse(&self, error: &str);
}

type Answer<T> = Result<Result<T, String>, Box<dyn Any + Send>>;

struct Write<F, T> {
    statement: F,
    answer: Mutex<Option<Answer<T>>>,
}

impl<F, T> Write<F, T> {
    fn answer(&self) -> MutexGuard<'_, Option<Answer<T>>> {
        self.answer.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl<F, T> Job for Write<F, T>
where
    F: Fn(&mut rusqlite::Connection) -> Result<T, String> + Sync,
    T: Send,
{
    fn run(&self, conn: &mut rusqlite::Connection) -> bool {
        let answer = catch_unwind(AssertUnwindSafe(|| (self.statement)(conn)));
        let ran = answer.is_ok();
        *self.answer() = Some(answer);
        ran
    }

    fn refuse(&self, error: &str) {
        *self.answer() = Some(Ok(Err(error.to_string())));
    }
}

impl Writers {
    /// Run one statement that writes, and return once it is committed.
    ///
    /// `statement` must be a single write: SQLite undoes one it refuses, and
    /// nothing here would undo the first of two. It may run on another thread,
    /// with another connection of `pool`, and more than once.
    pub(crate) fn write<M: Database, T: Send>(
        &self,
        pool: &Pool<M>,
        statement: impl Fn(&mut rusqlite::Connection) -> Result<T, String> + Sync,
    ) -> Result<T, String> {
        let write = Write {
            statement,
            answer: Mutex::new(None),
        };
        let ticket = {
            let mut queue = self.queue();
            if queue.must_wait() {
                let ticket = Arc::new(Ticket::new(&write));
                queue.waiting.push(Arc::clone(&ticket));
                Some(ticket)
            } else {
                queue.writing += 1;
                None
            }
        };
        match ticket.map(|ticket| ticket.wait()) {
            None => self.run(pool, &write, false),
            Some(LEAD) => self.run(pool, &write, true),
            Some(_) => {}
        }
        let answer = write.answer().take();
        match answer {
            Some(Ok(answer)) => answer,
            Some(Err(panic)) => std::panic::resume_unwind(panic),
            None => Err("sqlite: the write was given no answer".to_string()),
        }
    }

    fn queue(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Commit `own`, then what came meanwhile unless another thread sees to it.
    /// The caller is counted in `writing`, and `leads` when it was told to.
    fn run<M: Database>(&self, pool: &Pool<M>, own: &dyn Job, mut leads: bool) {
        let mut conn: Pooled<M> = match pool.get() {
            Ok(conn) => conn,
            Err(e) => {
                let error = format!("sqlite checkout: {e}");
                own.refuse(&error);
                return self.give_up(&error, leads);
            }
        };
        own.run(&mut conn);
        for _ in 0..ROUNDS {
            let group: Vec<Arc<Ticket>> = {
                let mut queue = self.queue();
                // Another thread still writes by itself: it sees to those who
                // wait. Group after group from here, the lock would be taken
                // again before that thread has seen it free.
                if queue.waiting.is_empty() || (!leads && queue.writing > 1) {
                    return queue.leave(leads);
                }
                queue.led = true;
                leads = true;
                let size = queue.waiting.len().min(GROUP);
                queue.waiting.drain(..size).collect()
            };
            {
                // SAFETY: these are told once this block has let go of them.
                let jobs: Vec<&dyn Job> = group.iter().map(|t| unsafe { t.job() }).collect();
                run_together(&mut conn, &jobs);
            }
            for ticket in &group {
                ticket.tell(DONE);
            }
        }
        // The next one needs a connection too.
        drop(conn);
        let mut queue = self.queue();
        if queue.waiting.is_empty() {
            queue.leave(leads);
        } else {
            // It takes this thread's place, for itself and for the others.
            queue.waiting.remove(0).tell(LEAD);
        }
    }

    /// There is no connection to be had, and looking for one took its time: the
    /// others would each wait as long again. Another thread that writes has one,
    /// and sees to them.
    fn give_up(&self, error: &str, leads: bool) {
        let waiting = {
            let mut queue = self.queue();
            queue.leave(leads);
            if queue.writing > 0 {
                return;
            }
            std::mem::take(&mut queue.waiting)
        };
        for ticket in waiting {
            // SAFETY: told on the next line.
            unsafe { ticket.job() }.refuse(error);
            ticket.tell(DONE);
        }
    }
}

impl Queue {
    /// Whether a thread that comes to write waits for a group.
    fn must_wait(&mut self) -> bool {
        self.crowd = if self.writing + self.waiting.len() >= ALONE {
            CROWD
        } else {
            self.crowd.saturating_sub(1)
        };
        let alone = if self.crowd > 0 { 1 } else { ALONE };
        self.led || self.writing >= alone
    }

    /// A thread has done its writing, for others too when it `leads`.
    fn leave(&mut self, leads: bool) {
        self.writing -= 1;
        if leads {
            self.led = false;
        }
    }
}

/// Run `jobs` in one transaction, or each by itself when it does not hold.
fn run_together(conn: &mut rusqlite::Connection, jobs: &[&dyn Job]) {
    if let [job] = jobs {
        job.run(conn);
        return;
    }
    let execute = |conn: &rusqlite::Connection, sql: &str| {
        let mut statement = conn.prepare_cached(sql)?;
        statement.execute([]).map(|_| ())
    };
    let refuse = |error: String| jobs.iter().for_each(|job| job.refuse(&error));
    // The write lock did not come free in the time a writer waits for it.
    if let Err(e) = execute(conn, "BEGIN IMMEDIATE") {
        return refuse(format!("sqlite BEGIN: {e}"));
    }
    // A constraint that rolls back ends the transaction, and takes the writes
    // before it along.
    let whole = jobs
        .iter()
        .all(|job| job.run(conn) && !conn.is_autocommit());
    if whole && execute(conn, "COMMIT").is_ok() {
        return;
    }
    if !conn.is_autocommit() {
        if let Err(e) = conn.execute_batch("ROLLBACK") {
            return refuse(format!("sqlite ROLLBACK: {e}"));
        }
    }
    for job in jobs {
        job.run(conn);
    }
}

#[cfg(test)]
#[path = "sqlite_writers_tests.rs"]
mod tests;
