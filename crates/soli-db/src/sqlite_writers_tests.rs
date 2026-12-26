//! What each writer is answered, and how many commits it took.

use super::*;
use std::sync::atomic::AtomicUsize;
use std::sync::mpsc;
use std::time::Duration;

type Done = Result<(), Box<dyn std::error::Error>>;

/// Opens one database file, and counts its commits.
struct File {
    path: std::path::PathBuf,
    commits: Arc<AtomicUsize>,
    _dir: tempfile::TempDir,
}

impl Manager for File {
    type Conn = rusqlite::Connection;

    fn connect(&self) -> Result<rusqlite::Connection, String> {
        let open = || {
            let mut conn = rusqlite::Connection::open(&self.path)?;
            conn.execute_batch(
                "PRAGMA journal_mode = WAL; PRAGMA foreign_keys = ON; PRAGMA synchronous = NORMAL",
            )?;
            conn.busy_timeout(Duration::from_millis(300))?;
            let commits = Arc::clone(&self.commits);
            conn.commit_hook(Some(move || {
                commits.fetch_add(1, Ordering::Relaxed);
                false
            }))?;
            Ok(conn)
        };
        open().map_err(|e: rusqlite::Error| e.to_string())
    }

    fn ping(&self, _conn: &mut rusqlite::Connection) -> bool {
        true
    }
}

const TABLES: &str = "
    CREATE TABLE notes (id INTEGER PRIMARY KEY, text TEXT NOT NULL UNIQUE);
    CREATE TABLE strict_notes (text TEXT UNIQUE ON CONFLICT ROLLBACK);
    CREATE TABLE replies (
        note INTEGER REFERENCES notes (id) DEFERRABLE INITIALLY DEFERRED
    );";

fn database(connections: usize) -> Result<Pool<File>, Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let file = File {
        path: dir.path().join("app.db"),
        commits: Arc::default(),
        _dir: dir,
    };
    let pool = Pool::new(file, connections, Duration::from_millis(100), None);
    pool.get()?.execute_batch(TABLES)?;
    pool.manager().commits.store(0, Ordering::Relaxed);
    Ok(pool)
}

fn commits(pool: &Pool<File>) -> usize {
    pool.manager().commits.load(Ordering::Relaxed)
}

fn texts(pool: &Pool<File>) -> Result<Vec<String>, Box<dyn std::error::Error>> {
    let conn = pool.get()?;
    let mut rows = conn.prepare("SELECT text FROM notes ORDER BY text")?;
    let texts = rows.query_map([], |row| row.get(0))?;
    Ok(texts.collect::<Result<_, _>>()?)
}

fn insert(
    table: &str,
    text: &str,
) -> impl Fn(&mut rusqlite::Connection) -> Result<String, String> + Sync {
    let sql = format!("INSERT INTO {table} (text) VALUES (?) RETURNING text");
    let text = text.to_string();
    move |conn| {
        conn.query_row(&sql, [&text], |row| row.get(0))
            .map_err(|e| e.to_string())
    }
}

/// Wait for the queue to be in the state a test needs.
fn until(writers: &Writers, ready: impl Fn(&Queue) -> bool) {
    let started = std::time::Instant::now();
    while !ready(&writers.queue()) {
        assert!(started.elapsed() < Duration::from_secs(20), "still waiting");
        std::thread::yield_now();
    }
}

/// A write that ends when it is told to, or when its test has failed.
fn held(
    go: &Mutex<mpsc::Receiver<()>>,
) -> impl Fn(&mut rusqlite::Connection) -> Result<(), String> + Sync + '_ {
    |_| {
        let go = go.lock().map_err(|e| e.to_string())?;
        go.recv().map_err(|e| e.to_string())
    }
}

/// `statements`, each from a thread of its own, all waiting for the same
/// commit. Their answers, in the same order.
fn at_once<T: Send, F>(
    writers: &Writers,
    pool: &Pool<File>,
    statements: &[F],
) -> Vec<std::thread::Result<Result<T, String>>>
where
    F: Fn(&mut rusqlite::Connection) -> Result<T, String> + Sync,
{
    let (go, wait) = mpsc::channel::<()>();
    let wait = Mutex::new(wait);
    std::thread::scope(|scope| {
        let go = go;
        // As many as write by themselves, and these write nothing until all of
        // the others wait.
        let first = [(); ALONE].map(|()| scope.spawn(|| writers.write(pool, held(&wait))));
        until(writers, |queue| queue.writing == ALONE);
        let mut waiting = Vec::new();
        for statement in statements {
            waiting.push(scope.spawn(move || writers.write(pool, statement)));
            until(writers, |queue| queue.waiting.len() == waiting.len());
        }
        for _ in &first {
            assert!(go.send(()).is_ok());
        }
        for one in first {
            assert!(matches!(one.join(), Ok(Ok(()))));
        }
        waiting.into_iter().map(|one| one.join()).collect()
    })
}

fn nobody_writes(writers: &Writers) -> bool {
    let queue = writers.queue();
    queue.writing == 0 && !queue.led && queue.waiting.is_empty()
}

/// The answers of [`at_once`] when none of them panicked.
fn answers<T>(joined: Vec<std::thread::Result<Result<T, String>>>) -> Vec<Result<T, String>> {
    let unwound = || Err("panicked".to_string());
    joined
        .into_iter()
        .map(|one| one.unwrap_or_else(|_| unwound()))
        .collect()
}

#[test]
fn those_who_wait_share_one_commit() -> Done {
    let (pool, writers) = (database(4)?, Writers::default());
    assert_eq!(writers.write(&pool, insert("notes", "z"))?, "z");
    assert_eq!(commits(&pool), 1);

    let statements = ["a", "b", "c", "d"].map(|text| insert("notes", text));
    let answered = answers(at_once(&writers, &pool, &statements));
    assert_eq!(answered, ["a", "b", "c", "d"].map(|t| Ok(t.to_string())));
    assert_eq!(commits(&pool), 2);
    assert_eq!(texts(&pool)?, ["a", "b", "c", "d", "z"]);
    // Nobody is left to wait for.
    assert!(nobody_writes(&writers));
    Ok(())
}

/// Two writes that end only once both have begun: it takes two threads that
/// write by themselves.
fn two_by_themselves(writers: &Writers, pool: &Pool<File>) {
    let begun = std::sync::Barrier::new(ALONE);
    std::thread::scope(|scope| {
        let write = || writers.write(pool, |_| Ok(begun.wait().is_leader()));
        let threads = [(); ALONE].map(|()| scope.spawn(write));
        let leaders = answers(threads.map(|thread| thread.join()).into());
        assert_eq!(leaders.iter().filter(|one| **one == Ok(true)).count(), 1);
    });
    assert!(nobody_writes(writers));
}

#[test]
fn two_writers_wait_for_each_other_only_after_a_crowd() -> Done {
    let (pool, writers) = (database(ALONE)?, Writers::default());
    two_by_themselves(&writers, &pool);
    assert_eq!(writers.queue().crowd, 0);

    at_once(&writers, &pool, &[insert("notes", "a")]);
    assert_eq!(writers.queue().crowd, CROWD);
    let (go, wait) = mpsc::channel::<()>();
    let wait = Mutex::new(wait);
    std::thread::scope(|scope| {
        let go = go;
        let first = scope.spawn(|| writers.write(&pool, held(&wait)));
        until(&writers, |queue| queue.writing == 1);
        let second = scope.spawn(|| writers.write(&pool, insert("notes", "b")));
        until(&writers, |queue| queue.waiting.len() == 1);
        assert!(go.send(()).is_ok());
        assert!(matches!(first.join(), Ok(Ok(()))));
        assert!(matches!(second.join(), Ok(Ok(_))));
    });

    // Two writes since the crowd.
    for left in (0..CROWD - 2).rev() {
        writers.write(&pool, |_| Ok(()))?;
        assert_eq!(writers.queue().crowd, left);
    }
    two_by_themselves(&writers, &pool);
    assert_eq!(texts(&pool)?, ["a", "b"]);
    Ok(())
}

#[test]
fn a_long_queue_is_handed_over() -> Done {
    let (pool, writers) = (database(ALONE)?, Writers::default());
    // Two groups of four from the first thread; the next one takes the lead,
    // writes its own, then the two that are left.
    let names: Vec<String> = (10..21).map(|n| n.to_string()).collect();
    let statements: Vec<_> = names.iter().map(|text| insert("notes", text)).collect();
    let answered = answers(at_once(&writers, &pool, &statements));
    assert_eq!(answered, names.iter().cloned().map(Ok).collect::<Vec<_>>());
    assert_eq!(commits(&pool), 4);
    assert_eq!(texts(&pool)?, names);
    assert!(nobody_writes(&writers));
    Ok(())
}

/// It would find the lock taken by group after group, until it gives up.
#[test]
fn no_group_goes_before_a_thread_that_writes_by_itself() -> Done {
    let (pool, writers) = (database(ALONE)?, Writers::default());
    let (go, wait) = mpsc::channel::<()>();
    let (go_on, wait_on) = mpsc::channel::<()>();
    let (wait, wait_on) = (Mutex::new(wait), Mutex::new(wait_on));
    std::thread::scope(|scope| {
        let (go, go_on) = (go, go_on);
        let first = scope.spawn(|| writers.write(&pool, held(&wait)));
        let second = scope.spawn(|| writers.write(&pool, held(&wait_on)));
        until(&writers, |queue| queue.writing == ALONE);
        let third = scope.spawn(|| writers.write(&pool, insert("notes", "a")));
        until(&writers, |queue| queue.waiting.len() == 1);
        assert!(go.send(()).is_ok());
        assert!(matches!(first.join(), Ok(Ok(()))));
        assert_eq!(writers.queue().waiting.len(), 1);
        assert!(go_on.send(()).is_ok());
        assert!(matches!(second.join(), Ok(Ok(()))));
        assert_eq!(answers(vec![third.join()]), [Ok("a".to_string())]);
    });
    assert!(nobody_writes(&writers));
    assert_eq!(texts(&pool)?, ["a"]);
    Ok(())
}

#[test]
fn a_refused_write_leaves_the_others_alone() -> Done {
    let (pool, writers) = (database(2)?, Writers::default());
    let statements = ["a", "b", "a", "c"].map(|text| insert("notes", text));
    let answered = answers(at_once(&writers, &pool, &statements));
    assert_eq!(answered[1], Ok("b".to_string()));
    assert_eq!(answered[3], Ok("c".to_string()));
    let refused = answered[2].clone().err().unwrap_or_default();
    assert!(refused.contains("UNIQUE constraint failed: notes.text"));
    assert_eq!(commits(&pool), 1);
    assert_eq!(texts(&pool)?, ["a", "b", "c"]);
    Ok(())
}

#[test]
fn a_constraint_that_rolls_back_takes_no_other_write_along() -> Done {
    let (pool, writers) = (database(2)?, Writers::default());
    writers.write(&pool, insert("strict_notes", "taken"))?;
    let statements = [
        insert("notes", "a"),
        insert("strict_notes", "taken"),
        insert("notes", "b"),
    ];
    let answered = answers(at_once(&writers, &pool, &statements));
    assert_eq!(answered[0], Ok("a".to_string()));
    assert!(answered[1].is_err());
    assert_eq!(answered[2], Ok("b".to_string()));
    assert_eq!(texts(&pool)?, ["a", "b"]);
    Ok(())
}

#[test]
fn a_group_that_cannot_commit_is_run_one_by_one() -> Done {
    let (pool, writers) = (database(2)?, Writers::default());
    let run = |sql: &'static str| {
        move |conn: &mut rusqlite::Connection| conn.execute(sql, []).map_err(|e| e.to_string())
    };
    // The note it answers does not exist, which only the commit finds out.
    let statements = [
        run("INSERT INTO notes (id, text) VALUES (1, 'a')"),
        run("INSERT INTO replies (note) VALUES (7)"),
        run("INSERT INTO replies (note) VALUES (1)"),
    ];
    let answered = answers(at_once(&writers, &pool, &statements));
    assert_eq!(answered[0], Ok(1));
    let refused = answered[1].clone().err().unwrap_or_default();
    assert!(
        refused.contains("FOREIGN KEY constraint failed"),
        "{refused}"
    );
    assert_eq!(answered[2], Ok(1));
    assert_eq!(texts(&pool)?, ["a"]);
    Ok(())
}

#[test]
fn a_panic_reaches_the_thread_that_wrote_it_only() -> Done {
    let (pool, writers) = (database(2)?, Writers::default());
    let write = |text: &'static str| {
        move |conn: &mut rusqlite::Connection| {
            let written = insert("notes", text)(conn);
            assert!(text != "b", "the write of b panics");
            written
        }
    };
    let statements = [write("a"), write("b"), write("c")];
    let mut joined = at_once(&writers, &pool, &statements);
    let panic = joined.remove(1).err().ok_or("b did not panic")?;
    let message = panic.downcast_ref::<&str>().copied().unwrap_or_default();
    assert_eq!(message, "the write of b panics");
    assert_eq!(answers(joined), [Ok("a".to_string()), Ok("c".to_string())]);
    // Alone, `b` was committed before it panicked, as it always was.
    assert_eq!(texts(&pool)?, ["a", "b", "c"]);
    assert_eq!(writers.write(&pool, insert("notes", "d"))?, "d");
    Ok(())
}

#[test]
fn a_locked_database_refuses_the_whole_group_at_once() -> Done {
    let (pool, writers) = (database(3)?, Writers::default());
    let locked = pool.get()?;
    locked.execute_batch("BEGIN IMMEDIATE")?;
    let started = std::time::Instant::now();
    let statements = ["a", "b", "c", "d"].map(|text| insert("notes", text));
    for answer in answers(at_once(&writers, &pool, &statements)) {
        let refused = answer.err().unwrap_or_default();
        assert_eq!(refused, "sqlite BEGIN: database is locked");
    }
    // One wait of 300 ms, not one for each.
    assert!(started.elapsed() < Duration::from_millis(900));
    locked.execute_batch("ROLLBACK")?;
    assert_eq!(writers.write(&pool, insert("notes", "e"))?, "e");
    assert_eq!(texts(&pool)?, ["e"]);
    Ok(())
}

#[test]
fn without_a_connection_everyone_is_refused() -> Done {
    let (pool, writers) = (database(1)?, Writers::default());
    let only = pool.get()?;
    let texts = ["a", "b", "c"];
    let refused: Vec<Result<String, String>> = std::thread::scope(|scope| {
        let write = |text| writers.write(&pool, insert("notes", text));
        let threads = texts.map(|text| scope.spawn(move || write(text)));
        answers(threads.map(|thread| thread.join()).into())
    });
    for answer in refused {
        let error = answer.err().unwrap_or_default();
        assert!(error.starts_with("sqlite checkout: timed out"), "{error}");
    }
    assert!(nobody_writes(&writers));
    drop(only);
    assert_eq!(writers.write(&pool, insert("notes", "d"))?, "d");
    Ok(())
}

#[test]
fn one_without_a_connection_leaves_the_others_to_one_that_has_it() -> Done {
    let (pool, writers) = (database(1)?, Writers::default());
    let (go, wait) = mpsc::channel::<()>();
    let wait = Mutex::new(wait);
    std::thread::scope(|scope| {
        let go = go;
        let first = scope.spawn(|| writers.write(&pool, held(&wait)));
        until(&writers, |queue| queue.writing == 1);
        // The second one, which is still looking for a connection.
        writers.queue().writing += 1;
        let third = scope.spawn(|| writers.write(&pool, insert("notes", "a")));
        until(&writers, |queue| queue.waiting.len() == 1);
        writers.give_up("no connection", false);
        assert_eq!(writers.queue().waiting.len(), 1);
        assert!(go.send(()).is_ok());
        assert!(matches!(first.join(), Ok(Ok(()))));
        assert_eq!(answers(vec![third.join()]), [Ok("a".to_string())]);
    });
    assert!(nobody_writes(&writers));
    assert_eq!(texts(&pool)?, ["a"]);
    Ok(())
}

#[test]
fn every_thread_reads_its_own_answer() -> Done {
    let (pool, writers) = (database(3)?, Writers::default());
    let (threads, each) = (8, 60);
    std::thread::scope(|scope| {
        for thread in 0..threads {
            let (pool, writers) = (&pool, &writers);
            scope.spawn(move || {
                for n in 0..each {
                    let text = format!("{thread}-{n}");
                    let answer = writers.write(pool, insert("notes", &text));
                    assert_eq!(answer, Ok(text));
                }
            });
        }
    });
    assert_eq!(texts(&pool)?.len(), threads * each);
    assert!(commits(&pool) <= threads * each);
    Ok(())
}
