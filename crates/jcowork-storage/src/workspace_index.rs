//! Workspace document indexing with full-text search and vector search.
//!
//! Provides per-user SQLite-based document indexing for files uploaded to the workspace.
//! PDF files are automatically parsed via Docling service into structured Markdown.
//! Text-based files (md, html, etc.) are indexed directly from their content.
//! Document chunks are embedded using the Docling embedding service for semantic search.

use anyhow::Result;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions, SqliteJournalMode};
use sqlx::SqlitePool;
use std::collections::HashMap;
use std::path::Path;
use std::str::FromStr;
use std::sync::{Arc, LazyLock, Mutex};
use tokio::sync::RwLock;
use tracing::{info, warn};

use crate::doc_chunker::{DocChunk, chunk_markdown};
use crate::html_text::html_to_plain_text;
use crate::embedding_client::{EmbeddingClient, bytes_to_embedding, embedding_to_bytes};
use crate::vector_index::VectorIndex;

/// Maximum content size to index (characters). Larger content is truncated.
/// Kept generous so PDF previews can page through effectively the whole
/// document; it only guards against pathological inputs.
const MAX_INDEX_CONTENT_LEN: usize = 2_000_000;

/// Document types that may appear in the aggregated AI feed. Everything else
/// (scripts, code, images, archives, ...) stays out of the stream even when it
/// is indexed. Matched against the lowercased filename suffix.
const FEED_DOC_EXTENSIONS: &[&str] = &[
    "html", "htm", "md", "markdown", "doc", "docx", "ppt", "pptx", "pdf",
];

/// Feed-eligible text documents that can be indexed cheaply from a read
/// path. Binary formats (PDF/Office) stay out of this list because their
/// Docling parsing is far too slow for a feed request; they are indexed by
/// upload and by the manual re-index endpoint instead.
const PLAIN_TEXT_FEED_EXTENSIONS: &[&str] = &["html", "htm", "md", "markdown"];

/// SQL predicate matching `documents.filename` against [`FEED_DOC_EXTENSIONS`].
fn feed_doc_extension_filter() -> String {
    FEED_DOC_EXTENSIONS
        .iter()
        .map(|ext| format!("lower(filename) LIKE '%.{}'", ext))
        .collect::<Vec<_>>()
        .join(" OR ")
}

/// Manages per-user workspace document index.
///
/// Each user gets their own SQLite database with FTS5 full-text search
/// for quickly finding documents by content or filename.
#[derive(Debug, Clone)]
pub struct WorkspaceIndex {
    pool: SqlitePool,
    data_dir: String,
    user_id: String,
    /// HNSW vector index, lazily created on first embedding insert.
    /// Shared across clones so cached instances stay in sync with writes.
    vector_index: Arc<Mutex<Option<Arc<VectorIndex>>>>,
}

/// Process-wide cache of opened workspace indexes, keyed by `data_dir::user_id`.
///
/// Opening an index runs migrations and rebuilds the HNSW vector index from
/// all stored embeddings — far too expensive to repeat on every tool call.
static INDEX_CACHE: LazyLock<RwLock<HashMap<String, WorkspaceIndex>>> =
    LazyLock::new(|| RwLock::new(HashMap::new()));

impl WorkspaceIndex {
    /// Create or open the workspace index database for a user.
    pub async fn new(data_dir: &str, user_id: &str) -> Result<Self> {
        let user_dir = format!("{}/{}", data_dir, user_id);
        tokio::fs::create_dir_all(&user_dir).await?;

        let db_path = format!("{}/workspace_index.db", user_dir);
        let db_url = format!("sqlite:{}?mode=rwc", db_path);

        let options = SqliteConnectOptions::from_str(&db_url)?
            .journal_mode(SqliteJournalMode::Wal)
            .busy_timeout(std::time::Duration::from_secs(5));

        let pool = SqlitePoolOptions::new()
            .max_connections(3)
            .connect_with(options)
            .await?;

        Self::run_migrations(&pool).await?;

        // Build HNSW vector index from existing embeddings
        let vector_index = Self::build_vector_index(&pool).await;
        if let Some(ref vi) = vector_index {
            info!(user_id = user_id, count = vi.count(), "HNSW vector index loaded");
        } else {
            info!(user_id = user_id, "No embeddings found, HNSW index not created");
        }

        info!(user_id = user_id, "Workspace index initialized");
        Ok(Self {
            pool,
            data_dir: data_dir.to_string(),
            user_id: user_id.to_string(),
            vector_index: Arc::new(Mutex::new(vector_index)),
        })
    }

    /// Get the shared workspace index for a user, opening it on first access.
    ///
    /// Subsequent calls return a cheap clone of the cached instance — the
    /// SQLite pool, migrations, and HNSW index build happen only once per
    /// process. Writes through any clone are visible to all of them (the
    /// pool and vector index are shared), so all callers must use this
    /// accessor instead of [`WorkspaceIndex::new`].
    pub async fn cached(data_dir: &str, user_id: &str) -> Result<Self> {
        let key = format!("{}::{}", data_dir, user_id);

        if let Some(index) = INDEX_CACHE.read().await.get(&key) {
            return Ok(index.clone());
        }

        let mut cache = INDEX_CACHE.write().await;
        // Double-check: another task may have opened it while we waited.
        if let Some(index) = cache.get(&key) {
            return Ok(index.clone());
        }

        let index = Self::new(data_dir, user_id).await?;
        cache.insert(key, index.clone());
        Ok(index)
    }

    /// Run database migrations to create required tables.
    async fn run_migrations(pool: &SqlitePool) -> Result<()> {
        // Main documents table — uses INTEGER PRIMARY KEY for FTS5 rowid compatibility
        sqlx::query(
            r#"
            CREATE TABLE IF NOT EXISTS documents (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                file_path TEXT NOT NULL UNIQUE,
                dir_path TEXT NOT NULL,
                filename TEXT NOT NULL,
                content_type TEXT NOT NULL DEFAULT 'text',
                size INTEGER NOT NULL DEFAULT 0,
                content_text TEXT NOT NULL DEFAULT '',
                indexed_at TEXT NOT NULL DEFAULT (datetime('now'))
            )
            "#,
        )
        .execute(pool)
        .await?;

        // FTS5 virtual table for full-text search on filename + content
        sqlx::query(
            r#"
            CREATE VIRTUAL TABLE IF NOT EXISTS documents_fts USING fts5(
                filename,
                content_text,
                content='documents',
                content_rowid='id'
            )
            "#,
        )
        .execute(pool)
        .await?;

        // Triggers to keep FTS in sync with documents table
        sqlx::query(
            r#"
            CREATE TRIGGER IF NOT EXISTS documents_fts_insert AFTER INSERT ON documents BEGIN
                INSERT INTO documents_fts(rowid, filename, content_text)
                VALUES (NEW.id, NEW.filename, NEW.content_text);
            END
            "#,
        )
        .execute(pool)
        .await?;

        sqlx::query(
            r#"
            CREATE TRIGGER IF NOT EXISTS documents_fts_delete AFTER DELETE ON documents BEGIN
                INSERT INTO documents_fts(documents_fts, rowid, filename, content_text)
                VALUES ('delete', OLD.id, OLD.filename, OLD.content_text);
            END
            "#,
        )
        .execute(pool)
        .await?;

        sqlx::query(
            r#"
            CREATE TRIGGER IF NOT EXISTS documents_fts_update AFTER UPDATE ON documents BEGIN
                INSERT INTO documents_fts(documents_fts, rowid, filename, content_text)
                VALUES ('delete', OLD.id, OLD.filename, OLD.content_text);
                INSERT INTO documents_fts(rowid, filename, content_text)
                VALUES (NEW.id, NEW.filename, NEW.content_text);
            END
            "#,
        )
        .execute(pool)
        .await?;

        // Index on dir_path for directory-based queries
        sqlx::query("CREATE INDEX IF NOT EXISTS idx_documents_dir ON documents(dir_path)")
            .execute(pool)
            .await?;

        // Add doc_hash column if it doesn't exist (for Docling image assets)
        // SQLite doesn't support IF NOT EXISTS for ADD COLUMN, so we use a try-insert approach
        sqlx::query("ALTER TABLE documents ADD COLUMN doc_hash TEXT DEFAULT ''")
            .execute(pool)
            .await
            .ok(); // Ignore error if column already exists

        // Add is_public column if it doesn't exist (public document flag).
        // Documents default to private; users toggle this per document.
        sqlx::query("ALTER TABLE documents ADD COLUMN is_public INTEGER NOT NULL DEFAULT 0")
            .execute(pool)
            .await
            .ok(); // Ignore error if column already exists

        // Add summary column if it doesn't exist (AI teaser for the feed).
        sqlx::query("ALTER TABLE documents ADD COLUMN summary TEXT NOT NULL DEFAULT ''")
            .execute(pool)
            .await
            .ok(); // Ignore error if column already exists

        // Add detail_summary column if it doesn't exist (long-form AI summary
        // shown above the document when it is opened from the feed).
        sqlx::query("ALTER TABLE documents ADD COLUMN detail_summary TEXT NOT NULL DEFAULT ''")
            .execute(pool)
            .await
            .ok(); // Ignore error if column already exists

        // --- Vector search tables ---
        
        // Document chunks table (for semantic search)
        sqlx::query(
            r#"
            CREATE TABLE IF NOT EXISTS doc_chunks (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                file_path TEXT NOT NULL,
                chunk_type TEXT NOT NULL DEFAULT 'text',
                content TEXT NOT NULL,
                heading TEXT NOT NULL DEFAULT '',
                chunk_index INTEGER NOT NULL DEFAULT 0,
                image_path TEXT,
                created_at TEXT NOT NULL DEFAULT (datetime('now'))
            )
            "#,
        )
        .execute(pool)
        .await?;

        // Chunk embeddings table (vector storage)
        sqlx::query(
            r#"
            CREATE TABLE IF NOT EXISTS chunk_embeddings (
                chunk_id INTEGER PRIMARY KEY REFERENCES doc_chunks(id) ON DELETE CASCADE,
                embedding BLOB NOT NULL
            )
            "#,
        )
        .execute(pool)
        .await?;

        // FTS5 virtual table for chunk full-text search
        sqlx::query(
            r#"
            CREATE VIRTUAL TABLE IF NOT EXISTS doc_chunks_fts USING fts5(
                content,
                heading,
                content='doc_chunks',
                content_rowid='id'
            )
            "#,
        )
        .execute(pool)
        .await?;

        // Triggers for chunk FTS sync
        sqlx::query(
            r#"
            CREATE TRIGGER IF NOT EXISTS doc_chunks_fts_insert AFTER INSERT ON doc_chunks BEGIN
                INSERT INTO doc_chunks_fts(rowid, content, heading)
                VALUES (NEW.id, NEW.content, NEW.heading);
            END
            "#,
        )
        .execute(pool)
        .await?;

        sqlx::query(
            r#"
            CREATE TRIGGER IF NOT EXISTS doc_chunks_fts_delete AFTER DELETE ON doc_chunks BEGIN
                INSERT INTO doc_chunks_fts(doc_chunks_fts, rowid, content, heading)
                VALUES ('delete', OLD.id, OLD.content, OLD.heading);
            END
            "#,
        )
        .execute(pool)
        .await?;

        // Indexes for chunk queries
        sqlx::query("CREATE INDEX IF NOT EXISTS idx_doc_chunks_file ON doc_chunks(file_path)")
            .execute(pool)
            .await?;
        sqlx::query("CREATE INDEX IF NOT EXISTS idx_doc_chunks_type ON doc_chunks(chunk_type)")
            .execute(pool)
            .await?;

        Ok(())
    }

    /// Build HNSW vector index from existing embeddings in the database.
    /// Returns None if no embeddings exist or dimension cannot be determined.
    async fn build_vector_index(pool: &SqlitePool) -> Option<Arc<VectorIndex>> {
        // Check if there are any embeddings
        let count: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM chunk_embeddings")
            .fetch_one(pool)
            .await
            .ok()?;

        if count.0 == 0 {
            return None;
        }

        // Determine embedding dimension from first embedding
        let dim_row: (Vec<u8>,) = sqlx::query_as("SELECT embedding FROM chunk_embeddings LIMIT 1")
            .fetch_one(pool)
            .await
            .ok()?;

        let dimension = dim_row.0.len() / 4; // f32 = 4 bytes
        if dimension == 0 {
            return None;
        }

        let vi = Arc::new(VectorIndex::new(dimension, count.0 as usize).ok()?);

        // Load all embeddings into the HNSW index
        let rows: Vec<(i64, Vec<u8>)> = sqlx::query_as(
            "SELECT chunk_id, embedding FROM chunk_embeddings"
        )
        .fetch_all(pool)
        .await
        .ok()?;

        let mut loaded = 0usize;
        for (chunk_id, embedding_bytes) in &rows {
            let embedding = bytes_to_embedding(embedding_bytes);
            if vi.add(*chunk_id, &embedding).is_ok() {
                loaded += 1;
            }
        }

        tracing::info!(
            total = rows.len(),
            loaded = loaded,
            dimension = dimension,
            "Built HNSW vector index from database"
        );

        Some(vi)
    }

    /// Add or update a document in the index.
    ///
    /// For PDF, Word (doc/docx) and PowerPoint (ppt/pptx) files, automatically
    /// parses the content using the Docling service (as Markdown).
    /// For text files, reads the content directly.
    /// Excel files (xlsx/xls) are imported into a per-document SQLite database
    /// (see `excel_db` module) and a structural summary is indexed.
    /// Other binary files are indexed with metadata only.
    /// 
    /// For parsed documents and Markdown files, document chunks are also stored
    /// and embedded for semantic (vector) search.
    pub async fn add_document(&self, file_path: &str, workspace_root: &str) -> Result<()> {
        let full_path = Path::new(workspace_root).join(file_path);
        if !full_path.exists() {
            anyhow::bail!("File does not exist: {}", file_path);
        }

        let filename = full_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(file_path)
            .to_string();

        let dir_path = Path::new(file_path)
            .parent()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default();
        let dir_path = if dir_path.is_empty() { ".".to_string() } else { dir_path };

        let ext = full_path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_lowercase();

        let content_type = match ext.as_str() {
            "pdf" => "pdf",
            "md" | "markdown" => "markdown",
            "html" | "htm" => "html",
            "xlsx" | "xls" => "excel",
            "docx" | "doc" => "word",
            "pptx" | "ppt" => "presentation",
            _ => "text",
        };

        let metadata = tokio::fs::metadata(&full_path).await?;
        let size = metadata.len() as i64;

        // Extract text content based on file type
        let mut doc_hash = String::new();
        let content_text = if matches!(ext.as_str(), "pdf" | "doc" | "docx" | "ppt" | "pptx") {
            // Parse PDF / Word / PowerPoint documents using Docling service
            // (returns Markdown). Legacy .doc/.ppt binaries are converted to
            // .docx/.pptx inside the service.
            match self.parse_with_docling(&full_path.to_string_lossy(), file_path, workspace_root).await {
                Ok((markdown, hash)) => {
                    doc_hash = hash;
                    markdown
                }
                Err(e) => {
                    warn!(file = %file_path, err = %e, "Failed to parse document with Docling");
                    // Graceful degradation: while the Docling stack is still
                    // installing on a fresh setup, fall back to the lightweight
                    // pdftext parser so PDFs remain searchable instead of being
                    // stored as an error placeholder. Word docs still need Docling.
                    if ext == "pdf" {
                        match self.parse_pdf_with_pdftext_fallback(&full_path.to_string_lossy()).await {
                            Ok(text) if !text.trim().is_empty() => {
                                info!(file = %file_path, "Indexed PDF via pdftext fallback (Docling unavailable)");
                                text
                            }
                            Ok(_) => format!(
                                "[Document parse pending: {} — no extractable text layer (likely a scanned PDF). Re-index once Docling finishes installing.]",
                                e
                            ),
                            Err(fallback_err) => format!(
                                "[Document parse pending: {} — pdftext fallback also unavailable ({}). Dependencies are still installing; re-index the file once installation completes.]",
                                e, fallback_err
                            ),
                        }
                    } else {
                        format!("[Document parse error: {}]", e)
                    }
                }
            }
        } else if matches!(ext.as_str(), "md" | "markdown" | "html" | "htm" | "txt" | "csv" | "json" | "xml" | "yaml" | "yml" | "toml" | "rs" | "py" | "js" | "ts" | "tsx" | "jsx" | "css" | "sh" | "bash") {
            // Read text files directly
            match tokio::fs::read_to_string(&full_path).await {
                Ok(text) => text,
                Err(e) => {
                    warn!(file = %file_path, err = %e, "Failed to read text file for indexing");
                    String::new()
                }
            }
        } else if matches!(ext.as_str(), "xlsx" | "xls") {
            // Excel files: parse into a per-document SQLite database (one table
            // per sheet, every column indexed) and index a structural summary.
            match crate::excel_db::import_excel(&self.data_dir, &self.user_id, file_path, workspace_root).await {
                Ok(summary) => summary.to_index_text(),
                Err(e) => {
                    warn!(file = %file_path, err = %e, "Failed to import Excel into SQLite");
                    format!("[Excel import error: {}]", e)
                }
            }
        } else {
            // Binary files (docx, etc.) - no content extraction for now
            String::new()
        };

        // Truncate very long content (use char boundary to avoid cutting UTF-8 mid-character)
        let content_text = if content_text.len() > MAX_INDEX_CONTENT_LEN {
            let mut end = MAX_INDEX_CONTENT_LEN;
            // Walk back to find a valid char boundary
            while end > 0 && !content_text.is_char_boundary(end) {
                end -= 1;
            }
            let mut truncated = content_text[..end].to_string();
            truncated.push_str("\n\n[... content truncated for indexing ...]");
            truncated
        } else {
            content_text
        };

        // Upsert into database
        let now = chrono::Utc::now().to_rfc3339();

        sqlx::query(
            r#"
            INSERT INTO documents (file_path, dir_path, filename, content_type, size, content_text, doc_hash, indexed_at)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
            ON CONFLICT(file_path) DO UPDATE SET
                dir_path = ?2,
                filename = ?3,
                content_type = ?4,
                size = ?5,
                content_text = ?6,
                doc_hash = ?7,
                indexed_at = ?8,
                summary = CASE WHEN excluded.content_text IS NOT documents.content_text
                               THEN '' ELSE documents.summary END,
                detail_summary = CASE WHEN excluded.content_text IS NOT documents.content_text
                                      THEN '' ELSE documents.detail_summary END
            "#,
        )
        .bind(file_path)
        .bind(&dir_path)
        .bind(&filename)
        .bind(content_type)
        .bind(size)
        .bind(&content_text)
        .bind(&doc_hash)
        .bind(&now)
        .execute(&self.pool)
        .await?;

        // Preserve the row for file visibility and incremental re-indexing,
        // but never mark a placeholder as searchable or embed the error text.
        if matches!(content_type, "pdf" | "word" | "presentation")
            && (content_text.trim().is_empty() || content_text.starts_with("[Document parse"))
        {
            self.delete_file_chunks(file_path).await?;
            anyhow::bail!("Document saved but no text was extracted; retry indexing later");
        }

        // For parsed documents and Markdown files, also store chunks for
        // vector search
        if matches!(ext.as_str(), "pdf" | "doc" | "docx" | "ppt" | "pptx" | "md" | "markdown") && !content_text.is_empty() {
            // Delete existing chunks first (in case of re-index)
            self.delete_file_chunks(file_path).await?;
            
            // Chunk the document and store with embeddings
            if let Err(e) = self.store_document_chunks(file_path, &content_text).await {
                warn!(file = %file_path, err = %e, "Failed to store document chunks for vector search");
                // Don't fail the whole operation - FTS still works
            }
        }

        info!(file = %file_path, content_type = %content_type, "Document indexed");
        Ok(())
    }

    /// Remove a file from the index.
    pub async fn remove_file(&self, file_path: &str) -> Result<()> {
        sqlx::query("DELETE FROM documents WHERE file_path = ?")
            .bind(file_path)
            .execute(&self.pool)
            .await?;

        // Also delete document chunks (cascades to embeddings via FK)
        self.delete_file_chunks(file_path).await?;

        // If it was an Excel file, also drop its imported SQLite database.
        let ext = file_path.rsplit('.').next().unwrap_or("").to_lowercase();
        if matches!(ext.as_str(), "xlsx" | "xls") {
            if let Err(e) = crate::excel_db::remove_db_for(&self.data_dir, &self.user_id, file_path).await {
                warn!(file = %file_path, err = %e, "Failed to remove Excel database");
            }
        }

        info!(file = %file_path, "Document removed from index");
        Ok(())
    }

    /// Remove all documents under a directory from the index.
    pub async fn remove_directory(&self, dir_path: &str) -> Result<()> {
        // Remove the directory itself and all files under it
        let pattern = if dir_path == "." {
            "%".to_string()
        } else {
            format!("{}%", dir_path)
        };

        // Get file paths before deleting (to also delete chunks)
        let files: Vec<String> = sqlx::query_scalar(
            "SELECT file_path FROM documents WHERE dir_path = ?1 OR dir_path LIKE ?2"
        )
        .bind(dir_path)
        .bind(&pattern)
        .fetch_all(&self.pool)
        .await?;

        sqlx::query("DELETE FROM documents WHERE dir_path = ? OR dir_path LIKE ?")
            .bind(dir_path)
            .bind(&pattern)
            .execute(&self.pool)
            .await?;

        // Delete chunks for all removed files
        for file_path in files {
            let _ = self.delete_file_chunks(&file_path).await;
        }

        info!(dir = %dir_path, "Directory removed from index");
        Ok(())
    }

    /// Update index when a file or directory is moved.
    ///
    /// Updates file_path and dir_path for affected documents.
    pub async fn move_path(&self, from: &str, to: &str) -> Result<()> {
        // Check if it's a file move (exact match) or directory move (prefix match)
        let exact = sqlx::query(
            "UPDATE documents SET file_path = ?1, dir_path = ?2, indexed_at = ?3 WHERE file_path = ?4"
        )
        .bind(to)
        .bind(
            Path::new(to)
                .parent()
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_default(),
        )
        .bind(chrono::Utc::now().to_rfc3339())
        .bind(from)
        .execute(&self.pool)
        .await?;

        if exact.rows_affected() == 0 {
            // Might be a directory move - update all files under the directory
            let from_prefix = format!("{}/", from);

            // Get all documents under the old directory
            let docs = sqlx::query_as::<_, (i64, String)>(
                "SELECT id, file_path FROM documents WHERE file_path LIKE ?1 OR dir_path = ?2 OR dir_path LIKE ?3"
            )
            .bind(format!("{}%", from_prefix))
            .bind(from)
            .bind(format!("{}/%", from))
            .fetch_all(&self.pool)
            .await?;

            let count = docs.len();
            for (id, old_path) in docs {
                let new_path = old_path.replacen(from, to, 1);
                let new_dir = Path::new(&new_path)
                    .parent()
                    .map(|p| p.to_string_lossy().to_string())
                    .unwrap_or_default();

                sqlx::query("UPDATE documents SET file_path = ?1, dir_path = ?2, indexed_at = ?3 WHERE id = ?4")
                    .bind(&new_path)
                    .bind(&new_dir)
                    .bind(chrono::Utc::now().to_rfc3339())
                    .bind(&id)
                    .execute(&self.pool)
                    .await?;
            }

            if count > 0 {
                info!(from = %from, to = %to, count = count, "Directory moved in index");
            }
        } else {
            info!(from = %from, to = %to, "File moved in index");
        }

        Ok(())
    }

    /// Search documents by keyword using FTS5.
    ///
    /// Returns matching documents with relevance scores and content snippets.
    pub async fn search(&self, query: &str, limit: u32) -> Result<Vec<IndexedDocument>> {
        // Use FTS5 search with snippet extraction
        let docs = sqlx::query_as::<_, IndexedDocumentRow>(
            r#"
            SELECT d.id, d.file_path, d.dir_path, d.filename, d.content_type, d.size, d.indexed_at,
                   snippet(documents_fts, 1, '>>>', '<<<', '...', 32) as snippet,
                   d.is_public,
                   rank
            FROM documents_fts
            JOIN documents d ON d.id = documents_fts.rowid
            WHERE documents_fts MATCH ?1
            ORDER BY rank
            LIMIT ?2
            "#,
        )
        .bind(query)
        .bind(limit as i64)
        .fetch_all(&self.pool)
        .await?;

        Ok(docs
            .into_iter()
            .map(|r| IndexedDocument {
                id: r.id,
                file_path: r.file_path,
                dir_path: r.dir_path,
                filename: r.filename,
                content_type: r.content_type,
                size: r.size,
                indexed_at: r.indexed_at,
                snippet: r.snippet,
                is_public: r.is_public,
            })
            .collect())
    }

    /// List all indexed documents in a directory.
    pub async fn list_by_directory(&self, dir_path: &str) -> Result<Vec<IndexedDocument>> {
        let docs = sqlx::query_as::<_, IndexedDocumentRow>(
            r#"
            SELECT id, file_path, dir_path, filename, content_type, size, indexed_at,
                   substr(content_text, 1, 200) as snippet, is_public
            FROM documents
            WHERE dir_path = ?1
            ORDER BY filename
            "#,
        )
        .bind(dir_path)
        .fetch_all(&self.pool)
        .await?;

        Ok(docs
            .into_iter()
            .map(|r| IndexedDocument {
                id: r.id,
                file_path: r.file_path,
                dir_path: r.dir_path,
                filename: r.filename,
                content_type: r.content_type,
                size: r.size,
                indexed_at: r.indexed_at,
                snippet: r.snippet,
                is_public: r.is_public,
            })
            .collect())
    }

    /// Whether a document row already exists for this file. Lightweight check
    /// used by incremental re-indexing to skip files that are already indexed.
    pub async fn is_indexed(&self, file_path: &str) -> Result<bool> {
        let row = sqlx::query_as::<_, (i64,)>(
            "SELECT 1 FROM documents WHERE file_path = ?1"
        )
        .bind(file_path)
        .fetch_optional(&self.pool)
        .await?;

        Ok(row.is_some())
    }

    /// True when the document still needs (re)indexing: it has no index row,
    /// or its stored text is empty / a parse-error placeholder (e.g. a format
    /// that was not supported yet when the file was first indexed).
    pub async fn needs_index(&self, file_path: &str) -> Result<bool> {
        let row = sqlx::query_as::<_, (String,)>(
            "SELECT content_text FROM documents WHERE file_path = ?1"
        )
        .bind(file_path)
        .fetch_optional(&self.pool)
        .await?;

        Ok(match row {
            None => true,
            Some((text,)) => {
                let text = text.trim();
                text.is_empty()
                    || text.starts_with("[Document parse")
                    || text.starts_with("[Excel import error")
            }
        })
    }

    /// Indexed content converted to readable plain text. HTML markup is
    /// stripped (the stored text stays raw for the HTML preview); other
    /// formats are returned unchanged. None when the file is not indexed.
    pub async fn get_plain_text(&self, file_path: &str) -> Result<Option<String>> {
        let row: Option<(String, String)> = sqlx::query_as(
            "SELECT content_type, content_text FROM documents WHERE file_path = ?1",
        )
        .bind(file_path)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|(content_type, text)| {
            if content_type == "html" {
                html_to_plain_text(&text)
            } else {
                text
            }
        }))
    }

    /// Get the full indexed content of a document by its file path.
    /// Returns None if the file is not indexed.
    pub async fn get_content(&self, file_path: &str) -> Result<Option<String>> {
        let row = sqlx::query_as::<_, (String,)>(
            "SELECT content_text FROM documents WHERE file_path = ?1"
        )
        .bind(file_path)
        .fetch_optional(&self.pool)
        .await?;

        Ok(row.map(|r| r.0))
    }

    /// Overwrite the indexed content text of a document — the parsed preview
    /// (e.g. a user-edited PDF extraction). FTS stays in sync via the
    /// `documents_fts_update` trigger; both AI summaries are cleared because
    /// they are stale once the content changed, and chunks are rebuilt so
    /// vector search matches the edited text.
    pub async fn update_content(&self, file_path: &str, content: &str) -> Result<()> {
        let updated = sqlx::query(
            "UPDATE documents SET content_text = ?2, summary = '', detail_summary = '' WHERE file_path = ?1"
        )
        .bind(file_path)
        .bind(content)
        .execute(&self.pool)
        .await?;

        if updated.rows_affected() == 0 {
            anyhow::bail!("Document not indexed: {}", file_path);
        }

        let ext = file_path
            .rsplit('.')
            .next()
            .unwrap_or("")
            .to_lowercase();
        if matches!(ext.as_str(), "pdf" | "doc" | "docx" | "md" | "markdown") && !content.is_empty() {
            self.delete_file_chunks(file_path).await?;
            if let Err(e) = self.store_document_chunks(file_path, content).await {
                warn!(file = %file_path, err = %e, "Failed to re-chunk edited document");
            }
        }

        info!(file = %file_path, "Document content updated");
        Ok(())
    }

    /// Get a character-based slice of the indexed content, for paginated preview.
    ///
    /// `offset` is 0-based and counted in Unicode code points (SQLite
    /// `substr`/`length` semantics on TEXT), so slices never split a
    /// multi-byte UTF-8 character. Returns `(slice, total_chars)`, or None
    /// if the file is not indexed.
    pub async fn get_content_slice(
        &self,
        file_path: &str,
        offset: i64,
        limit: i64,
    ) -> Result<Option<(String, i64)>> {
        let row = sqlx::query_as::<_, (String, i64)>(
            // substr is 1-indexed on characters for TEXT
            "SELECT substr(content_text, ?2 + 1, ?3), length(content_text) FROM documents WHERE file_path = ?1"
        )
        .bind(file_path)
        .bind(offset)
        .bind(limit)
        .fetch_optional(&self.pool)
        .await?;

        Ok(row)
    }

    /// Find the character offset where a chunk's content starts within the
    /// document's indexed full text.
    ///
    /// Chunks are stored separately from `documents.content_text`, so this
    /// locates the chunk by its opening characters (which are verbatim from
    /// the source even for re-joined chunks). The returned offset uses the
    /// same Unicode-code-point unit as [`WorkspaceIndex::get_content_slice`],
    /// so it can be passed straight to `doc_content`. Returns None when the
    /// position cannot be determined.
    pub async fn find_chunk_offset(&self, file_path: &str, chunk_content: &str) -> Result<Option<i64>> {
        let Some(full) = self.get_content(file_path).await? else {
            return Ok(None);
        };
        Ok(locate_offset(&full, chunk_content))
    }

    /// Get the Docling document hash for a file (used for image asset URLs).
    /// Returns None if the file is not indexed or has no doc_hash.
    pub async fn get_doc_hash(&self, file_path: &str) -> Result<Option<String>> {
        let row = sqlx::query_as::<_, (String,)>(
            "SELECT doc_hash FROM documents WHERE file_path = ?1"
        )
        .bind(file_path)
        .fetch_optional(&self.pool)
        .await?;

        Ok(row.and_then(|r| if r.0.is_empty() { None } else { Some(r.0) }))
    }

    /// List all indexed documents (optionally filtered by directory prefix).
    pub async fn list_all(&self, dir_prefix: Option<&str>) -> Result<Vec<IndexedDocument>> {
        let docs = if let Some(prefix) = dir_prefix {
            let pattern = format!("{}%", prefix);
            sqlx::query_as::<_, IndexedDocumentRow>(
                r#"
                SELECT id, file_path, dir_path, filename, content_type, size, indexed_at,
                       substr(content_text, 1, 200) as snippet, is_public
                FROM documents
                WHERE dir_path LIKE ?1 OR dir_path = ?1
                ORDER BY dir_path, filename
                "#,
            )
            .bind(&pattern)
            .fetch_all(&self.pool)
            .await?
        } else {
            sqlx::query_as::<_, IndexedDocumentRow>(
                r#"
                SELECT id, file_path, dir_path, filename, content_type, size, indexed_at,
                       substr(content_text, 1, 200) as snippet, is_public
                FROM documents
                ORDER BY dir_path, filename
                "#,
            )
            .fetch_all(&self.pool)
            .await?
        };

        Ok(docs
            .into_iter()
            .map(|r| IndexedDocument {
                id: r.id,
                file_path: r.file_path,
                dir_path: r.dir_path,
                filename: r.filename,
                content_type: r.content_type,
                size: r.size,
                indexed_at: r.indexed_at,
                snippet: r.snippet,
                is_public: r.is_public,
            })
            .collect())
    }

   /// Get the count of indexed documents.
    pub async fn count(&self) -> Result<i64> {
        let row = sqlx::query_as::<_, (i64,)>("SELECT COUNT(*) FROM documents")
            .fetch_one(&self.pool)
            .await?;
        Ok(row.0)
    }

    // ========== Public document access ==========

    /// Read the public flag of an indexed document.
    /// Returns None when the document is not indexed.
    pub async fn is_public(&self, file_path: &str) -> Result<Option<bool>> {
        let row = sqlx::query_as::<_, (bool,)>(
            "SELECT is_public FROM documents WHERE file_path = ?1",
        )
        .bind(file_path)
        .fetch_optional(&self.pool)
        .await?;

        Ok(row.map(|r| r.0))
    }

    /// Set the public flag of an indexed document.
    /// Returns false when the document is not indexed.
    pub async fn set_public(&self, file_path: &str, is_public: bool) -> Result<bool> {
        let result = sqlx::query("UPDATE documents SET is_public = ?2 WHERE file_path = ?1")
            .bind(file_path)
            .bind(is_public)
            .execute(&self.pool)
            .await?;

        Ok(result.rows_affected() > 0)
    }

    /// List public documents only (optionally filtered by directory prefix).
    ///
    /// Used for cross-user access to a public account's index; private
    /// documents are never returned.
    pub async fn list_public(&self, dir_prefix: Option<&str>) -> Result<Vec<IndexedDocument>> {
        let docs = if let Some(prefix) = dir_prefix {
            let pattern = format!("{}%", prefix);
            sqlx::query_as::<_, IndexedDocumentRow>(
                r#"
                SELECT id, file_path, dir_path, filename, content_type, size, indexed_at,
                       substr(content_text, 1, 200) as snippet, is_public
                FROM documents
                WHERE is_public = 1 AND (dir_path LIKE ?1 OR dir_path = ?1)
                ORDER BY dir_path, filename
                "#,
            )
            .bind(&pattern)
            .fetch_all(&self.pool)
            .await?
        } else {
            sqlx::query_as::<_, IndexedDocumentRow>(
                r#"
                SELECT id, file_path, dir_path, filename, content_type, size, indexed_at,
                       substr(content_text, 1, 200) as snippet, is_public
                FROM documents
                WHERE is_public = 1
                ORDER BY dir_path, filename
                "#,
            )
            .fetch_all(&self.pool)
            .await?
        };

        Ok(docs
            .into_iter()
            .map(|r| IndexedDocument {
                id: r.id,
                file_path: r.file_path,
                dir_path: r.dir_path,
                filename: r.filename,
                content_type: r.content_type,
                size: r.size,
                indexed_at: r.indexed_at,
                snippet: r.snippet,
                is_public: r.is_public,
            })
            .collect())
    }

    /// Newest-indexed documents (all visibility), for the aggregated feed.
    ///
    /// Only [`FEED_DOC_EXTENSIONS`] files are returned: the feed is a reading
    /// stream, so scripts/code/images never show up there even when indexed.
    /// The filter lives in SQL so offset pagination stays exact.
    pub async fn list_recent(&self, limit: i64, offset: i64) -> Result<Vec<FeedDocument>> {
        let sql = format!(
            r#"
            SELECT file_path, dir_path, filename, content_type, size, indexed_at,
                   substr(content_text, 1, 20000) as snippet, summary, is_public
            FROM documents
            WHERE {}
            ORDER BY indexed_at DESC, id DESC
            LIMIT ?1 OFFSET ?2
            "#,
            feed_doc_extension_filter(),
        );
        let docs = sqlx::query_as::<_, FeedDocumentRow>(&sql)
            .bind(limit)
            .bind(offset)
            .fetch_all(&self.pool)
            .await?;

        Ok(docs.into_iter().map(FeedDocument::from).collect())
    }

    /// Newest-indexed public documents, for a public account's feed.
    /// Extension filter matches [`list_recent`](Self::list_recent).
    pub async fn list_public_recent(&self, limit: i64, offset: i64) -> Result<Vec<FeedDocument>> {
        let sql = format!(
            r#"
            SELECT file_path, dir_path, filename, content_type, size, indexed_at,
                   substr(content_text, 1, 20000) as snippet, summary, is_public
            FROM documents
            WHERE is_public = 1 AND ({})
            ORDER BY indexed_at DESC, id DESC
            LIMIT ?1 OFFSET ?2
            "#,
            feed_doc_extension_filter(),
        );
        let docs = sqlx::query_as::<_, FeedDocumentRow>(&sql)
            .bind(limit)
            .bind(offset)
            .fetch_all(&self.pool)
            .await?;

        Ok(docs.into_iter().map(FeedDocument::from).collect())
    }

    /// Index feed-eligible text documents that were created on disk without
    /// going through an indexing endpoint — a report generated by a shell
    /// script, a file dropped into the workspace, and so on. Only missing
    /// rows are added, and at most `limit` per call so a large backlog cannot
    /// stall a feed request. Returns the number of rows created.
    pub async fn sync_missing_feed_docs(&self, workspace_root: &str, limit: usize) -> Result<usize> {
        if limit == 0 {
            return Ok(0);
        }
        // A brand-new account has no workspace directory yet.
        let has_workspace = tokio::fs::metadata(workspace_root)
            .await
            .map(|m| m.is_dir())
            .unwrap_or(false);
        if !has_workspace {
            return Ok(0);
        }
        let store = crate::file_store::FileStore::new(workspace_root);
        let files = store.list_dir_recursive(".").await?;

        let mut indexed = 0usize;
        for file in files {
            if indexed >= limit {
                break;
            }
            let filename = file.rsplit('/').next().unwrap_or(&file).to_lowercase();
            let eligible = PLAIN_TEXT_FEED_EXTENSIONS
                .iter()
                .any(|ext| filename.ends_with(&format!(".{}", ext)));
            if !eligible {
                continue;
            }

            let exists = sqlx::query_as::<_, (i64,)>(
                "SELECT 1 FROM documents WHERE file_path = ?1",
            )
            .bind(&file)
            .fetch_optional(&self.pool)
            .await?
            .is_some();
            if exists {
                continue;
            }

            match self.add_document(&file, workspace_root).await {
                Ok(()) => indexed += 1,
                Err(e) => warn!(file = %file, err = %e, "Failed to index new feed document"),
            }
        }
        Ok(indexed)
    }

    /// Persist the AI teaser summary of one indexed document.
    pub async fn set_document_summary(&self, file_path: &str, summary: &str) -> Result<()> {
        sqlx::query("UPDATE documents SET summary = ?2 WHERE file_path = ?1")
            .bind(file_path)
            .bind(summary)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Persist the long-form AI summary shown above a document in the feed.
    pub async fn set_document_detail_summary(&self, file_path: &str, summary: &str) -> Result<()> {
        sqlx::query("UPDATE documents SET detail_summary = ?2 WHERE file_path = ?1")
            .bind(file_path)
            .bind(summary)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// The stored long-form summary plus content samples, read together
    /// when generating one. `public_only` restricts the lookup to documents
    /// their owner marked public (feed visitors).
    ///
    /// The head and tail are capped so a long document still fits in one
    /// prompt while its opening (thesis) and ending (conclusions) reach the
    /// model; `total_len` tells the caller whether anything was omitted.
    pub async fn get_detail_summary_source(
        &self,
        file_path: &str,
        public_only: bool,
    ) -> Result<Option<DetailSummarySource>> {
        let sql = if public_only {
            r#"
            SELECT detail_summary, filename, length(content_text) as total_len,
                   length(substr(content_text, 1, 6000)) as head_len,
                   substr(content_text, 1, 6000) as head,
                   CASE WHEN length(content_text) > 6000
                        THEN substr(content_text, -3000) ELSE '' END as tail
            FROM documents
            WHERE file_path = ?1 AND is_public = 1
            "#
        } else {
            r#"
            SELECT detail_summary, filename, length(content_text) as total_len,
                   length(substr(content_text, 1, 6000)) as head_len,
                   substr(content_text, 1, 6000) as head,
                   CASE WHEN length(content_text) > 6000
                        THEN substr(content_text, -3000) ELSE '' END as tail
            FROM documents
            WHERE file_path = ?1
            "#
        };
        let row: Option<DetailSummarySource> = sqlx::query_as(sql)
            .bind(file_path)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row)
    }

    /// The stored summary plus a head of the content text (for summary
    /// generation). Returns None when the document is not indexed.
    pub async fn get_summary_source(&self, file_path: &str) -> Result<Option<SummarySource>> {
        let row: Option<SummarySource> = sqlx::query_as(
            r#"
            SELECT summary, substr(content_text, 1, 4000) as head
            FROM documents
            WHERE file_path = ?1
            "#,
        )
        .bind(file_path)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row)
    }

    /// Keyword search (FTS5) restricted to public documents.
    ///
    /// Unlike [`WorkspaceIndex::search`], matching private documents are
    /// filtered out at the SQL level.
    pub async fn search_public(&self, query: &str, limit: u32) -> Result<Vec<IndexedDocument>> {
        let docs = sqlx::query_as::<_, IndexedDocumentRow>(
            r#"
            SELECT d.id, d.file_path, d.dir_path, d.filename, d.content_type, d.size, d.indexed_at,
                   snippet(documents_fts, 1, '>>>', '<<<', '...', 32) as snippet,
                   d.is_public,
                   rank
            FROM documents_fts
            JOIN documents d ON d.id = documents_fts.rowid
            WHERE documents_fts MATCH ?1 AND d.is_public = 1
            ORDER BY rank
            LIMIT ?2
            "#,
        )
        .bind(query)
        .bind(limit as i64)
        .fetch_all(&self.pool)
        .await?;

        Ok(docs
            .into_iter()
            .map(|r| IndexedDocument {
                id: r.id,
                file_path: r.file_path,
                dir_path: r.dir_path,
                filename: r.filename,
                content_type: r.content_type,
                size: r.size,
                indexed_at: r.indexed_at,
                snippet: r.snippet,
                is_public: r.is_public,
            })
            .collect())
    }

    /// Set of file paths currently marked public.
    async fn public_file_paths(&self) -> Result<std::collections::HashSet<String>> {
        let rows = sqlx::query_as::<_, (String,)>(
            "SELECT file_path FROM documents WHERE is_public = 1",
        )
        .fetch_all(&self.pool)
        .await?;

        Ok(rows.into_iter().map(|r| r.0).collect())
    }

    /// Semantic chunk search restricted to public documents.
    ///
    /// Mirrors the retrieval approach used by the `doc_retrieve` tool:
    /// generate a query embedding, run vector search over the whole index
    /// (no file filter), then post-filter chunks to the set of public
    /// `file_path`s and truncate to `top_k`. Falls back to a public-only
    /// FTS chunk search when the embedding service is unavailable.
    pub async fn search_chunks_public(&self, query: &str, top_k: u32) -> Result<Vec<ScoredChunk>> {
        let public_paths = self.public_file_paths().await?;
        if public_paths.is_empty() {
            return Ok(Vec::new());
        }

        let embedding_client = EmbeddingClient::shared();
        match embedding_client.embed_query(query).await {
            Ok(query_embedding) => {
                // Over-fetch so post-filtering still leaves enough candidates.
                let results = self.vector_search(&query_embedding, top_k * 4, None).await?;
                let mut filtered: Vec<ScoredChunk> = results
                    .into_iter()
                    .filter(|c| public_paths.contains(&c.file_path))
                    .collect();
                filtered.truncate(top_k as usize);
                if !filtered.is_empty() {
                    return Ok(filtered);
                }
                // Public documents may have no embeddings (service was down
                // at index time) — fall back to keyword search.
                tracing::info!("Vector search found no public chunks, falling back to public FTS chunk search");
                self.fts_chunk_search_public(query, top_k).await
            }
            Err(e) => {
                tracing::info!(err = %e, "Embedding failed, falling back to public FTS chunk search");
                self.fts_chunk_search_public(query, top_k).await
            }
        }
    }

    /// FTS5 chunk search restricted to public documents (fallback for
    /// [`WorkspaceIndex::search_chunks_public`] when embeddings are
    /// unavailable).
    async fn fts_chunk_search_public(&self, query: &str, top_k: u32) -> Result<Vec<ScoredChunk>> {
        let rows = sqlx::query_as::<_, DocChunkRow>(
            r#"
            SELECT c.id, c.file_path, c.chunk_type, c.content, c.heading, c.chunk_index, c.image_path, c.created_at
            FROM doc_chunks_fts fts
            JOIN doc_chunks c ON c.id = fts.rowid
            JOIN documents d ON d.file_path = c.file_path
            WHERE doc_chunks_fts MATCH ?1 AND d.is_public = 1
            ORDER BY rank
            LIMIT ?2
            "#,
        )
        .bind(query)
        .bind(top_k as i64)
        .fetch_all(&self.pool)
        .await?;

        Ok(rows.into_iter().map(|r| {
            let chunk: DocChunk = r.into();
            ScoredChunk {
                id: chunk.chunk_index as i64,
                file_path: chunk.file_path,
                chunk_type: chunk.chunk_type,
                content: chunk.content,
                heading: chunk.heading,
                chunk_index: chunk.chunk_index,
                image_path: chunk.image_path,
                score: 1.0,
            }
        }).collect())
    }

    /// Get the full indexed content of a document, only when it is public.
    /// Returns None when the file is not indexed or not public.
    pub async fn get_content_public(&self, file_path: &str) -> Result<Option<String>> {
        let row = sqlx::query_as::<_, (String,)>(
            "SELECT content_text FROM documents WHERE file_path = ?1 AND is_public = 1"
        )
        .bind(file_path)
        .fetch_optional(&self.pool)
        .await?;

        Ok(row.map(|r| r.0))
    }

    /// Get a character-based slice of a public document's indexed content,
    /// for paginated cross-user preview. Same semantics as
    /// [`WorkspaceIndex::get_content_slice`] but returns None for
    /// non-public documents.
    pub async fn get_content_slice_public(
        &self,
        file_path: &str,
        offset: i64,
        limit: i64,
    ) -> Result<Option<(String, i64)>> {
        let row = sqlx::query_as::<_, (String, i64)>(
            "SELECT substr(content_text, ?2 + 1, ?3), length(content_text) FROM documents WHERE file_path = ?1 AND is_public = 1"
        )
        .bind(file_path)
        .bind(offset)
        .bind(limit)
        .fetch_optional(&self.pool)
        .await?;

        Ok(row)
    }

    // ========== Docling Integration ==========

    /// Lightweight PDF text extraction used while Docling is unavailable.
    ///
    /// On a fresh install the bootstrap script installs `pdftext` within the
    /// first minute (phase 1), well before the multi-GB Docling stack finishes
    /// (phase 2). If `pdftext` is not ready yet but setup is still running, we
    /// wait briefly for it so the very first upload after install still yields
    /// searchable text rather than an error placeholder.
    async fn parse_pdf_with_pdftext_fallback(&self, pdf_path: &str) -> Result<String> {
        let manager = crate::docling_manager::DoclingManager::global();

        // Wait up to ~90s for pdftext to become available, but only while the
        // dependency setup is actively installing. If setup already failed or
        // was never started, do not block the request.
        if !manager.pdftext_ready() {
            let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(90);
            while tokio::time::Instant::now() < deadline {
                use crate::docling_manager::SetupState;
                match manager.setup_state() {
                    SetupState::Installing | SetupState::NotStarted => {
                        tokio::time::sleep(std::time::Duration::from_secs(3)).await;
                        if manager.pdftext_ready() {
                            break;
                        }
                    }
                    // Done/Failed/NotNeeded: stop waiting and try once below.
                    _ => break,
                }
            }
        }

        manager.extract_text_with_pdftext(pdf_path).await
    }

    /// Parse a PDF or Word file using the Docling HTTP service.
    ///
    /// If the service is not running, attempts to auto-start it (useful for
    /// the desktop app where the service is not started alongside the server).
    /// Returns the structured Markdown content and the document hash (for image assets).
    async fn parse_with_docling(&self, source_path: &str, file_path: &str, _workspace_root: &str) -> Result<(String, String)> {
        let service_url = crate::DoclingManager::service_url();

        // Ensure the Docling service is running (auto-start if needed).
        let manager = crate::docling_manager::DoclingManager::global();
        if !manager.is_healthy().await {
            info!("Docling service not reachable, attempting auto-start");
            let pdf = source_path.to_ascii_lowercase().ends_with(".pdf");
            if pdf && manager.pdftext_ready() {
                // Keep the service warming up, but use pdftext for this upload
                // if the model is not ready within the short startup budget.
                tokio::time::timeout(std::time::Duration::from_secs(8), manager.ensure_running())
                    .await.map_err(|_| anyhow::anyhow!("Docling is still starting"))??;
            } else {
                manager.ensure_running().await?;
            }
        }

        let client = crate::DoclingManager::client_builder(&service_url)
            .timeout(std::time::Duration::from_secs(180))
            .build()?;
        
        // Read the source document
        let file_content = tokio::fs::read(source_path).await?;
        
        // Send to Docling service
        let mime = match Path::new(source_path).extension().and_then(|e| e.to_str()).map(|e| e.to_lowercase()).as_deref() {
            Some("docx") => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
            Some("doc") => "application/msword",
            Some("pptx") => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
            Some("ppt") => "application/vnd.ms-powerpoint",
            _ => "application/pdf",
        };
        let form = reqwest::multipart::Form::new()
            .part("file", reqwest::multipart::Part::bytes(file_content)
                .file_name(Path::new(source_path).file_name().unwrap_or_default().to_string_lossy().to_string())
                .mime_str(mime)?);
        
        let response = client
            .post(format!("{}/convert", service_url))
            .multipart(form)
            .send()
            .await?;
        
        if !response.status().is_success() {
            let status = response.status();
            let body = response.text().await.unwrap_or_default();
            anyhow::bail!("Docling service error ({}): {}", status, body);
        }
        
        // Parse response
        #[derive(serde::Deserialize)]
        #[allow(dead_code)]
        struct ConvertResponse {
            markdown: String,
            tables: Vec<String>,
            images: Vec<serde_json::Value>,
            metadata: serde_json::Value,
        }
        
        let result: ConvertResponse = response.json().await?;
        
        // Extract doc_hash from metadata (used for image asset URLs)
        let doc_hash = result.metadata.get("doc_hash")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        
        info!(
            file = %file_path,
            tables = result.tables.len(),
            images = result.images.len(),
            doc_hash = %doc_hash,
            "Document parsed with Docling"
        );
        
        Ok((result.markdown, doc_hash))
    }

    // ========== Vector Search (Chunk Storage) ==========

    /// Store document chunks with embeddings for vector search.
    async fn store_document_chunks(&self, file_path: &str, content: &str) -> Result<()> {
        // Chunk the document
        let chunks = chunk_markdown(content, file_path);
        
        if chunks.is_empty() {
            return Ok(());
        }
        
        // Get the shared embedding client (reuses one HTTP connection pool)
        let embedding_client = EmbeddingClient::shared();
        
        // Prepare texts for embedding
        let texts: Vec<String> = chunks.iter().map(|c| {
            format!("{}\n{}", c.heading, c.content)
        }).collect();
        let text_refs: Vec<&str> = texts.iter().map(|s| s.as_str()).collect();
        
        // Generate embeddings (skip health check, fail gracefully)
        let embeddings = match embedding_client.embed_batch(&text_refs).await {
            Ok(e) => e,
            Err(e) => {
                warn!(err = %e, "Embedding service unavailable, storing text chunks only");
                Vec::new()
            }
        };
        
        // Lazily create the HNSW index on first insert. The cached index may
        // have been opened when the database had no embeddings yet.
        let vector_index = {
            let mut guard = self.vector_index.lock().unwrap();
            if guard.is_none()
                && let Some(dim) = embeddings.first().map(|e| e.len())
            {
                match VectorIndex::new(dim, embeddings.len()) {
                    Ok(vi) => {
                        info!(dimension = dim, "Created HNSW vector index on first embedding insert");
                        *guard = Some(Arc::new(vi));
                    }
                    Err(e) => warn!(err = %e, "Failed to create HNSW vector index"),
                }
            }
            guard.clone()
        };
        
        // Store chunks and embeddings
        for (position, chunk) in chunks.into_iter().enumerate() {
            // Insert chunk
            let chunk_id: i64 = sqlx::query_scalar(
                r#"
                INSERT INTO doc_chunks (file_path, chunk_type, content, heading, chunk_index, image_path)
                VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                RETURNING id
                "#
            )
            .bind(&chunk.file_path)
            .bind(&chunk.chunk_type)
            .bind(&chunk.content)
            .bind(&chunk.heading)
            .bind(chunk.chunk_index)
            .bind(&chunk.image_path)
            .fetch_one(&self.pool)
            .await?;
            
            // Text chunks remain available for the preview even without vectors.
            let Some(embedding) = embeddings.get(position) else { continue };
            let embedding_bytes = embedding_to_bytes(embedding);
            sqlx::query(
                "INSERT INTO chunk_embeddings (chunk_id, embedding) VALUES (?1, ?2)"
            )
            .bind(chunk_id)
            .bind(&embedding_bytes)
            .execute(&self.pool)
            .await?;
            
            // Add to HNSW index
            if let Some(ref vi) = vector_index {
                let _ = vi.add(chunk_id, embedding);
            }
        }
        
        info!(file = %file_path, "Stored document chunks for vector search");
        Ok(())
    }

    /// Delete all chunks for a file.
    pub async fn delete_file_chunks(&self, file_path: &str) -> Result<()> {
        // Get chunk IDs first (for cascade delete of embeddings)
        let chunk_ids: Vec<i64> = sqlx::query_scalar(
            "SELECT id FROM doc_chunks WHERE file_path = ?1"
        )
        .bind(file_path)
        .fetch_all(&self.pool)
        .await?;
        
        if chunk_ids.is_empty() {
            return Ok(());
        }
        
        // Remove from HNSW index first
        let vector_index = self.vector_index.lock().unwrap().clone();
        if let Some(ref vi) = vector_index {
            for chunk_id in &chunk_ids {
                let _ = vi.remove(*chunk_id);
            }
        }
        
        // Delete embeddings
        for chunk_id in &chunk_ids {
            sqlx::query("DELETE FROM chunk_embeddings WHERE chunk_id = ?1")
                .bind(chunk_id)
                .execute(&self.pool)
                .await?;
        }
        
        // Delete chunks
        sqlx::query("DELETE FROM doc_chunks WHERE file_path = ?1")
            .bind(file_path)
            .execute(&self.pool)
            .await?;
        
        Ok(())
    }

    /// Get all chunks for a file.
    pub async fn get_file_chunks(&self, file_path: &str) -> Result<Vec<DocChunk>> {
        let chunks = sqlx::query_as::<_, DocChunkRow>(
            r#"
            SELECT id, file_path, chunk_type, content, heading, chunk_index, image_path, created_at
            FROM doc_chunks
            WHERE file_path = ?1
            ORDER BY chunk_index
            "#
        )
        .bind(file_path)
        .fetch_all(&self.pool)
        .await?;
        
        Ok(chunks.into_iter().map(|r| r.into()).collect())
    }

    /// Perform vector similarity search using HNSW index.
    ///
    /// Returns chunks ranked by cosine similarity to the query embedding.
    /// Falls back to brute-force if HNSW index is not available.
    pub async fn vector_search(
        &self,
        query_embedding: &[f32],
        top_k: u32,
        file_path_filter: Option<&str>,
    ) -> Result<Vec<ScoredChunk>> {
        // Try HNSW index first
        let vector_index = self.vector_index.lock().unwrap().clone();
        if let Some(ref vi) = vector_index {
            let search_start = std::time::Instant::now();
            
            // Search with larger k if filtering, then post-filter
            let search_k = if file_path_filter.is_some() {
                (top_k * 10).max(50) // Search more candidates when filtering
            } else {
                top_k
            };
            
            let results = vi.search(query_embedding, search_k)?;
            
            // Collect chunk IDs from HNSW results
            let chunk_ids: Vec<i64> = results.iter().map(|r| r.chunk_id).collect();
            
            if chunk_ids.is_empty() {
                return Ok(Vec::new());
            }
            
            // Fetch full chunk details from DB
            let placeholders: Vec<String> = chunk_ids.iter().map(|_| "?".to_string()).collect();
            let query = format!(
                "SELECT c.id, c.file_path, c.chunk_type, c.content, c.heading, c.chunk_index, c.image_path, c.created_at \
                 FROM doc_chunks c WHERE c.id IN ({})",
                placeholders.join(",")
            );
            
            let mut sql_query = sqlx::query_as::<_, DocChunkRow>(&query);
            for id in &chunk_ids {
                sql_query = sql_query.bind(id);
            }
            
            let rows: Vec<DocChunkRow> = sql_query.fetch_all(&self.pool).await?;
            
            // Build score map from HNSW results
            let score_map: std::collections::HashMap<i64, f32> = results
                .into_iter()
                .map(|r| (r.chunk_id, r.score))
                .collect();
            
            // Convert to ScoredChunk and optionally filter by file_path
            let mut scored: Vec<ScoredChunk> = rows
                .into_iter()
                .filter_map(|row| {
                    // Apply file_path filter if specified
                    if let Some(fp) = file_path_filter {
                        if row.file_path != fp {
                            return None;
                        }
                    }
                    let score = score_map.get(&row.id).copied().unwrap_or(0.0);
                    let chunk: DocChunk = row.into();
                    Some(ScoredChunk {
                        id: chunk.chunk_index as i64,
                        file_path: chunk.file_path,
                        chunk_type: chunk.chunk_type,
                        content: chunk.content,
                        heading: chunk.heading,
                        chunk_index: chunk.chunk_index,
                        image_path: chunk.image_path,
                        score,
                    })
                })
                .collect();
            
            // Sort by score descending
            scored.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal));
            scored.truncate(top_k as usize);
            
            tracing::info!(
                elapsed_ms = search_start.elapsed().as_millis() as u64,
                results = scored.len(),
                "HNSW vector search completed"
            );
            
            return Ok(scored);
        }
        
        // Fallback: brute-force search (no HNSW index)
        tracing::warn!("No HNSW index available, using brute-force vector search");
        let rows = if let Some(fp) = file_path_filter {
            sqlx::query_as::<_, ChunkEmbeddingRow>(
                r#"
                SELECT c.id, c.file_path, c.chunk_type, c.content, c.heading, c.chunk_index, c.image_path, e.embedding
                FROM chunk_embeddings e
                JOIN doc_chunks c ON c.id = e.chunk_id
                WHERE c.file_path = ?1
                "#
            )
            .bind(fp)
            .fetch_all(&self.pool)
            .await?
        } else {
            sqlx::query_as::<_, ChunkEmbeddingRow>(
                r#"
                SELECT c.id, c.file_path, c.chunk_type, c.content, c.heading, c.chunk_index, c.image_path, e.embedding
                FROM chunk_embeddings e
                JOIN doc_chunks c ON c.id = e.chunk_id
                "#
            )
            .fetch_all(&self.pool)
            .await?
        };
        
        let mut scored: Vec<ScoredChunk> = rows
            .into_iter()
            .map(|row| {
                let chunk_embedding = bytes_to_embedding(&row.embedding);
                let score = crate::embedding_client::cosine_similarity(query_embedding, &chunk_embedding);
                ScoredChunk {
                    id: row.id,
                    file_path: row.file_path,
                    chunk_type: row.chunk_type,
                    content: row.content,
                    heading: row.heading,
                    chunk_index: row.chunk_index,
                    image_path: row.image_path,
                    score,
                }
            })
            .collect();
        
        scored.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal));
        scored.truncate(top_k as usize);
        
        Ok(scored)
    }

    /// Perform hybrid search (FTS5 + vector).
    ///
    /// Combines keyword search with semantic search for best results.
    pub async fn hybrid_search(
        &self,
        query: &str,
        top_k: u32,
        file_paths: Option<&[String]>,
    ) -> Result<Vec<ScoredChunk>> {
        let search_start = std::time::Instant::now();
        
        let embedding_client = EmbeddingClient::shared();
        
        // Try semantic search directly (skip separate health check to save ~3s)
        tracing::info!("Generating query embedding");
        let embed_start = std::time::Instant::now();
        match embedding_client.embed_query(query).await {
            Ok(query_embedding) => {
                tracing::info!(embedding_dim = query_embedding.len(), elapsed_ms = embed_start.elapsed().as_millis(), "Query embedding generated");
                
                let vs_start = std::time::Instant::now();
                let result = if let Some(paths) = file_paths {
                    let mut all_results = Vec::new();
                    for path in paths {
                        let results = self.vector_search(&query_embedding, top_k, Some(path)).await?;
                        all_results.extend(results);
                    }
                    all_results.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal));
                    all_results.truncate(top_k as usize);
                    Ok(all_results)
                } else {
                    self.vector_search(&query_embedding, top_k, None).await
                };
                tracing::info!(elapsed_ms = vs_start.elapsed().as_millis(), "Vector search completed");
                tracing::info!(total_elapsed_ms = search_start.elapsed().as_millis(), "Hybrid search completed");
                result
            }
            Err(e) => {
                tracing::info!(err = %e, elapsed_ms = embed_start.elapsed().as_millis(), "Embedding failed, falling back to FTS5");
                let fts_start = std::time::Instant::now();
                let result = self.fts_chunk_search(query, top_k).await;
                tracing::info!(elapsed_ms = fts_start.elapsed().as_millis(), "FTS5 fallback search completed");
                tracing::info!(total_elapsed_ms = search_start.elapsed().as_millis(), "Hybrid search completed");
                result
            }
        }
    }

    /// FTS5-based chunk search (fallback when embedding service is unavailable or semantic search returns no results).
    pub async fn fts_chunk_search(&self, query: &str, top_k: u32) -> Result<Vec<ScoredChunk>> {
        let rows = sqlx::query_as::<_, DocChunkRow>(
            r#"
            SELECT c.id, c.file_path, c.chunk_type, c.content, c.heading, c.chunk_index, c.image_path, c.created_at
            FROM doc_chunks_fts fts
            JOIN doc_chunks c ON c.id = fts.rowid
            WHERE doc_chunks_fts MATCH ?1
            ORDER BY rank
            LIMIT ?2
            "#
        )
        .bind(query)
        .bind(top_k as i64)
        .fetch_all(&self.pool)
        .await?;
        
        Ok(rows.into_iter().map(|r| {
            let chunk: DocChunk = r.into();
            ScoredChunk {
                id: chunk.chunk_index as i64, // Use chunk_index as pseudo-id
                file_path: chunk.file_path,
                chunk_type: chunk.chunk_type,
                content: chunk.content,
                heading: chunk.heading,
                chunk_index: chunk.chunk_index,
                image_path: chunk.image_path,
                score: 1.0, // FTS results have equal score
            }
        }).collect())
    }
}

/// Locate the start of `chunk_content` within `full` text.
///
/// Chunk interiors may be re-joined (paragraph/sentence splitting normalizes
/// whitespace), but a chunk's opening characters are always verbatim from the
/// source. Tries progressively shorter prefixes (most specific first) and
/// returns the offset in Unicode code points.
pub fn locate_offset(full: &str, chunk_content: &str) -> Option<i64> {
    let trimmed = chunk_content.trim_start();
    let total = trimmed.chars().count();
    if total == 0 {
        return None;
    }

    let mut candidates: Vec<usize> = [64, 32, 16, 8].iter().map(|t| (*t).min(total)).collect();
    candidates.dedup();

    for n in candidates {
        let prefix: String = trimmed.chars().take(n).collect();
        if let Some(byte_pos) = full.find(&prefix) {
            return Some(full[..byte_pos].chars().count() as i64);
        }
    }
    None
}

/// A document entry from the workspace index.
#[derive(Debug, Clone, serde::Serialize)]
pub struct IndexedDocument {
    pub id: i64,
    pub file_path: String,
    pub dir_path: String,
    pub filename: String,
    pub content_type: String,
    pub size: i64,
    pub indexed_at: String,
    pub snippet: String,
    /// Whether the document is marked public by its owner.
    pub is_public: bool,
}

/// Internal row type for SQL query results.
#[derive(Debug, sqlx::FromRow)]
struct IndexedDocumentRow {
    id: i64,
    file_path: String,
    dir_path: String,
    filename: String,
    content_type: String,
    size: i64,
    indexed_at: String,
    snippet: String,
    is_public: bool,
}

/// An indexed document as it appears in the aggregated feed, carrying the
/// AI teaser summary (empty until generated).
#[derive(Debug, Clone)]
pub struct FeedDocument {
    pub file_path: String,
    pub dir_path: String,
    pub filename: String,
    pub content_type: String,
    pub size: i64,
    pub indexed_at: String,
    /// Raw head of the content text (SQL-truncated fallback display).
    pub snippet: String,
    /// AI-generated teaser summary; empty when not yet generated.
    pub summary: String,
    /// Whether the owner marked this document public (share eligibility).
    pub is_public: bool,
}

/// Internal row type for the feed document queries.
#[derive(Debug, sqlx::FromRow)]
struct FeedDocumentRow {
    file_path: String,
    dir_path: String,
    filename: String,
    content_type: String,
    size: i64,
    indexed_at: String,
    snippet: String,
    summary: String,
    is_public: bool,
}

impl From<FeedDocumentRow> for FeedDocument {
    fn from(r: FeedDocumentRow) -> Self {
        // HTML is indexed as-is (the detail view renders it in an iframe),
        // so the card snippet must drop the markup before display.
        let snippet = if r.content_type == "html" {
            html_to_plain_text(&r.snippet)
                .chars()
                .take(200)
                .collect()
        } else {
            r.snippet
        };
        FeedDocument {
            file_path: r.file_path,
            dir_path: r.dir_path,
            filename: r.filename,
            content_type: r.content_type,
            size: r.size,
            indexed_at: r.indexed_at,
            snippet,
            summary: r.summary,
            is_public: r.is_public,
        }
    }
}

/// Stored summary plus a content-text head, read together when generating
/// a document's teaser summary.
#[derive(Debug, sqlx::FromRow)]
pub struct SummarySource {
    pub summary: String,
    pub head: String,
}

/// Stored long-form summary plus the material needed to write one, read
/// together when a document is opened in the feed.
#[derive(Debug, sqlx::FromRow)]
pub struct DetailSummarySource {
    /// Long-form summary; empty until generated.
    pub detail_summary: String,
    pub filename: String,
    /// Character length of the full indexed content text.
    pub total_len: i64,
    /// Character length of `head` (tells whether the content was truncated).
    pub head_len: i64,
    /// Opening of the content text (SQL-truncated).
    pub head: String,
    /// Closing of the content text, so conclusions are not missed.
    pub tail: String,
}

/// Row type for doc_chunks queries.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct DocChunkRow {
    pub id: i64,
    pub file_path: String,
    pub chunk_type: String,
    pub content: String,
    pub heading: String,
    pub chunk_index: i32,
    pub image_path: Option<String>,
    pub created_at: String,
}

impl From<DocChunkRow> for DocChunk {
    fn from(row: DocChunkRow) -> Self {
        DocChunk {
            file_path: row.file_path,
            chunk_type: row.chunk_type,
            content: row.content,
            heading: row.heading,
            chunk_index: row.chunk_index,
            image_path: row.image_path,
        }
    }
}

/// Row type for chunk + embedding queries.
#[derive(Debug, sqlx::FromRow)]
struct ChunkEmbeddingRow {
    id: i64,
    file_path: String,
    chunk_type: String,
    content: String,
    heading: String,
    chunk_index: i32,
    image_path: Option<String>,
    embedding: Vec<u8>,
}

/// A document chunk with a relevance score.
#[derive(Debug, Clone, serde::Serialize)]
pub struct ScoredChunk {
    pub id: i64,
    pub file_path: String,
    pub chunk_type: String,
    pub content: String,
    pub heading: String,
    pub chunk_index: i32,
    pub image_path: Option<String>,
    pub score: f32,
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    async fn setup_test_index() -> (WorkspaceIndex, tempfile::TempDir) {
        let dir = tempdir().unwrap();
        let index = WorkspaceIndex::new(dir.path().to_str().unwrap(), "test-user")
            .await
            .unwrap();
        (index, dir)
    }

    #[tokio::test]
    async fn test_index_initialization() {
        let (index, _dir) = setup_test_index().await;
        assert_eq!(index.count().await.unwrap(), 0);
    }

    #[tokio::test]
    async fn test_add_text_document() {
        let (index, dir) = setup_test_index().await;

        // Create a test file
        let workspace = dir.path().join("test-workspace");
        tokio::fs::create_dir_all(&workspace).await.unwrap();
        tokio::fs::write(workspace.join("test.md"), "# Hello World\nThis is a test document.")
            .await
            .unwrap();

        let ws_str = workspace.to_string_lossy().to_string();
        index.add_document("test.md", &ws_str).await.unwrap();

        assert_eq!(index.count().await.unwrap(), 1);

        let docs = index.list_by_directory(".").await.unwrap();
        assert_eq!(docs.len(), 1);
        assert_eq!(docs[0].filename, "test.md");
        assert_eq!(docs[0].content_type, "markdown");
    }

    #[test]
    fn test_locate_offset() {
        let full = "# 雨的四季\n我喜欢雨，无论什么季节的雨，我都喜欢。\n\n春天，树叶开始闪出黄青。";

        // Exact chunk content (as stored for single-section chunks, trimmed)
        let offset = locate_offset(full, "我喜欢雨，无论什么季节的雨，我都喜欢。");
        assert_eq!(offset, Some(7)); // "# 雨的四季\n" is 7 characters

        // Leading whitespace in chunk content is ignored
        let offset = locate_offset(full, "  春天，树叶开始闪出黄青。");
        assert_eq!(offset, Some(28));

        // Content not present returns None
        assert_eq!(locate_offset(full, "冬天来了"), None);
        assert_eq!(locate_offset(full, ""), None);
    }

    #[tokio::test]
    async fn test_cached_index_shares_state() {
        let dir = tempdir().unwrap();
        let data_dir = dir.path().to_str().unwrap();

        // Two calls for the same user must return handles sharing the same
        // underlying pool — writes through one are visible through the other.
        let idx1 = WorkspaceIndex::cached(data_dir, "cache-test-user").await.unwrap();
        let idx2 = WorkspaceIndex::cached(data_dir, "cache-test-user").await.unwrap();

        let workspace = dir.path().join("test-workspace");
        tokio::fs::create_dir_all(&workspace).await.unwrap();
        tokio::fs::write(workspace.join("a.md"), "# Alpha\nCached index test document.")
            .await
            .unwrap();

        let ws_str = workspace.to_string_lossy().to_string();
        idx1.add_document("a.md", &ws_str).await.unwrap();

        let docs = idx2.list_all(None).await.unwrap();
        assert_eq!(docs.len(), 1);
        assert_eq!(docs[0].filename, "a.md");
    }

    #[tokio::test]
    async fn test_get_content_slice_paginates_by_characters() {
        let (index, dir) = setup_test_index().await;

        let workspace = dir.path().join("test-workspace");
        tokio::fs::create_dir_all(&workspace).await.unwrap();
        // 12 Chinese characters = 36 bytes; byte-based slicing would split chars
        tokio::fs::write(workspace.join("poem.md"), "# 诗\n陈太丘与友期行期日中")
            .await
            .unwrap();

        let ws_str = workspace.to_string_lossy().to_string();
        index.add_document("poem.md", &ws_str).await.unwrap();

        let full = index.get_content("poem.md").await.unwrap().unwrap();
        let total_chars = full.chars().count() as i64;

        // Pages must concatenate back to the full content without splitting chars
        let mut reassembled = String::new();
        let mut offset = 0i64;
        loop {
            let (slice, total) = index
                .get_content_slice("poem.md", offset, 5)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(total, total_chars);
            offset += slice.chars().count() as i64;
            reassembled.push_str(&slice);
            if offset >= total {
                break;
            }
        }
        assert_eq!(reassembled, full);

        // Unknown file returns None
        assert!(index.get_content_slice("nope.md", 0, 10).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn test_search_documents() {
        let (index, dir) = setup_test_index().await;

        let workspace = dir.path().join("test-workspace");
        tokio::fs::create_dir_all(&workspace).await.unwrap();
        tokio::fs::write(
            workspace.join("report.html"),
            "<html><body>Financial quarterly report analysis</body></html>",
        )
        .await
        .unwrap();

        let ws_str = workspace.to_string_lossy().to_string();
        index.add_document("report.html", &ws_str).await.unwrap();

        // Search should find the document
        let results = index.search("financial", 10).await.unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].filename, "report.html");
    }

    #[tokio::test]
    async fn test_remove_document() {
        let (index, dir) = setup_test_index().await;

        let workspace = dir.path().join("test-workspace");
        tokio::fs::create_dir_all(&workspace).await.unwrap();
        tokio::fs::write(workspace.join("temp.txt"), "temporary content").await.unwrap();

        let ws_str = workspace.to_string_lossy().to_string();
        index.add_document("temp.txt", &ws_str).await.unwrap();
        assert_eq!(index.count().await.unwrap(), 1);

        index.remove_file("temp.txt").await.unwrap();
        assert_eq!(index.count().await.unwrap(), 0);
    }

    #[tokio::test]
    async fn test_move_document() {
        let (index, dir) = setup_test_index().await;

        let workspace = dir.path().join("test-workspace");
        tokio::fs::create_dir_all(workspace.join("old_dir")).await.unwrap();
        tokio::fs::write(workspace.join("old_dir/file.txt"), "content").await.unwrap();

        let ws_str = workspace.to_string_lossy().to_string();
        index.add_document("old_dir/file.txt", &ws_str).await.unwrap();

        // Move the file
        index.move_path("old_dir/file.txt", "new_dir/file.txt").await.unwrap();

        let docs = index.list_all(None).await.unwrap();
        assert_eq!(docs.len(), 1);
        assert_eq!(docs[0].file_path, "new_dir/file.txt");
        assert_eq!(docs[0].dir_path, "new_dir");
    }

    #[tokio::test]
    async fn test_remove_directory() {
        let (index, dir) = setup_test_index().await;

        let workspace = dir.path().join("test-workspace");
        tokio::fs::create_dir_all(workspace.join("docs")).await.unwrap();
        tokio::fs::write(workspace.join("docs/a.txt"), "a").await.unwrap();
        tokio::fs::write(workspace.join("docs/b.txt"), "b").await.unwrap();

        let ws_str = workspace.to_string_lossy().to_string();
        index.add_document("docs/a.txt", &ws_str).await.unwrap();
        index.add_document("docs/b.txt", &ws_str).await.unwrap();
        assert_eq!(index.count().await.unwrap(), 2);

        index.remove_directory("docs").await.unwrap();
        assert_eq!(index.count().await.unwrap(), 0);
    }

    /// End-to-end Word indexing through the live Docling service.
    /// Requires: Docling service running on DOCLING_SERVICE_URL and the test
    /// fixture at the path in the JCOWORK_TEST_DOC env var (a legacy .doc).
    #[tokio::test]
    #[ignore]
    async fn test_add_word_document_via_docling() {
        let doc_path = std::env::var("JCOWORK_TEST_DOC")
            .expect("Set JCOWORK_TEST_DOC to a legacy .doc file to run this test");

        let (index, dir) = setup_test_index().await;
        let workspace = dir.path().join("test-workspace");
        tokio::fs::create_dir_all(&workspace).await.unwrap();
        tokio::fs::copy(&doc_path, workspace.join("course.doc")).await.unwrap();

        let ws_str = workspace.to_string_lossy().to_string();
        index.add_document("course.doc", &ws_str).await.unwrap();

        let content = index.get_content("course.doc").await.unwrap().unwrap();
        assert!(
            !content.starts_with("[Document parse error"),
            "Docling parsing failed: {}",
            content.chars().take(200).collect::<String>()
        );
        assert!(content.len() > 100, "expected real markdown content, got {} chars", content.len());

        // Word documents also get chunked for vector search
        let chunks = index.get_file_chunks("course.doc").await.unwrap();
        assert!(!chunks.is_empty(), "expected chunks for the Word document");
    }

    #[tokio::test]
    async fn test_add_excel_imports_sqlite_database() {
        use rust_xlsxwriter::Workbook;

        let (index, dir) = setup_test_index().await;
        let workspace = dir.path().join("test-workspace");
        tokio::fs::create_dir_all(&workspace).await.unwrap();

        // Build a real .xlsx on disk
        let mut wb = Workbook::new();
        let ws = wb.add_worksheet().set_name("库存").unwrap();
        ws.write_string(0, 0, "商品").unwrap();
        ws.write_string(0, 1, "数量").unwrap();
        ws.write_string(1, 0, "苹果").unwrap();
        ws.write_number(1, 1, 42).unwrap();
        wb.save(workspace.join("库存表.xlsx")).unwrap();

        let ws_str = workspace.to_string_lossy().to_string();
        index.add_document("库存表.xlsx", &ws_str).await.unwrap();

        // The FTS index holds the structural summary
        let content = index.get_content("库存表.xlsx").await.unwrap().unwrap();
        assert!(content.contains("库存"), "summary should mention the table name");
        assert!(content.contains("库存表.xlsx"));

        // The SQLite database was created with one table, two indexed columns
        let db_path = crate::excel_db::db_path_for(
            dir.path().to_str().unwrap(),
            "test-user",
            "库存表.xlsx",
        );
        let info = crate::excel_db::describe_database(&db_path).await.unwrap();
        assert_eq!(info.len(), 1);
        assert_eq!(info[0].name, "库存");
        assert_eq!(info[0].row_count, 1);
        assert_eq!(info[0].indexes.len(), 2);

        // Removing the file also removes the database
        index.remove_file("库存表.xlsx").await.unwrap();
        assert!(!db_path.exists());
    }

    #[tokio::test]
    async fn test_public_document_visibility() {
        let (index, dir) = setup_test_index().await;

        let workspace = dir.path().join("test-workspace");
        tokio::fs::create_dir_all(&workspace).await.unwrap();
        tokio::fs::write(
            workspace.join("public.md"),
            "# Public\nshareable knowledge content about rust",
        )
        .await
        .unwrap();
        tokio::fs::write(
            workspace.join("private.md"),
            "# Private\nhidden content about rust and secrets",
        )
        .await
        .unwrap();

        let ws_str = workspace.to_string_lossy().to_string();
        index.add_document("public.md", &ws_str).await.unwrap();
        index.add_document("private.md", &ws_str).await.unwrap();

        // Default state: everything private
        assert_eq!(index.is_public("public.md").await.unwrap(), Some(false));
        assert_eq!(index.is_public("nope.md").await.unwrap(), None);
        assert!(index.list_public(None).await.unwrap().is_empty());
        assert!(index.get_content_public("public.md").await.unwrap().is_none());
        assert!(index
            .get_content_slice_public("public.md", 0, 100)
            .await
            .unwrap()
            .is_none());

        // Flag one document public; unknown files report false
        assert!(index.set_public("public.md", true).await.unwrap());
        assert!(!index.set_public("nope.md", true).await.unwrap());
        assert_eq!(index.is_public("public.md").await.unwrap(), Some(true));

        // list_public shows only the public document
        let docs = index.list_public(None).await.unwrap();
        assert_eq!(docs.len(), 1);
        assert_eq!(docs[0].filename, "public.md");
        assert!(docs[0].is_public);

        // FTS search only returns public docs (both match "rust")
        let results = index.search_public("rust", 10).await.unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].filename, "public.md");

        // Content access is gated on the flag
        assert!(index.get_content_public("public.md").await.unwrap().is_some());
        assert!(index.get_content_public("private.md").await.unwrap().is_none());
        let slice = index
            .get_content_slice_public("public.md", 0, 100)
            .await
            .unwrap();
        assert!(slice.is_some());
        assert!(index
            .get_content_slice_public("private.md", 0, 100)
            .await
            .unwrap()
            .is_none());

        // Re-index preserves the flag (UPSERT does not touch is_public)
        index.add_document("public.md", &ws_str).await.unwrap();
        assert_eq!(index.is_public("public.md").await.unwrap(), Some(true));

        // Toggle back to private
        assert!(index.set_public("public.md", false).await.unwrap());
        assert!(index.list_public(None).await.unwrap().is_empty());
        assert!(index.search_public("rust", 10).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn test_search_chunks_public_gates_on_flag() {
        let (index, dir) = setup_test_index().await;

        let workspace = dir.path().join("test-workspace");
        tokio::fs::create_dir_all(&workspace).await.unwrap();
        tokio::fs::write(
            workspace.join("public.md"),
            "# Public\npublic sharing knowledge content",
        )
        .await
        .unwrap();
        tokio::fs::write(
            workspace.join("private.md"),
            "# Private\nprivate sharing knowledge content",
        )
        .await
        .unwrap();

        let ws_str = workspace.to_string_lossy().to_string();
        index.add_document("public.md", &ws_str).await.unwrap();
        index.add_document("private.md", &ws_str).await.unwrap();

        // Insert chunk rows directly: the embedding service may be
        // unavailable in tests, in which case add_document stores no chunks.
        // The FTS triggers keep doc_chunks_fts in sync, so the fallback
        // path stays exerciseable either way.
        for (path, text) in [
            ("public.md", "public sharing knowledge content"),
            ("private.md", "private sharing knowledge content"),
        ] {
            sqlx::query(
                "INSERT INTO doc_chunks (file_path, chunk_type, content, heading, chunk_index) VALUES (?1, 'text', ?2, '', 0)",
            )
            .bind(path)
            .bind(text)
            .execute(&index.pool)
            .await
            .unwrap();
        }

        // Without public documents, chunk search short-circuits to empty
        assert!(index.search_chunks_public("sharing", 5).await.unwrap().is_empty());
        // FTS chunk search (embedding-unavailable fallback) also gates on the flag
        assert!(index.fts_chunk_search_public("sharing", 5).await.unwrap().is_empty());

        index.set_public("public.md", true).await.unwrap();

        let fts = index.fts_chunk_search_public("sharing", 5).await.unwrap();
        assert!(!fts.is_empty(), "public chunks should be retrievable");
        assert!(fts.iter().all(|c| c.file_path == "public.md"));

        // search_chunks_public never returns chunks of private documents,
        // whether the vector or the FTS fallback path serves the query.
        let results = index.search_chunks_public("sharing", 5).await.unwrap();
        assert!(results.iter().all(|c| c.file_path == "public.md"));

        // Toggling the document private hides its chunks again
        index.set_public("public.md", false).await.unwrap();
        assert!(index.search_chunks_public("sharing", 5).await.unwrap().is_empty());
        assert!(index.fts_chunk_search_public("sharing", 5).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn test_sync_missing_feed_docs_indexes_new_text_documents() {
        let (index, dir) = setup_test_index().await;
        let workspace = dir.path().join("workspace");
        tokio::fs::create_dir_all(workspace.join("docs")).await.unwrap();
        tokio::fs::write(workspace.join("docs/fresh.html"), "<h1>Fresh</h1>")
            .await
            .unwrap();
        tokio::fs::write(workspace.join("notes.md"), "# Notes\n\nbody")
            .await
            .unwrap();
        tokio::fs::write(workspace.join("script.py"), "print(1)")
            .await
            .unwrap();

        let ws = workspace.to_string_lossy().to_string();
        assert_eq!(index.sync_missing_feed_docs(&ws, 10).await.unwrap(), 2);

        let recent = index.list_recent(10, 0).await.unwrap();
        let names: Vec<&str> = recent.iter().map(|d| d.filename.as_str()).collect();
        assert!(names.contains(&"fresh.html"));
        assert!(names.contains(&"notes.md"));
        assert!(!names.contains(&"script.py"), "scripts stay out of the feed");

        // Already indexed files are skipped on the next pass.
        assert_eq!(index.sync_missing_feed_docs(&ws, 10).await.unwrap(), 0);

        // The cap bounds how many new documents one feed read will index.
        tokio::fs::write(workspace.join("a.html"), "<h1>A</h1>").await.unwrap();
        tokio::fs::write(workspace.join("b.html"), "<h1>B</h1>").await.unwrap();
        assert_eq!(index.sync_missing_feed_docs(&ws, 1).await.unwrap(), 1);
    }

    #[tokio::test]
    async fn test_html_feed_snippet_and_plain_text_drop_markup() {
        let (index, dir) = setup_test_index().await;
        let workspace = dir.path().join("workspace");
        tokio::fs::create_dir_all(&workspace).await.unwrap();
        let html = "<!DOCTYPE html><html><head><style>:root{--ink:#1c1f23}</style>\
<script>var x = 1;</script></head><body><h1>智能座舱方案</h1>\
<p>核心结论：内存 32G &amp; 算力 20 TOPS。</p></body></html>";
        tokio::fs::write(workspace.join("report.html"), html)
            .await
            .unwrap();

        let ws = workspace.to_string_lossy().to_string();
        index.add_document("report.html", &ws).await.unwrap();

        // The raw markup is preserved: the feed's HTML detail renders it.
        let raw = index.get_content("report.html").await.unwrap().unwrap();
        assert!(raw.contains("<style>"));

        // Snippets and summary prompts get readable text instead.
        let plain = index.get_plain_text("report.html").await.unwrap().unwrap();
        assert!(plain.contains("核心结论：内存 32G & 算力 20 TOPS。"));
        assert!(!plain.contains('<'), "markup must be stripped: {}", plain);

        let recent = index.list_recent(10, 0).await.unwrap();
        assert_eq!(recent.len(), 1);
        assert!(recent[0].snippet.contains("智能座舱方案"));
        assert!(!recent[0].snippet.contains('<'), "snippet: {}", recent[0].snippet);
    }
}
