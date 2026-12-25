//! Jcowork Desktop — Tauri v2 桌面应用
//!
//! 启动流程:
//! 1. 初始化 tracing + 加载 .env（优先从 app bundle 资源目录）
//! 2. 复用 jcowork-server 的初始化逻辑创建 AppState + Axum app
//! 3. 在后台 tokio task 中启动 Axum 服务器 (localhost:3000)
//! 4. 等待服务器就绪后，通过 Tauri 打开窗口加载 http://localhost:3000

use std::sync::Arc;
use std::sync::RwLock;
use tower_http::cors::CorsLayer;
use tracing::{error, info, warn};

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
use tauri::Manager;

/// Port the embedded web server listens on (must match the frontend config).
const WEB_PORT: u16 = 3000;

/// Label of the floating always-on-top quick-entry window.
const QUICK_LABEL: &str = "quick";
/// Collapsed quick-orb footprint (logical px). Sized larger than the 68px
/// orb widget so the breathing glow fades out before the window edge — a
/// clipped glow would paint a faint square halo on the desktop. The extra
/// transparent ring stays interactive (click expands, drag moves).
const QUICK_ORB_SIZE: f64 = 112.0;
/// Expanded quick-panel footprint (logical px).
const QUICK_PANEL_W: f64 = 400.0;
const QUICK_PANEL_H: f64 = 620.0;

/// Resolve the Tauri resource directory relative to the current executable.
///
/// Layouts per platform:
///   macOS bundle:
///     Jcowork.app/Contents/MacOS/jcowork-desktop   ← current_exe
///     Jcowork.app/Contents/Resources/               ← resource_dir
///   Windows NSIS install:
///     InstallDir/jcowork-desktop.exe                ← current_exe
///     InstallDir/web/dist/...                       ← resources (same dir)
///   Windows dev build (target/release/):
///     target/release/jcowork-desktop.exe            ← current_exe
///     web/dist/                                     ← project root (exe/../..)
fn resolve_resource_dir() -> Option<std::path::PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let exe_dir = exe.parent()?;

    // macOS: exe is in Contents/MacOS/, resources in Contents/Resources/
    let macos_resources = exe_dir.parent()?.join("Resources");
    if macos_resources.is_dir() {
        return Some(macos_resources);
    }

    // Windows/Linux NSIS install: resources (web/dist, providers.json) are
    // alongside the exe.
    if exe_dir.join("web").join("dist").is_dir() {
        return Some(exe_dir.to_path_buf());
    }

    // Dev build: exe at target/release/, project root at exe/../..
    let project_root = exe_dir.parent()?.parent()?.to_path_buf();
    if project_root.join("web").join("dist").is_dir() {
        return Some(project_root);
    }

    // Fallback: return exe dir even if nothing found yet
    Some(exe_dir.to_path_buf())
}

/// Try to load .env from the app bundle resource directory.
fn load_env_from_resources() {
    if let Some(res_dir) = resolve_resource_dir() {
        let env_path = res_dir.join(".env");
        if env_path.exists() {
            if let Err(e) = dotenvy::from_path(&env_path) {
                warn!(path = %env_path.display(), error = %e, "Failed to load .env from resources");
            } else {
                info!(path = %env_path.display(), "Loaded .env from app resources");
            }
            return;
        }
    }
    // Fallback: try default locations
    let _ = dotenvy::dotenv();
}

/// Find providers.json — first in resource dir, then standard paths.
fn find_providers_json() -> Option<String> {
    if let Some(res_dir) = resolve_resource_dir() {
        let path = res_dir.join("providers.json");
        if path.exists() {
            return path.to_str().map(|s| s.to_string());
        }
    }
    // Fallback: check standard paths
    for p in &["providers.json", "config/providers.json"] {
        if std::path::Path::new(p).exists() {
            return Some(p.to_string());
        }
    }
    None
}

/// Set JCWORK_WEB_DIR to the bundled frontend resources so the Axum server
/// can find the static files when running from the app bundle.
fn set_web_dir_from_resources() {
    if std::env::var("JCWORK_WEB_DIR").is_ok() {
        return; // Already set externally
    }
    if let Some(res_dir) = resolve_resource_dir() {
        // Tauri encodes ".." as "_up_" in resource paths (used on some platforms)
        let candidates = [
            res_dir.join("web").join("dist"),
            res_dir.join("_up_").join("_up_").join("web").join("dist"),
        ];
        for web_dist in &candidates {
            if web_dist.exists() {
                // SAFETY: We set this env var once at startup before any threads are spawned.
                unsafe { std::env::set_var("JCWORK_WEB_DIR", web_dist.to_str().unwrap_or("")); }
                info!(path = %web_dist.display(), "Set JCWORK_WEB_DIR from app resources");
                return;
            }
        }
    }
    // Fallback: try relative to current working directory
    let cwd_web = std::path::Path::new("web/dist");
    if cwd_web.exists() {
        if let Ok(abs) = std::path::absolute(cwd_web) {
            unsafe { std::env::set_var("JCWORK_WEB_DIR", abs.to_str().unwrap_or("")); }
            info!(path = %abs.display(), "Set JCWORK_WEB_DIR from cwd");
        }
    }
}

/// Set JCWORK_SCRIPTS_DIR to the bundled scripts directory.
fn set_scripts_dir_from_resources() {
    if std::env::var("JCWORK_SCRIPTS_DIR").is_ok() {
        return;
    }
    if let Some(res_dir) = resolve_resource_dir() {
        // Check for web_search.py in resources (bundle root or scripts/ subdir)
        let candidates = [
            res_dir.join("web_search.py"),
            res_dir.join("scripts").join("web_search.py"),
            res_dir.join("_up_").join("_up_").join("web_search.py"),
            res_dir.join("_up_").join("_up_").join("scripts").join("web_search.py"),
        ];
        for script in &candidates {
            if script.exists() {
                // Set the parent directory as scripts dir
                if let Some(parent) = script.parent() {
                    unsafe { std::env::set_var("JCWORK_SCRIPTS_DIR", parent.to_str().unwrap_or("")); }
                    info!(path = %parent.display(), "Set JCWORK_SCRIPTS_DIR from app resources");
                }
                return;
            }
        }
    }
}

#[tokio::main]
async fn main() {
    // ── 1. Load .env ──
    load_env_from_resources();

    // ── 2. Set web dir from bundle resources ──
    set_web_dir_from_resources();

    // ── 4. Set scripts dir from bundle resources ──
    set_scripts_dir_from_resources();

    // ── 2. Initialize tracing ──
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "jcowork=info".parse().unwrap()),
        )
        .init();

    info!("Starting Jcowork Desktop");

    // ── 3. Load configuration ──
    let config = ServerConfig::from_env();
    info!(
        ?config.host,
        ?config.port,
        ?config.data_dir,
        ?config.default_model,
        "Server configuration loaded"
    );

    // ── 4. Create data directory ──
    let data_dir = shellexpand::tilde(&config.data_dir).to_string();
    if let Err(e) = tokio::fs::create_dir_all(&data_dir).await {
        error!(error = %e, "Failed to create data directory");
        show_error_and_exit(&format!("无法创建数据目录: {}\n\n{}", data_dir, e));
        return;
    }

    // ── 5. Initialize LLM router ──
    let llm_router = match find_providers_json() {
        Some(path) => {
            info!(path = %path, "Loading providers.json from resource path");
            match jcowork_llm::LlmRouter::from_env_with_config_path(Some(&path)) {
                Ok(r) => r,
                Err(e) => {
                    warn!(error = %e, "Failed to load providers from {}, using empty router", path);
                    jcowork_llm::LlmRouter::new()
                }
            }
        }
        None => {
            warn!("providers.json not found, using empty LLM router");
            jcowork_llm::LlmRouter::new()
        }
    };
    info!(
        providers = ?llm_router.available_providers(),
        "LLM providers registered"
    );

    // Migrate providers to persistent file on first run (same as server)
    let providers_file = jcowork_llm::LlmRouter::providers_file_path(&data_dir);
    if !std::path::Path::new(&providers_file).exists() {
        // Load bundled providers.json from Tauri resources
        let bundled_configs = find_providers_json()
            .and_then(|path| jcowork_llm::LlmRouter::load_provider_configs_from_path(&path).ok())
            .unwrap_or_default();

        let entries: Vec<jcowork_llm::ProviderEntry> = bundled_configs.into_iter().map(|c| {
            let api_key = if c.env_key.is_empty() {
                String::new()
            } else {
                std::env::var(&c.env_key).unwrap_or_default()
            };
            let base_url_env = format!("{}_BASE_URL", c.id.to_uppercase());
            let base_url = std::env::var(&base_url_env).unwrap_or_else(|_| c.base_url.clone());
            jcowork_llm::ProviderEntry {
                id: c.id,
                name: c.name,
                api_key,
                base_url,
                default_model: c.default_model,
                context_length: c.context_length,
                models: c.models,
            }
        }).collect();

        if !entries.is_empty() {
            if let Err(e) = jcowork_llm::LlmRouter::save_entries_to_file(&providers_file, &entries) {
                warn!(error = %e, "Failed to save initial providers to file");
            } else {
                info!(path = %providers_file, count = entries.len(), "Migrated providers to persistent file");
            }
        }
    }

    // Load router from persistent file if available
    let llm_router = if std::path::Path::new(&providers_file).exists() {
        match jcowork_llm::LlmRouter::load_entries_from_file(&providers_file) {
            Ok(entries) => {
                let router = jcowork_llm::LlmRouter::rebuild_from_entries(&entries);
                info!(providers = ?router.available_providers(), "LLM router loaded from persistent file");
                router
            }
            Err(e) => {
                warn!(error = %e, "Failed to load from providers file, using env-based router");
                llm_router
            }
        }
    } else {
        llm_router
    };

    // ── 6. Initialize memory provider (SQLite) ──
    let db_path = format!("{}/jcowork.db", data_dir);
    let pool = match sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(10)
        .connect(&format!("sqlite:{}?mode=rwc", db_path))
        .await
    {
        Ok(p) => p,
        Err(e) => {
            error!(error = %e, "Failed to connect to SQLite");
            show_error_and_exit(&format!("无法连接数据库: {}\n\n{}", db_path, e));
            return;
        }
    };

    if let Err(e) = jcowork_storage::migration::run_migrations(&pool).await {
        error!(error = %e, "Failed to run database migrations");
        show_error_and_exit(&format!("数据库迁移失败:\n\n{}", e));
        return;
    }

    let memory_provider = BuiltinMemoryProvider::new(pool.clone());
    if let Err(e) = memory_provider.init().await {
        warn!(error = %e, "Memory provider init failed, continuing without memory");
    }
    info!(db = %db_path, "Memory database initialized");

    let mut memory_manager = MemoryManager::new();
    memory_manager.add_provider(Arc::new(memory_provider));
    let memory_manager = Arc::new(memory_manager);

    // ── 7. Initialize skill manager ──
    let skill_manager = Arc::new(SkillManager::new(pool.clone()));
    info!("Skill manager initialized");

    // ── 8. Initialize cron scheduler (SQLite-backed: survives restarts, restores jobs) ──
    let mut cron_scheduler = jcowork_cron::CronScheduler::new();
    cron_scheduler.with_store(Arc::new(jcowork_storage::CronJobStore::new(pool.clone())));
    cron_scheduler.restore().await;
    let cron_scheduler = Arc::new(cron_scheduler);
    info!("Cron scheduler initialized (persistent)");

    // ── 9. Initialize user store ──
    let user_store = match jcowork_storage::UserStore::new(&data_dir).await {
        Ok(s) => Arc::new(s),
        Err(e) => {
            error!(error = %e, "Failed to initialize user store");
            show_error_and_exit(&format!("用户存储初始化失败:\n\n{}", e));
            return;
        }
    };
    info!("User store initialized");

    // ── 9b. Seed the default admin account (fixed username, idempotent) ──
    if let Err(e) = jcowork_gateway::auth::ensure_default_admin(&user_store).await {
        tracing::warn!(error = %e, "Failed to seed default admin account");
    }

    // ── 10. Initialize log writer ──
    let log_dir = format!("{}/logs", data_dir);
    let log_writer = match LogWriter::new(log_dir.into()).await {
        Ok(w) => Arc::new(w),
        Err(e) => {
            warn!(error = %e, "Log writer init failed, continuing without logging");
            Arc::new(LogWriter::new_disabled())
        }
    };
    info!("Log writer initialized");

    // ── 11. Feishu skill plumbing (configs, client cache, CLI runner) ──
    let feishu_config_store = Arc::new(FeishuConfigStore::new(pool.clone()));
    let feishu_client_cache = Arc::new(dashmap::DashMap::new());
    let lark_cli = jcowork_feishu::lark_cli::LarkCliRunner::new(data_dir.clone());

    let tool_registry = jcowork_gateway::ws::build_tool_registry(
        cron_scheduler.clone(),
        memory_manager.clone(),
        log_writer.clone(),
        lark_cli.clone(),
        feishu_config_store.clone(),
        feishu_client_cache.clone(),
    );

    // ── 11b. Initialize connector manager (user-managed API/MCP tools) ──
    let connector_manager = jcowork_connectors::ConnectorManager::new(pool.clone());
    connector_manager
        .attach_registry(tool_registry.clone())
        .await;
    if let Err(e) = connector_manager.sync_registry().await {
        warn!(error = %e, "Initial connector sync failed");
    }
    info!("Connector manager initialized");

    // ── 12. Initialize session manager ──
    let session_manager = Arc::new(SessionManager::new());

    // ── 13. Build app state ──
    let auth_config = AuthConfig {
        jwt_secret: config.jwt_secret.clone(),
        token_duration_hours: config.token_duration_hours,
    };

    let sms = match router::SmsRuntime::from_env() {
        Ok(sms) => sms,
        Err(e) => {
            show_error_and_exit(&format!("短信通道配置错误:\n\n{}", e));
            return;
        }
    };

    let mail = match router::MailRuntime::from_env() {
        Ok(mail) => mail,
        Err(e) => {
            show_error_and_exit(&format!("邮件通道配置错误:\n\n{}", e));
            return;
        }
    };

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

    // ── 13b. Daemon coordinator (background tasks + hybrid voice) ──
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
    // the environment on every restart — on desktop this is the only way a
    // real SMTP channel exists at all.
    router::apply_stored_mail_config(&state).await;

    // Same for the voice channel — on desktop the Settings page is the only
    // way to configure it at all (no .env file in the bundle).
    router::apply_stored_voice_config(&state).await;

    // Probe the Feishu CLI and reopen bot connections for accounts that had
    // the Feishu skill enabled before this launch.
    {
        let state = state.clone();
        tokio::spawn(async move {
            state.lark_cli.refresh().await;
            state.feishu_bot.restore(&state).await;
        });
    }

    // ── 14. Build router ──
    router::knowledge::start(state.clone());
    let app = router::build_router(state.clone()).layer(CorsLayer::permissive());

    // ── 14b. Spawn background cron executor ──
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

    // ── 14b1. Spawn the RSI scheduler ──
    // One self-improvement analysis per local day for accounts that turned
    // the nav switch on (default from 03:00).
    rsi.spawn_scheduler();
    info!("RSI scheduler spawned");

    // ── 14b2. Spawn the trash purger ──
    // Permanently removes account records that have been in the recycle bin
    // for more than TRASH_RETENTION_DAYS days.
    jcowork_gateway::cron_executor::spawn_trash_purger(
        state.user_store.clone(),
        std::time::Duration::from_secs(3600),
    );
    info!("Trash purger spawned");

    // ── 14c. Pre-warm the Docling service (PDF/Word parsing & embeddings) ──
    // Delay 10s so the app window opens first, then start the service in the
    // background and wait (up to 180s — first run may download models) until
    // it is healthy. By the time a user uploads a document the service is
    // already ready instead of cold-starting inline.
    tokio::spawn(async {
        match jcowork_storage::DoclingManager::global()
            .prewarm(
                std::time::Duration::from_secs(10),
                std::time::Duration::from_secs(180),
            )
            .await
        {
            jcowork_storage::PreWarmStatus::AlreadyRunning => {
                tracing::info!("Docling service already running, skip pre-warm");
            }
            jcowork_storage::PreWarmStatus::Ready => {
                tracing::info!("Docling service pre-warm complete, service is ready");
            }
            jcowork_storage::PreWarmStatus::Failed => {
                tracing::warn!("Docling pre-warm unsuccessful; it will be retried on demand");
            }
        }
    });

    // ── 15. Start Axum server in background ──
    // Bind to 0.0.0.0 (not just 127.0.0.1) so the web app can also be reached
    // from other devices on the LAN via the shared "Web访问" URL.
    let bind_addr = format!("0.0.0.0:{}", WEB_PORT);
    let listener = match tokio::net::TcpListener::bind(&bind_addr).await {
        Ok(l) => l,
        Err(e) => {
            error!(error = %e, addr = %bind_addr, "Failed to bind server port");
            show_error_and_exit(&format!("无法启动服务器 (端口 {} 可能被占用):\n\n{}", bind_addr, e));
            return;
        }
    };
    info!(%bind_addr, "Jcowork Desktop server listening");

    tokio::spawn(async move {
        if let Err(e) = axum::serve(listener, app).await {
            tracing::error!(error = %e, "Server error");
        }
    });

    // ── 16. Wait for server to be ready ──
    // Poll until the Axum server actually accepts connections (not just bound).
    let local_addr = format!("127.0.0.1:{}", WEB_PORT);
    for i in 0..40 {
        if tokio::net::TcpStream::connect(&local_addr).await.is_ok() {
            break;
        }
        if i == 39 {
            error!("Server did not become ready within 4 seconds");
            show_error_and_exit("服务器启动超时，请重试。");
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    info!("Server ready, launching Tauri window");

    // ── 17. Launch Tauri desktop app ──
    // Closing the main window hides it instead of quitting: the floating
    // quick-entry orb stays on top of every other app so Jcowork is always
    // one click away. A real quit is available from the quick panel.
    let tauri_app = match tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![
            open_in_browser,
            get_web_access_url,
            open_doc_window,
            toggle_quick_panel,
            show_main_window,
            set_quick_expanded,
            quit_app,
            capture_screen_frame
        ])
        .setup(|app| {
            // Floating quick-entry window: frameless, transparent, always on
            // top of other apps, skipped from the taskbar. Loads the #/quick
            // route of the same embedded web app (shared localStorage login).
            if let Err(e) = create_quick_window(app.handle()) {
                warn!(error = %e, "Failed to create quick-entry window");
            }
            Ok(())
        })
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                match window.label() {
                    "main" => {
                        api.prevent_close();
                        let _ = window.hide();
                        // Never leave the user without an entry point: hiding
                        // the main window guarantees the orb is visible.
                        let app = window.app_handle();
                        match app.get_webview_window(QUICK_LABEL) {
                            Some(w) => {
                                let _ = w.show();
                                let _ = w.set_always_on_top(true);
                            }
                            None => {
                                if let Err(e) = create_quick_window(app) {
                                    warn!(error = %e, "Failed to recreate quick window");
                                }
                            }
                        }
                    }
                    QUICK_LABEL => {
                        api.prevent_close();
                        let _ = window.hide();
                    }
                    _ => {}
                }
            }
        })
        .build(tauri::generate_context!())
    {
        Ok(app) => app,
        Err(e) => {
            error!(error = %e, "Tauri application error");
            eprintln!("Tauri error: {}", e);
            return;
        }
    };

    tauri_app.run(|app, event| {
        // macOS dock icon click while everything is hidden → bring main back.
        if let tauri::RunEvent::Reopen { has_visible_windows, .. } = event {
            if !has_visible_windows {
                let _ = show_main_window(app.clone());
            }
        }
    });

    info!("Jcowork Desktop stopped");
}

/// Open a URL in the system's default browser.
#[tauri::command]
fn open_in_browser(url: String) -> Result<(), String> {
    open::that(&url).map_err(|e| format!("Failed to open browser: {}", e))
}

/// Create the floating quick-entry window anchored to the right screen edge.
fn create_quick_window(app: &tauri::AppHandle) -> tauri::Result<tauri::WebviewWindow> {
    let url: tauri::Url = format!("http://localhost:{}/#/quick", WEB_PORT)
        .parse()
        .expect("valid quick window URL");
    let win = tauri::WebviewWindowBuilder::new(app, QUICK_LABEL, tauri::WebviewUrl::External(url))
        .title("Jcowork Quick")
        .inner_size(QUICK_ORB_SIZE, QUICK_ORB_SIZE)
        .decorations(false)
        .transparent(true)
        .always_on_top(true)
        .skip_taskbar(true)
        .resizable(false)
        .shadow(false)
        .build()?;
    position_quick_window(app, &win, QUICK_ORB_SIZE, QUICK_ORB_SIZE, None);
    Ok(win)
}

/// Place the quick window near the right edge of the main window's monitor.
/// `anchor_right` keeps the right edge fixed while the window grows/shrinks.
fn position_quick_window(
    app: &tauri::AppHandle,
    win: &tauri::WebviewWindow,
    w: f64,
    h: f64,
    anchor_right: Option<f64>,
) {
    let monitor = app
        .get_webview_window("main")
        .and_then(|m| m.current_monitor().ok().flatten())
        .or_else(|| win.current_monitor().ok().flatten());
    let Some(monitor) = monitor else { return };
    let scale = monitor.scale_factor();
    let origin = monitor.position();
    let size = monitor.size();
    let mon_x = origin.x as f64 / scale;
    let mon_y = origin.y as f64 / scale;
    let mon_w = size.width as f64 / scale;
    let mon_h = size.height as f64 / scale;
    let (x, y) = match anchor_right {
        Some(right) => (right - w, win.outer_position().map(|p| p.y as f64 / scale).unwrap_or(mon_y + mon_h * 0.32)),
        None => (mon_x + mon_w - w - 18.0, mon_y + mon_h * 0.32),
    };
    // Clamp inside the monitor so the panel never opens off-screen.
    let x = x.max(mon_x + 8.0).min(mon_x + mon_w - w - 8.0);
    let y = y.max(mon_y + 8.0).min(mon_y + mon_h - h - 8.0);
    let _ = win.set_position(tauri::LogicalPosition::new(x, y));
}

/// Show/hide the floating quick-entry window (sidebar toggle).
#[tauri::command]
fn toggle_quick_panel(app: tauri::AppHandle) -> Result<bool, String> {
    match app.get_webview_window(QUICK_LABEL) {
        Some(win) => {
            let visible = win.is_visible().unwrap_or(false);
            if visible {
                win.hide().map_err(|e| e.to_string())?;
                Ok(false)
            } else {
                win.show().map_err(|e| e.to_string())?;
                win.set_always_on_top(true).map_err(|e| e.to_string())?;
                let _ = win.set_focus();
                Ok(true)
            }
        }
        None => {
            create_quick_window(&app).map_err(|e| e.to_string())?;
            Ok(true)
        }
    }
}

/// Bring the main window back (quick panel "open main window" action).
#[tauri::command]
fn show_main_window(app: tauri::AppHandle) -> Result<(), String> {
    if let Some(win) = app.get_webview_window("main") {
        win.show().map_err(|e| e.to_string())?;
        win.unminimize().map_err(|e| e.to_string())?;
        win.set_focus().map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Resize the quick window between the collapsed orb and the expanded panel,
/// keeping its right edge anchored and clamping it inside the monitor.
#[tauri::command]
fn set_quick_expanded(app: tauri::AppHandle, expanded: bool) -> Result<(), String> {
    let win = app
        .get_webview_window(QUICK_LABEL)
        .ok_or_else(|| "quick window not found".to_string())?;
    let (w, h) = if expanded {
        (QUICK_PANEL_W, QUICK_PANEL_H)
    } else {
        (QUICK_ORB_SIZE, QUICK_ORB_SIZE)
    };
    // Current right edge in logical px (anchor so growth extends leftward).
    let anchor_right = match (win.outer_position(), win.inner_size(), win.scale_factor()) {
        (Ok(pos), Ok(size), Ok(scale)) => Some((pos.x as f64 + size.width as f64) / scale),
        _ => None,
    };
    win.set_size(tauri::LogicalSize::new(w, h)).map_err(|e| e.to_string())?;
    position_quick_window(&app, &win, w, h, anchor_right);
    win.set_always_on_top(true).map_err(|e| e.to_string())?;
    Ok(())
}

/// Quit the whole application (quick panel power action).
#[tauri::command]
fn quit_app(app: tauri::AppHandle) {
    app.exit(0);
}

/// Counter for unique document window labels.
static DOC_WINDOW_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Open the standalone document viewer in a separate app window.
///
/// `window.open` is blocked inside the Tauri webview, so the frontend routes
/// document links here instead; a real OS window gives the same "new tab"
/// experience as the web app (and keeps the main window's state intact).
#[tauri::command]
fn open_doc_window(app: tauri::AppHandle, url: String) -> Result<(), String> {
    let label = format!(
        "doc-{}",
        DOC_WINDOW_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    );
    let parsed: tauri::Url = url
        .parse()
        .map_err(|e| format!("Invalid document URL: {}", e))?;
    tauri::WebviewWindowBuilder::new(&app, label, tauri::WebviewUrl::External(parsed))
        .title("Jcowork")
        .inner_size(1000.0, 800.0)
        .min_inner_size(600.0, 400.0)
        .build()
        .map_err(|e| format!("Failed to open document window: {}", e))?;
    Ok(())
}

/// Return a browser-reachable URL for the embedded web app.
///
/// Uses the machine's LAN IP when detectable so the link can be opened from
/// other devices; falls back to localhost (e.g. no default route / offline).
#[tauri::command]
fn get_web_access_url() -> String {
    let host = detect_lan_ip().unwrap_or_else(|| "localhost".to_string());
    format!("http://{}:{}", host, WEB_PORT)
}

/// Detect the LAN IP via a UDP socket on the default route.
///
/// UDP `connect` does not send any packets — it only asks the OS to resolve
/// the local address used for the default route, which is the machine's LAN IP.
fn detect_lan_ip() -> Option<String> {
    let socket = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("8.8.8.8:80").ok()?;
    socket.local_addr().ok().map(|a| a.ip().to_string())
}

/// Capture one compressed JPEG frame of the main display for the full-duplex
/// call's screen-share stream. WKWebView on macOS does not implement
/// `getDisplayMedia`, so the call panel routes here instead.
#[tauri::command]
async fn capture_screen_frame() -> Result<String, String> {
    tokio::task::spawn_blocking(capture_screen_frame_blocking)
        .await
        .map_err(|e| format!("screen capture task failed: {e}"))?
}

#[cfg(target_os = "macos")]
fn capture_screen_frame_blocking() -> Result<String, String> {
    screen_capture::capture_frame()
}

#[cfg(not(target_os = "macos"))]
fn capture_screen_frame_blocking() -> Result<String, String> {
    Err("SCREEN_DENIED".to_string())
}

#[cfg(target_os = "macos")]
mod screen_capture {
    use base64::Engine;
    use std::sync::atomic::{AtomicU64, Ordering};

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGPreflightScreenCaptureAccess() -> bool;
        fn CGRequestScreenCaptureAccess() -> bool;
    }

    static CAPTURE_SEQ: AtomicU64 = AtomicU64::new(0);

    pub fn capture_frame() -> Result<String, String> {
        // Screen Recording is a TCC permission: without it screencapture only
        // returns the desktop wallpaper. Prompt once and tell the UI to show
        // the "allow in System Settings" guidance.
        unsafe {
            if !CGPreflightScreenCaptureAccess() {
                CGRequestScreenCaptureAccess();
                return Err("SCREEN_PERMISSION".to_string());
            }
        }

        let seq = CAPTURE_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir();
        let raw = dir.join(format!("jcowork_screen_{}_{}.jpg", std::process::id(), seq));
        let out = dir.join(format!("jcowork_screen_{}_{}_s.jpg", std::process::id(), seq));
        let raw_str = raw.to_string_lossy().to_string();
        let out_str = out.to_string_lossy().to_string();

        let status = std::process::Command::new("/usr/sbin/screencapture")
            .args(["-x", "-t", "jpg", &raw_str])
            .status()
            .map_err(|e| format!("screen capture failed: {e}"))?;
        if !status.success() {
            let _ = std::fs::remove_file(&raw);
            return Err("SCREEN_PERMISSION".to_string());
        }

        // Downscale to <=1280px and step the JPEG quality down until the raw
        // image fits the realtime API's ~190 KB limit (base64 <= 256 KB).
        let mut best: Option<Vec<u8>> = None;
        for (max_edge, quality) in [(1280, 60), (1280, 40), (1024, 30), (800, 25)] {
            let _ = std::fs::remove_file(&out);
            let sips = std::process::Command::new("/usr/bin/sips")
                .args([
                    "-Z",
                    &max_edge.to_string(),
                    "-s",
                    "format",
                    "jpeg",
                    "-s",
                    "formatOptions",
                    &quality.to_string(),
                    &raw_str,
                    "--out",
                    &out_str,
                ])
                .status();
            if !matches!(sips, Ok(s) if s.success()) {
                continue;
            }
            if let Ok(bytes) = std::fs::read(&out) {
                let small_enough = bytes.len() <= 190 * 1024;
                best = Some(bytes);
                if small_enough {
                    break;
                }
            }
        }
        let _ = std::fs::remove_file(&raw);
        let _ = std::fs::remove_file(&out);

        let bytes = best.ok_or_else(|| "screen capture failed".to_string())?;
        if bytes.len() > 190 * 1024 {
            return Err("SCREEN_FRAME_TOO_LARGE".to_string());
        }
        Ok(base64::engine::general_purpose::STANDARD.encode(bytes))
    }
}

/// Show a native error dialog and exit.
fn show_error_and_exit(msg: &str) {
    eprintln!("\n{}", msg);
    // Try to show a native dialog via osascript (macOS)
    let _ = std::process::Command::new("osascript")
        .args([
            "-e",
            &format!(
                "display dialog \"{}\" buttons {{\"OK\"}} default button \"OK\" with icon stop with title \"Jcowork 启动失败\"",
                msg.replace('"', "\\\"").replace('\n', "\\n")
            ),
        ])
        .output();
    std::process::exit(1);
}
