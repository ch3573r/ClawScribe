//! Per-meeting exclusion for work that rewrites a saved meeting's transcript.
//!
//! Corrections (edit, replace, undo, restore, the file retry), retranscription
//! and speaker detection each rewrite one meeting's transcript rows and its
//! `transcripts.json` mirror. They exclude each other only on that meeting. A
//! recording, background indexing or a job on another meeting never blocks a
//! correction; the global inference job slot is for native engines only.
//!
//! A running job is refused at once. A correction in flight on the same
//! meeting is short, so a second correction or a job starting on that meeting
//! waits for it for a bounded time instead of failing.
use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TranscriptWork {
    Correction,
    Retranscription,
    SpeakerDetection,
}

impl TranscriptWork {
    /// Shown to the user when this work holds the meeting another request wants.
    pub(crate) fn busy_message(self) -> &'static str {
        match self {
            Self::Correction => {
                "Another change to this transcript is still being saved. Try again in a moment."
            }
            Self::Retranscription => {
                "This meeting is being transcribed again. Correct its transcript when that has finished."
            }
            Self::SpeakerDetection => {
                "Wait for speaker detection to finish before editing its transcript"
            }
        }
    }
}

static HELD: Mutex<BTreeMap<String, TranscriptWork>> = Mutex::new(BTreeMap::new());
static RELEASED: tokio::sync::Notify = tokio::sync::Notify::const_new();

/// How long a request waits for a correction of the same meeting to finish.
const CORRECTION_WAIT: Duration = Duration::from_secs(10);

fn held() -> std::sync::MutexGuard<'static, BTreeMap<String, TranscriptWork>> {
    HELD.lock().unwrap_or_else(|error| error.into_inner())
}

/// Exclusive right to rewrite one meeting's transcript. Released on drop, also
/// when the owning task is cancelled.
#[must_use = "the meeting is released as soon as the guard is dropped"]
pub(crate) struct TranscriptGuard {
    meeting: String,
}

impl Drop for TranscriptGuard {
    fn drop(&mut self) {
        held().remove(&self.meeting);
        RELEASED.notify_waiters();
    }
}

fn try_claim(meeting: &str, work: TranscriptWork) -> Result<TranscriptGuard, TranscriptWork> {
    let mut held = held();
    if let Some(holder) = held.get(meeting) {
        return Err(*holder);
    }
    held.insert(meeting.to_owned(), work);
    Ok(TranscriptGuard {
        meeting: meeting.to_owned(),
    })
}

/// Claims `meeting` for `work`. Refuses at once while a retranscription or
/// speaker detection holds it, and waits up to ten seconds for a correction of
/// it to finish. The error is a sentence for the user.
pub(crate) async fn claim(meeting: &str, work: TranscriptWork) -> Result<TranscriptGuard, String> {
    claim_with_wait(meeting, work, CORRECTION_WAIT).await
}

async fn claim_with_wait(
    meeting: &str,
    work: TranscriptWork,
    wait: Duration,
) -> Result<TranscriptGuard, String> {
    let deadline = tokio::time::Instant::now() + wait;
    loop {
        // Registered before the check, so a release in between is not missed.
        let released = RELEASED.notified();
        tokio::pin!(released);
        released.as_mut().enable();
        match try_claim(meeting, work) {
            Ok(guard) => return Ok(guard),
            Err(TranscriptWork::Correction) => {
                if tokio::time::timeout_at(deadline, released).await.is_err() {
                    return Err(TranscriptWork::Correction.busy_message().into());
                }
            }
            Err(holder) => return Err(holder.busy_message().into()),
        }
    }
}

/// The work holding `meeting`, if any.
#[cfg(test)]
pub(crate) fn holder(meeting: &str) -> Option<TranscriptWork> {
    held().get(meeting).copied()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    #[tokio::test]
    async fn a_job_on_one_meeting_does_not_block_another_meeting() {
        let job = claim("guard-a", TranscriptWork::Retranscription)
            .await
            .unwrap();
        let other = claim("guard-b", TranscriptWork::Correction).await.unwrap();
        assert_eq!(holder("guard-a"), Some(TranscriptWork::Retranscription));
        assert_eq!(holder("guard-b"), Some(TranscriptWork::Correction));
        drop((job, other));
        assert_eq!(holder("guard-a"), None);
        assert_eq!(holder("guard-b"), None);
    }

    #[tokio::test]
    async fn a_running_job_is_refused_at_once_with_its_own_message() {
        let job = claim("guard-c", TranscriptWork::SpeakerDetection)
            .await
            .unwrap();
        let started = std::time::Instant::now();
        let refused = claim("guard-c", TranscriptWork::Correction)
            .await
            .err()
            .unwrap();
        assert!(started.elapsed() < Duration::from_secs(1));
        assert_eq!(refused, TranscriptWork::SpeakerDetection.busy_message());
        let refused = claim("guard-c", TranscriptWork::Retranscription)
            .await
            .err()
            .unwrap();
        assert_eq!(refused, TranscriptWork::SpeakerDetection.busy_message());
        drop(job);
        drop(claim("guard-c", TranscriptWork::Correction).await.unwrap());
    }

    #[tokio::test]
    async fn a_second_correction_waits_for_the_first_and_gives_up_after_the_bound() {
        let first = claim("guard-d", TranscriptWork::Correction).await.unwrap();
        let first_done = Arc::new(AtomicBool::new(false));
        let done = first_done.clone();
        let second = tokio::spawn(async move {
            let guard = claim("guard-d", TranscriptWork::Correction).await.unwrap();
            // The first correction had finished before this one started.
            assert!(done.load(Ordering::SeqCst));
            drop(guard);
        });
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!second.is_finished());
        first_done.store(true, Ordering::SeqCst);
        drop(first);
        second.await.unwrap();

        let held = claim("guard-d", TranscriptWork::Correction).await.unwrap();
        let refused = claim_with_wait(
            "guard-d",
            TranscriptWork::Correction,
            Duration::from_millis(50),
        )
        .await
        .err()
        .unwrap();
        assert_eq!(refused, TranscriptWork::Correction.busy_message());
        drop(held);
    }

    #[tokio::test]
    async fn a_cancelled_owner_releases_the_meeting() {
        let task = tokio::spawn(async {
            let _guard = claim("guard-e", TranscriptWork::Retranscription)
                .await
                .unwrap();
            std::future::pending::<()>().await;
        });
        while holder("guard-e").is_none() {
            tokio::task::yield_now().await;
        }
        task.abort();
        let _ = task.await;
        assert_eq!(holder("guard-e"), None);
    }
}
