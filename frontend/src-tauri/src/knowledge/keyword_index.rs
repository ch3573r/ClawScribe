//! The keyword index (`knowledge_fts`) carries each row's meeting as an indexed
//! column. Migration 20261216120000 rebuilds it in place for libraries up to
//! 100,000 transcript rows. Larger libraries are filled here in short write
//! transactions after start, so the update does not hold the window back.
//!
//! The progress marker is the last transcript rowid already handled. Every
//! batch inserts only rows the triggers have not added since, and moves the
//! marker in the same transaction, so a closed app resumes where it stopped.
use sqlx::SqlitePool;
use std::time::{Duration, Instant};

/// About 70 ms of writing per batch on a 900,000-row synthetic library.
const BATCH_ROWS: i64 = 5_000;
static FILLING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub(crate) async fn pending(pool: &SqlitePool) -> Result<bool, sqlx::Error> {
    Ok(sqlx::query_scalar::<_, Option<i64>>(
        "SELECT keyword_backfill_after FROM knowledge_settings WHERE singleton=1",
    )
    .fetch_optional(pool)
    .await?
    .flatten()
    .is_some())
}

/// Fill the remaining rows. Returns the number of rows added.
pub(crate) async fn backfill(pool: &SqlitePool) -> Result<u64, sqlx::Error> {
    let _filling = FILLING.lock().await;
    let started = Instant::now();
    let mut added = 0;
    loop {
        let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
        let Some(after) = sqlx::query_scalar::<_, Option<i64>>(
            "SELECT keyword_backfill_after FROM knowledge_settings WHERE singleton=1",
        )
        .fetch_optional(&mut *tx)
        .await?
        .flatten() else {
            return Ok(added);
        };
        let end: Option<i64> = sqlx::query_scalar(
            "SELECT max(rowid) FROM (SELECT rowid FROM transcripts WHERE rowid>? ORDER BY rowid LIMIT ?)",
        )
        .bind(after)
        .bind(BATCH_ROWS)
        .fetch_one(&mut *tx)
        .await?;
        if let Some(end) = end {
            added += sqlx::query(
                "INSERT INTO knowledge_fts(rowid,transcript_id,source_id,text,speaker,scope)
                 SELECT t.rowid,t.id,'meeting:' || t.meeting_id,t.transcript,t.speaker,'m' || lower(hex(t.meeting_id))
                 FROM transcripts t WHERE t.rowid>?1 AND t.rowid<=?2
                 AND NOT EXISTS(SELECT 1 FROM knowledge_fts f WHERE f.rowid=t.rowid)",
            )
            .bind(after)
            .bind(end)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        }
        sqlx::query("UPDATE knowledge_settings SET keyword_backfill_after=? WHERE singleton=1")
            .bind(end)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        if end.is_none() {
            log::info!(
                "Keyword index filled: {added} rows in {} ms",
                started.elapsed().as_millis()
            );
            return Ok(added);
        }
        // Leave room for recording and editing writes between batches.
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Start the fill in the background when a migration left it pending.
pub(crate) async fn resume(pool: &SqlitePool) {
    match pending(pool).await {
        Ok(true) => {}
        Ok(false) => return,
        Err(error) => {
            log::warn!("Could not read the keyword index state: {error}");
            return;
        }
    }
    let pool = pool.clone();
    tokio::spawn(async move {
        for attempt in 1..=5u64 {
            match backfill(&pool).await {
                Ok(_) => return,
                Err(error) => {
                    log::warn!("Keyword index fill paused (attempt {attempt}): {error}");
                    tokio::time::sleep(Duration::from_secs(5 * attempt)).await;
                }
            }
        }
        log::warn!("Keyword index fill stopped; it resumes at the next start");
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCOPE_MIGRATION: i64 = 20261216120000;

    async fn count(pool: &SqlitePool, sql: &str) -> i64 {
        sqlx::query_scalar(sql).fetch_one(pool).await.unwrap()
    }

    async fn before_scope() -> (SqlitePool, sqlx::migrate::Migrator) {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        let current = sqlx::migrate!("./migrations");
        sqlx::migrate::Migrator {
            migrations: std::borrow::Cow::Owned(
                current
                    .iter()
                    .filter(|migration| migration.version < SCOPE_MIGRATION)
                    .cloned()
                    .collect(),
            ),
            ..sqlx::migrate::Migrator::DEFAULT
        }
        .run(&pool)
        .await
        .unwrap();
        sqlx::raw_sql(
            "INSERT INTO meetings(id,title,created_at,updated_at) VALUES
                ('alpha','Alpha','2024-01-01','2024-01-01'),('beta','Beta','2024-01-02','2024-01-02');
             INSERT INTO transcripts(id,meeting_id,transcript,timestamp,speaker) VALUES
                ('a1','alpha','Budget review for the next phase','00:00','Anna'),
                ('a2','alpha','Nothing else','00:01',NULL),
                ('b1','beta','Budget planning','00:00','Ben');",
        )
        .execute(&pool)
        .await
        .unwrap();
        (pool, current)
    }

    async fn scoped(pool: &SqlitePool, meeting: &str, terms: &str) -> Vec<String> {
        let token: String = sqlx::query_scalar("SELECT 'm' || lower(hex(?))")
            .bind(meeting)
            .fetch_one(pool)
            .await
            .unwrap();
        sqlx::query_scalar(
            "SELECT transcript_id FROM knowledge_fts WHERE knowledge_fts MATCH ? ORDER BY rank",
        )
        .bind(format!("scope: \"{token}\" AND ({terms})"))
        .fetch_all(pool)
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn the_migration_rebuilds_a_populated_keyword_index_with_its_meetings() {
        let (pool, current) = before_scope().await;
        let order = "SELECT transcript_id FROM knowledge_fts WHERE knowledge_fts MATCH 'budget OR review OR planning' ORDER BY rank";
        let order_before: Vec<String> = sqlx::query_scalar(order).fetch_all(&pool).await.unwrap();
        current.run(&pool).await.unwrap();
        assert!(!pending(&pool).await.unwrap());
        assert_eq!(count(&pool, "SELECT count(*) FROM knowledge_fts").await, 3);
        assert_eq!(scoped(&pool, "alpha", "budget").await, ["a1"]);
        assert_eq!(scoped(&pool, "beta", "speaker: ben").await, ["b1"]);
        // The meeting column has no weight. It adds one token to each row's
        // length, which leaves the order of these hits unchanged.
        let order_after: Vec<String> = sqlx::query_scalar(order).fetch_all(&pool).await.unwrap();
        assert_eq!(order_before, order_after);

        sqlx::query("INSERT INTO transcripts(id,meeting_id,transcript,timestamp) VALUES ('a3','alpha','Budget approved','00:02')")
            .execute(&pool).await.unwrap();
        sqlx::query("UPDATE transcripts SET meeting_id='beta' WHERE id='a1'")
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(scoped(&pool, "alpha", "budget").await, ["a3"]);
        assert_eq!(scoped(&pool, "beta", "budget").await.len(), 2);
        sqlx::query("DELETE FROM meetings WHERE id='beta'")
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(count(&pool, "SELECT count(*) FROM knowledge_fts").await, 2);
        assert!(scoped(&pool, "beta", "budget").await.is_empty());
        let misaligned = count(&pool, "SELECT count(*) FROM transcripts t LEFT JOIN knowledge_fts f ON f.rowid=t.rowid WHERE f.transcript_id IS NOT t.id").await;
        assert_eq!(misaligned, 0);
    }

    #[tokio::test]
    async fn a_deferred_fill_completes_once_and_skips_rows_written_meanwhile() {
        let (pool, current) = before_scope().await;
        current.run(&pool).await.unwrap();
        // Stand in for a library above the migration's threshold.
        sqlx::raw_sql(
            "DELETE FROM knowledge_fts;
             UPDATE knowledge_settings SET keyword_backfill_after=(SELECT min(rowid)-1 FROM transcripts);",
        )
        .execute(&pool)
        .await
        .unwrap();
        assert!(pending(&pool).await.unwrap());
        // Triggers keep writing while the fill is pending.
        sqlx::query("UPDATE transcripts SET transcript='Budget changed' WHERE id='a2'")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO transcripts(id,meeting_id,transcript,timestamp) VALUES ('b2','beta','Budget late','00:03')")
            .execute(&pool).await.unwrap();
        assert_eq!(backfill(&pool).await.unwrap(), 2);
        assert!(!pending(&pool).await.unwrap());
        assert_eq!(count(&pool, "SELECT count(*) FROM knowledge_fts").await, 4);
        let misaligned = count(&pool, "SELECT count(*) FROM transcripts t LEFT JOIN knowledge_fts f ON f.rowid=t.rowid WHERE f.transcript_id IS NOT t.id").await;
        assert_eq!(misaligned, 0);
        assert_eq!(scoped(&pool, "alpha", "budget").await.len(), 2);
        // An interrupted fill restarts from its marker and adds nothing twice.
        sqlx::query("UPDATE knowledge_settings SET keyword_backfill_after=0")
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(backfill(&pool).await.unwrap(), 0);
        assert_eq!(count(&pool, "SELECT count(*) FROM knowledge_fts").await, 4);
    }
}
