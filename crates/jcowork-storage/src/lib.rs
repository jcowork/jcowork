//! Jcowork Storage - Database and file storage layer.

pub mod app_settings;
pub mod background_tasks;
pub mod database;
pub mod doc_chunker;
pub mod cron_store;
pub mod docling_manager;
pub mod embedding_client;
pub mod excel_db;
pub mod feishu_store;
pub mod file_store;
pub mod html_text;
pub mod migration;
pub mod rsi_store;
pub mod user_settings;
pub mod user_store;
pub mod vector_index;
pub mod workspace_index;

pub use database::Database;
pub use app_settings::AppSettingsStore;
pub use background_tasks::{BackgroundTaskRow, BackgroundTaskStore};
pub use cron_store::CronJobStore;
pub use doc_chunker::{DocChunk, chunk_markdown};
pub use embedding_client::{EmbeddingClient, cosine_similarity, embedding_to_bytes, bytes_to_embedding};
pub use feishu_store::FeishuConfigStore;
pub use user_settings::UserSettingsStore;
pub use rsi_store::{CronTaskStat, RsiReport, RsiReportSummary, RsiStore};
pub use docling_manager::{DoclingManager, DoclingStatus, PreWarmStatus, SetupState};
pub use file_store::FileStore;
pub use user_store::{UserStore, sms_only_password_hash};
pub use vector_index::VectorIndex;
pub use workspace_index::{WorkspaceIndex, ScoredChunk, DocChunkRow, DetailSummarySource, locate_offset};
