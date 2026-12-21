//! Opt-in local knowledge resources; meeting persistence remains in AppState.
pub mod answers;
pub mod chunking;
pub mod commands;
pub mod conversations;
pub mod document_cleanup;
pub mod document_context;
#[cfg(test)]
mod document_contract_tests;
#[cfg(test)]
mod document_lifecycle_tests;
pub mod documents;
pub mod embedding;
pub mod evidence;
#[cfg(test)]
mod index_bench;
pub mod indexer;
pub(crate) mod keyword_index;
pub mod live;
pub mod live_context;
pub(crate) mod live_notes;
pub mod model;
pub(crate) mod note_review;
pub mod retrieval;
pub mod scheduler;
pub mod store;
pub mod types;
mod vector_scan;
use std::sync::Arc;
pub struct KnowledgeState {
    note_reviews: note_review::Reviews,
    pub live: Arc<live::LiveState>,
    pub documents: documents::Imports,
    pub answers: Arc<answers::AnswerRegistry>,
    pub index_worker: indexer::IndexWorker,
    pub configuration: Arc<tokio::sync::Mutex<()>>,
    pub cancellation: Arc<scheduler::CancellationRegistry>,
    pub scheduler: Arc<scheduler::Scheduler>,
    pub downloads: model::ModelDownloads,
}
impl Default for KnowledgeState {
    fn default() -> Self {
        let cancellation = Arc::new(scheduler::CancellationRegistry::default());
        Self {
            note_reviews: Default::default(),
            live: Arc::new(live::LiveState::default()),
            documents: documents::Imports::default(),
            answers: Arc::new(answers::AnswerRegistry::default()),
            index_worker: indexer::IndexWorker::default(),
            configuration: Arc::new(tokio::sync::Mutex::new(())),
            scheduler: scheduler::Scheduler::new(cancellation.clone()),
            cancellation,
            downloads: model::ModelDownloads::default(),
        }
    }
}
