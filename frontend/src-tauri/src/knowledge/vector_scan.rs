//! Exact nearest-vector scan over published sources.
//!
//! A library-wide question reads every stored vector. Fetching those through
//! SQLx copies each row across its worker channel, which cost several times
//! more than the arithmetic. This scan steps one statement on the locked
//! connection and scores the vectors in SQLite's own page memory.
use super::types::KnowledgeError;
use libsqlite3_sys as ffi;
use sqlx::{pool::PoolConnection, sqlite::LockedSqliteHandle, Sqlite, SqlitePool};
use std::{
    cmp::Ordering,
    collections::BinaryHeap,
    ffi::CString,
    marker::PhantomData,
    sync::{
        atomic::{AtomicBool, Ordering as Memory},
        Arc,
    },
};

const DIMENSIONS: usize = 384;
const VECTOR_BYTES: usize = DIMENSIONS * 4;
/// Rows between two looks at the cancellation flag.
const CHECK_ROWS: usize = 256;
/// Page cache while a scan runs: the vector lookup index of a large library
/// stays in memory instead of being read again for every row.
const SCAN_CACHE_KIB: i64 = 32 * 1024;

/// Ordered so that the greatest element is the weakest match.
#[derive(Debug, PartialEq)]
struct Scored {
    score: f32,
    id: String,
}
impl Eq for Scored {}
impl PartialOrd for Scored {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for Scored {
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .score
            .total_cmp(&self.score)
            .then_with(|| self.id.cmp(&other.id))
    }
}

/// The `limit` best matches seen so far; equal scores prefer the smaller ID.
struct Shortlist {
    limit: usize,
    heap: BinaryHeap<Scored>,
}
impl Shortlist {
    fn new(limit: usize) -> Self {
        Self {
            limit,
            heap: BinaryHeap::with_capacity(limit + 1),
        }
    }
    fn offer(&mut self, score: f32, id: &str) {
        if !score.is_finite() {
            return;
        }
        if self.heap.len() >= self.limit {
            let Some(weakest) = self.heap.peek() else {
                return;
            };
            if weakest
                .score
                .total_cmp(&score)
                .then_with(|| id.cmp(&weakest.id))
                != Ordering::Less
            {
                return;
            }
            self.heap.pop();
        }
        self.heap.push(Scored {
            score,
            id: id.to_owned(),
        });
    }
}

/// Independent lanes let the compiler use vector instructions. Single precision
/// can reorder matches whose scores differ by about 1e-7, which is no more than
/// the model itself varies between runs.
fn dot(bytes: &[u8], query: &[f32; DIMENSIONS]) -> f32 {
    const LANES: usize = 16;
    let mut sums = [0_f32; LANES];
    for (bytes, weights) in bytes.chunks_exact(LANES * 4).zip(query.chunks_exact(LANES)) {
        for lane in 0..LANES {
            let at = lane * 4;
            let value =
                f32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]);
            sums[lane] += value * weights[lane];
        }
    }
    sums.iter().sum()
}

/// A prepared read-only statement that cannot outlive the locked connection.
struct Statement<'a> {
    raw: *mut ffi::sqlite3_stmt,
    _connection: PhantomData<&'a mut ffi::sqlite3>,
}
impl<'a> Statement<'a> {
    fn prepare(handle: &'a mut LockedSqliteHandle<'_>, sql: &str) -> Result<Self, KnowledgeError> {
        let sql = CString::new(sql).map_err(|_| KnowledgeError::InvalidInput)?;
        let mut raw = std::ptr::null_mut();
        // SAFETY: the locked handle excludes SQLx's worker for this borrow, and
        // SQLite copies the terminated text before returning.
        let status = unsafe {
            ffi::sqlite3_prepare_v2(
                handle.as_raw_handle().as_ptr(),
                sql.as_ptr(),
                -1,
                &mut raw,
                std::ptr::null_mut(),
            )
        };
        if status != ffi::SQLITE_OK || raw.is_null() {
            return Err(KnowledgeError::Storage);
        }
        Ok(Self {
            raw,
            _connection: PhantomData,
        })
    }
    fn bind(&mut self, index: i32, value: &str) -> Result<(), KnowledgeError> {
        let length = i32::try_from(value.len()).map_err(|_| KnowledgeError::InvalidInput)?;
        // SAFETY: the pointer covers `length` bytes and SQLITE_TRANSIENT makes
        // SQLite copy them during the call.
        let status = unsafe {
            ffi::sqlite3_bind_text(
                self.raw,
                index,
                value.as_ptr().cast(),
                length,
                ffi::SQLITE_TRANSIENT(),
            )
        };
        (status == ffi::SQLITE_OK)
            .then_some(())
            .ok_or(KnowledgeError::Storage)
    }
    /// The first column as text and the second as bytes, or `None` at the end.
    fn next(&mut self) -> Result<Option<(&str, &[u8])>, KnowledgeError> {
        // SAFETY: the statement is live. Column pointers stay valid until the
        // next step, which needs the exclusive borrow these slices hold.
        unsafe {
            match ffi::sqlite3_step(self.raw) {
                ffi::SQLITE_DONE => return Ok(None),
                ffi::SQLITE_ROW => {}
                _ => return Err(KnowledgeError::Storage),
            }
            let id = std::str::from_utf8(self.column(0)).map_err(|_| KnowledgeError::Storage)?;
            Ok(Some((id, self.column(1))))
        }
    }
    /// SAFETY: call only while the statement rests on a row.
    unsafe fn column(&self, index: i32) -> &[u8] {
        let data = ffi::sqlite3_column_blob(self.raw, index);
        let length = ffi::sqlite3_column_bytes(self.raw, index);
        if data.is_null() || length <= 0 {
            return &[];
        }
        std::slice::from_raw_parts(data.cast(), length as usize)
    }
}
impl Drop for Statement<'_> {
    fn drop(&mut self) {
        // SAFETY: finalized exactly once, while the connection is still locked.
        unsafe {
            ffi::sqlite3_finalize(self.raw);
        }
    }
}

fn scan_source(
    handle: &mut LockedSqliteHandle<'_>,
    sql: &str,
    source: &str,
    space: &str,
    query: &[f32; DIMENSIONS],
    limit: usize,
    cancelled: &AtomicBool,
) -> Result<Shortlist, KnowledgeError> {
    let mut best = Shortlist::new(limit);
    let mut statement = Statement::prepare(handle, sql)?;
    statement.bind(1, source)?;
    statement.bind(2, space)?;
    let mut rows = 0_usize;
    while let Some((id, vector)) = statement.next()? {
        if rows % CHECK_ROWS == 0 && cancelled.load(Memory::Acquire) {
            return Err(KnowledgeError::Cancelled);
        }
        rows += 1;
        if vector.len() == VECTOR_BYTES {
            best.offer(dot(vector, query), id);
        }
    }
    Ok(best)
}

struct CancelOnDrop(Arc<AtomicBool>);
impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Memory::Release);
    }
}

/// Keeps a connection whose cache size was changed out of the pool, unless the
/// size was put back.
struct ScanConnection {
    connection: PoolConnection<Sqlite>,
    restored: bool,
}
impl Drop for ScanConnection {
    fn drop(&mut self) {
        if !self.restored {
            self.connection.close_on_drop();
        }
    }
}

/// Chunk IDs of the best matches, best first. `sql` selects `(id, vector)` for
/// source `?1` in embedding space `?2`. Each source contributes at most
/// `per_source` matches and is read in its own short transaction.
///
/// The blocking worker owns the connection until SQLite returns, so dropping
/// the future stops the scan without releasing a handle still in use.
pub(super) async fn nearest(
    pool: &SqlitePool,
    sql: &'static str,
    sources: Vec<String>,
    space: &str,
    query: Vec<f32>,
    per_source: usize,
    limit: usize,
) -> Result<Vec<String>, KnowledgeError> {
    if sources.is_empty() {
        return Ok(Vec::new());
    }
    let query: [f32; DIMENSIONS] = query.try_into().map_err(|_| KnowledgeError::InvalidInput)?;
    let space = space.to_owned();
    let mut scan = ScanConnection {
        connection: pool.acquire().await?,
        restored: true,
    };
    let cancelled = Arc::new(AtomicBool::new(false));
    let _cancel = CancelOnDrop(cancelled.clone());
    let runtime = tokio::runtime::Handle::current();
    let best = tokio::task::spawn_blocking(move || {
        runtime.block_on(async move {
            let scan = &mut scan;
            let cache: i64 = sqlx::query_scalar("PRAGMA cache_size")
                .fetch_one(&mut *scan.connection)
                .await?;
            scan.restored = false;
            sqlx::query(&format!("PRAGMA cache_size=-{SCAN_CACHE_KIB}"))
                .execute(&mut *scan.connection)
                .await?;
            let result = async {
                let mut handle = scan.connection.lock_handle().await?;
                let mut best = Shortlist::new(limit);
                for source in &sources {
                    let found = scan_source(
                        &mut handle,
                        sql,
                        source,
                        &space,
                        &query,
                        per_source,
                        &cancelled,
                    )?;
                    for hit in found.heap {
                        best.offer(hit.score, &hit.id);
                    }
                }
                Ok::<_, KnowledgeError>(best)
            }
            .await;
            // The connection goes back to the pool with its usual cache.
            sqlx::query(&format!("PRAGMA cache_size={cache}"))
                .execute(&mut *scan.connection)
                .await?;
            scan.restored = true;
            result
        })
    })
    .await
    .map_err(|_| KnowledgeError::ProviderFailure)??;
    // Ascending order of `Scored` is best first.
    Ok(best
        .heap
        .into_sorted_vec()
        .into_iter()
        .map(|hit| hit.id)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Built with this option, all connections share one page cache that stops
    /// caching once it is full. The root `.cargo/config.toml` removes it.
    #[test]
    fn every_connection_has_its_own_page_cache() {
        // SAFETY: a static terminated name; the call only compares strings.
        let shared =
            unsafe { ffi::sqlite3_compileoption_used(c"ENABLE_MEMORY_MANAGEMENT".as_ptr()) };
        assert_eq!(shared, 0, "run cargo inside the repository");
    }

    #[test]
    fn a_shortlist_keeps_the_best_and_breaks_ties_by_id() {
        let mut list = Shortlist::new(3);
        for (score, id) in [
            (0.2, "e"),
            (0.9, "d"),
            (0.5, "c"),
            (f32::NAN, "nan"),
            (0.5, "a"),
            (0.5, "b"),
            (0.1, "f"),
        ] {
            list.offer(score, id);
        }
        let ids: Vec<_> = list
            .heap
            .into_sorted_vec()
            .into_iter()
            .map(|hit| hit.id)
            .collect();
        assert_eq!(ids, ["d", "a", "b"]);
    }

    #[test]
    fn the_dot_product_covers_every_dimension() {
        let query: [f32; DIMENSIONS] = std::array::from_fn(|index| index as f32 / 100. - 1.);
        let stored: Vec<f32> = (0..DIMENSIONS)
            .map(|index| 1. - index as f32 / 200.)
            .collect();
        let bytes: Vec<u8> = stored
            .iter()
            .flat_map(|value| value.to_le_bytes())
            .collect();
        let expected: f64 = stored
            .iter()
            .zip(&query)
            .map(|(a, b)| f64::from(*a) * f64::from(*b))
            .sum();
        assert!((f64::from(dot(&bytes, &query)) - expected).abs() < 1e-3);
    }

    #[tokio::test]
    async fn sources_are_capped_and_the_connection_keeps_its_cache_size() {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::query("CREATE TABLE v(id TEXT, source TEXT, space TEXT, vector BLOB)")
            .execute(&pool)
            .await
            .unwrap();
        for (id, source, first) in [
            ("a1", "a", 0.9_f32),
            ("a2", "a", 0.8),
            ("a3", "a", 0.7),
            ("b1", "b", 0.1),
            ("c1", "c", 1.0),
        ] {
            let mut vector = vec![0_f32; DIMENSIONS];
            vector[0] = first;
            let bytes: Vec<u8> = vector
                .iter()
                .flat_map(|value| value.to_le_bytes())
                .collect();
            sqlx::query("INSERT INTO v VALUES (?,?,'space',?)")
                .bind(id)
                .bind(source)
                .bind(bytes)
                .execute(&pool)
                .await
                .unwrap();
        }
        sqlx::query("INSERT INTO v VALUES ('short','b','space',x'00')")
            .execute(&pool)
            .await
            .unwrap();
        let before: i64 = sqlx::query_scalar("PRAGMA cache_size")
            .fetch_one(&pool)
            .await
            .unwrap();
        let mut query = vec![0_f32; DIMENSIONS];
        query[0] = 1.;
        let ids = nearest(
            &pool,
            "SELECT id,vector FROM v WHERE source=?1 AND space=?2",
            vec!["a".into(), "b".into()],
            "space",
            query,
            2,
            8,
        )
        .await
        .unwrap();
        assert_eq!(ids, ["a1", "a2", "b1"], "two per source, none out of scope");
        let failed = nearest(
            &pool,
            "SELECT id FROM missing WHERE source=?1 AND space=?2",
            vec!["a".into()],
            "space",
            vec![0.; DIMENSIONS],
            2,
            8,
        )
        .await;
        assert!(failed.is_err());
        let after: i64 = sqlx::query_scalar("PRAGMA cache_size")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(after, before);
    }

    #[tokio::test]
    async fn a_connection_that_kept_the_scan_cache_leaves_the_pool() {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        for (restored, expected) in [(true, -4321_i64), (false, -2000)] {
            let mut scan = ScanConnection {
                connection: pool.acquire().await.unwrap(),
                restored,
            };
            sqlx::query("PRAGMA cache_size=-4321")
                .execute(&mut *scan.connection)
                .await
                .unwrap();
            drop(scan);
            let size: i64 = sqlx::query_scalar("PRAGMA cache_size")
                .fetch_one(&pool)
                .await
                .unwrap();
            assert_eq!(size, expected, "restored: {restored}");
        }
    }
}
