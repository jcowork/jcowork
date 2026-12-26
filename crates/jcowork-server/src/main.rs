//! Jcowork Server - Main entry point.
//!
//! Starts the axum HTTP server with WebSocket support,
//! initializes the session manager, tool registry, and LLM router.

use anyhow::Result;
use std::sync::Arc;
use std::sync::RwLock;
use tower_http::cors::CorsLayer;
use tracing::info;

use jcowork_gateway::{
    auth::AuthConfig,
    router::{self, AppState},
    session::SessionManager,
};
use jcowork_logs::LogWriter;
use jcowork_memory::{BuiltinMemoryProvider, MemoryManager};
use jcowork_server::config::ServerConfig;
use jcowork_skills::SkillManager;
use jcowork_storage::{AppSettingsStore, FeishuConfigStore};

#[tokio::main]
async fn main() -> Result<()> {
    // Load .env file
    let _ = dotenvy::dotenv();

    // Initialize tracing
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "jcowork=info".parse().unwrap()),
        )
        .init();

    // Load configuration
    let config = ServerConfig::from_env();
    info!(?config.host, ?config.port, ?config.data_dir, ?config.default_model, "Starting Jcowork Server");

    // Create data directory
    let data_dir = shellexpand::tilde(&config.data_dir).to_string();
    tokio::fs::create_dir_all(&data_dir).await?;

    let llm_router = jcowork_llm::LlmRouter::accounts(&data_dir);

    // Initialize memory provider (SQLite)
    let db_path = format!("{}/jcowork.db", data_dir);
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(10)
        .connect(&format!("sqlite:{}?mode=rwc", db_path))
        .await?;
    // Run schema migrations (tables: memories, skills, cron_jobs, etc.)
    jcowork_storage::migration::run_migrations(&pool).await?;
    let memory_provider = BuiltinMemoryProvider::new(pool.clone());
    memory_provider.init().await?;
    info!(db = %db_path, "Memory database initialized");

    let mut memory_manager = MemoryManager::new();
    memory_manager.add_provider(std::sync::Arc::new(memory_provider));
    let memory_manager = std::sync::Arc::new(memory_manager);

    // Initialize skill manager (shares the same pool — no locking conflicts)
    let skill_manager = Arc::new(SkillManager::new(pool.clone()));
    info!("Skill manager initialized");

    // Initialize cron scheduler (SQLite-backed: survives restarts, restores jobs)
    let mut cron_scheduler = jcowork_cron::CronScheduler::new();
    cron_scheduler.with_store(Arc::new(jcowork_storage::CronJobStore::new(pool.clone())));
    cron_scheduler.restore().await;
    let cron_scheduler = Arc::new(cron_scheduler);
    info!("Cron scheduler initialized (persistent)");

    // Initialize user store (global accounts database)
    let user_store = Arc::new(jcowork_storage::UserStore::new(&data_dir).await?);
    info!("User store initialized");

    // Seed the default admin account (fixed username, idempotent)
    if let Err(e) = jcowork_gateway::auth::ensure_default_admin(&user_store).await {
        tracing::warn!(error = %e, "Failed to seed default admin account");
    }

    // Initialize log writer
    let log_dir = format!("{}/logs", data_dir);
    let log_writer = Arc::new(LogWriter::new(log_dir.into()).await?);
    info!("Log writer initialized");

    // Feishu skill plumbing: per-user app configs, the shared client cache
    // (tenant-token cache), and the official CLI runner.
    let feishu_config_store = Arc::new(FeishuConfigStore::new(pool.clone()));
    let feishu_client_cache = Arc::new(dashmap::DashMap::new());
    let lark_cli = jcowork_feishu::lark_cli::LarkCliRunner::new(data_dir.clone());

    // Initialize tool registry
    let tool_registry = jcowork_gateway::ws::build_tool_registry(
        cron_scheduler.clone(),
        memory_manager.clone(),
        log_writer.clone(),
        lark_cli.clone(),
        feishu_config_store.clone(),
        feishu_client_cache.clone(),
    );

    // Initialize connector manager (user-managed API/MCP tool integrations).
    // Enabled connector tools are synced into the registry's dynamic area.
    let connector_manager = jcowork_connectors::ConnectorManager::new(pool.clone());
    connector_manager.attach_registry(tool_registry.clone()).await;
    if let Err(e) = connector_manager.sync_registry().await {
        tracing::warn!(err = %e, "Initial connector sync failed");
    }
    info!("Connector manager initialized");

    // Initialize session manager
    let session_manager = Arc::new(SessionManager::new());

    // Build app state
    let auth_config = AuthConfig {
        jwt_secret: config.jwt_secret.clone(),
        token_duration_hours: config.token_duration_hours,
    };

    // Fail fast on an explicitly-configured-but-incomplete SMS channel: starting
    // up anyway would leave every user unable to log in.
    let sms = router::SmsRuntime::from_env()?;
    // Same contract for the email channel.
    let mail = router::MailRuntime::from_env()?;

    let llm_router = Arc::new(RwLock::new(llm_router));
    // Shared with the summary service so feed summaries run on the model the
    // user actually chats with, not the deployment default.
    let user_settings = Arc::new(jcowork_storage::UserSettingsStore::new(pool.clone()));
    let summary = Arc::new(jcowork_gateway::summary::SummaryService::new(
        llm_router.clone(),
        user_settings.clone(),
        config.default_model.clone(),
    ));

    // Daily RSI (recursive self-improvement) runner for opted-in accounts.
    // Deployment-level settings are shared so an admin-configured source
    // directory is visible to the runner and to `GET /api/rsi`.
    let app_settings = Arc::new(AppSettingsStore::new(pool.clone()));
    let rsi = Arc::new(jcowork_gateway::rsi::RsiService::new(
        llm_router.clone(),
        config.default_model.clone(),
        tool_registry.clone(),
        log_writer.clone(),
        data_dir.clone(),
        user_store.clone(),
        user_settings.clone(),
        Arc::new(jcowork_storage::RsiStore::new(pool.clone())),
        cron_scheduler.clone(),
        app_settings.clone(),
    ));

    // Daemon coordinator: owns background task lifecycle, the FIFO
    // announcement queue and the hybrid voice foreground tool router.
    let daemon = jcowork_daemon::Daemon::new(jcowork_daemon::DaemonDeps {
        llm_router: llm_router.clone(),
        tool_registry: tool_registry.clone(),
        memory_manager: memory_manager.clone(),
        skill_manager: skill_manager.clone(),
        log_writer: log_writer.clone(),
        data_dir: data_dir.clone(),
        default_model: config.default_model.clone(),
        task_store: Some(Arc::new(jcowork_storage::BackgroundTaskStore::new(pool.clone()))),
        background_model: None,
        executor: None,
    });
    let recovered_tasks = daemon.recover_interrupted().await;
    if recovered_tasks > 0 {
        info!(count = recovered_tasks, "Marked interrupted background tasks after restart");
    }
    let daemon = Arc::new(daemon);

    let state = AppState {
        session_manager,
        auth_config,
        llm_router,
        default_model: config.default_model.clone(),
        cron_scheduler,
        memory_manager,
        skill_manager,
        tool_registry,
        daemon,
        connector_manager,
        user_store,
        log_writer,
        app_settings,
        captcha: Arc::new(router::CaptchaService::new()),
        summary,
        rsi: rsi.clone(),
        feishu_config_store,
        feishu_client_cache,
        lark_cli: lark_cli.clone(),
        feishu_bot: Arc::new(jcowork_gateway::feishu_bot::FeishuBotManager::new()),
        user_settings,
        sms,
        mail: Arc::new(RwLock::new(mail)),
        voice: Arc::new(RwLock::new(jcowork_voice::VoiceConfig::from_env())),
        data_dir: data_dir.clone(),
    };

    // An admin-configured mail channel (stored by /api/admin/mail) wins over
    // the environment on every restart.
    router::apply_stored_mail_config(&state).await;

    // Same for the voice channel: a Settings-page configuration wins over env.
    router::apply_stored_voice_config(&state).await;

    // Probe the Feishu CLI and reopen bot connections for accounts that had
    // the Feishu skill enabled before this restart. Spawned so a slow probe
    // (or a missing CLI) never delays the HTTP server.
    {
        let state = state.clone();
        tokio::spawn(async move {
            state.lark_cli.refresh().await;
            state.feishu_bot.restore(&state).await;
        });
    }

    // Build router
    router::knowledge::start(state.clone());
    router::start_project_notifications(state.clone());
    let app = router::build_router(state.clone())
        .layer(CorsLayer::permissive());

    // Spawn background cron executor — runs periodic tasks independently of WS connections
    jcowork_gateway::cron_executor::spawn_cron_executor(
        state.cron_scheduler.clone(),
        state.llm_router.clone(),
        state.default_model.clone(),
        state.summary.clone(),
        state.tool_registry.clone(),
        state.memory_manager.clone(),
        state.skill_manager.clone(),
        state.log_writer.clone(),
        state.data_dir.clone(),
        state.user_store.clone(),
    );
    info!("Background cron executor spawned");

    // Spawn the RSI scheduler — accounts that turned the nav switch on get
    // one analysis per local day (default from 03:00).
    rsi.spawn_scheduler();
    info!("RSI scheduler spawned");

    // Spawn the trash purger — permanently removes account records that have
    // been in the recycle bin for more than TRASH_RETENTION_DAYS days.
    jcowork_gateway::cron_executor::spawn_trash_purger(
        state.user_store.clone(),
        std::time::Duration::from_secs(3600),
    );
    info!("Trash purger spawned");

    // Bind and serve
    let addr = format!("{}:{}", config.host, config.port);
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    info!(%addr, "Jcowork Server listening");

    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await?;

    info!("Jcowork Server stopped");
    Ok(())
}

async fn shutdown_signal() {
    tokio::signal::ctrl_c()
        .await
        .expect("Failed to install Ctrl+C handler");
    info!("Shutdown signal received");
}
