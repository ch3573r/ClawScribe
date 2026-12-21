//! Manual timings for the meeting index on an on-disk database opened like the
//! installed library. All rows are synthetic. Run with a release test build:
//! `cargo test --release --lib knowledge::index_bench -- --ignored --nocapture --test-threads=1`
use super::{indexer, model, retrieval, scheduler, store, types::*};
use sqlx::SqlitePool;
use std::time::Instant;

/// Finished sentences of 9 to 24 words, as local speech recognition stores them.
fn sentence(seed: usize) -> String {
    const WORDS: [&str; 24] = [
        "wir",
        "prüfen",
        "am",
        "Dienstag",
        "die",
        "offenen",
        "Punkte",
        "und",
        "planen",
        "den",
        "nächsten",
        "Termin",
        "the",
        "release",
        "needs",
        "another",
        "review",
        "before",
        "Friday",
        "because",
        "customer",
        "migration",
        "bleibt",
        "blockiert",
    ];
    let length = 9 + seed * 7 % 16;
    let words: Vec<_> = (0..length)
        .map(|index| WORDS[(seed * 31 + index * (seed % 5 + 1)) % WORDS.len()])
        .collect();
    format!("{} {seed}.", words.join(" "))
}

/// The connection settings of `database::manager`, without its migrations of
/// stored credentials.
async fn open(path: &std::path::Path) -> SqlitePool {
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .connect_with(
            sqlx::sqlite::SqliteConnectOptions::new()
                .filename(path)
                .create_if_missing(true)
                .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal)
                .synchronous(sqlx::sqlite::SqliteSynchronous::Normal)
                .pragma("secure_delete", "ON")
                .foreign_keys(true),
        )
        .await
        .unwrap();
    sqlx::migrate!("./migrations").run(&pool).await.unwrap();
    pool
}

async fn add_meeting(pool: &SqlitePool, id: &str, rows: usize) {
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("INSERT INTO meetings(id,title,created_at,updated_at) VALUES (?,'Fixture','2026-01-01','2026-01-01')")
        .bind(id)
        .execute(&mut *tx)
        .await
        .unwrap();
    for row in 0..rows {
        let start = row as f64 * 3.;
        sqlx::query("INSERT INTO transcripts(id,meeting_id,transcript,timestamp,audio_start_time,audio_end_time,duration,speaker) VALUES (?,?,?,?,?,?,2.5,'Me')")
            .bind(format!("{id}-{row:05}"))
            .bind(id)
            .bind(sentence(row))
            .bind(format!("{:02}:{:02}:{:02}", row * 3 / 3600, row * 3 / 60 % 60, row * 3 % 60))
            .bind(start)
            .bind(start + 2.5)
            .execute(&mut *tx)
            .await
            .unwrap();
    }
    tx.commit().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "manual timing on a release test build"]
async fn index_a_two_hour_meeting_and_one_correction() {
    let _serial = crate::audio::inference::GLOBAL_JOB_TEST_LOCK.lock().await;
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("bench.sqlite");
    let pool = &open(&path).await;
    const ROWS: usize = 2_400;
    add_meeting(pool, "long", ROWS).await;
    // The synthetic model costs nothing, so this times everything around it.
    let runtime = scheduler::synthetic_query_scheduler();
    for (label, edit) in [("first index", false), ("one corrected row", true)] {
        if edit {
            sqlx::query("UPDATE transcripts SET transcript='Korrigiert.' WHERE id='long-01200'")
                .execute(pool)
                .await
                .unwrap();
        }
        let job = store::next_job(pool).await.unwrap().unwrap();
        let started = Instant::now();
        indexer::index_source(pool, &runtime, &job).await.unwrap();
        println!(
            "INDEX_BENCH {label} rows={ROWS} ms={}",
            started.elapsed().as_millis()
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "manual timing on a release test build"]
async fn search_a_large_library() {
    let _serial = crate::audio::inference::GLOBAL_JOB_TEST_LOCK.lock().await;
    const MEETINGS: usize = 100;
    const ROWS: usize = 1_500;
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("bench.sqlite");
    let pool = &open(&path).await;
    let space = model::PINS.space().id;
    let mut state = 0x9e37_79b9_7f4a_7c15_u64;
    for meeting in 0..MEETINGS {
        let id = format!("m{meeting:03}");
        add_meeting(pool, &id, ROWS).await;
        let job: store::SourceJob = sqlx::query_as("SELECT id AS source_id,meeting_id,revision,generation FROM knowledge_sources WHERE meeting_id=?")
            .bind(&id).fetch_one(pool).await.unwrap();
        let rows: Vec<store::CanonicalRow> = sqlx::query_as("SELECT id,meeting_id,transcript,speaker,timestamp,audio_start_time,audio_end_time,duration,word_timestamps_json FROM transcripts WHERE meeting_id=? ORDER BY id")
            .bind(&id).fetch_all(pool).await.unwrap();
        let mut tx = pool.begin().await.unwrap();
        for row in 0..ROWS {
            let bytes: Vec<u8> = (0..384)
                .flat_map(|_| {
                    state ^= state << 13;
                    state ^= state >> 7;
                    state ^= state << 17;
                    ((state % 2_001) as f32 / 1_000. - 1.).to_le_bytes()
                })
                .collect();
            let canonical = &rows[row];
            let span = TextSpan {
                transcript_id: canonical.id.clone(),
                start_byte: 0,
                end_byte: canonical.transcript.len(),
            };
            let evidence = store::evidence(&job, canonical, &span).unwrap();
            let chunk = &evidence.chunk_id;
            sqlx::query("INSERT INTO knowledge_chunks(id,source_id,revision,generation,ordinal,transcript_id,start_byte,end_byte,fingerprint,text) VALUES (?,?,?,?,?,?,0,?,?,?)")
                .bind(chunk).bind(&job.source_id).bind(job.revision).bind(job.generation)
                .bind(row as i64).bind(&canonical.id).bind(span.end_byte as i64)
                .bind(&evidence.fingerprint).bind(&canonical.transcript)
                .execute(&mut *tx).await.unwrap();
            sqlx::query("INSERT INTO knowledge_vectors VALUES (?,?,384,?)")
                .bind(chunk)
                .bind(&space)
                .bind(bytes)
                .execute(&mut *tx)
                .await
                .unwrap();
        }
        sqlx::query("UPDATE knowledge_sources SET semantic_revision=revision,semantic_space=? WHERE meeting_id=?")
            .bind(&space).bind(&id).execute(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
    }
    let ids: Vec<String> = (0..MEETINGS).map(|index| format!("m{index:03}")).collect();
    let mut query = [0.01_f32; 384];
    query[7] = 1.;
    for (label, count, runs) in [("one meeting", 1, 5), ("whole library", MEETINGS, 5)] {
        let scope = retrieval::freeze_scope(
            pool,
            &KnowledgeScope::Library {
                filter: MeetingFilter {
                    meeting_ids: ids[..count].to_vec(),
                    ..Default::default()
                },
            },
        )
        .await
        .unwrap();
        let mut times = Vec::new();
        for _ in 0..runs {
            let started = Instant::now();
            let found =
                retrieval::search_channels(pool, &scope, "xylophone", Some((&space, &query)))
                    .await
                    .unwrap();
            times.push(started.elapsed().as_millis());
            assert!(!found.is_empty());
        }
        println!("SEARCH_BENCH {label} vectors={} ms={times:?}", count * ROWS);
    }
    println!(
        "SEARCH_BENCH database_mib={}",
        std::fs::metadata(path).unwrap().len() >> 20
    );
}
