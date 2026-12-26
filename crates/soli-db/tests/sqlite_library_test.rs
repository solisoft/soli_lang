//! Alone in its process: SQLite takes these settings once, before the first
//! connection anything opens.
#![cfg(feature = "sqlite")]

use soli_db::sqlite::prepare_library;

#[test]
fn sqlite_does_not_count_the_memory_it_allocates() -> rusqlite::Result<()> {
    prepare_library();
    let db = rusqlite::Connection::open_in_memory()?;
    db.execute_batch("CREATE TABLE t (n INTEGER); INSERT INTO t VALUES (1), (2)")?;
    assert_eq!(
        db.query_row("SELECT SUM(n) FROM t", [], |row| row.get(0)),
        Ok(3)
    );
    // SAFETY: reads a counter, which stays at zero when nothing is counted.
    assert_eq!(unsafe { rusqlite::ffi::sqlite3_memory_used() }, 0);
    Ok(())
}
