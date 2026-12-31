//! API Integration Tests for jcowork-gateway
//!
//! These tests verify the core HTTP API endpoints:
//! - Authentication (SMS verification-code login, email verification login,
//!   admin bootstrap)
//! - Provider management (list)
//! - Health endpoint

use axum::{
    body::Body,
    http::{Request, StatusCode},
    Router,
};
use serde_json::json;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, RwLock};

use jcowork_gateway::{
    auth::AuthConfig,
    router::{self, AppState},
    session::SessionManager,
    summary::SummaryService,
};
use jcowork_llm::{LlmRouter, MockLlmProvider};
use jcowork_logs::LogWriter;
use jcowork_memory::{BuiltinMemoryProvider, MemoryManager};
use jcowork_skills::SkillManager;
use jcowork_storage::{FeishuConfigStore, UserStore};
use jcowork_tools::registry::ToolRegistry;
use sqlx::sqlite::SqlitePoolOptions;
use tempfile::TempDir;

/// Records every verification code the gateway hands to the carrier, so tests
/// can complete an SMS login without a real channel.
///
/// This lives in the test binary rather than in `jcowork-sms`: a fixed or
/// readable code path in production code would be a universal backdoor.
#[derive(Default)]
struct CaptureSms {
    sent: Arc<std::sync::Mutex<Vec<(String, String)>>>,
}

#[async_trait::async_trait]
impl jcowork_sms::SmsSender for CaptureSms {
    async fn send_code(&self, phone: &str, code: &str) -> anyhow::Result<()> {
        self.sent
            .lock()
            .expect("capture lock poisoned")
            .push((phone.to_string(), code.to_string()));
        Ok(())
    }

    fn name(&self) -> &'static str {
        "capture"
    }
}

/// Records every verification code the gateway hands to the mail channel, so
/// tests can complete an email flow without SMTP. Same rule as `CaptureSms`:
/// capture lives in the test binary, never in production code.
#[derive(Default)]
struct CaptureMail {
    sent: Arc<std::sync::Mutex<Vec<(String, String)>>>,
    /// Full messages (registration credentials), as (email, subject, body).
    messages: Arc<std::sync::Mutex<Vec<(String, String, String)>>>,
}

#[async_trait::async_trait]
impl jcowork_mail::MailSender for CaptureMail {
    async fn send_code(&self, email: &str, code: &str) -> anyhow::Result<()> {
        self.sent
            .lock()
            .expect("capture lock poisoned")
            .push((email.to_string(), code.to_string()));
        Ok(())
    }

    async fn send_message(
        &self,
        email: &str,
        subject: &str,
        body: &str,
    ) -> anyhow::Result<()> {
        self.messages
            .lock()
            .expect("capture lock poisoned")
            .push((email.to_string(), subject.to_string(), body.to_string()));
        Ok(())
    }

    fn name(&self) -> &'static str {
        "capture"
    }
}

/// Deterministic captcha generator: records every `(id, code)` it issues so
/// tests can complete a registration without reading the rendered image.
/// Same rule as `CaptureSms`/`CaptureMail`: the fake lives in the test binary
/// only — a readable code path in production code would defeat the captcha.
struct RecordingCaptcha {
    issued: Arc<std::sync::Mutex<Vec<(String, String)>>>,
}

impl router::CaptchaProvider for RecordingCaptcha {
    fn generate(&self) -> (String, String, String) {
        let mut issued = self.issued.lock().expect("capture lock poisoned");
        let id = format!("cap-{}", issued.len());
        let code = format!("CAP{:04}", issued.len());
        issued.push((id.clone(), code.clone()));
        (id, code, "data:image/png;base64,fake".to_string())
    }
}

/// Test fixture that sets up a minimal gateway with in-memory SQLite
struct TestApp {
    state: AppState,
    _temp_dir: TempDir,
    router: Router,
    token: Option<String>,
    /// Per-user data root (workspaces + index DBs live under here).
    data_dir: String,
    /// Shared handle to the user store (for seeding/purge assertions).
    user_store: Arc<UserStore>,
    /// Codes captured from the fake SMS channel, as (phone, code) pairs.
    sms_sent: Arc<std::sync::Mutex<Vec<(String, String)>>>,
    /// Codes captured from the fake mail channel, as (email, code) pairs.
    mail_sent: Arc<std::sync::Mutex<Vec<(String, String)>>>,
    /// Full messages captured from the fake mail channel (registration
    /// credentials), as (email, subject, body) triples.
    mail_messages: Arc<std::sync::Mutex<Vec<(String, String, String)>>>,
    /// Captchas issued by the recording provider, as (id, code) pairs.
    captcha_issued: Arc<std::sync::Mutex<Vec<(String, String)>>>,
    /// Counter behind `next_phone`.
    phone_seq: AtomicU32,
    /// Counter behind `next_email`.
    email_seq: AtomicU32,
}

impl TestApp {
    async fn new() -> Self {
        Self::with_sms(jcowork_sms::config::SmsConfig::default()).await
    }

    /// Build the test app with a specific SMS configuration, so tests can
    /// exercise the daily cap and the invite-only (`allow_register = false`)
    /// mode without touching the process environment.
    async fn with_sms(config: jcowork_sms::config::SmsConfig) -> Self {
        let mail_capture = CaptureMail::default();
        let (mail_sent, mail_messages) = (mail_capture.sent.clone(), mail_capture.messages.clone());
        let mail = router::MailRuntime::new(Arc::new(mail_capture), 500, true);
        Self::build(config, mail, mail_sent, mail_messages).await
    }

    /// Build the test app with email registration turned off
    /// (`JCWORK_MAIL_ALLOW_REGISTER=false`).
    async fn with_email_registration(allow: bool) -> Self {
        let mail_capture = CaptureMail::default();
        let (mail_sent, mail_messages) = (mail_capture.sent.clone(), mail_capture.messages.clone());
        let mail = router::MailRuntime::new(Arc::new(mail_capture), 500, allow);
        Self::build(jcowork_sms::config::SmsConfig::default(), mail, mail_sent, mail_messages).await
    }

    /// A test app whose mail channel sits on the unconfigured auto→dev
    /// fallback — the state a fresh deployment (server or desktop) boots in
    /// before the admin configures SMTP, and the trigger for the admin
    /// mail-setup gate. Uses the real dev sender, so nothing is captured and
    /// `mail_sent` stays empty.
    async fn with_mail_auto_dev() -> Self {
        let mail = router::MailRuntime::from_config(&jcowork_mail::config::MailConfig::default())
            .expect("the default mail config must build");
        let empty_codes: Arc<std::sync::Mutex<Vec<(String, String)>>> =
            Arc::new(std::sync::Mutex::new(Vec::new()));
        let empty_messages: Arc<std::sync::Mutex<Vec<(String, String, String)>>> =
            Arc::new(std::sync::Mutex::new(Vec::new()));
        Self::build(jcowork_sms::config::SmsConfig::default(), mail, empty_codes, empty_messages)
            .await
    }

    async fn build(
        config: jcowork_sms::config::SmsConfig,
        mail: router::MailRuntime,
        mail_sent: Arc<std::sync::Mutex<Vec<(String, String)>>>,
        mail_messages: Arc<std::sync::Mutex<Vec<(String, String, String)>>>,
    ) -> Self {
        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let data_dir = temp_dir.path().to_str().unwrap().to_string();

        // Create SQLite pool
        let db_path = format!("{}/test.db", data_dir);
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect(&format!("sqlite:{}?mode=rwc", db_path))
            .await
            .expect("Failed to create SQLite pool");

        // Run migrations
        jcowork_storage::migration::run_migrations(&pool)
            .await
            .expect("Failed to run migrations");

        // Initialize components
        let user_store = Arc::new(UserStore::new(&data_dir).await.unwrap());
        let log_writer = Arc::new(LogWriter::new_disabled());
        let memory_provider = BuiltinMemoryProvider::new(pool.clone());
        memory_provider.init().await.unwrap();
        let mut memory_manager = MemoryManager::new();
        memory_manager.add_provider(Arc::new(memory_provider));
        let memory_manager = Arc::new(memory_manager);
        let skill_manager = Arc::new(SkillManager::new(pool.clone()));
        let tool_registry = Arc::new(ToolRegistry::new());
        let session_manager = Arc::new(SessionManager::new());
        let feishu_config_store = Arc::new(FeishuConfigStore::new(pool.clone()));

        // Connector manager (user-managed API/MCP tools)
        let connector_manager = jcowork_connectors::ConnectorManager::new(pool.clone());
        connector_manager.attach_registry(tool_registry.clone()).await;

        // Create mock LLM router
        let mock_provider = Arc::new(MockLlmProvider::new());
        let llm_router = Arc::new(RwLock::new(LlmRouter::from_mock(mock_provider)));
        let user_settings = Arc::new(jcowork_storage::UserSettingsStore::new(pool.clone()));
        let summary = Arc::new(SummaryService::new(
            llm_router.clone(),
            user_settings.clone(),
            "mock:test-model".to_string(),
        ));

        let user_store_handle = user_store.clone();

        // Cron scheduler shares the test pool, so periodic tasks persist like
        // the server binaries do.
        let cron_scheduler = {
            let mut scheduler = jcowork_cron::CronScheduler::new();
            scheduler.with_store(Arc::new(jcowork_storage::CronJobStore::new(pool.clone())));
            Arc::new(scheduler)
        };

        // RSI service: the toggle endpoints are exercised by tests; no
        // scheduler loop is spawned in the test harness. The source-directory
        // setting is shared with the app state, like the binaries do.
        let app_settings = Arc::new(jcowork_storage::AppSettingsStore::new(pool.clone()));
        let rsi = Arc::new(jcowork_gateway::rsi::RsiService::new(
            llm_router.clone(),
            "mock:test-model".to_string(),
            tool_registry.clone(),
            log_writer.clone(),
            data_dir.clone(),
            user_store.clone(),
            user_settings.clone(),
            Arc::new(jcowork_storage::RsiStore::new(pool.clone())),
            cron_scheduler.clone(),
            app_settings.clone(),
        ));

        let capture = CaptureSms::default();
        let sms_sent = capture.sent.clone();
        let sms = router::SmsRuntime::new(
            Arc::new(capture),
            config.daily_global_cap,
            config.allow_register,
        );

        let captcha_issued: Arc<std::sync::Mutex<Vec<(String, String)>>> =
            Arc::new(std::sync::Mutex::new(Vec::new()));
        let captcha = router::CaptchaService::with_provider(Arc::new(RecordingCaptcha {
            issued: captcha_issued.clone(),
        }));

        let daemon = Arc::new(jcowork_daemon::Daemon::new(jcowork_daemon::DaemonDeps {
            llm_router: llm_router.clone(),
            tool_registry: tool_registry.clone(),
            memory_manager: memory_manager.clone(),
            skill_manager: skill_manager.clone(),
            log_writer: log_writer.clone(),
            data_dir: data_dir.clone(),
            default_model: "mock:test-model".to_string(),
            task_store: Some(Arc::new(jcowork_storage::BackgroundTaskStore::new(pool.clone()))),
            background_model: None,
            executor: None,
        }));

        let state = AppState {
            session_manager,
            auth_config: AuthConfig {
                jwt_secret: "test-secret".to_string(),
                token_duration_hours: 24,
            },
            llm_router,
            default_model: "mock:test-model".to_string(),
            cron_scheduler,
            memory_manager,
            skill_manager,
            tool_registry,
            daemon,
            connector_manager,
            user_store,
            log_writer,
            app_settings,
            captcha: Arc::new(captcha),
            summary,
            rsi,
            feishu_config_store,
            feishu_client_cache: Arc::new(dashmap::DashMap::new()),
            lark_cli: jcowork_feishu::lark_cli::LarkCliRunner::new(data_dir.clone()),
            feishu_bot: Arc::new(jcowork_gateway::feishu_bot::FeishuBotManager::new()),
            user_settings,
            sms,
            mail: Arc::new(RwLock::new(mail)),
            voice: Arc::new(RwLock::new(jcowork_voice::VoiceConfig::from_env())),
            data_dir: data_dir.clone(),
        };

        let router = router::build_router(state.clone());

        Self {
            state,
            _temp_dir: temp_dir,
            router,
            token: None,
            data_dir,
            user_store: user_store_handle,
            sms_sent,
            mail_sent,
            mail_messages,
            captcha_issued,
            phone_seq: AtomicU32::new(0),
            email_seq: AtomicU32::new(0),
        }
    }

    /// Next unused valid phone number.
    ///
    /// Every account a test needs must be provisioned on a fresh number: the
    /// 60-second resend cooldown means a given number yields exactly one code.
    fn next_phone(&self) -> String {
        format!("137{:08}", self.phone_seq.fetch_add(1, Ordering::SeqCst))
    }

    /// Next unused email address (fresh per test for the same cooldown reason
    /// as `next_phone`).
    fn next_email(&self) -> String {
        format!("user{}@example.com", self.email_seq.fetch_add(1, Ordering::SeqCst))
    }

    /// The single code captured for `email`, failing the test if none or
    /// several were sent (several would mean the fixture reused an address
    /// across a cooldown boundary).
    fn mail_code(&self, email: &str) -> String {
        let sent = self.mail_sent.lock().expect("capture lock poisoned");
        let matches: Vec<&String> = sent
            .iter()
            .filter(|(e, _)| e == email)
            .map(|(_, c)| c)
            .collect();
        assert_eq!(
            matches.len(),
            1,
            "expected exactly one code for {email}, got {}",
            matches.len()
        );
        matches[0].clone()
    }

    /// Fetch a fresh image captcha through the public endpoint and return its
    /// (id, code) as recorded by the fake provider — the code itself never
    /// leaves the server, so tests can only read it from the recording.
    async fn fetch_captcha(&self) -> (String, String) {
        let res = self
            .make_request_with_token(None, "GET", "/api/auth/captcha", None)
            .await;
        assert_eq!(res.status(), StatusCode::OK);
        let body = json_body(res).await;
        let id = body["captcha_id"].as_str().expect("captcha_id").to_string();
        assert!(
            body["image"].as_str().unwrap_or("").starts_with("data:"),
            "the image must be a data URL: {:?}",
            body["image"]
        );
        assert_eq!(body["expires_in"], json!(300));
        let issued = self.captcha_issued.lock().expect("capture lock poisoned");
        let (_, code) = issued
            .iter()
            .rev()
            .find(|(i, _)| i == &id)
            .expect("the endpoint must have used the recording provider");
        (id, code.clone())
    }

    /// Register an email account through the public flow: fetch a captcha,
    /// then submit it with the form fields. Returns (status, body).
    async fn register_email(
        &self,
        username: &str,
        email: &str,
        password: &str,
    ) -> (StatusCode, serde_json::Value) {
        let (captcha_id, captcha_code) = self.fetch_captcha().await;
        self.post_public(
            "/api/auth/email/register",
            json!({
                "username": username,
                "email": email,
                "password": password,
                "captcha_id": captcha_id,
                "captcha_code": captcha_code,
            }),
        )
        .await
    }

    /// Provision a fresh account through the SMS flow, returning
    /// (user_id, token, phone).
    async fn provision_user_on(&self) -> (String, String, String) {
        let phone = self.next_phone();
        let (status, body) = self.sms_send_and_login(&phone).await;
        assert_eq!(status, StatusCode::OK, "provisioning {} failed: {:?}", phone, body);
        (
            body["user_id"].as_str().unwrap().to_string(),
            body["token"].as_str().unwrap().to_string(),
            phone,
        )
    }

    /// Provision a fresh account through the SMS flow, returning (user_id, token).
    async fn provision_user(&self) -> (String, String) {
        let (id, token, _) = self.provision_user_on().await;
        (id, token)
    }

    /// Provision a fresh account through the SMS flow and make it the fixture's
    /// current identity.
    async fn sms_login(&mut self) {
        let (_, token) = self.provision_user().await;
        self.token = Some(token);
    }

    /// Make an authenticated request using the fixture's current token
    async fn make_request(&self, method: &str, path: &str, body: Option<serde_json::Value>) -> axum::http::Response<Body> {
        self.make_request_with_token(self.token.as_deref(), method, path, body).await
    }

    /// Make a request with an explicit bearer token (None = unauthenticated)
    async fn make_request_with_token(&self, token: Option<&str>, method: &str, path: &str, body: Option<serde_json::Value>) -> axum::http::Response<Body> {
        use tower::ServiceExt;

        let mut req_builder = Request::builder().method(method).uri(path);

        if let Some(token) = token {
            req_builder = req_builder.header("Authorization", format!("Bearer {}", token));
        }

        let body_str = match body {
            Some(b) => b.to_string(),
            None => String::new(),
        };

        let req = req_builder
            .header("Content-Type", "application/json")
            .body(Body::from(body_str))
            .unwrap();

        self.router.clone().oneshot(req).await.unwrap()
    }

    /// Attempt a login and return (status, body).
    async fn login_raw(&self, username: &str, password: &str) -> (StatusCode, serde_json::Value) {
        use tower::ServiceExt;

        let login_req = Request::builder()
            .method("POST")
            .uri("/api/auth/login")
            .header("Content-Type", "application/json")
            .body(Body::from(
                json!({ "username": username, "password": password }).to_string(),
            ))
            .unwrap();

        let res = self.router.clone().oneshot(login_req).await.unwrap();
        let status = res.status();
        let body_bytes = axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap();
        let resp: serde_json::Value =
            serde_json::from_slice(&body_bytes).unwrap_or(serde_json::Value::Null);
        (status, resp)
    }

    /// Seed the default admin account and log in through the bootstrap password.
    ///
    /// The returned token has not replaced the bootstrap password yet, so the
    /// bootstrap gate only lets it reach `/api/profile` and
    /// `/api/profile/password`. Call `change_admin_password` to unlock the
    /// rest of the API.
    async fn bootstrap_admin(&self) -> String {
        jcowork_gateway::auth::ensure_default_admin(&self.user_store)
            .await
            .expect("failed to seed default admin");
        let (status, resp) = self
            .login_raw(
                jcowork_gateway::auth::DEFAULT_ADMIN_USERNAME,
                jcowork_gateway::auth::DEFAULT_ADMIN_PASSWORD,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "admin bootstrap login should succeed");
        assert_eq!(resp["is_admin"], json!(true), "admin login should report is_admin");
        assert_eq!(
            resp["must_change_password"],
            json!(true),
            "bootstrap login must flag the account as needing a new password"
        );
        resp["token"].as_str().unwrap().to_string()
    }

    /// Replace the bootstrap password on the account holding `token`.
    /// Returns the new password.
    async fn change_admin_password(&self, token: &str) -> String {
        const NEW_PASSWORD: &str = "replaced-admin-pass";
        let res = self
            .make_request_with_token(
                Some(token),
                "POST",
                "/api/profile/password",
                Some(json!({ "new_password": NEW_PASSWORD })),
            )
            .await;
        assert_eq!(res.status(), StatusCode::OK, "changing the admin password should succeed");
        NEW_PASSWORD.to_string()
    }

    /// Seed the default admin, walk it through the bootstrap password door, and
    /// replace the bootstrap password — returning a token that can reach the
    /// whole API.
    async fn seed_and_login_admin(&self) -> String {
        let token = self.bootstrap_admin().await;
        self.change_admin_password(&token).await;
        // The same JWT keeps working after the change: the middleware re-reads
        // the account on every request, so the gate opens as soon as the
        // password is no longer the bootstrap one.
        token
    }

    /// POST to a public (unauthenticated) endpoint and return (status, body).
    async fn post_public(&self, path: &str, body: serde_json::Value) -> (StatusCode, serde_json::Value) {
        use tower::ServiceExt;

        let req = Request::builder()
            .method("POST")
            .uri(path)
            .header("Content-Type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();

        let res = self.router.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let body_bytes = axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap();
        let resp: serde_json::Value =
            serde_json::from_slice(&body_bytes).unwrap_or(serde_json::Value::Null);
        (status, resp)
    }

    /// Most recent code the fake channel captured for `phone`.
    fn captured_code(&self, phone: &str) -> String {
        self.sms_sent
            .lock()
            .expect("capture lock poisoned")
            .iter()
            .rev()
            .find(|(p, _)| p == phone)
            .map(|(_, c)| c.clone())
            .unwrap_or_else(|| panic!("no code was sent to {}", phone))
    }

    /// Number of messages the fake channel has been asked to deliver.
    fn captured_count(&self) -> usize {
        self.sms_sent.lock().expect("capture lock poisoned").len()
    }

    /// PUT a new display name for the account owning `token`.
    async fn rename(&self, token: &str, name: &str) -> axum::http::Response<Body> {
        self.make_request_with_token(
            Some(token),
            "PUT",
            "/api/profile/username",
            Some(json!({ "username": name })),
        )
        .await
    }

    /// Send a code to `phone` and immediately log in with it.
    /// Asserts the send succeeded and returns the login (status, body).
    async fn sms_send_and_login(&self, phone: &str) -> (StatusCode, serde_json::Value) {
        let (status, _) = self
            .post_public("/api/auth/sms/send", json!({ "phone": phone }))
            .await;
        assert_eq!(status, StatusCode::OK, "sending a code to {} should work", phone);
        let code = self.captured_code(phone);
        self.post_public("/api/auth/sms/login", json!({ "phone": phone, "code": code }))
            .await
    }
}

#[tokio::test]
async fn test_password_signup_endpoints_are_gone() {
    let app = TestApp::new().await;

    // SMS login is the only way in, so none of these may still resolve. The
    // router's GET-only SPA fallback answers unmatched paths, which turns a
    // deleted POST route into a 405 rather than a 404.
    for path in [
        "/api/auth/register",
        "/api/auth/forgot-password",
        "/api/auth/reset-password",
    ] {
        let (status, _) = app
            .post_public(path, json!({ "username": "x", "password": "y", "code": "z" }))
            .await;
        assert!(
            status == StatusCode::NOT_FOUND || status == StatusCode::METHOD_NOT_ALLOWED,
            "{} must not accept a signup request, got {}",
            path,
            status
        );
    }
}

#[tokio::test]
async fn test_password_login_is_admin_bootstrap_only() {
    let app = TestApp::new().await;
    jcowork_gateway::auth::ensure_default_admin(&app.user_store)
        .await
        .unwrap();

    let (status, _) = app.login_raw("admin", "not-the-password").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // A non-admin account is refused even when it holds the right password, and
    // the body is identical to a plain wrong-password failure — otherwise the
    // endpoint would disclose which usernames hold admin accounts.
    let hash =
        jcowork_gateway::auth::hash_password(jcowork_gateway::auth::DEFAULT_ADMIN_PASSWORD)
            .unwrap();
    app.user_store
        .create_user("normal", &hash, false)
        .await
        .unwrap();
    let (status, body) = app
        .login_raw("normal", jcowork_gateway::auth::DEFAULT_ADMIN_PASSWORD)
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["error"], json!("Invalid username or password"));

    // The bootstrap door admits the admin while the bootstrap password is in
    // place, and flags the forced change.
    let (status, body) = app
        .login_raw(
            jcowork_gateway::auth::DEFAULT_ADMIN_USERNAME,
            jcowork_gateway::auth::DEFAULT_ADMIN_PASSWORD,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{:?}", body);
    assert_eq!(body["must_change_password"], json!(true));

    // After the change the self-chosen password is the permanent login.
    let token = body["token"].as_str().unwrap();
    let new_password = app.change_admin_password(token).await;
    let (status, body) = app
        .login_raw(jcowork_gateway::auth::DEFAULT_ADMIN_USERNAME, &new_password)
        .await;
    assert_eq!(status, StatusCode::OK, "{:?}", body);
    assert_eq!(body["must_change_password"], json!(false));

    // A bound phone no longer closes the password door.
    let admin = app
        .user_store
        .get_user_by_username(jcowork_gateway::auth::DEFAULT_ADMIN_USERNAME)
        .await
        .unwrap()
        .unwrap();
    let phone = app.next_phone();
    app.user_store.set_user_phone(&admin.id, &phone).await.unwrap();
    let (status, body) = app
        .login_raw(jcowork_gateway::auth::DEFAULT_ADMIN_USERNAME, &new_password)
        .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "a phone-bound admin must still be able to use password login: {:?}",
        body
    );
}

/// A pre-upgrade admin whose password was sentinel-stamped (phone-bound,
/// SMS-only) fails closed at password login, is flagged at SMS login, and is
/// fully restored once the forced change sets a real password.
#[tokio::test]
async fn test_sentinel_admin_is_migrated_through_forced_password_change() {
    let app = TestApp::new().await;

    // Recreate the pre-upgrade state by seeding the admin directly: sentinel
    // hash (unparseable by Argon2), a bound phone, and no self-set password.
    // `ensure_admin_user` leaves `password_changed_at` NULL, unlike
    // `update_password_hash`, which is exactly what the era looked like.
    app.user_store
        .ensure_admin_user(
            jcowork_gateway::auth::DEFAULT_ADMIN_USERNAME,
            &jcowork_storage::sms_only_password_hash(),
        )
        .await
        .unwrap();
    let admin = app
        .user_store
        .get_user_by_username(jcowork_gateway::auth::DEFAULT_ADMIN_USERNAME)
        .await
        .unwrap()
        .unwrap();
    let phone = app.next_phone();
    app.user_store.set_user_phone(&admin.id, &phone).await.unwrap();

    // Password login fails closed on the unparseable hash — same body as any
    // other wrong password, so nothing about the account leaks.
    let (status, body) = app
        .login_raw(jcowork_gateway::auth::DEFAULT_ADMIN_USERNAME, "whatever-they-type")
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["error"], json!("Invalid username or password"));

    // SMS login works and flags the forced change.
    let (status, body) = app.sms_send_and_login(&phone).await;
    assert_eq!(status, StatusCode::OK, "{:?}", body);
    assert_eq!(body["is_admin"], json!(true));
    assert_eq!(body["must_change_password"], json!(true));

    // Until the change happens the token is locked to the profile endpoints…
    let token = body["token"].as_str().unwrap();
    let res = app
        .make_request_with_token(Some(token), "GET", "/api/providers", None)
        .await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);

    // …and one change restores password login permanently.
    let new_password = app.change_admin_password(token).await;
    let (status, body) = app
        .login_raw(jcowork_gateway::auth::DEFAULT_ADMIN_USERNAME, &new_password)
        .await;
    assert_eq!(status, StatusCode::OK, "{:?}", body);
    assert_eq!(body["must_change_password"], json!(false));
}

/// The change-password endpoint validates its input and is admin-only.
#[tokio::test]
async fn test_change_password_validates_input() {
    let app = TestApp::new().await;
    let token = app.bootstrap_admin().await;

    for bad in ["short", "        "] {
        let res = app
            .make_request_with_token(
                Some(&token),
                "POST",
                "/api/profile/password",
                Some(json!({ "new_password": bad })),
            )
            .await;
        assert_eq!(res.status(), StatusCode::BAD_REQUEST, "{:?} should be rejected", bad);
    }

    // A non-admin caller is refused outright: only the admin bootstrap gate
    // uses this endpoint, everyone else resets passwords by email code.
    let (_, other_token) = app.provision_user().await;
    let res = app
        .make_request_with_token(
            Some(&other_token),
            "POST",
            "/api/profile/password",
            Some(json!({ "new_password": "a-valid-password" })),
        )
        .await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn test_providers_list_without_auth() {
    use tower::ServiceExt;
    
    let app = TestApp::new().await;

    // Try to list providers without authentication
    let req = Request::builder()
        .method("GET")
        .uri("/api/providers")
        .body(Body::empty())
        .unwrap();

    let res = app.router.oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn test_providers_list_with_auth() {
    let mut app = TestApp::new().await;
    app.sms_login().await;

    // List providers with valid token
    let res = app.make_request("GET", "/api/providers", None).await;

    assert_eq!(res.status(), StatusCode::OK);

    let body_bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .unwrap();
    let resp: serde_json::Value = serde_json::from_slice(&body_bytes).unwrap();

    // Verify response structure
    assert!(resp.get("providers").is_some());
    assert!(resp.get("default_model").is_some());
}

#[tokio::test]
async fn test_providers_save_add_modify_and_vision_flag() {
    let mut app = TestApp::new().await;
    app.sms_login().await;

    // Save two providers: one with a vision-capable model, one local without
    let save_body = json!({
        "entries": [{
            "id": "moonshot",
            "name": "Moonshot",
            "api_key": "sk-test-key",
            "base_url": "https://api.moonshot.cn/v1",
            "default_model": "kimi-k2.7-code",
            "context_length": 256000,
            "models": [
                {"id": "kimi-k2.6", "name": "Kimi K2.6", "context_length": 256000, "vision": true},
                {"id": "kimi-k2.7-code", "name": "Kimi K2.7", "context_length": 256000}
            ]
        }, {
            "id": "llamacpp",
            "name": "Local",
            "api_key": "",
            "base_url": "http://localhost:20261/v1",
            "default_model": "qwen3.5-35b-a3b",
            "context_length": 131072,
            "models": [
                {"id": "qwen3.5-35b-a3b", "name": "Qwen3.5 35B-A3B", "context_length": 131072, "vision": false}
            ]
        }]
    });
    let res = app.make_request("POST", "/api/providers", Some(save_body)).await;
    assert_eq!(res.status(), StatusCode::OK);

    // GET /api/providers/entries: vision flags must be persisted, key masked
    let res = app.make_request("GET", "/api/providers/entries", None).await;
    assert_eq!(res.status(), StatusCode::OK);
    let body_bytes = axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap();
    let resp: serde_json::Value = serde_json::from_slice(&body_bytes).unwrap();
    let entries = resp["entries"].as_array().expect("entries array");
    assert_eq!(entries.len(), 2);

    let moonshot = entries.iter().find(|e| e["id"] == "moonshot").unwrap();
    assert_eq!(moonshot["api_key"], "*******-key", "api key must be masked");
    let models = moonshot["models"].as_array().unwrap();
    let k26 = models.iter().find(|m| m["id"] == "kimi-k2.6").unwrap();
    assert_eq!(k26["vision"], true, "vision flag must persist for kimi-k2.6");
    let k27 = models.iter().find(|m| m["id"] == "kimi-k2.7-code").unwrap();
    assert_eq!(k27["vision"], false, "missing vision flag must default to false");

    // GET /api/providers: the rebuilt router must expose vision in model info
    let res = app.make_request("GET", "/api/providers", None).await;
    assert_eq!(res.status(), StatusCode::OK);
    let body_bytes = axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap();
    let resp: serde_json::Value = serde_json::from_slice(&body_bytes).unwrap();
    let providers = resp["providers"].as_array().expect("providers array");
    let moonshot = providers.iter().find(|p| p["id"] == "moonshot").unwrap();
    let models = moonshot["models"].as_array().unwrap();
    let k26 = models.iter().find(|m| m["id"] == "kimi-k2.6").unwrap();
    assert_eq!(k26["vision"], true, "rebuilt router must keep vision flag");

    // Modify: toggle kimi-k2.7-code to vision, add a new provider, drop llamacpp
    let save_body = json!({
        "entries": [{
            "id": "moonshot",
            "name": "Moonshot",
            "api_key": "sk-test-key",
            "base_url": "https://api.moonshot.cn/v1",
            "default_model": "kimi-k2.7-code",
            "context_length": 256000,
            "models": [
                {"id": "kimi-k2.6", "name": "Kimi K2.6", "context_length": 256000, "vision": true},
                {"id": "kimi-k2.7-code", "name": "Kimi K2.7", "context_length": 256000, "vision": true}
            ]
        }, {
            "id": "newprovider",
            "name": "New Provider",
            "api_key": "sk-new-key",
            "base_url": "https://api.example.com/v1",
            "default_model": "vision-model",
            "context_length": 128000,
            "models": [
                {"id": "vision-model", "name": "Vision Model", "context_length": 128000, "vision": true}
            ]
        }]
    });
    let res = app.make_request("POST", "/api/providers", Some(save_body)).await;
    assert_eq!(res.status(), StatusCode::OK);

    // Verify modification took effect everywhere
    let res = app.make_request("GET", "/api/providers", None).await;
    let body_bytes = axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap();
    let resp: serde_json::Value = serde_json::from_slice(&body_bytes).unwrap();
    let providers = resp["providers"].as_array().unwrap();
    assert!(providers.iter().any(|p| p["id"] == "newprovider"), "new provider must appear");
    assert!(!providers.iter().any(|p| p["id"] == "llamacpp"), "removed provider must be gone");
    let moonshot = providers.iter().find(|p| p["id"] == "moonshot").unwrap();
    let k27 = moonshot["models"].as_array().unwrap().iter()
        .find(|m| m["id"] == "kimi-k2.7-code").unwrap();
    assert_eq!(k27["vision"], true, "toggled vision flag must take effect");
}

#[tokio::test]
async fn test_health_endpoint_public() {
    use tower::ServiceExt;
    
    let app = TestApp::new().await;

    // Health endpoint should be public (no auth required)
    let req = Request::builder()
        .method("GET")
        .uri("/api/health")
        .body(Body::empty())
        .unwrap();

    let res = app.router.oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
}

#[tokio::test]
async fn test_401_triggers_frontend_logout() {
    use tower::ServiceExt;
    
    // This test documents the expected behavior:
    // When API returns 401, frontend's global fetch interceptor should:
    // 1. Clear localStorage.removeItem('jcowork_auth')
    // 2. Reload page to redirect to login
    //
    // The actual clearing logic is in web/src/App.tsx global fetch wrapper
    
    let app = TestApp::new().await;

    // Make unauthenticated request to protected endpoint
    let req = Request::builder()
        .method("GET")
        .uri("/api/providers")
        .body(Body::empty())
        .unwrap();

    let res = app.router.oneshot(req).await.unwrap();
    
    // Should return 401, which triggers frontend auto-logout
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
    
    let body_bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .unwrap();
    let resp: serde_json::Value = serde_json::from_slice(&body_bytes).unwrap();
    
    // Verify error message
    assert!(resp.get("error").is_some());
}

// ─── Connector API tests ────────────────────────────────────────────

fn api_connector_body() -> serde_json::Value {
    json!({
        "name": "weather",
        "ctype": "api",
        "description": "Weather service",
        "config": {
            "tools": [{
                "name": "get_weather",
                "description": "Get current weather for a city",
                "method": "GET",
                "url": "https://api.example.com/weather?city={{city}}",
                "params": {
                    "type": "object",
                    "properties": {"city": {"type": "string"}},
                    "required": ["city"]
                }
            }]
        }
    })
}

#[tokio::test]
async fn test_connectors_require_auth() {
    use tower::ServiceExt;

    let app = TestApp::new().await;
    let req = Request::builder()
        .method("GET")
        .uri("/api/connectors")
        .body(Body::empty())
        .unwrap();
    let res = app.router.oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn test_connector_crud_flow() {
    let mut app = TestApp::new().await;
    app.sms_login().await;

    // Create
    let res = app
        .make_request("POST", "/api/connectors", Some(api_connector_body()))
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    let body: serde_json::Value =
        serde_json::from_slice(&axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap())
            .unwrap();
    let id = body["id"].as_str().unwrap().to_string();
    assert!(body["enabled"].as_bool().unwrap());

    // List
    let res = app.make_request("GET", "/api/connectors", None).await;
    assert_eq!(res.status(), StatusCode::OK);
    let body: serde_json::Value =
        serde_json::from_slice(&axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap())
            .unwrap();
    assert_eq!(body.as_array().unwrap().len(), 1);

    // Tools list
    let res = app
        .make_request("GET", &format!("/api/connectors/{}/tools", id), None)
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    let body: serde_json::Value =
        serde_json::from_slice(&axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap())
            .unwrap();
    assert_eq!(body[0]["name"], "get_weather");
    assert_eq!(body[0]["enabled"], true);

    // Tool-level toggle (disable)
    let res = app
        .make_request(
            "POST",
            &format!("/api/connectors/{}/tools/get_weather/toggle", id),
            Some(json!({"enabled": false})),
        )
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    let res = app
        .make_request("GET", &format!("/api/connectors/{}/tools", id), None)
        .await;
    let body: serde_json::Value =
        serde_json::from_slice(&axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap())
            .unwrap();
    assert_eq!(body[0]["enabled"], false);

    // Connector-level toggle (disable)
    let res = app
        .make_request(
            "POST",
            &format!("/api/connectors/{}/toggle", id),
            Some(json!({"enabled": false})),
        )
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    let res = app
        .make_request("GET", &format!("/api/connectors/{}", id), None)
        .await;
    let body: serde_json::Value =
        serde_json::from_slice(&axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap())
            .unwrap();
    assert_eq!(body["enabled"], false);

    // Update preserves enabled state
    let mut update_body = api_connector_body();
    update_body["name"] = json!("weather-v2");
    let res = app
        .make_request("PUT", &format!("/api/connectors/{}", id), Some(update_body))
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    let body: serde_json::Value =
        serde_json::from_slice(&axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap())
            .unwrap();
    assert_eq!(body["name"], "weather-v2");
    assert_eq!(body["enabled"], false, "update must preserve enabled state");

    // Delete
    let res = app
        .make_request("DELETE", &format!("/api/connectors/{}", id), None)
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    let res = app.make_request("GET", "/api/connectors", None).await;
    let body: serde_json::Value =
        serde_json::from_slice(&axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap())
            .unwrap();
    assert_eq!(body.as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn test_connector_validation_errors() {
    let mut app = TestApp::new().await;
    app.sms_login().await;

    // Empty name -> 400
    let mut body = api_connector_body();
    body["name"] = json!("  ");
    let res = app.make_request("POST", "/api/connectors", Some(body)).await;
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);

    // Undeclared placeholder -> 400
    let mut body = api_connector_body();
    body["config"]["tools"][0]["url"] = json!("https://x.com/{{undeclared}}");
    let res = app.make_request("POST", "/api/connectors", Some(body)).await;
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);

    // Unknown connector type -> 400
    let mut body = api_connector_body();
    body["ctype"] = json!("carrier-pigeon");
    let res = app.make_request("POST", "/api/connectors", Some(body)).await;
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);

    // MCP with invalid transport config -> 400
    let res = app
        .make_request(
            "POST",
            "/api/connectors",
            Some(json!({
                "name": "bad-mcp",
                "ctype": "mcp",
                "config": {"transport": "http", "url": "not-a-url"}
            })),
        )
        .await;
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);

    // API connector test endpoint validates without saving
    let res = app
        .make_request("POST", "/api/connectors/test", Some(api_connector_body()))
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    let body: serde_json::Value =
        serde_json::from_slice(&axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap())
            .unwrap();
    assert_eq!(body["status"], "ok");

    // Nothing was persisted
    let res = app.make_request("GET", "/api/connectors", None).await;
    let body: serde_json::Value =
        serde_json::from_slice(&axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap())
            .unwrap();
    assert_eq!(body.as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn test_skill_config_save_get_clear() {
    let mut app = TestApp::new().await;
    app.sms_login().await;

    let skill_id = "builtin:image_to_html";
    let cfg_url = format!("/api/skills/{}/config", skill_id);

    // Initially unset
    let res = app.make_request("GET", &cfg_url, None).await;
    assert_eq!(res.status(), StatusCode::OK);
    let body: serde_json::Value =
        serde_json::from_slice(&axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap())
            .unwrap();
    assert_eq!(body["vl_model"], serde_json::Value::Null);

    // Save a VL model selection
    let res = app
        .make_request("PUT", &cfg_url, Some(json!({"vl_model": "moonshot:kimi-k2.6"})))
        .await;
    assert_eq!(res.status(), StatusCode::OK);

    let res = app.make_request("GET", &cfg_url, None).await;
    let body: serde_json::Value =
        serde_json::from_slice(&axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap())
            .unwrap();
    assert_eq!(body["vl_model"], "moonshot:kimi-k2.6");

    // Overwrite with another model: exactly one entry must remain
    let res = app
        .make_request("PUT", &cfg_url, Some(json!({"vl_model": "moonshot:kimi-k3"})))
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    let res = app.make_request("GET", &cfg_url, None).await;
    let body: serde_json::Value =
        serde_json::from_slice(&axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap())
            .unwrap();
    assert_eq!(body["vl_model"], "moonshot:kimi-k3");

    // Clear the selection (null), and empty string also clears
    let res = app.make_request("PUT", &cfg_url, Some(json!({"vl_model": null}))).await;
    assert_eq!(res.status(), StatusCode::OK);
    let res = app.make_request("GET", &cfg_url, None).await;
    let body: serde_json::Value =
        serde_json::from_slice(&axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap())
            .unwrap();
    assert_eq!(body["vl_model"], serde_json::Value::Null);
}

// ─────────────────────────────────────────────────────────────────────────────
// Admin user management & recycle bin
// ─────────────────────────────────────────────────────────────────────────────

/// Full lifecycle: trash → login blocked → restore → login works → purge record.
#[tokio::test]
async fn test_admin_user_management_flow() {
    let app = TestApp::new().await;
    let admin_token = app.seed_and_login_admin().await;

    // A regular user cannot access the admin API
    let (victim_id, victim_token) = app.provision_user().await;

    let res = app
        .make_request_with_token(Some(&victim_token), "GET", "/api/admin/users", None)
        .await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN, "non-admin must be rejected");

    // Admin sees the victim in the active list, without any password hash
    let res = app
        .make_request_with_token(Some(&admin_token), "GET", "/api/admin/users?status=active", None)
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    let body: serde_json::Value =
        serde_json::from_slice(&axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap())
            .unwrap();
    let items = body.as_array().unwrap();
    assert!(items.iter().any(|u| u["user_id"] == json!(victim_id)));
    assert!(items.iter().all(|u| u.get("password_hash").is_none()));

    // Move the victim to the trash
    let trash_url = format!("/api/admin/users/{}/trash", victim_id);
    let res = app
        .make_request_with_token(Some(&admin_token), "POST", &trash_url, None)
        .await;
    assert_eq!(res.status(), StatusCode::OK);

    // The old token is rejected. That a trashed account also cannot log back in
    // over SMS is covered by `test_sms_login_rejects_trashed_account` — the
    // resend cooldown means this number cannot yield a second code here.
    let res = app
        .make_request_with_token(Some(&victim_token), "GET", "/api/providers", None)
        .await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN, "trashed user token must be rejected");

    // The trash list shows the victim with days_left and deleted_at
    let res = app
        .make_request_with_token(Some(&admin_token), "GET", "/api/admin/users?status=trash", None)
        .await;
    let body: serde_json::Value =
        serde_json::from_slice(&axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap())
            .unwrap();
    let trashed = body
        .as_array()
        .unwrap()
        .iter()
        .find(|u| u["user_id"] == json!(victim_id))
        .expect("victim should be in the trash list");
    assert_eq!(trashed["days_left"], json!(7));
    assert!(!trashed["deleted_at"].is_null());

    // Trashing again conflicts
    let res = app
        .make_request_with_token(Some(&admin_token), "POST", &trash_url, None)
        .await;
    assert_eq!(res.status(), StatusCode::CONFLICT);

    // The admin account itself can never be trashed
    let res = app
        .make_request_with_token(Some(&admin_token), "GET", "/api/admin/users?status=active", None)
        .await;
    let body: serde_json::Value =
        serde_json::from_slice(&axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap())
            .unwrap();
    let admin_id = body
        .as_array()
        .unwrap()
        .iter()
        .find(|u| u["username"] == json!("admin"))
        .unwrap()["user_id"]
        .as_str()
        .unwrap()
        .to_string();
    let res = app
        .make_request_with_token(
            Some(&admin_token),
            "POST",
            &format!("/api/admin/users/{}/trash", admin_id),
            None,
        )
        .await;
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);

    // Restore: the victim can log in again with the same token flow
    let restore_url = format!("/api/admin/users/{}/restore", victim_id);
    let res = app
        .make_request_with_token(Some(&admin_token), "POST", &restore_url, None)
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    let res = app
        .make_request_with_token(Some(&victim_token), "GET", "/api/providers", None)
        .await;
    assert_eq!(res.status(), StatusCode::OK, "old token must work again after restore");

    // Permanently delete the account; its token stops resolving to a user.
    // Logging in again would prove nothing here — the freed number would simply
    // auto-provision a brand-new account.
    let res = app
        .make_request_with_token(Some(&admin_token), "DELETE", &format!("/api/admin/users/{}", victim_id), None)
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    let res = app
        .make_request_with_token(Some(&victim_token), "GET", "/api/providers", None)
        .await;
    assert_eq!(
        res.status(),
        StatusCode::UNAUTHORIZED,
        "a permanently deleted account's token must be rejected"
    );
    let res = app
        .make_request_with_token(Some(&admin_token), "DELETE", &format!("/api/admin/users/{}", admin_id), None)
        .await;
    assert_eq!(res.status(), StatusCode::BAD_REQUEST, "admin account cannot be deleted");
}

/// Trashed public accounts disappear from the public directory and 404 on profile access.
#[tokio::test]
async fn test_public_users_excludes_trashed() {
    let app = TestApp::new().await;
    let admin_token = app.seed_and_login_admin().await;

    // Provisioned accounts are always private now that self-service signup is
    // gone, so the admin has to publish the one this test expects to find.
    let (pub_id, _) = app.provision_user().await;
    let res = app
        .make_request_with_token(
            Some(&admin_token),
            "POST",
            &format!("/api/admin/users/{}/public", pub_id),
            Some(json!({ "is_public": true })),
        )
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    let (_, regular_token) = app.provision_user().await;

    // Public directory contains the user while active
    let res = app
        .make_request_with_token(Some(&regular_token), "GET", "/api/public-users", None)
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    let body: serde_json::Value =
        serde_json::from_slice(&axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap())
            .unwrap();
    assert!(body
        .as_array()
        .unwrap()
        .iter()
        .any(|u| u["user_id"] == json!(pub_id)));

    // Trash the public user
    let res = app
        .make_request_with_token(
            Some(&admin_token),
            "POST",
            &format!("/api/admin/users/{}/trash", pub_id),
            None,
        )
        .await;
    assert_eq!(res.status(), StatusCode::OK);

    // Directory no longer lists it, and profile access returns 404
    let res = app
        .make_request_with_token(Some(&regular_token), "GET", "/api/public-users", None)
        .await;
    let body: serde_json::Value =
        serde_json::from_slice(&axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap())
            .unwrap();
    assert!(
        !body
            .as_array()
            .unwrap()
            .iter()
            .any(|u| u["user_id"] == json!(pub_id)),
        "trashed public user must be invisible in the directory"
    );
    let res = app
        .make_request_with_token(
            Some(&regular_token),
            "GET",
            &format!("/api/public-users/{}/documents", pub_id),
            None,
        )
        .await;
    assert_eq!(res.status(), StatusCode::NOT_FOUND, "trashed public profile must 404");

    // Restore brings it back
    let res = app
        .make_request_with_token(
            Some(&admin_token),
            "POST",
            &format!("/api/admin/users/{}/restore", pub_id),
            None,
        )
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    let res = app
        .make_request_with_token(Some(&regular_token), "GET", "/api/public-users", None)
        .await;
    let body: serde_json::Value =
        serde_json::from_slice(&axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap())
            .unwrap();
    assert!(body
        .as_array()
        .unwrap()
        .iter()
        .any(|u| u["user_id"] == json!(pub_id)));
}

/// `purge_expired_trash` keeps fresh trashed users and deletes expired ones.
#[tokio::test]
async fn test_trash_purge_expired_trash() {
    let app = TestApp::new().await;

    // Create a user directly in the store and trash it
    let hash = jcowork_gateway::auth::hash_password("purgepass123").unwrap();
    let user = app.user_store.create_user("purgevictim", &hash, false).await.unwrap();
    app.user_store.soft_delete_user(&user.id).await.unwrap();

    // Fresh trash entry is NOT purged with the 7-day retention window
    let purged = app.user_store.purge_expired_trash(7).await.unwrap();
    assert_eq!(purged, 0, "fresh trash entry must survive the 7-day purge");
    assert!(app.user_store.get_user_by_id(&user.id).await.unwrap().is_some());

    // With a zero-day window the same entry counts as expired and is removed
    let purged = app.user_store.purge_expired_trash(0).await.unwrap();
    assert!(purged >= 1, "expired trash entry must be purged");
    assert!(app.user_store.get_user_by_id(&user.id).await.unwrap().is_none());

    // Active (non-trashed) users are never purged
    let active = app.user_store.create_user("activeuser", &hash, false).await.unwrap();
    let purged = app.user_store.purge_expired_trash(0).await.unwrap();
    assert_eq!(purged, 0, "active users must never be purged");
    assert!(app.user_store.get_user_by_id(&active.id).await.unwrap().is_some());
}

/// `ensure_default_admin` is idempotent and promotes an existing `admin` account.
#[tokio::test]
async fn test_ensure_default_admin_idempotent() {
    let app = TestApp::new().await;

    // Pre-create an account named "admin"; seeding must promote it, not duplicate
    let hash = jcowork_gateway::auth::hash_password("someOtherPass").unwrap();
    let existing = app.user_store.create_user("admin", &hash, false).await.unwrap();
    assert!(!existing.is_admin);

    jcowork_gateway::auth::ensure_default_admin(&app.user_store).await.unwrap();
    let promoted = app.user_store.get_user_by_username("admin").await.unwrap().unwrap();
    assert!(promoted.is_admin, "existing admin account must be promoted");
    assert_eq!(promoted.id, existing.id, "no duplicate admin account may be created");
    assert!(
        jcowork_gateway::auth::verify_password("someOtherPass", &promoted.password_hash)
            .unwrap_or(false),
        "promotion must not overwrite the account's existing password"
    );

    // Second call is a no-op
    jcowork_gateway::auth::ensure_default_admin(&app.user_store).await.unwrap();
    let again = app.user_store.get_user_by_username("admin").await.unwrap().unwrap();
    assert!(again.is_admin);
    assert_eq!(again.id, existing.id);
}

/// Admin can flip a user's public flag in both directions.
#[tokio::test]
async fn test_admin_toggles_user_public_flag() {
    let app = TestApp::new().await;
    let admin_token = app.seed_and_login_admin().await;

    // A private target user and an unrelated observer
    let (target_id, _, target_phone) = app.provision_user_on().await;
    let (_, observer_token) = app.provision_user().await;

    let public_url = format!("/api/admin/users/{}/public", target_id);

    // Non-admin callers are rejected
    let res = app
        .make_request_with_token(Some(&observer_token), "POST", &public_url, Some(json!({"is_public": true})))
        .await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);

    // Unknown user returns 404
    let res = app
        .make_request_with_token(Some(&admin_token), "POST", "/api/admin/users/does-not-exist/public", Some(json!({"is_public": true})))
        .await;
    assert_eq!(res.status(), StatusCode::NOT_FOUND);

    // Private user is invisible in the public directory…
    let is_listed = |app_body: &serde_json::Value| {
        app_body
            .as_array()
            .unwrap()
            .iter()
            .any(|u| u["user_id"] == json!(target_id))
    };
    let res = app
        .make_request_with_token(Some(&observer_token), "GET", "/api/public-users", None)
        .await;
    let body: serde_json::Value =
        serde_json::from_slice(&axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap())
            .unwrap();
    assert!(!is_listed(&body), "private user must not be in the public directory");

    // …until the admin makes it public
    let res = app
        .make_request_with_token(Some(&admin_token), "POST", &public_url, Some(json!({"is_public": true})))
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    let res = app
        .make_request_with_token(Some(&observer_token), "GET", "/api/public-users", None)
        .await;
    let body: serde_json::Value =
        serde_json::from_slice(&axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap())
            .unwrap();
    assert!(is_listed(&body), "public user must appear in the public directory");

    // The admin list reflects the updated flag, and finds the account by phone
    // number as well as by name
    let res = app
        .make_request_with_token(
            Some(&admin_token),
            "GET",
            &format!("/api/admin/users?query={}&status=active", target_phone),
            None,
        )
        .await;
    let body: serde_json::Value =
        serde_json::from_slice(&axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap())
            .unwrap();
    let row = body
        .as_array()
        .unwrap()
        .iter()
        .find(|u| u["user_id"] == json!(target_id))
        .unwrap();
    assert_eq!(row["is_public"], json!(true));

    // …and back to private
    let res = app
        .make_request_with_token(Some(&admin_token), "POST", &public_url, Some(json!({"is_public": false})))
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    let res = app
        .make_request_with_token(Some(&observer_token), "GET", "/api/public-users", None)
        .await;
    let body: serde_json::Value =
        serde_json::from_slice(&axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap())
            .unwrap();
    assert!(!is_listed(&body), "user made private must leave the public directory");

    // The target's stored flag matches the store as well
    let stored = app.user_store.get_user_by_id(&target_id).await.unwrap().unwrap();
    assert!(!stored.is_public);
}

// ── SMS verification-code login ──
//
// The 60-second per-phone resend cooldown means a test can only ever obtain one
// code per phone number, so each case below uses a distinct number whenever it
// needs to send twice.

#[tokio::test]
async fn test_sms_login_provisions_account_and_returns_working_token() {
    let app = TestApp::new().await;
    let phone = "13800138001";

    let (status, body) = app.sms_send_and_login(phone).await;
    assert_eq!(status, StatusCode::OK, "sms login should succeed: {:?}", body);
    assert!(!body["token"].as_str().unwrap().is_empty());
    assert_eq!(body["is_admin"], json!(false));
    // A phone-provisioned account never sees the change-password screen.
    assert_eq!(body["must_change_password"], json!(false));
    // The display name is derived from the last four digits only.
    assert_eq!(body["username"], json!("用户8001"));

    let token = body["token"].as_str().unwrap();
    let res = app
        .make_request_with_token(Some(token), "GET", "/api/profile", None)
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    let profile: serde_json::Value =
        serde_json::from_slice(&axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap())
            .unwrap();
    assert_eq!(profile["phone_bound"], json!(true));
    assert_eq!(profile["phone_masked"], json!("*******8001"));
    // The full number must never come back to the client.
    assert!(!profile.to_string().contains(phone));
}

#[tokio::test]
async fn test_sms_send_response_never_leaks_the_code() {
    let app = TestApp::new().await;
    let phone = "13800138002";

    let (status, body) = app
        .post_public("/api/auth/sms/send", json!({ "phone": phone }))
        .await;
    assert_eq!(status, StatusCode::OK);

    // The code exists only in the server log. Echoing it — or naming the channel
    // that produced it — would tell an attacker exactly where to look.
    let text = body.to_string();
    let code = app.captured_code(phone);
    assert!(!code.is_empty());
    assert!(!text.contains(&code), "response leaked the code: {}", text);
    assert!(body.get("code").is_none(), "response has a `code` field: {}", text);
    assert!(!text.contains("dev"), "response leaked the provider name: {}", text);
    assert!(!text.contains("capture"), "response leaked the provider name: {}", text);
    // Only the timings the client needs to drive its countdown.
    assert_eq!(body["expires_in"], json!(300));
    assert_eq!(body["resend_after"], json!(60));
}

#[tokio::test]
async fn test_sms_rejects_invalid_phone_numbers() {
    let app = TestApp::new().await;

    for bad in ["12345", "23800138000", "138001380001", "not-a-phone", ""] {
        let (status, _) = app
            .post_public("/api/auth/sms/send", json!({ "phone": bad }))
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{:?} should be rejected", bad);
    }
    assert_eq!(app.captured_count(), 0, "no message should reach the carrier");

    let (status, _) = app
        .post_public("/api/auth/sms/login", json!({ "phone": "12345", "code": "000000" }))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn test_sms_code_is_single_use_and_rejected_when_wrong() {
    let app = TestApp::new().await;
    let phone = "13800138003";

    let (status, _) = app
        .post_public("/api/auth/sms/send", json!({ "phone": phone }))
        .await;
    assert_eq!(status, StatusCode::OK);
    let code = app.captured_code(phone);

    let (status, body) = app
        .post_public("/api/auth/sms/login", json!({ "phone": phone, "code": "000000" }))
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["error"], json!("Invalid verification code"));
    assert_eq!(body["attempts_left"], json!(4));

    let (status, _) = app
        .post_public("/api/auth/sms/login", json!({ "phone": phone, "code": code }))
        .await;
    assert_eq!(status, StatusCode::OK);

    // Replaying the spent code must not mint a second session.
    let (status, _) = app
        .post_public("/api/auth/sms/login", json!({ "phone": phone, "code": code }))
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "a spent code must not log in again");

    // Nor may it be used against a number that never requested one.
    let (status, _) = app
        .post_public("/api/auth/sms/login", json!({ "phone": "13800138099", "code": code }))
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn test_sms_locks_out_after_repeated_wrong_codes() {
    let app = TestApp::new().await;
    let phone = "13800138004";

    let (status, _) = app
        .post_public("/api/auth/sms/send", json!({ "phone": phone }))
        .await;
    assert_eq!(status, StatusCode::OK);
    let code = app.captured_code(phone);

    for expected_left in (0..5).rev() {
        let (status, body) = app
            .post_public("/api/auth/sms/login", json!({ "phone": phone, "code": "000000" }))
            .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(body["attempts_left"], json!(expected_left));
    }

    // The sixth attempt trips the lock even with the correct code — that is what
    // keeps a 6-digit number from being brute-forceable inside the 5-minute TTL.
    let (status, body) = app
        .post_public("/api/auth/sms/login", json!({ "phone": phone, "code": code }))
        .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert!(body["retry_after"].as_i64().unwrap() > 0);

    let (status, _) = app
        .post_public("/api/auth/sms/login", json!({ "phone": phone, "code": code }))
        .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
async fn test_sms_resend_cooldown() {
    let app = TestApp::new().await;
    let phone = "13800138005";

    let (status, _) = app
        .post_public("/api/auth/sms/send", json!({ "phone": phone }))
        .await;
    assert_eq!(status, StatusCode::OK);

    let (status, body) = app
        .post_public("/api/auth/sms/send", json!({ "phone": phone }))
        .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert!(body["retry_after"].as_i64().unwrap() > 0);
    assert_eq!(app.captured_count(), 1, "a blocked resend must not reach the carrier");

    // A different number is unaffected.
    let (status, _) = app
        .post_public("/api/auth/sms/send", json!({ "phone": "13800138006" }))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(app.captured_count(), 2);
}

#[tokio::test]
async fn test_sms_daily_global_cap_stops_toll_fraud() {
    let config = jcowork_sms::config::SmsConfig {
        daily_global_cap: 3,
        ..jcowork_sms::config::SmsConfig::default()
    };
    let app = TestApp::with_sms(config).await;

    // Distinct numbers, so only the process-wide budget can stop these.
    for i in 0..3 {
        let (status, _) = app
            .post_public("/api/auth/sms/send", json!({ "phone": format!("1390013800{}", i) }))
            .await;
        assert_eq!(status, StatusCode::OK, "send {} should be within budget", i);
    }
    assert_eq!(app.captured_count(), 3);

    let (status, body) = app
        .post_public("/api/auth/sms/send", json!({ "phone": "13900138009" }))
        .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(body["error"], json!("SMS quota exhausted, please try again tomorrow"));
    assert_eq!(app.captured_count(), 3, "the cap must be enforced before the carrier call");
}

#[tokio::test]
async fn test_sms_invite_only_mode_refuses_unknown_numbers() {
    let config = jcowork_sms::config::SmsConfig {
        allow_register: false,
        ..jcowork_sms::config::SmsConfig::default()
    };
    let app = TestApp::with_sms(config).await;

    let unknown = "13800138007";
    let (status, body) = app.sms_send_and_login(unknown).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["error"], json!("Phone number is not registered"));
    assert!(
        app.user_store.get_user_by_phone(unknown).await.unwrap().is_none(),
        "invite-only mode must not provision an account"
    );

    // A number an admin has assigned can still log in.
    let assigned = "13800138017";
    let seeded = app
        .user_store
        .create_user("seeded-user", "irrelevant", false)
        .await
        .unwrap();
    app.user_store.set_user_phone(&seeded.id, assigned).await.unwrap();

    let (status, body) = app.sms_send_and_login(assigned).await;
    assert_eq!(status, StatusCode::OK, "{:?}", body);
    assert_eq!(body["user_id"], json!(seeded.id));
}

#[tokio::test]
async fn test_sms_login_rejects_trashed_account() {
    let app = TestApp::new().await;
    let phone = "13800138008";

    let user = app.user_store.create_user("trash-me", "irrelevant", false).await.unwrap();
    app.user_store.set_user_phone(&user.id, phone).await.unwrap();
    app.user_store.soft_delete_user(&user.id).await.unwrap();

    // The number is still occupied by the trashed row, so the lookup finds it and
    // the handler rejects instead of falling through to a second INSERT that
    // would hit the unique index and surface as an opaque 500.
    let (status, body) = app.sms_send_and_login(phone).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["error"], json!("Account has been deleted"));
}

#[tokio::test]
async fn test_change_password_closes_the_bootstrap_door() {
    let app = TestApp::new().await;

    // Deliberately stop short of changing the password: this test does it.
    let admin_token = app.bootstrap_admin().await;

    // The bootstrap password works until it is replaced.
    let (status, _) = app
        .login_raw(
            jcowork_gateway::auth::DEFAULT_ADMIN_USERNAME,
            jcowork_gateway::auth::DEFAULT_ADMIN_PASSWORD,
        )
        .await;
    assert_eq!(status, StatusCode::OK);

    let new_password = app.change_admin_password(&admin_token).await;

    // The default admin password is a published constant, so replacing it has
    // to retire it — otherwise anyone who can reach the port keeps a way in.
    let (status, _) = app
        .login_raw(
            jcowork_gateway::auth::DEFAULT_ADMIN_USERNAME,
            jcowork_gateway::auth::DEFAULT_ADMIN_PASSWORD,
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "the bootstrap password must fail once replaced");

    let (status, body) = app
        .login_raw(jcowork_gateway::auth::DEFAULT_ADMIN_USERNAME, &new_password)
        .await;
    assert_eq!(status, StatusCode::OK, "{:?}", body);
    assert_eq!(body["must_change_password"], json!(false));

    // A token minted during bootstrap stays valid until it expires; there is no
    // token-version column to revoke it with. This is a known, documented limit.
    let res = app
        .make_request_with_token(Some(&admin_token), "GET", "/api/profile", None)
        .await;
    assert_eq!(res.status(), StatusCode::OK);
}

#[tokio::test]
async fn test_profile_requires_auth_and_validates_username() {
    let app = TestApp::new().await;

    let res = app.make_request_with_token(None, "GET", "/api/profile", None).await;
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);

    let (status, body) = app.sms_send_and_login("13800138011").await;
    assert_eq!(status, StatusCode::OK);
    let token = body["token"].as_str().unwrap().to_string();

    // Too short, too long, and characters that would break `@`-mentions or
    // markdown rendering.
    for bad in [
        "a",
        "way-too-long-a-display-name-that-exceeds-the-limit",
        "a@b",
        "a b",
        "a/b",
        "a\\b",
    ] {
        let res = app.rename(&token, bad).await;
        assert_eq!(res.status(), StatusCode::BAD_REQUEST, "{:?} should be rejected", bad);
    }

    let res = app.rename(&token, "新名字").await;
    assert_eq!(res.status(), StatusCode::OK);
    let profile: serde_json::Value =
        serde_json::from_slice(&axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap())
            .unwrap();
    assert_eq!(profile["username"], json!("新名字"));

    // A name that is already taken is a conflict, not a server error.
    let (status, body2) = app.sms_send_and_login("13800138012").await;
    assert_eq!(status, StatusCode::OK);
    let token2 = body2["token"].as_str().unwrap().to_string();
    let res = app.rename(&token2, "新名字").await;
    assert_eq!(res.status(), StatusCode::CONFLICT);
}

async fn json_body(res: axum::http::Response<Body>) -> serde_json::Value {
    let bytes = axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

// ── Forced password change ──

/// An admin still on the bootstrap password may only reach the endpoints the
/// change-password screen needs; everything else is refused until the
/// password is replaced.
#[tokio::test]
async fn test_bootstrap_admin_is_locked_to_password_endpoints() {
    let app = TestApp::new().await;
    let token = app.bootstrap_admin().await;

    let res = app
        .make_request_with_token(Some(&token), "GET", "/api/profile", None)
        .await;
    assert_eq!(
        res.status(),
        StatusCode::OK,
        "the change-password screen must be able to read the profile"
    );

    for path in ["/api/providers", "/api/sessions", "/api/admin/users"] {
        let res = app
            .make_request_with_token(Some(&token), "GET", path, None)
            .await;
        assert_eq!(res.status(), StatusCode::FORBIDDEN, "{} must be gated", path);
        // The frontend branches on this code to redirect, so it has to be there.
        assert_eq!(json_body(res).await["code"], json!("password_change_required"));
    }

    // Changing the password lifts the gate for the very same token.
    app.change_admin_password(&token).await;
    let res = app
        .make_request_with_token(Some(&token), "GET", "/api/providers", None)
        .await;
    assert_eq!(
        res.status(),
        StatusCode::OK,
        "replacing the bootstrap password must unlock the rest of the API"
    );
}

// ── Admin mail-channel gate & configuration ──

/// A full, syntactically valid SMTP configuration body.
fn smtp_config_body() -> serde_json::Value {
    json!({
        "provider": "smtp",
        "smtp_host": "smtp.example.com",
        "smtp_port": 465,
        "smtp_username": "bot@example.com",
        "smtp_password": "mailbox-auth-code",
        "smtp_from": "bot@example.com",
    })
}

/// On a deployment whose mail channel still resolves `auto` to the dev
/// fallback, the admin's token is locked to the profile and mail config
/// endpoints; a stored SMTP configuration lifts the lock in place.
#[tokio::test]
async fn test_mail_auto_dev_locks_admin_until_configured() {
    let app = TestApp::with_mail_auto_dev().await;
    let token = app.seed_and_login_admin().await;

    // The gate allowlist: the profile (flag read) and the config endpoints.
    let res = app
        .make_request_with_token(Some(&token), "GET", "/api/profile", None)
        .await;
    assert_eq!(res.status(), StatusCode::OK, "profile must stay reachable");
    assert_eq!(
        json_body(res).await["must_configure_mail"],
        json!(true),
        "the profile must flag the pending mail setup"
    );
    let res = app
        .make_request_with_token(Some(&token), "GET", "/api/admin/mail", None)
        .await;
    assert_eq!(res.status(), StatusCode::OK, "mail config read must stay reachable");

    // Everything else answers with the mail gate.
    for path in ["/api/providers", "/api/sessions", "/api/skills", "/api/admin/users"] {
        let res = app
            .make_request_with_token(Some(&token), "GET", path, None)
            .await;
        assert_eq!(res.status(), StatusCode::FORBIDDEN, "{} must be gated", path);
        assert_eq!(json_body(res).await["code"], json!("mail_config_required"));
    }

    // Ordinary users are never locked behind the mail gate: they cannot
    // rescue themselves from the setup screen.
    let (_, user_token) = app.provision_user().await;
    let res = app
        .make_request_with_token(Some(&user_token), "GET", "/api/providers", None)
        .await;
    assert_eq!(
        res.status(),
        StatusCode::OK,
        "ordinary users must keep working while the admin's mail is unset"
    );

    // Storing a working SMTP configuration lifts the gate for the same token
    // — the runtime is rebuilt in place, no restart needed.
    let res = app
        .make_request_with_token(Some(&token), "PUT", "/api/admin/mail", Some(smtp_config_body()))
        .await;
    assert_eq!(res.status(), StatusCode::OK, "storing the SMTP config should succeed");
    let res = app
        .make_request_with_token(Some(&token), "GET", "/api/providers", None)
        .await;
    assert_eq!(res.status(), StatusCode::OK, "a configured mail channel must unlock the API");
    let res = app
        .make_request_with_token(Some(&token), "GET", "/api/profile", None)
        .await;
    assert_eq!(
        json_body(res).await["must_configure_mail"],
        json!(false),
        "the profile must stop flagging the mail setup"
    );
}

/// Declaring `provider = "dev"` is the admin's explicit choice: it lifts the
/// gate exactly like a full SMTP configuration would, and reads back as a
/// deliberate dev channel rather than an unconfigured one.
#[tokio::test]
async fn test_mail_gate_escape_hatch_declared_dev() {
    let app = TestApp::with_mail_auto_dev().await;
    let token = app.seed_and_login_admin().await;

    let res = app
        .make_request_with_token(Some(&token), "PUT", "/api/admin/mail", Some(json!({"provider": "dev"})))
        .await;
    assert_eq!(res.status(), StatusCode::OK, "declaring dev should succeed");
    let res = app
        .make_request_with_token(Some(&token), "GET", "/api/providers", None)
        .await;
    assert_eq!(res.status(), StatusCode::OK, "a declared dev channel must unlock the API");

    let res = app
        .make_request_with_token(Some(&token), "GET", "/api/admin/mail", None)
        .await;
    let body = json_body(res).await;
    assert_eq!(body["resolved"], json!("dev"));
    assert_eq!(body["auto_dev"], json!(false), "declared dev is not 'unconfigured'");
    assert_eq!(body["source"], json!("stored"), "the declaration itself is persisted");
}

/// The two bootstrap gates compose in order on a fresh deployment: bootstrap
/// password first, mail setup second, application after that.
#[tokio::test]
async fn test_sequential_admin_bootstrap_gates() {
    let app = TestApp::with_mail_auto_dev().await;
    let token = app.bootstrap_admin().await;

    // Both gates would apply, but the password one speaks first.
    let res = app
        .make_request_with_token(Some(&token), "GET", "/api/providers", None)
        .await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
    assert_eq!(json_body(res).await["code"], json!("password_change_required"));

    app.change_admin_password(&token).await;
    let res = app
        .make_request_with_token(Some(&token), "GET", "/api/providers", None)
        .await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN, "the mail gate takes over");
    assert_eq!(json_body(res).await["code"], json!("mail_config_required"));

    let res = app
        .make_request_with_token(Some(&token), "PUT", "/api/admin/mail", Some(smtp_config_body()))
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    let res = app
        .make_request_with_token(Some(&token), "GET", "/api/providers", None)
        .await;
    assert_eq!(res.status(), StatusCode::OK, "both gates cleared — full access");
}

/// The mail config endpoints never echo the SMTP password; `GET` reports only
/// whether one is set, and every response is redacted the same way.
#[tokio::test]
async fn test_mail_config_get_redacts_password() {
    let app = TestApp::with_mail_auto_dev().await;
    let token = app.seed_and_login_admin().await;

    let res = app
        .make_request_with_token(Some(&token), "PUT", "/api/admin/mail", Some(smtp_config_body()))
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    let put_body = json_body(res).await;
    assert!(put_body.get("smtp_password").is_none(), "PUT must not echo the password");
    assert_eq!(put_body["password_set"], json!(true));

    let res = app
        .make_request_with_token(Some(&token), "GET", "/api/admin/mail", None)
        .await;
    let body = json_body(res).await;
    assert!(body.get("smtp_password").is_none(), "GET must not echo the password");
    assert_eq!(body["password_set"], json!(true));
    assert_eq!(body["smtp_host"], json!("smtp.example.com"));
    assert_eq!(body["resolved"], json!("smtp"));
    assert_eq!(body["source"], json!("stored"));
}

/// `PUT /api/admin/mail` is a merge: partial updates keep unspecified fields,
/// an empty password keeps the stored one, and `provider = "smtp"` with
/// incomplete credentials is refused rather than silently downgraded.
#[tokio::test]
async fn test_mail_config_put_validation_and_merge() {
    let app = TestApp::with_mail_auto_dev().await;
    let token = app.seed_and_login_admin().await;

    // SMTP without credentials must be refused up front.
    let res = app
        .make_request_with_token(Some(&token), "PUT", "/api/admin/mail", Some(json!({"provider": "smtp"})))
        .await;
    assert_eq!(res.status(), StatusCode::BAD_REQUEST, "smtp with no credentials must be refused");

    // A port outside u16 fails JSON deserialization before the handler runs;
    // axum's Json rejection is 422 rather than a handler-level 400.
    let res = app
        .make_request_with_token(Some(&token), "PUT", "/api/admin/mail", Some(json!({"smtp_port": 99999})))
        .await;
    assert_eq!(res.status(), StatusCode::UNPROCESSABLE_ENTITY, "an invalid port must be refused");

    // Full config, then a partial update that leaves the password out.
    let res = app
        .make_request_with_token(Some(&token), "PUT", "/api/admin/mail", Some(smtp_config_body()))
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    let res = app
        .make_request_with_token(
            Some(&token),
            "PUT",
            "/api/admin/mail",
            Some(json!({"smtp_host": "smtp2.example.com", "smtp_password": "", "allow_register": false})),
        )
        .await;
    assert_eq!(res.status(), StatusCode::OK, "a partial update must succeed");

    let res = app
        .make_request_with_token(Some(&token), "GET", "/api/admin/mail", None)
        .await;
    let body = json_body(res).await;
    assert_eq!(body["smtp_host"], json!("smtp2.example.com"), "the host must be updated");
    assert_eq!(body["password_set"], json!(true), "an empty password must keep the stored one");
    assert_eq!(body["allow_register"], json!(false), "the register toggle must persist");
}

/// The test endpoint goes through the same channel as real codes — capture
/// sees the recipient — but its `test:` probe key can never collide with a
/// real verification code, and the shared cooldown throttles repeat probes.
#[tokio::test]
async fn test_mail_test_endpoint_sends_and_throttles() {
    let app = TestApp::new().await;
    let token = app.seed_and_login_admin().await;

    // Admin-only.
    let (_, user_token) = app.provision_user().await;
    let res = app
        .make_request_with_token(Some(&user_token), "POST", "/api/admin/mail/test", Some(json!({"to": "a@example.com"})))
        .await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN, "non-admins may not probe the channel");

    let res = app
        .make_request_with_token(Some(&token), "POST", "/api/admin/mail/test", Some(json!({"to": "friend@example.com"})))
        .await;
    assert_eq!(res.status(), StatusCode::OK, "the first probe should go out");
    let sent = app.mail_sent.lock().expect("capture lock poisoned").clone();
    assert_eq!(sent.len(), 1, "exactly one test message");
    assert_eq!(sent[0].0, "friend@example.com", "the recipient is the test address");
    assert!(!sent[0].1.starts_with("test:"), "the probe key must not leak into the message key");

    let res = app
        .make_request_with_token(Some(&token), "POST", "/api/admin/mail/test", Some(json!({"to": "friend@example.com"})))
        .await;
    assert_eq!(res.status(), StatusCode::TOO_MANY_REQUESTS, "the shared cooldown throttles probes");
}

/// An existing deployment whose admin already changed the bootstrap password
/// gets the mail-setup flag on the next password login — the upgrade path for
/// `is_auto_dev` deployments.
#[tokio::test]
async fn test_admin_login_flags_mail_setup_on_upgrade() {
    let app = TestApp::with_mail_auto_dev().await;
    let token = app.seed_and_login_admin().await;
    let new_password = "replaced-admin-pass";

    let (status, resp) = app
        .login_raw(jcowork_gateway::auth::DEFAULT_ADMIN_USERNAME, new_password)
        .await;
    assert_eq!(status, StatusCode::OK, "the replaced password logs in");
    assert_eq!(resp["must_change_password"], json!(false));
    assert_eq!(resp["must_configure_mail"], json!(true), "the mail setup must be flagged");

    // Once the channel is configured the flag goes away on the next login.
    let res = app
        .make_request_with_token(Some(&token), "PUT", "/api/admin/mail", Some(json!({"provider": "dev"})))
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    let (status, resp) = app
        .login_raw(jcowork_gateway::auth::DEFAULT_ADMIN_USERNAME, new_password)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(resp["must_configure_mail"], json!(false));
}

/// `DELETE /api/admin/mail` drops the stored row and falls back to the
/// environment — on a machine with no `JCWORK_MAIL_*` that is the auto→dev
/// fallback again, so the admin gate re-arms.
#[tokio::test]
async fn test_delete_stored_mail_config_rearms_gate() {
    let app = TestApp::with_mail_auto_dev().await;
    let token = app.seed_and_login_admin().await;

    let res = app
        .make_request_with_token(Some(&token), "PUT", "/api/admin/mail", Some(smtp_config_body()))
        .await;
    assert_eq!(res.status(), StatusCode::OK);

    let res = app
        .make_request_with_token(Some(&token), "DELETE", "/api/admin/mail", None)
        .await;
    assert_eq!(res.status(), StatusCode::OK, "clearing the stored config should succeed");
    let body = json_body(res).await;
    assert_eq!(body["source"], json!("env"), "env applies again after the delete");

    let res = app
        .make_request_with_token(Some(&token), "GET", "/api/providers", None)
        .await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN, "the gate re-arms on the fallback");
    assert_eq!(json_body(res).await["code"], json!("mail_config_required"));
}

// ── Admin voice channel configuration ──

/// The voice config endpoints never echo the DashScope key; a partial update
/// keeps it, and changing the workspace re-derives the Omni endpoint URL.
#[tokio::test]
async fn test_voice_config_put_merge_and_redaction() {
    let app = TestApp::new().await;
    let token = app.seed_and_login_admin().await;

    let res = app
        .make_request_with_token(
            Some(&token),
            "PUT",
            "/api/admin/voice",
            Some(json!({"api_key": "sk-voice-test", "workspace_id": "ws-abc"})),
        )
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    let body = json_body(res).await;
    assert!(body.get("api_key").is_none(), "PUT must not echo the API key");
    assert_eq!(body["api_key_set"], json!(true));
    assert_eq!(body["enabled"], json!(true));
    assert_eq!(body["source"], json!("stored"));
    assert_eq!(
        body["asr_url"],
        json!("wss://ws-abc.cn-beijing.maas.aliyuncs.com/api-ws/v1/realtime?model=qwen3.8-omni-flash-realtime")
    );

    // The call button gate sees the stored config immediately.
    let res = app
        .make_request_with_token(Some(&token), "GET", "/api/voice/config", None)
        .await;
    assert_eq!(json_body(res).await["enabled"], json!(true));

    // Partial update: empty key keeps the stored one; a new workspace must
    // re-derive the workspace-bound ASR URL.
    let res = app
        .make_request_with_token(
            Some(&token),
            "PUT",
            "/api/admin/voice",
            Some(json!({"api_key": "", "workspace_id": "ws-xyz", "tts_voice": "Cherry"})),
        )
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    let body = json_body(res).await;
    assert_eq!(body["api_key_set"], json!(true), "an empty key must keep the stored one");
    assert_eq!(body["tts_voice"], json!("Cherry"));
    assert!(
        body["asr_url"].as_str().unwrap().starts_with("wss://ws-xyz."),
        "the ASR URL must follow the new workspace"
    );

    let res = app
        .make_request_with_token(Some(&token), "GET", "/api/admin/voice", None)
        .await;
    let body = json_body(res).await;
    assert_eq!(body["workspace_id"], json!("ws-xyz"));
    assert_eq!(body["source"], json!("stored"));
}

/// DELETE drops the stored voice config and the environment applies again.
#[tokio::test]
async fn test_voice_config_delete_falls_back_to_env() {
    let app = TestApp::new().await;
    let token = app.seed_and_login_admin().await;

    let res = app
        .make_request_with_token(
            Some(&token),
            "PUT",
            "/api/admin/voice",
            Some(json!({"api_key": "sk-voice-test", "workspace_id": "ws-abc"})),
        )
        .await;
    assert_eq!(res.status(), StatusCode::OK);

    let res = app
        .make_request_with_token(Some(&token), "DELETE", "/api/admin/voice", None)
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(json_body(res).await["source"], json!("env"));

    let res = app
        .make_request_with_token(Some(&token), "GET", "/api/admin/voice", None)
        .await;
    assert_eq!(json_body(res).await["source"], json!("env"));
}

/// Full-duplex realtime fields round-trip through the admin API: the model
/// name drives the workspace-bound endpoint, and the hybrid switch is stored
/// independently from the credentials so it can be toggled without losing them.
#[tokio::test]
async fn test_voice_config_realtime_model_fields() {
    let app = TestApp::new().await;
    let token = app.seed_and_login_admin().await;

    let res = app
        .make_request_with_token(
            Some(&token),
            "PUT",
            "/api/admin/voice",
            Some(json!({
                "api_key": "sk-voice-test",
                "workspace_id": "ws-full",
                "asr_model": "qwen3.8-omni-flash-realtime",
                "realtime_voice": "Serena",
                "hybrid": true,
            })),
        )
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    let body = json_body(res).await;
    assert_eq!(body["asr_model"], json!("qwen3.8-omni-flash-realtime"));
    assert_eq!(body["realtime_voice"], json!("Serena"));
    assert_eq!(body["hybrid"], json!(true));
    assert_eq!(body["hybrid_active"], json!(true));
    assert_eq!(
        body["asr_url"],
        json!("wss://ws-full.cn-beijing.maas.aliyuncs.com/api-ws/v1/realtime?model=qwen3.8-omni-flash-realtime")
    );

    // A local backend keeps the stored hybrid flag but makes it inactive.
    let res = app
        .make_request_with_token(
            Some(&token),
            "PUT",
            "/api/admin/voice",
            Some(json!({"backend": "local"})),
        )
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    let body = json_body(res).await;
    assert_eq!(body["hybrid"], json!(true));
    assert_eq!(body["hybrid_active"], json!(false));

    // Turning hybrid off keeps the credentials and endpoint stored.
    let res = app
        .make_request_with_token(
            Some(&token),
            "PUT",
            "/api/admin/voice",
            Some(json!({"backend": "cloud", "hybrid": false, "realtime_voice": "Tina"})),
        )
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    let body = json_body(res).await;
    assert_eq!(body["hybrid"], json!(false));
    assert_eq!(body["hybrid_active"], json!(false));
    assert_eq!(body["realtime_voice"], json!("Tina"));
    assert_eq!(body["api_key_set"], json!(true));

    // Changing the model re-derives the endpoint when no override is sent.
    let res = app
        .make_request_with_token(
            Some(&token),
            "PUT",
            "/api/admin/voice",
            Some(json!({"asr_model": "qwen3.8-omni-flash-realtime-preview"})),
        )
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    let body = json_body(res).await;
    assert_eq!(
        body["asr_url"],
        json!("wss://ws-full.cn-beijing.maas.aliyuncs.com/api-ws/v1/realtime?model=qwen3.8-omni-flash-realtime-preview")
    );
}

// ── Admin phone assignment ──

/// Assigning a number is the only way back into an account that predates SMS
/// login, so it has to work end to end. The stored password is kept — only
/// the password door's admin-only rule stops it from logging in.
#[tokio::test]
async fn test_admin_assigns_and_removes_a_phone_number() {
    let app = TestApp::new().await;
    let admin_token = app.seed_and_login_admin().await;

    // A legacy account: no number, so nothing it holds can authenticate.
    let hash = jcowork_gateway::auth::hash_password("legacypass1").unwrap();
    let legacy = app
        .user_store
        .create_user("legacy", &hash, false)
        .await
        .unwrap();
    assert!(legacy.phone.is_none());

    let phone = app.next_phone();
    let url = format!("/api/admin/users/{}/phone", legacy.id);

    // Only an admin may assign numbers.
    let (_, other_token) = app.provision_user().await;
    let res = app
        .make_request_with_token(Some(&other_token), "POST", &url, Some(json!({ "phone": phone })))
        .await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);

    let res = app
        .make_request_with_token(
            Some(&admin_token),
            "POST",
            &url,
            Some(json!({ "phone": "12345" })),
        )
        .await;
    assert_eq!(res.status(), StatusCode::BAD_REQUEST, "an invalid number must be rejected");

    let res = app
        .make_request_with_token(Some(&admin_token), "POST", &url, Some(json!({ "phone": phone })))
        .await;
    assert_eq!(res.status(), StatusCode::OK);

    // The number now authenticates that same account, not a new one.
    let (status, body) = app.sms_send_and_login(&phone).await;
    assert_eq!(status, StatusCode::OK, "{:?}", body);
    assert_eq!(body["user_id"], json!(legacy.id));

    // Assigning keeps the stored hash: binding a phone adds SMS login but
    // never destroys the account's own credential.
    let stored = app.user_store.get_user_by_id(&legacy.id).await.unwrap().unwrap();
    assert!(
        jcowork_gateway::auth::verify_password("legacypass1", &stored.password_hash)
            .unwrap_or(false),
        "assigning a phone must keep the account's password hash"
    );
    let (status, _) = app.login_raw("legacy", "legacypass1").await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "non-admin password login stays closed regardless of the stored hash"
    );

    // The admin list masks the number and can search by it.
    let res = app
        .make_request_with_token(
            Some(&admin_token),
            "GET",
            &format!("/api/admin/users?query={}&status=active", phone),
            None,
        )
        .await;
    let body = json_body(res).await;
    let row = body
        .as_array()
        .unwrap()
        .iter()
        .find(|u| u["user_id"] == json!(legacy.id))
        .expect("the assigned number must make the account searchable");
    assert_eq!(row["phone_bound"], json!(true));
    assert_eq!(row["phone_masked"], json!(format!("*******{}", &phone[7..])));
    assert!(row.get("password_hash").is_none());

    // Unbinding frees the number; doing it twice is a conflict.
    let res = app
        .make_request_with_token(Some(&admin_token), "DELETE", &url, None)
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    let res = app
        .make_request_with_token(Some(&admin_token), "DELETE", &url, None)
        .await;
    assert_eq!(res.status(), StatusCode::CONFLICT);

    // The admin cannot unbind itself: the number is the admin's SMS-login
    // channel, and the guard keeps it from being cut off by a stray click
    // (the admin password no longer depends on the phone either way).
    let res = app
        .make_request_with_token(Some(&admin_token), "GET", "/api/admin/users?status=active", None)
        .await;
    let body = json_body(res).await;
    let admin_id = body
        .as_array()
        .unwrap()
        .iter()
        .find(|u| u["username"] == json!("admin"))
        .unwrap()["user_id"]
        .as_str()
        .unwrap()
        .to_string();
    let res = app
        .make_request_with_token(
            Some(&admin_token),
            "DELETE",
            &format!("/api/admin/users/{}/phone", admin_id),
            None,
        )
        .await;
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
}

// ── Email verification login ──

/// The send response tells the client when the code expires and when a resend
/// is allowed — and nothing else. The code itself travels only through the
/// mail channel, so it must not appear anywhere in the HTTP body.
#[tokio::test]
async fn test_email_send_response_never_leaks_the_code() {
    let app = TestApp::new().await;
    let email = app.next_email();

    let (status, body) = app.post_public("/api/auth/email/send", json!({ "email": email })).await;
    assert_eq!(status, StatusCode::OK, "{:?}", body);
    assert_eq!(body["expires_in"], json!(300));
    assert!(body["resend_after"].as_i64().unwrap() > 0);

    let code = app.mail_code(&email);
    let raw = body.to_string();
    assert!(
        !raw.contains(&code),
        "the mailed code must not appear in the send response"
    );

    // Malformed addresses are refused before anything is staged or sent.
    for bad in ["", "no-at-sign", "a@b", "user@@example.com", "user@.example.com"] {
        let (status, body) = app.post_public("/api/auth/email/send", json!({ "email": bad })).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad:?} should be rejected: {:?}", body);
        assert_eq!(body["error"], json!("Invalid email address"));
        assert_eq!(app.mail_sent.lock().unwrap().len(), 1, "nothing more may be sent");
    }
}

/// Register (image captcha, no mailed code) → token works despite having no
/// phone (the gate keys on phone-or-email) → the credentials mail carries the
/// chosen account name and the plaintext password → login by account name and
/// by registration email → duplicate address or duplicate name is a conflict.
#[tokio::test]
async fn test_email_register_login_and_gate_passes_without_phone() {
    let app = TestApp::new().await;
    let email = app.next_email();
    let username = "alice";
    let password = "initial-pass-1";

    // Cheap rejections happen before the captcha is spent, so one captcha can
    // carry both the bad attempt and the good one.
    let (captcha_id, captcha_code) = app.fetch_captcha().await;
    let (status, body) = app
        .post_public(
            "/api/auth/email/register",
            json!({
                "username": "bad name with spaces",
                "email": email,
                "password": password,
                "captcha_id": captcha_id,
                "captcha_code": captcha_code,
            }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{:?}", body);
    assert_eq!(
        body["error"],
        json!("Username cannot contain spaces, @, / or control characters")
    );

    let (status, body) = app
        .post_public(
            "/api/auth/email/register",
            json!({
                "username": username,
                "email": email,
                "password": password,
                "captcha_id": captcha_id,
                "captcha_code": captcha_code,
            }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{:?}", body);
    assert_eq!(body["is_admin"], json!(false));
    assert_eq!(body["email_sent"], json!(true));
    assert_eq!(
        body["must_change_password"],
        json!(false),
        "an email-born account never sees the change-password screen"
    );
    let user_id = body["user_id"].as_str().unwrap().to_string();
    assert_eq!(body["username"], json!(username), "the name is the caller's choice");

    // The credentials mail went to the right address and carries the account
    // name and the password the user chose.
    {
        let messages = app.mail_messages.lock().expect("capture lock poisoned");
        let matches: Vec<&(String, String, String)> =
            messages.iter().filter(|(e, _, _)| e == &email).collect();
        assert_eq!(matches.len(), 1, "exactly one credentials mail: {:?}", messages);
        let (_, subject, mail_body) = matches[0];
        assert_eq!(subject, "Jcowork 注册成功");
        assert!(mail_body.contains(username), "the mail names the account: {mail_body}");
        assert!(mail_body.contains(password), "the mail carries the password: {mail_body}");
    }
    // Registration is captcha-gated, not code-gated: nothing was mailed as a
    // verification code.
    assert!(
        app.mail_sent.lock().expect("capture lock poisoned").is_empty(),
        "registration must not mint an emailed code"
    );

    // The token reaches normal endpoints even though the account has no phone.
    let token = body["token"].as_str().unwrap().to_string();
    let res = app.make_request_with_token(Some(&token), "GET", "/api/skills", None).await;
    assert_eq!(
        res.status(),
        StatusCode::OK,
        "an email-only account must not be stopped by the phone-binding gate"
    );
    let res = app.make_request_with_token(Some(&token), "GET", "/api/profile", None).await;
    let profile = json_body(res).await;
    assert_eq!(profile["email_bound"], json!(true));
    assert_eq!(profile["phone_bound"], json!(false));
    assert_eq!(profile["email_masked"], json!("****@example.com"));

    // Login works with the account name...
    let (status, body) = app
        .post_public(
            "/api/auth/email/login",
            json!({ "username": username, "password": password }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{:?}", body);
    assert_eq!(body["user_id"], json!(user_id));
    assert_eq!(body["must_change_password"], json!(false));

    // ...and the registration email still works for accounts whose mailed
    // credentials only ever named the address. Case-insensitively, because
    // the server normalizes before the email lookup.
    let (status, body) = app
        .post_public(
            "/api/auth/email/login",
            json!({ "username": email.to_uppercase(), "password": password }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{:?}", body);
    assert_eq!(body["user_id"], json!(user_id));

    let (status, body) = app
        .post_public(
            "/api/auth/email/login",
            json!({ "username": username, "password": "wrong-password" }),
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["error"], json!("Invalid username or password"));

    // Unknown names fail exactly like wrong passwords.
    let (status, body) = app
        .post_public(
            "/api/auth/email/login",
            json!({ "username": "nobody-here", "password": password }),
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["error"], json!("Invalid username or password"));

    // Re-registering the address is a conflict — behind a fresh captcha, since
    // every attempt burns one.
    let (status, body) = app.register_email("alice2", &email, "another-pass-2").await;
    assert_eq!(status, StatusCode::CONFLICT, "{:?}", body);
    assert_eq!(body["error"], json!("Email address is already registered"));
    // ...and so is re-registering the account name.
    let (status, body) = app.register_email(username, &app.next_email(), "another-pass-2").await;
    assert_eq!(status, StatusCode::CONFLICT, "{:?}", body);
    assert_eq!(body["error"], json!("Username already exists"));
    // The duplicates never mailed anything.
    let messages = app.mail_messages.lock().expect("capture lock poisoned");
    assert_eq!(
        messages.iter().filter(|(e, _, _)| e == &email).count(),
        1,
        "only the successful registration mailed credentials"
    );
}

/// The registration captcha: missing fields read as a readable 400 (not
/// axum's 422), a wrong answer is refused, every attempt burns the captcha —
/// even a correct code cannot revive a spent one — and a fresh captcha carries
/// the registration through. Registration never touches the mailed-code
/// channel, whose attempt counting belongs to password reset alone.
#[tokio::test]
async fn test_register_captcha_wrong_burns_and_single_use() {
    let app = TestApp::new().await;
    let email = app.next_email();

    // Missing captcha fields: readable 400 rather than the extractor's 422,
    // so a legacy client sees prose it can localize.
    let (status, body) = app
        .post_public(
            "/api/auth/email/register",
            json!({ "username": "capuser", "email": email, "password": "some-pass-123" }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{:?}", body);
    assert_eq!(body["error"], json!("Captcha is required"));

    let (captcha_id, captcha_code) = app.fetch_captcha().await;

    // Wrong answer: refused...
    let (status, body) = app
        .post_public(
            "/api/auth/email/register",
            json!({
                "username": "capuser",
                "email": email,
                "password": "some-pass-123",
                "captcha_id": captcha_id,
                "captcha_code": "NOPE0",
            }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{:?}", body);
    assert_eq!(body["error"], json!("Captcha is incorrect or has expired"));

    // ...and burned: the attempt itself spent it, so even the right code
    // cannot pass a second time.
    let (status, body) = app
        .post_public(
            "/api/auth/email/register",
            json!({
                "username": "capuser",
                "email": email,
                "password": "some-pass-123",
                "captcha_id": captcha_id,
                "captcha_code": captcha_code,
            }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{:?}", body);
    assert_eq!(body["error"], json!("Captcha is incorrect or has expired"));

    // An unknown id fails the same way — nothing is revealed about which ids
    // ever existed.
    let (status, body) = app
        .post_public(
            "/api/auth/email/register",
            json!({
                "username": "capuser",
                "email": email,
                "password": "some-pass-123",
                "captcha_id": "cap-never-issued",
                "captcha_code": "WHATEVER",
            }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{:?}", body);
    assert_eq!(body["error"], json!("Captcha is incorrect or has expired"));

    // A fresh captcha carries the same registration through.
    let (status, body) = app.register_email("capuser", &email, "some-pass-123").await;
    assert_eq!(status, StatusCode::OK, "{:?}", body);

    // All of the above cost no mailed code: that channel is reset-only now.
    assert!(
        app.mail_sent.lock().expect("capture lock poisoned").is_empty(),
        "captcha rejections must not mint emailed codes"
    );
}

/// The credentials mail is real mail, so it is throttled like one: a second
/// registration for the same address inside the 60-second cooldown is a 429.
/// The duplicate check has to pass first, which in practice means the first
/// account was removed in the meantime.
#[tokio::test]
async fn test_register_credentials_mail_shares_the_cooldown() {
    let app = TestApp::new().await;
    let email = app.next_email();

    let (status, body) = app.register_email("throttle-user", &email, "throttle-pass-1").await;
    assert_eq!(status, StatusCode::OK, "{:?}", body);
    let user_id = body["user_id"].as_str().unwrap().to_string();

    // Remove the account so the duplicate check passes again; the regcred
    // cooldown is keyed on the address, not on the account.
    app.user_store.permanently_delete_user(&user_id).await.unwrap();

    let (status, body) = app
        .register_email("throttle-user", &email, "throttle-pass-2")
        .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{:?}", body);
    assert_eq!(body["error"], json!("Please wait before requesting another code"));
    assert!(
        body["retry_after"].as_u64().unwrap_or(0) > 0,
        "the 429 carries a retry hint: {:?}",
        body
    );
    // The refused attempt never reached the mail channel.
    let messages = app.mail_messages.lock().expect("capture lock poisoned");
    assert_eq!(
        messages.iter().filter(|(e, _, _)| e == &email).count(),
        1,
        "only the first registration mailed credentials"
    );
}

/// Forgot password: a mailed code unlocks setting a new one, after which only
/// the new password authenticates.
#[tokio::test]
async fn test_email_reset_password_flow() {
    let app = TestApp::new().await;
    let email = app.next_email();

    // Seeded directly so the address has never been mailed to: the 60-second
    // resend cooldown would otherwise block the test's own send.
    let old_hash = jcowork_gateway::auth::hash_password("old-pass-123").unwrap();
    app.user_store
        .create_email_user("reset-user", &email, &old_hash)
        .await
        .unwrap();

    let (status, body) = app.post_public("/api/auth/email/send", json!({ "email": email })).await;
    assert_eq!(status, StatusCode::OK, "{:?}", body);
    let code = app.mail_code(&email);

    // A too-short new password is refused without spending the code.
    let (status, body) = app
        .post_public(
            "/api/auth/password/reset",
            json!({ "email": email, "code": code, "new_password": "short" }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{:?}", body);

    let (status, body) = app
        .post_public(
            "/api/auth/password/reset",
            json!({ "email": email, "code": code, "new_password": "fresh-pass-45" }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{:?}", body);

    let (status, body) = app
        .post_public(
            "/api/auth/email/login",
            json!({ "username": email, "password": "fresh-pass-45" }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "the new password must authenticate: {:?}", body);

    let (status, body) = app
        .post_public(
            "/api/auth/email/login",
            json!({ "username": email, "password": "old-pass-123" }),
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "the old password must be dead: {:?}", body);
}

/// The send endpoint answers registered and unregistered addresses alike
/// (anti-enumeration); only consuming a code — proof of mailbox control —
/// earns a 404 from reset.
#[tokio::test]
async fn test_email_reset_unknown_address_is_not_found() {
    let app = TestApp::new().await;
    let email = app.next_email();

    let (status, body) = app.post_public("/api/auth/email/send", json!({ "email": email })).await;
    assert_eq!(status, StatusCode::OK, "send must not reveal whether the address holds an account: {:?}", body);
    let code = app.mail_code(&email);

    let (status, body) = app
        .post_public(
            "/api/auth/password/reset",
            json!({ "email": email, "code": code, "new_password": "some-pass-67" }),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{:?}", body);
    assert_eq!(body["error"], json!("Account not found"));
}

/// `JCWORK_MAIL_ALLOW_REGISTER=false` turns the mailbox into a recovery-only
/// channel: codes still go out, but registration is refused outright — before
/// the captcha is even judged.
#[tokio::test]
async fn test_email_registration_can_be_disabled() {
    let app = TestApp::with_email_registration(false).await;
    let email = app.next_email();

    let (status, _) = app.post_public("/api/auth/email/send", json!({ "email": email })).await;
    assert_eq!(status, StatusCode::OK, "reset still needs codes to flow");
    let code = app.mail_code(&email);

    let (status, body) = app
        .post_public(
            "/api/auth/email/register",
            json!({
                "username": "shut-out",
                "email": email,
                "password": "some-pass-89",
                "captcha_id": "cap-anything",
                "captcha_code": "ANYPE",
            }),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{:?}", body);
    assert_eq!(body["error"], json!("Email registration is disabled"));
    // Refused before the mail channel was touched for credentials.
    assert!(
        app.mail_messages.lock().expect("capture lock poisoned").is_empty(),
        "a refused registration mails nothing"
    );

    // The code that did go out still serves the reset flow.
    let (status, body) = app
        .post_public(
            "/api/auth/password/reset",
            json!({ "email": email, "code": code, "new_password": "fresh-pass-89" }),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{:?}", body);
    assert_eq!(body["error"], json!("Account not found"));
}

// ── Aggregated AI feed ──

#[tokio::test]
async fn test_feed_requires_auth() {
    let app = TestApp::new().await;
    let res = app
        .make_request_with_token(None, "GET", "/api/feed", None)
        .await;
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
    let res = app
        .make_request_with_token(None, "GET", "/api/feed/results/whatever", None)
        .await;
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn test_own_feed_public_feed_and_result_visibility() {
    let app = TestApp::new().await;
    let (a_id, a_token) = app.provision_user().await;
    let (_b_id, b_token) = app.provision_user().await;
    let admin_token = app.seed_and_login_admin().await;

    // User A creates a periodic task and stores one execution result.
    let res = app
        .make_request_with_token(
            Some(&a_token),
            "POST",
            "/api/cron-jobs",
            Some(json!({
                "name": "Daily news digest",
                "prompt": "Summarize today's AI news",
                "model": "mock:test-model",
                "frequency": "daily",
                "hour": 9,
                "minute": 0,
                "second": 0,
            })),
        )
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    let body: serde_json::Value =
        serde_json::from_slice(&axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap())
            .unwrap();
    let job_id = body["id"].as_str().unwrap().to_string();

    let res = app
        .make_request_with_token(
            Some(&a_token),
            "POST",
            &format!("/api/cron-jobs/{}/results", job_id),
            Some(json!({
                "output": "# Headline one\n\nLong output body with **markdown**.",
                "status": "success",
            })),
        )
        .await;
    assert_eq!(res.status(), StatusCode::OK);

    // A's own feed lists the result as a task item with an excerpt and job metadata.
    let res = app
        .make_request_with_token(Some(&a_token), "GET", "/api/feed?offset=0&limit=20", None)
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    let feed: serde_json::Value =
        serde_json::from_slice(&axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap())
            .unwrap();
    let items = feed["items"].as_array().unwrap().clone();
    assert_eq!(items.len(), 1, "feed: {:?}", feed);
    assert_eq!(items[0]["type"], json!("task"));
    assert_eq!(items[0]["job_name"], json!("Daily news digest"));
    assert_eq!(items[0]["status"], json!("success"));
    assert!(items[0]["excerpt"].as_str().unwrap().contains("Headline one"));
    assert_eq!(feed["has_more"], json!(false));
    let result_id = items[0]["id"].as_str().unwrap().to_string();

    // The owner can fetch the full output by result id.
    let res = app
        .make_request_with_token(Some(&a_token), "GET", &format!("/api/feed/results/{}", result_id), None)
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    let full: serde_json::Value =
        serde_json::from_slice(&axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap())
            .unwrap();
    assert!(full["output"].as_str().unwrap().contains("**markdown**"));
    assert_eq!(full["job_name"], json!("Daily news digest"));

    // While A is private, another account sees neither the result nor A's feed.
    let res = app
        .make_request_with_token(Some(&b_token), "GET", &format!("/api/feed/results/{}", result_id), None)
        .await;
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
    let res = app
        .make_request_with_token(Some(&b_token), "GET", &format!("/api/public-users/{}/feed", a_id), None)
        .await;
    assert_eq!(res.status(), StatusCode::NOT_FOUND);

    // Admin flips A public: B now reads A's task through the public feed
    // and can fetch the full result by id.
    let res = app
        .make_request_with_token(
            Some(&admin_token),
            "POST",
            &format!("/api/admin/users/{}/public", a_id),
            Some(json!({ "is_public": true })),
        )
        .await;
    assert_eq!(res.status(), StatusCode::OK);

    let res = app
        .make_request_with_token(Some(&b_token), "GET", &format!("/api/public-users/{}/feed?limit=5", a_id), None)
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    let feed: serde_json::Value =
        serde_json::from_slice(&axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap())
            .unwrap();
    let items = feed["items"].as_array().unwrap().clone();
    assert_eq!(items.len(), 1, "public feed: {:?}", feed);
    assert_eq!(items[0]["type"], json!("task"));
    assert_eq!(items[0]["job_name"], json!("Daily news digest"));

    let res = app
        .make_request_with_token(Some(&b_token), "GET", &format!("/api/feed/results/{}", result_id), None)
        .await;
    assert_eq!(res.status(), StatusCode::OK);

    // Unknown result ids are a plain 404.
    let res = app
        .make_request_with_token(Some(&a_token), "GET", "/api/feed/results/no-such-result", None)
        .await;
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
}

// ── AI teaser summaries on feed items ──

/// The fixed string the mock LLM returns for every non-streaming call; a
/// stored summary must equal exactly this.
const MOCK_SUMMARY: &str = "This is a mock response for testing.";

async fn get_feed_json(app: &TestApp, token: &str) -> serde_json::Value {
    let res = app
        .make_request_with_token(Some(token), "GET", "/api/feed?limit=50", None)
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    serde_json::from_slice(&axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap())
        .unwrap()
}

/// Create one cron job owned by `token`'s account and return its id.
async fn create_cron_job(app: &TestApp, token: &str) -> String {
    let res = app
        .make_request_with_token(
            Some(token),
            "POST",
            "/api/cron-jobs",
            Some(json!({
                "name": "Daily news digest",
                "prompt": "Summarize today's AI news",
                "model": "mock:test-model",
                "frequency": "daily",
                "hour": 9,
                "minute": 0,
                "second": 0,
            })),
        )
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    let body: serde_json::Value =
        serde_json::from_slice(&axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap())
            .unwrap();
    body["id"].as_str().unwrap().to_string()
}

async fn store_result(app: &TestApp, token: &str, job_id: &str, output: &str, status: &str) {
    let res = app
        .make_request_with_token(
            Some(token),
            "POST",
            &format!("/api/cron-jobs/{}/results", job_id),
            Some(json!({ "output": output, "status": status })),
        )
        .await;
    assert_eq!(res.status(), StatusCode::OK);
}

#[tokio::test]
async fn test_feed_task_summary_generated_via_write_hook() {
    let app = TestApp::new().await;
    let (_a_id, a_token) = app.provision_user().await;
    let job_id = create_cron_job(&app, &a_token).await;

    // A long successful output earns an AI teaser; generation is a spawned
    // background task, so poll the feed until it lands.
    let long_output = format!("# AI Daily\n\n{}", "A concrete insight paragraph. ".repeat(20));
    store_result(&app, &a_token, &job_id, &long_output, "success").await;

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let mut summary = String::new();
    let mut excerpt = String::new();
    loop {
        let feed = get_feed_json(&app, &a_token).await;
        let items = feed["items"].as_array().unwrap();
        assert_eq!(items.len(), 1, "feed: {:?}", feed);
        assert_eq!(items[0]["type"], json!("task"));
        excerpt = items[0]["excerpt"].as_str().unwrap().to_string();
        if let Some(s) = items[0]["summary"].as_str() {
            if !s.is_empty() {
                summary = s.to_string();
                break;
            }
        }
        assert!(
            std::time::Instant::now() < deadline,
            "summary never generated, feed: {:?}",
            feed
        );
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert_eq!(summary, MOCK_SUMMARY);
    // The raw excerpt stays a truncation of the original output.
    assert!(excerpt.contains("AI Daily"));

    // Guards: a short output never gets a summary — the card keeps showing
    // the raw text, which already tells the story. Failed runs are hidden
    // from the feed entirely (success_only), so the error result below must
    // not add a third card.
    store_result(&app, &a_token, &job_id, "short output", "success").await;
    store_result(
        &app,
        &a_token,
        &job_id,
        &format!("Execution failed: {}", "boom ".repeat(100)),
        "error",
    ).await;
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;

    let feed = get_feed_json(&app, &a_token).await;
    let items = feed["items"].as_array().unwrap();
    assert_eq!(items.len(), 2, "failed runs must stay out of the feed: {:?}", feed);
    for item in items {
        assert_eq!(item["status"], json!("success"), "feed: {:?}", item);
        if item["excerpt"].as_str().unwrap() == "short output" {
            assert_eq!(
                item["summary"],
                json!(""),
                "short output must stay unsummarized: {:?}",
                item
            );
        }
    }
}

#[tokio::test]
async fn test_feed_doc_summary_backfilled_on_read() {
    let app = TestApp::new().await;
    let (a_id, a_token) = app.provision_user().await;

    // Write files straight into A's workspace and index them through the
    // storage layer — no HTTP write hook fires, so the summary can only come
    // from the feed's lazy backfill on first read.
    let ws = format!("{}/{}/workspace", app.data_dir, a_id);
    std::fs::create_dir_all(&ws).unwrap();
    let long_body = format!("# Quarterly report\n\n{}", "Revenue grew in every segment. ".repeat(20));
    std::fs::write(format!("{}/report.md", ws), &long_body).unwrap();
    std::fs::write(format!("{}/tiny.md", ws), "# Tiny\n\nshort note").unwrap();
    let index = jcowork_storage::WorkspaceIndex::cached(&app.data_dir, &a_id)
        .await
        .unwrap();
    index.add_document("report.md", &ws).await.unwrap();
    index.add_document("tiny.md", &ws).await.unwrap();

    // First read kicks off generation; poll until the long document's teaser
    // lands. The tiny document must never get one.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let mut report_summary = String::new();
    loop {
        let feed = get_feed_json(&app, &a_token).await;
        let items = feed["items"].as_array().unwrap();
        assert_eq!(items.len(), 2, "feed: {:?}", feed);
        let mut seen = std::collections::HashMap::new();
        for item in items {
            assert_eq!(item["type"], json!("document"));
            seen.insert(
                item["filename"].as_str().unwrap().to_string(),
                item["summary"].as_str().unwrap().to_string(),
            );
        }
        assert_eq!(
            seen.get("tiny.md").map(String::as_str),
            Some(""),
            "short documents must stay unsummarized"
        );
        if let Some(s) = seen.get("report.md") {
            if !s.is_empty() {
                report_summary = s.clone();
                break;
            }
        }
        assert!(
            std::time::Instant::now() < deadline,
            "doc summary never generated, feed: {:?}",
            feed
        );
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert_eq!(report_summary, MOCK_SUMMARY);

    // The snippet field is untouched: still the raw content head, so the
    // client fallback keeps working for anything not yet summarized.
    let feed = get_feed_json(&app, &a_token).await;
    for item in feed["items"].as_array().unwrap() {
        if item["filename"] == json!("report.md") {
            assert!(item["snippet"].as_str().unwrap().contains("Quarterly report"));
        }
    }
}

#[tokio::test]
async fn test_feed_document_detail_summary_generated_and_cached() {
    let app = TestApp::new().await;
    let (a_id, a_token) = app.provision_user().await;

    let ws = format!("{}/{}/workspace", app.data_dir, a_id);
    std::fs::create_dir_all(&ws).unwrap();
    let body = format!("# Quarterly report\n\n{}", "Revenue grew in every segment. ".repeat(20));
    std::fs::write(format!("{}/report.md", ws), &body).unwrap();
    std::fs::write(format!("{}/empty.md", ws), "   ").unwrap();
    let index = jcowork_storage::WorkspaceIndex::cached(&app.data_dir, &a_id)
        .await
        .unwrap();
    index.add_document("report.md", &ws).await.unwrap();
    index.add_document("empty.md", &ws).await.unwrap();

    // Opening the document asks the model for a core-content summary.
    let res = app
        .make_request_with_token(
            Some(&a_token),
            "GET",
            "/api/feed/documents/summary?path=report.md",
            None,
        )
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    let summary: serde_json::Value =
        serde_json::from_slice(&axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap())
            .unwrap();
    assert_eq!(summary["summary"], json!(MOCK_SUMMARY));

    // The result is stored on the document, so later opens skip the model.
    let stored = index
        .get_detail_summary_source("report.md", false)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.detail_summary, MOCK_SUMMARY);

    // A document without extractable text is rejected, not summarized.
    let res = app
        .make_request_with_token(
            Some(&a_token),
            "GET",
            "/api/feed/documents/summary?path=empty.md",
            None,
        )
        .await;
    assert_eq!(res.status(), StatusCode::UNPROCESSABLE_ENTITY);

    // Unknown paths are a plain 404.
    let res = app
        .make_request_with_token(
            Some(&a_token),
            "GET",
            "/api/feed/documents/summary?path=missing.md",
            None,
        )
        .await;
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn test_feed_indexes_documents_created_outside_the_app() {
    let app = TestApp::new().await;
    let (a_id, a_token) = app.provision_user().await;

    // A document generated straight on disk (a shell script, for example)
    // never passes an indexing endpoint. The first feed read must pick it up
    // so it is not silently missing from AI头条.
    let ws = format!("{}/{}/workspace", app.data_dir, a_id);
    std::fs::create_dir_all(format!("{}/docs", ws)).unwrap();
    std::fs::write(
        format!("{}/docs/fresh.html", ws),
        "<html><body><h1>Fresh report</h1><p>New content</p></body></html>",
    )
    .unwrap();

    let feed = get_feed_json(&app, &a_token).await;
    let docs: Vec<&serde_json::Value> = feed["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["type"] == json!("document"))
        .collect();
    assert!(
        docs.iter().any(|d| d["filename"] == json!("fresh.html")),
        "newly created document should appear in the feed, got: {:?}",
        feed
    );

    // The feed read indexed the file, so its detail content is available.
    let res = app
        .make_request_with_token(
            Some(&a_token),
            "GET",
            "/api/workspace/index/content?path=docs%2Ffresh.html",
            None,
        )
        .await;
    assert_eq!(res.status(), StatusCode::OK);
}

#[tokio::test]
async fn test_public_document_detail_summary_gating() {
    let app = TestApp::new().await;
    let (a_id, a_token) = app.provision_user().await;

    let ws = format!("{}/{}/workspace", app.data_dir, a_id);
    std::fs::create_dir_all(&ws).unwrap();
    let body = format!("# Shared\n\n{}", "Public body text. ".repeat(20));
    std::fs::write(format!("{}/share.md", ws), &body).unwrap();
    let index = jcowork_storage::WorkspaceIndex::cached(&app.data_dir, &a_id)
        .await
        .unwrap();
    index.add_document("share.md", &ws).await.unwrap();

    let summary_url = format!("/api/public-users/{}/documents/summary?path=share.md", a_id);

    // Private account: the anonymous endpoint does not reveal anything.
    let res = app
        .make_request_with_token(None, "GET", &summary_url, None)
        .await;
    assert_eq!(res.status(), StatusCode::NOT_FOUND);

    // Public account, private document: still hidden.
    let admin_token = app.seed_and_login_admin().await;
    let res = app
        .make_request_with_token(
            Some(&admin_token),
            "POST",
            &format!("/api/admin/users/{}/public", a_id),
            Some(json!({ "is_public": true })),
        )
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    let res = app
        .make_request_with_token(None, "GET", &summary_url, None)
        .await;
    assert_eq!(res.status(), StatusCode::NOT_FOUND);

    // Public document: readable without any token, and cached on first read.
    let res = app
        .make_request_with_token(
            Some(&a_token),
            "PUT",
            "/api/workspace/index/public",
            Some(json!({ "path": "share.md", "is_public": true })),
        )
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    let res = app
        .make_request_with_token(None, "GET", &summary_url, None)
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    let body: serde_json::Value =
        serde_json::from_slice(&axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap())
            .unwrap();
    assert_eq!(body["summary"], json!(MOCK_SUMMARY));
    let stored = index
        .get_detail_summary_source("share.md", true)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.detail_summary, MOCK_SUMMARY);
}

#[tokio::test]
async fn test_public_document_content_requires_no_login() {
    let app = TestApp::new().await;
    let (a_id, a_token) = app.provision_user().await;

    let ws = format!("{}/{}/workspace", app.data_dir, a_id);
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::write(format!("{}/share.md", ws), "# Shared\n\npublic body text").unwrap();
    let index = jcowork_storage::WorkspaceIndex::cached(&app.data_dir, &a_id)
        .await
        .unwrap();
    index.add_document("share.md", &ws).await.unwrap();

    // The document's own feed entry carries the public flag (off by default).
    let feed = get_feed_json(&app, &a_token).await;
    let items = feed["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["is_public"], json!(false));

    // Mark it public, then flip the account public (admin) — the state a
    // shareable standalone-doc link assumes.
    let res = app
        .make_request_with_token(
            Some(&a_token),
            "PUT",
            "/api/workspace/index/public",
            Some(json!({ "path": "share.md", "is_public": true })),
        )
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    let admin_token = app.seed_and_login_admin().await;
    let res = app
        .make_request_with_token(
            Some(&admin_token),
            "POST",
            &format!("/api/admin/users/{}/public", a_id),
            Some(json!({ "is_public": true })),
        )
        .await;
    assert_eq!(res.status(), StatusCode::OK);

    // The share link's backend: the content endpoint answers without any
    // Authorization header at all.
    let res = app
        .make_request_with_token(
            None,
            "GET",
            &format!(
                "/api/public-users/{}/documents/content?path=share.md&offset=0&limit=100",
                a_id
            ),
            None,
        )
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    let body: serde_json::Value =
        serde_json::from_slice(&axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap())
            .unwrap();
    assert!(body["content"].as_str().unwrap().contains("public body text"));

    // The feed entry now reports is_public, so the client builds a login-free
    // share URL for it.
    let feed = get_feed_json(&app, &a_token).await;
    assert_eq!(feed["items"][0]["is_public"], json!(true));
}

/// The raw-file download endpoint behind the DocViewer's "Original PDF" mode:
/// public document + public account serves the file without login; a document
/// that is not flagged public stays hidden.
#[tokio::test]
async fn test_public_document_download_serves_raw_file() {
    let app = TestApp::new().await;
    let (a_id, a_token) = app.provision_user().await;

    let ws = format!("{}/{}/workspace", app.data_dir, a_id);
    std::fs::create_dir_all(&ws).unwrap();
    // Real PDF streams contain binary (non-UTF-8) bytes — the download
    // endpoint must serve them byte-for-byte, not decode them as text.
    let pdf_bytes = b"%PDF-1.4\nraw pdf bytes: \xff\xfe\x00\x89PNG-like binary\n%%EOF";
    std::fs::write(format!("{}/doc.pdf", ws), pdf_bytes).unwrap();
    let index = jcowork_storage::WorkspaceIndex::cached(&app.data_dir, &a_id)
        .await
        .unwrap();
    index.add_document("doc.pdf", &ws).await.unwrap();

    // Not public yet: the anonymous download endpoint must refuse.
    let res = app
        .make_request_with_token(
            None,
            "GET",
            &format!("/api/public-users/{}/documents/download?path=doc.pdf", a_id),
            None,
        )
        .await;
    assert_eq!(res.status(), StatusCode::NOT_FOUND);

    // Mark the document public and the account public (admin).
    let res = app
        .make_request_with_token(
            Some(&a_token),
            "PUT",
            "/api/workspace/index/public",
            Some(json!({ "path": "doc.pdf", "is_public": true })),
        )
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    let admin_token = app.seed_and_login_admin().await;
    let res = app
        .make_request_with_token(
            Some(&admin_token),
            "POST",
            &format!("/api/admin/users/{}/public", a_id),
            Some(json!({ "is_public": true })),
        )
        .await;
    assert_eq!(res.status(), StatusCode::OK);

    // Now the original file is served without any Authorization header,
    // with the PDF content type so the viewer renders it inline.
    let res = app
        .make_request_with_token(
            None,
            "GET",
            &format!("/api/public-users/{}/documents/download?path=doc.pdf", a_id),
            None,
        )
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(
        res.headers()
            .get(axum::http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("application/pdf")
    );
    let body = axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap();
    assert_eq!(&body[..], pdf_bytes);
}

/// PUT /api/workspace/index/content overwrites the indexed (parsed) preview
/// text of a document — the storage behind the PDF parsed-content editor.
/// The raw file on disk stays untouched, and unindexed paths are refused.
#[tokio::test]
async fn test_update_indexed_content_overwrites_parsed_preview() {
    let app = TestApp::new().await;
    let (a_id, a_token) = app.provision_user().await;

    let ws = format!("{}/{}/workspace", app.data_dir, a_id);
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::write(format!("{}/note.md", ws), "# Original content\n").unwrap();
    let index = jcowork_storage::WorkspaceIndex::cached(&app.data_dir, &a_id)
        .await
        .unwrap();
    index.add_document("note.md", &ws).await.unwrap();

    // Unindexed path → 404.
    let res = app
        .make_request_with_token(
            Some(&a_token),
            "PUT",
            "/api/workspace/index/content",
            Some(json!({ "path": "missing.md", "content": "nope" })),
        )
        .await;
    assert_eq!(res.status(), StatusCode::NOT_FOUND);

    // Overwrite the indexed content (as the PDF parsed-content editor does).
    let res = app
        .make_request_with_token(
            Some(&a_token),
            "PUT",
            "/api/workspace/index/content",
            Some(json!({ "path": "note.md", "content": "# Edited by the user\n" })),
        )
        .await;
    assert_eq!(res.status(), StatusCode::OK);

    // The content endpoint now serves the edited text.
    let res = app
        .make_request_with_token(
            Some(&a_token),
            "GET",
            "/api/workspace/index/content?path=note.md",
            None,
        )
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    let body = axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap();
    let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body["content"], "# Edited by the user\n");

    // The raw file on disk is untouched.
    let raw = std::fs::read_to_string(format!("{}/note.md", ws)).unwrap();
    assert_eq!(raw, "# Original content\n");
}

/// Read a response body as JSON (null when it is not JSON).
async fn body_of(res: axum::http::Response<Body>) -> serde_json::Value {
    let bytes = axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap();
    serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null)
}

/// Same ancestor walk the RSI service uses for auto-detection, so assertions
/// track the process cwd instead of a hard-coded path.
fn expected_source_root() -> Option<String> {
    let start = std::env::var("JCWORK_PROJECT_ROOT")
        .ok()
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::current_dir().ok())?;
    start
        .ancestors()
        .find(|d| d.join("Cargo.toml").is_file() && d.join("crates").is_dir())
        .map(|d| d.to_string_lossy().to_string())
}

/// /api/rsi backs the nav switch: the flag is per account, the scope is
/// decided by the account role, and report reads are owner-scoped.
#[tokio::test]
async fn test_rsi_toggle_and_reports_are_per_account() {
    let app = TestApp::new().await;
    let (_a_id, a_token) = app.provision_user().await;

    async fn body_json(res: axum::http::Response<Body>) -> serde_json::Value {
        let bytes = axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap();
        serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null)
    }

    // New accounts start opted out and run with the personal scope.
    let res = app.make_request_with_token(Some(&a_token), "GET", "/api/rsi", None).await;
    assert_eq!(res.status(), StatusCode::OK);
    let body = body_json(res).await;
    assert_eq!(body["enabled"], json!(false));
    assert_eq!(body["role"], json!("user"));
    assert_eq!(body["running"], json!(false));
    assert_eq!(body["last_report_at"], json!(null));
    assert!(body["schedule_hour"].as_u64().unwrap() <= 23);
    // No source checkout is exposed to a personal run.
    assert_eq!(body["source_root"], json!(null));

    // Turning the switch on persists...
    let res = app
        .make_request_with_token(Some(&a_token), "PUT", "/api/rsi", Some(json!({ "enabled": true })))
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(body_json(res).await["enabled"], json!(true));

    let res = app.make_request_with_token(Some(&a_token), "GET", "/api/rsi", None).await;
    assert_eq!(body_json(res).await["enabled"], json!(true));

    // ...without leaking into another account's setting.
    let (_b_id, b_token) = app.provision_user().await;
    let res = app.make_request_with_token(Some(&b_token), "GET", "/api/rsi", None).await;
    assert_eq!(body_json(res).await["enabled"], json!(false));

    // History starts empty, and an unknown id is a 404 rather than another
    // account's report.
    let res = app.make_request_with_token(Some(&a_token), "GET", "/api/rsi/reports", None).await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(body_json(res).await.as_array().map(Vec::len), Some(0));

    let res = app
        .make_request_with_token(Some(&b_token), "GET", "/api/rsi/reports/does-not-exist", None)
        .await;
    assert_eq!(res.status(), StatusCode::NOT_FOUND);

    // The admin account runs the deployment-wide analysis instead, and the
    // status reports the checkout it may read as `source/`.
    let admin_token = app.seed_and_login_admin().await;
    let res = app.make_request_with_token(Some(&admin_token), "GET", "/api/rsi", None).await;
    assert_eq!(res.status(), StatusCode::OK);
    let admin_body = body_json(res).await;
    assert_eq!(admin_body["role"], json!("admin"));
    assert_eq!(admin_body["source_root"], json!(expected_source_root()));

    // Unauthenticated callers are refused by the auth middleware.
    let res = app.make_request_with_token(None, "GET", "/api/rsi", None).await;
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn test_rsi_source_directory_is_admin_configurable() {
    let app = TestApp::new().await;
    let (_uid, user_token) = app.provision_user().await;
    let admin_token = app.seed_and_login_admin().await;

    // Personal accounts can neither read nor change the deployment setting.
    let res = app.make_request_with_token(Some(&user_token), "GET", "/api/rsi/source", None).await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
    let res = app
        .make_request_with_token(Some(&user_token), "PUT", "/api/rsi/source", Some(json!({ "path": "/tmp" })))
        .await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);

    // A missing directory is refused...
    let res = app
        .make_request_with_token(
            Some(&admin_token),
            "PUT",
            "/api/rsi/source",
            Some(json!({ "path": "/definitely/not/a/checkout" })),
        )
        .await;
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);

    // ...and so is a directory that is not a repository root.
    let checkout = tempfile::tempdir().unwrap();
    let raw = checkout.path().to_string_lossy().to_string();
    let res = app
        .make_request_with_token(Some(&admin_token), "PUT", "/api/rsi/source", Some(json!({ "path": raw })))
        .await;
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);

    // A real checkout is stored (canonicalized) and reported by the status.
    std::fs::write(checkout.path().join("Cargo.toml"), "[workspace]\n").unwrap();
    let canonical = checkout.path().canonicalize().unwrap().to_string_lossy().to_string();
    let res = app
        .make_request_with_token(Some(&admin_token), "PUT", "/api/rsi/source", Some(json!({ "path": raw })))
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    let body = body_of(res).await;
    assert_eq!(body["source_root"], json!(canonical));
    assert_eq!(body["source_configured"], json!(canonical));

    let res = app.make_request_with_token(Some(&admin_token), "GET", "/api/rsi", None).await;
    let status = body_of(res).await;
    assert_eq!(status["source_root"], json!(canonical));
    assert_eq!(status["source_configured"], json!(canonical));

    // An empty path clears the override and auto-detection applies again.
    let res = app
        .make_request_with_token(Some(&admin_token), "PUT", "/api/rsi/source", Some(json!({ "path": "" })))
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    let body = body_of(res).await;
    assert_eq!(body["source_configured"], json!(null));
    assert_eq!(body["source_root"], json!(expected_source_root()));
}

// ── Voice confirmed barge-in (A2) ──────────────────────────────────────

/// Voice tests snapshot JCWORK_VOICE_* env into AppState at TestApp::new and
/// some flip JCWORK_VOICE_BARGEIN mid-test; the whole test must be exclusive
/// or parallel calls pick up each other's mock sidecars / barge-in mode.
static VOICE_ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Read the next JSON event from a voice WS, skipping binary frames.
async fn voice_recv<S>(ws: &mut S) -> serde_json::Value
where
    S: futures::Stream<Item = Result<tokio_tungstenite::tungstenite::Message, tokio_tungstenite::tungstenite::Error>>
        + Unpin,
{
    use futures::StreamExt;
    loop {
        let msg = tokio::time::timeout(std::time::Duration::from_secs(20), ws.next())
            .await
            .expect("voice event timeout")
            .expect("voice ws closed")
            .expect("voice ws error");
        if let tokio_tungstenite::tungstenite::Message::Text(t) = msg {
            return serde_json::from_str(&t).expect("voice event must be JSON");
        }
    }
}

/// Assert that within `ms` only `allowed` event types arrive — used to prove
/// playback is NOT cut during the protected windows.
async fn voice_expect_only<S>(ws: &mut S, ms: u64, allowed: &[&str])
where
    S: futures::Stream<Item = Result<tokio_tungstenite::tungstenite::Message, tokio_tungstenite::tungstenite::Error>>
        + Unpin,
{
    use futures::StreamExt;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(ms);
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        if left.is_zero() {
            return;
        }
        match tokio::time::timeout(left, ws.next()).await {
            Err(_) => return,
            Ok(Some(Ok(tokio_tungstenite::tungstenite::Message::Text(t)))) => {
                let v: serde_json::Value = serde_json::from_str(&t).unwrap();
                let ty = v["type"].as_str().unwrap_or("");
                assert!(
                    allowed.contains(&ty),
                    "unexpected voice event in protected window: {v}"
                );
            }
            Ok(Some(Ok(_))) => {}
            Ok(_) => panic!("voice ws closed during protected window"),
        }
    }
}

/// Drive /api/voice against mock local ASR/TTS sidecars and verify the
/// confirmed-barge-in contract: a raw VAD edge or a gate-rejected final must
/// NOT cut playback; only a gate-accepted final interrupts. The instant-mode
/// fallback is exercised in the SAME test because the process environment is
/// global and parallel tests would race on it.
#[tokio::test]
async fn test_voice_confirmed_barge_in() {
    use futures::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;
    let _voice_env_guard = VOICE_ENV_LOCK.lock().await;

    // Mock ASR: emits test-commanded events, drops mic frames. Accepts
    // sequential connections (one per call).
    let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::unbounded_channel::<serde_json::Value>();
    let asr_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let asr_addr = asr_listener.local_addr().unwrap();
    let asr_task = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = asr_listener.accept().await else { break };
            let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await else { continue };
            if ws
                .send(Message::Text(json!({"type": "ready"}).to_string().into()))
                .await
                .is_err()
            {
                continue;
            }
            loop {
                tokio::select! {
                    cmd = cmd_rx.recv() => match cmd {
                        Some(ev) => {
                            if ws.send(Message::Text(ev.to_string().into())).await.is_err() { break; }
                        }
                        None => return,
                    },
                    msg = ws.next() => match msg {
                        Some(Ok(_)) => {}
                        _ => break,
                    },
                }
            }
        }
    });

    // Mock TTS: streams 60 binary frames ~40ms apart per text chunk, giving
    // the test a real "playing" window to interrupt (or not).
    let tts_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let tts_addr = tts_listener.local_addr().unwrap();
    let tts_task = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = tts_listener.accept().await else { break };
            let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await else { continue };
            while let Some(Ok(msg)) = ws.next().await {
                if let Message::Text(t) = msg {
                    let v: serde_json::Value = serde_json::from_str(&t).unwrap_or(json!({}));
                    match v["type"].as_str().unwrap_or("") {
                        "text" => {
                            for i in 0..60u8 {
                                if ws.send(Message::Binary(vec![i; 1920].into())).await.is_err() {
                                    break;
                                }
                                tokio::time::sleep(std::time::Duration::from_millis(40)).await;
                            }
                        }
                        "finish" => {
                            let _ = ws
                                .send(Message::Text(json!({"type": "done"}).to_string().into()))
                                .await;
                        }
                        _ => {}
                    }
                }
            }
        }
    });

    // Point the local backend at the mocks. The config is snapshotted into
    // AppState by TestApp::new(), so the env is cleared right after.
    // SAFETY: single test, sequential env access; values restored immediately
    // after the snapshot so parallel tests see at most a brief local backend.
    unsafe {
        std::env::set_var("JCWORK_VOICE_BACKEND", "local");
        std::env::set_var("JCWORK_VOICE_LOCAL_ASR_URL", format!("ws://{asr_addr}/asr"));
        std::env::set_var("JCWORK_VOICE_LOCAL_TTS_URL", format!("ws://{tts_addr}/tts"));
    }
    let app = TestApp::new().await;
    // SAFETY: same rationale as above — restoring the process environment.
    unsafe {
        std::env::remove_var("JCWORK_VOICE_BACKEND");
        std::env::remove_var("JCWORK_VOICE_LOCAL_ASR_URL");
        std::env::remove_var("JCWORK_VOICE_LOCAL_TTS_URL");
    }
    let token = app.bootstrap_admin().await;
    // The bootstrap token is gated behind a forced password change.
    let new_pass = app.change_admin_password(&token).await;
    let (status, resp) = app
        .login_raw(jcowork_gateway::auth::DEFAULT_ADMIN_USERNAME, &new_pass)
        .await;
    assert_eq!(status, StatusCode::OK);
    let token = resp["token"].as_str().unwrap().to_string();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = app.router.clone();
    let serve_task = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });

    let start_msg = Message::Text(
        json!({"type": "start", "history": [], "model": "mock:test-model"}).to_string().into(),
    );

    // ── Confirmed mode (default) ──
    let (mut ws, _) = tokio_tungstenite::connect_async(format!(
        "ws://{addr}/api/voice?token={token}&conv=voicebarge1"
    ))
    .await
    .unwrap();
    ws.send(start_msg.clone()).await.unwrap();
    assert_eq!(voice_recv(&mut ws).await["type"], json!("voice_ready"));

    // Accepted utterance → agent turn → spoken rewrite → TTS playing.
    cmd_tx
        .send(json!({"type": "final", "text": "你好，请介绍一下你自己"}))
        .unwrap();
    loop {
        let ev = voice_recv(&mut ws).await;
        if ev["type"] == json!("tts_audio") {
            break;
        }
    }

    // Raw VAD edge while playing: must NOT cut playback.
    cmd_tx.send(json!({"type": "speech_started"})).unwrap();
    voice_expect_only(&mut ws, 250, &["tts_audio", "asr_partial"]).await;

    // Gate-rejected final (filler) while playing: still no cut.
    cmd_tx.send(json!({"type": "final", "text": "嗯。"})).unwrap();
    loop {
        let ev = voice_recv(&mut ws).await;
        if ev["type"] == json!("asr_ignored") {
            break;
        }
        assert_eq!(ev["type"], json!("tts_audio"), "unexpected event: {ev}");
    }
    voice_expect_only(&mut ws, 250, &["tts_audio"]).await;

    // Gate-accepted final: NOW the interruption lands. TTS frames already
    // in flight may still arrive before the cancel — tolerate those, but
    // nothing else (and never asr_ignored).
    cmd_tx
        .send(json!({"type": "final", "text": "换个话题，今天天气怎么样"}))
        .unwrap();
    loop {
        let ev = voice_recv(&mut ws).await;
        if ev["type"] == json!("tts_cancel") {
            break;
        }
        assert_eq!(ev["type"], json!("tts_audio"), "accepted final must cut TTS: {ev}");
    }
    let ev = voice_recv(&mut ws).await;
    assert_eq!(ev["type"], json!("user_speaking"));
    let ev = voice_recv(&mut ws).await;
    assert_eq!(ev["type"], json!("asr_final"));
    let _ = ws.close(None).await;

    // ── Instant mode (legacy fallback) ──
    // SAFETY: sequential env access within this single test; restored below.
    unsafe { std::env::set_var("JCWORK_VOICE_BARGEIN", "instant") };
    let (mut ws2, _) = tokio_tungstenite::connect_async(format!(
        "ws://{addr}/api/voice?token={token}&conv=voicebarge2"
    ))
    .await
    .unwrap();
    ws2.send(start_msg).await.unwrap();
    assert_eq!(voice_recv(&mut ws2).await["type"], json!("voice_ready"));
    cmd_tx.send(json!({"type": "speech_started"})).unwrap();
    let ev = voice_recv(&mut ws2).await;
    assert_eq!(ev["type"], json!("tts_cancel"), "instant mode cuts on VAD edge");
    let ev = voice_recv(&mut ws2).await;
    assert_eq!(ev["type"], json!("user_speaking"));
    let _ = ws2.close(None).await;
    // SAFETY: restoring the process environment (see above).
    unsafe { std::env::remove_var("JCWORK_VOICE_BARGEIN") };

    asr_task.abort();
    tts_task.abort();
    serve_task.abort();
}

// ── Generative-UI interaction on the voice channel (路线二 in call) ─────

/// value/context events never start a turn or cut playback; an action runs
/// the turn ON the voice channel (ui_turn + spoken reply), idempotent by
/// requestId, and rejects malformed payloads.
#[tokio::test]
async fn test_voice_ui_event_channel() {
    use futures::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;
    let _voice_env_guard = VOICE_ENV_LOCK.lock().await;

    let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::unbounded_channel::<serde_json::Value>();
    let asr_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let asr_addr = asr_listener.local_addr().unwrap();
    let asr_task = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = asr_listener.accept().await else { break };
            let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await else { continue };
            if ws
                .send(Message::Text(json!({"type": "ready"}).to_string().into()))
                .await
                .is_err()
            {
                continue;
            }
            loop {
                tokio::select! {
                    cmd = cmd_rx.recv() => match cmd {
                        Some(ev) => {
                            if ws.send(Message::Text(ev.to_string().into())).await.is_err() { break; }
                        }
                        None => return,
                    },
                    msg = ws.next() => match msg {
                        Some(Ok(_)) => {}
                        _ => break,
                    },
                }
            }
        }
    });

    // Mock TTS records every synthesized sentence so the test can assert
    // what the caller actually hears; two quick frames per chunk.
    let spoken_log = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let log_for_tts = spoken_log.clone();
    let tts_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let tts_addr = tts_listener.local_addr().unwrap();
    let tts_task = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = tts_listener.accept().await else { break };
            let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await else { continue };
            while let Some(Ok(msg)) = ws.next().await {
                if let Message::Text(t) = msg {
                    let v: serde_json::Value = serde_json::from_str(&t).unwrap_or(json!({}));
                    match v["type"].as_str().unwrap_or("") {
                        "text" => {
                            log_for_tts
                                .lock()
                                .unwrap()
                                .push(v["text"].as_str().unwrap_or("").to_string());
                            for i in 0..2u8 {
                                if ws.send(Message::Binary(vec![i; 1920].into())).await.is_err() {
                                    break;
                                }
                            }
                        }
                        "finish" => {
                            let _ = ws
                                .send(Message::Text(json!({"type": "done"}).to_string().into()))
                                .await;
                        }
                        _ => {}
                    }
                }
            }
        }
    });

    // SAFETY: single test, sequential env access; restored right after the
    // AppState snapshot so parallel tests see at most a brief local backend.
    unsafe {
        std::env::set_var("JCWORK_VOICE_BACKEND", "local");
        std::env::set_var("JCWORK_VOICE_LOCAL_ASR_URL", format!("ws://{asr_addr}/asr"));
        std::env::set_var("JCWORK_VOICE_LOCAL_TTS_URL", format!("ws://{tts_addr}/tts"));
    }
    let app = TestApp::new().await;
    unsafe {
        std::env::remove_var("JCWORK_VOICE_BACKEND");
        std::env::remove_var("JCWORK_VOICE_LOCAL_ASR_URL");
        std::env::remove_var("JCWORK_VOICE_LOCAL_TTS_URL");
    }
    let token = app.bootstrap_admin().await;
    let new_pass = app.change_admin_password(&token).await;
    let (status, resp) = app
        .login_raw(jcowork_gateway::auth::DEFAULT_ADMIN_USERNAME, &new_pass)
        .await;
    assert_eq!(status, StatusCode::OK);
    let token = resp["token"].as_str().unwrap().to_string();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = app.router.clone();
    let serve_task = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });

    let (mut ws, _) = tokio_tungstenite::connect_async(format!(
        "ws://{addr}/api/voice?token={token}&conv=voiceui1"
    ))
    .await
    .unwrap();
    ws.send(Message::Text(
        json!({"type": "start", "history": [], "model": "mock:test-model"}).to_string().into(),
    ))
    .await
    .unwrap();
    assert_eq!(voice_recv(&mut ws).await["type"], json!("voice_ready"));

    // value: context-only, acknowledged, and NO turn / playback cut.
    ws.send(Message::Text(
        json!({"type": "ui_event", "event": {
            "kind": "value", "uiId": "ui-1", "title": "空调", "bind": "temp", "value": 26
        }})
        .to_string()
        .into(),
    ))
    .await
    .unwrap();
    let ack = voice_recv(&mut ws).await;
    assert_eq!(ack["type"], json!("ui_event_ack"));
    assert_eq!(ack["ok"], json!(true));
    voice_expect_only(&mut ws, 250, &[]).await;

    // action: runs the turn on the voice channel; the caller hears the
    // spoken rewrite of the mock reply (never interface JSON).
    let content = "[界面动作] 应用设置\n界面: 空调 (id=ui-1)\n动作: apply";
    ws.send(Message::Text(
        json!({"type": "ui_event", "event": {
            "kind": "action", "uiId": "ui-1", "title": "空调",
            "actionId": "apply", "requestId": "r1", "content": content
        }})
        .to_string()
        .into(),
    ))
    .await
    .unwrap();
    let mut seen_ui_turn = false;
    let mut seen_done = false;
    loop {
        let ev = voice_recv(&mut ws).await;
        match ev["type"].as_str().unwrap_or("") {
            "ui_event_ack" => assert_eq!(ev["ok"], json!(true)),
            "ui_turn" => {
                assert_eq!(ev["text"], json!(content));
                seen_ui_turn = true;
            }
            "done" => seen_done = true,
            "tts_audio" => break,
            "error" => panic!("voice ui action error: {ev}"),
            _ => {}
        }
    }
    assert!(seen_ui_turn && seen_done);
    // Drain the remaining playback frames of the first turn so the next
    // read is the value ack, not leftover audio.
    loop {
        match tokio::time::timeout(std::time::Duration::from_millis(300), ws.next()).await {
            Ok(Some(Ok(Message::Text(t)))) => {
                let v: serde_json::Value = serde_json::from_str(&t).unwrap();
                assert_eq!(v["type"], json!("tts_audio"));
            }
            Ok(Some(Ok(_))) => {}
            _ => break,
        }
    }
    assert_eq!(
        spoken_log.lock().unwrap().clone(),
        vec!["Mock response for testing.".to_string()]
    );

    // value while audio plays: acknowledged, playback NOT cut.
    ws.send(Message::Text(
        json!({"type": "ui_event", "event": {
            "kind": "value", "uiId": "ui-1", "title": "空调", "bind": "temp", "value": 24
        }})
        .to_string()
        .into(),
    ))
    .await
    .unwrap();
    assert_eq!(voice_recv(&mut ws).await["ok"], json!(true));
    voice_expect_only(&mut ws, 250, &["tts_audio"]).await;

    // duplicate requestId: acknowledged, no second turn.
    ws.send(Message::Text(
        json!({"type": "ui_event", "event": {
            "kind": "action", "uiId": "ui-1", "title": "空调",
            "actionId": "apply", "requestId": "r1", "content": content
        }})
        .to_string()
        .into(),
    ))
    .await
    .unwrap();
    assert_eq!(voice_recv(&mut ws).await["ok"], json!(true));
    voice_expect_only(&mut ws, 300, &["tts_audio"]).await;
    assert_eq!(spoken_log.lock().unwrap().len(), 1);

    // malformed action: rejected without a turn.
    ws.send(Message::Text(
        json!({"type": "ui_event", "event": {
            "kind": "action", "uiId": "ui-1", "actionId": "apply", "content": "x"
        }})
        .to_string()
        .into(),
    ))
    .await
    .unwrap();
    let ack = voice_recv(&mut ws).await;
    assert_eq!(ack["ok"], json!(false));
    voice_expect_only(&mut ws, 200, &[]).await;

    // Unresolvable per-event model: rejected WITHOUT cutting playback or
    // emitting an orphan ui_turn bubble (resolve-before-cut ordering).
    ws.send(Message::Text(
        json!({"type": "ui_event", "model": "ghost:no-such-provider", "event": {
            "kind": "action", "uiId": "ui-1", "title": "空调",
            "actionId": "apply", "requestId": "r-badmodel", "content": content
        }})
        .to_string()
        .into(),
    ))
    .await
    .unwrap();
    let ack = voice_recv(&mut ws).await;
    assert_eq!(ack["ok"], json!(false));
    voice_expect_only(&mut ws, 250, &[]).await;

    // Valid per-event model override: turn runs and its rewrite uses the
    // same overridden model (turn_model carried into spoken_plan).
    ws.send(Message::Text(
        json!({"type": "ui_event", "model": "mock:test-model", "event": {
            "kind": "action", "uiId": "ui-1", "title": "空调",
            "actionId": "apply", "requestId": "r-override", "content": content
        }})
        .to_string()
        .into(),
    ))
    .await
    .unwrap();
    assert_eq!(voice_recv(&mut ws).await["ok"], json!(true));
    let (mut seen_turn2, mut seen_done2) = (false, false);
    loop {
        let ev = voice_recv(&mut ws).await;
        match ev["type"].as_str().unwrap_or("") {
            "ui_turn" => seen_turn2 = true,
            "done" => seen_done2 = true,
            "tts_audio" => break,
            "error" => panic!("voice ui override error: {ev}"),
            _ => {}
        }
    }
    assert!(seen_turn2 && seen_done2);
    assert_eq!(spoken_log.lock().unwrap().len(), 2);

    let _ = ws.close(None).await;
    asr_task.abort();
    tts_task.abort();
    serve_task.abort();
}

// ── Voiceprint enrollment + gate (A4) ──────────────────────────────

/// Minimal HTTP mock of the sidecar's POST /embed: answers every request
/// with the fixed "owner" embedding [1, 0, 0], one request per connection.
/// The returned flag flips it to 503 (model not loaded) — deterministic,
/// unlike closing the port, which parallel tests could immediately reuse.
async fn spawn_embed_mock() -> (
    std::net::SocketAddr,
    tokio::task::JoinHandle<()>,
    Arc<std::sync::atomic::AtomicBool>,
) {
    let down = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let down_task = down.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else { break };
            let down_conn = down_task.clone();
            tokio::spawn(async move {
                use tokio::io::{AsyncReadExt, AsyncWriteExt};
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                loop {
                    let Ok(n) = stream.read(&mut tmp).await else { return };
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        let headers = String::from_utf8_lossy(&buf[..pos]).to_lowercase();
                        let len = headers
                            .lines()
                            .find_map(|l| l.strip_prefix("content-length:"))
                            .and_then(|v| v.trim().parse::<usize>().ok())
                            .unwrap_or(0);
                        if buf.len() >= pos + 4 + len {
                            break;
                        }
                    }
                }
                let (status, body): (&str, &[u8]) =
                    if down_conn.load(std::sync::atomic::Ordering::SeqCst) {
                        ("503 Service Unavailable", br#"{"error":"voiceprint model not loaded"}"#)
                    } else {
                        ("200 OK", br#"{"embedding":[1.0,0.0,0.0]}"#)
                    };
                let resp = format!(
                    "HTTP/1.1 {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    status,
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes()).await;
                let _ = stream.write_all(body).await;
            });
        }
    });
    (addr, task, down)
}

/// Enrollment API (normal user) + the cosine gate on voice finals: a
/// stranger embedding is ignored, a missing embedding fails open, the
/// owner embedding passes. Uses the same mock-ASR pattern as the A2 test.
#[tokio::test]
async fn test_voiceprint_enrollment_and_gate() {
    use base64::Engine;
    use futures::SinkExt;
    use tokio_tungstenite::tungstenite::Message;
    let _voice_env_guard = VOICE_ENV_LOCK.lock().await;

    fn spk_b64(emb: &[f32]) -> String {
        let bytes: Vec<u8> = emb.iter().flat_map(|x| x.to_le_bytes()).collect();
        base64::engine::general_purpose::STANDARD.encode(bytes)
    }

    let (embed_addr, embed_task, embed_down) = spawn_embed_mock().await;

    // Mock ASR emitting test-commanded events (same shape as the A2 test).
    let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::unbounded_channel::<serde_json::Value>();
    let asr_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let asr_addr = asr_listener.local_addr().unwrap();
    let asr_task = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = asr_listener.accept().await else { break };
            let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await else { continue };
            if ws
                .send(Message::Text(json!({"type": "ready"}).to_string().into()))
                .await
                .is_err()
            {
                continue;
            }
            loop {
                tokio::select! {
                    cmd = cmd_rx.recv() => match cmd {
                        Some(ev) => {
                            if ws.send(Message::Text(ev.to_string().into())).await.is_err() { break; }
                        }
                        None => return,
                    },
                    msg = futures::StreamExt::next(&mut ws) => match msg {
                        Some(Ok(_)) => {}
                        _ => break,
                    },
                }
            }
        }
    });

    // A dead TTS address: accepted finals spawn agent turns whose spoken
    // rewrite finds no TTS — fine, the assertions stop at asr_final.
    let dead_tts = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dead_tts_addr = dead_tts.local_addr().unwrap();
    drop(dead_tts);

    // SAFETY: single test, sequential env access; restored right after the
    // TestApp snapshot so parallel tests see at most a brief local backend.
    unsafe {
        std::env::set_var("JCWORK_VOICE_BACKEND", "local");
        std::env::set_var("JCWORK_VOICE_LOCAL_ASR_URL", format!("ws://{asr_addr}/asr"));
        std::env::set_var("JCWORK_VOICE_LOCAL_TTS_URL", format!("ws://{dead_tts_addr}/tts"));
    }
    let app = TestApp::new().await;
    // SAFETY: restoring the process environment (see above).
    unsafe {
        std::env::remove_var("JCWORK_VOICE_BACKEND");
        std::env::remove_var("JCWORK_VOICE_LOCAL_ASR_URL");
        std::env::remove_var("JCWORK_VOICE_LOCAL_TTS_URL");
    }
    // A NORMAL user (not admin) owns the enrollment endpoints; the admin
    // only repoints the sidecar URL at the mocks via the existing API.
    let admin_token = app.seed_and_login_admin().await;
    let (uid, token) = app.provision_user().await;

    // Phase 1: local_asr_url points at the HTTP embed mock (the /embed URL
    // is derived from it).
    let res = app
        .make_request_with_token(
            Some(&admin_token),
            "PUT",
            "/api/admin/voice",
            Some(json!({"local_asr_url": format!("ws://{embed_addr}/asr")})),
        )
        .await;
    assert_eq!(res.status(), StatusCode::OK);

    // Unauthenticated access is refused; a fresh account is not enrolled.
    let res = app.make_request_with_token(None, "GET", "/api/voice/voiceprint", None).await;
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
    let res = app.make_request_with_token(Some(&token), "GET", "/api/voice/voiceprint", None).await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(body_of(res).await["enrolled"], json!(false));

    // Bad requests: empty list, invalid base64, too-short sample.
    let res = app
        .make_request_with_token(Some(&token), "POST", "/api/voice/voiceprint", Some(json!({"samples": []})))
        .await;
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    let res = app
        .make_request_with_token(Some(&token), "POST", "/api/voice/voiceprint", Some(json!({"samples": ["!!!"]})))
        .await;
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    let short = base64::engine::general_purpose::STANDARD.encode(vec![0u8; 1000]);
    let res = app
        .make_request_with_token(Some(&token), "POST", "/api/voice/voiceprint", Some(json!({"samples": [short]})))
        .await;
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);

    // Three valid samples → averaged enrollment persisted per user.
    let sample = base64::engine::general_purpose::STANDARD.encode(vec![0u8; 9600]);
    let res = app
        .make_request_with_token(
            Some(&token),
            "POST",
            "/api/voice/voiceprint",
            Some(json!({"samples": [sample, sample, sample]})),
        )
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    let body = body_of(res).await;
    assert_eq!(body["enrolled"], json!(true));
    assert_eq!(body["samples"], json!(3));
    let stored: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(format!("{}/{}/voiceprint.json", app.data_dir, uid)).unwrap(),
    )
    .unwrap();
    assert_eq!(stored["embedding"], json!([1.0, 0.0, 0.0]));
    let res = app.make_request_with_token(Some(&token), "GET", "/api/voice/voiceprint", None).await;
    let body = body_of(res).await;
    assert_eq!(body["enrolled"], json!(true));
    assert!(body["created_at"].as_str().is_some());

    // ── The gate on a live voice call ──
    // Phase 2: point the ASR URL back at the WS mock for the call itself.
    let res = app
        .make_request_with_token(
            Some(&admin_token),
            "PUT",
            "/api/admin/voice",
            Some(json!({"local_asr_url": format!("ws://{asr_addr}/asr")})),
        )
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = app.router.clone();
    let serve_task = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    let (mut ws, _) = tokio_tungstenite::connect_async(format!(
        "ws://{addr}/api/voice?token={token}&conv=voiceprint1"
    ))
    .await
    .unwrap();
    ws.send(Message::Text(
        json!({"type": "start", "history": [], "model": "mock:test-model"}).to_string().into(),
    ))
    .await
    .unwrap();
    assert_eq!(voice_recv(&mut ws).await["type"], json!("voice_ready"));

    // Stranger embedding (cos 0 < 0.5) → asr_ignored, no interruption.
    cmd_tx
        .send(json!({"type": "final", "text": "今天天气怎么样", "spk": spk_b64(&[0.0, 1.0, 0.0])}))
        .unwrap();
    let ev = voice_recv(&mut ws).await;
    assert_eq!(ev["type"], json!("asr_ignored"), "stranger must be gated: {ev}");
    voice_expect_only(&mut ws, 200, &[]).await;

    // Missing embedding (cloud path / short segment) → fail-open, accepted.
    cmd_tx
        .send(json!({"type": "final", "text": "你好，请介绍一下你自己"}))
        .unwrap();
    assert_eq!(voice_recv(&mut ws).await["type"], json!("tts_cancel"));
    assert_eq!(voice_recv(&mut ws).await["type"], json!("user_speaking"));
    assert_eq!(voice_recv(&mut ws).await["type"], json!("asr_final"));

    // Owner embedding (cos 1 ≥ 0.5) → accepted. The previous mock turn may
    // still be streaming, so collect events until asr_final and require the
    // confirmed-barge-in pair along the way.
    cmd_tx
        .send(json!({"type": "final", "text": "换个话题，今天天气怎么样", "spk": spk_b64(&[1.0, 0.0, 0.0])}))
        .unwrap();
    let mut seen: Vec<String> = Vec::new();
    loop {
        let ev = voice_recv(&mut ws).await;
        let ty = ev["type"].as_str().unwrap_or("").to_string();
        assert_ne!(ty, "asr_ignored", "owner final rejected: {ev}");
        seen.push(ty.clone());
        if ty == "asr_final" {
            break;
        }
    }
    assert!(seen.iter().any(|t| t == "tts_cancel"));
    assert!(seen.iter().any(|t| t == "user_speaking"));
    let _ = ws.close(None).await;

    // DELETE removes the enrollment; the gate goes back to fail-open.
    let res = app.make_request_with_token(Some(&token), "DELETE", "/api/voice/voiceprint", None).await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(body_of(res).await["enrolled"], json!(false));
    let res = app.make_request_with_token(Some(&token), "GET", "/api/voice/voiceprint", None).await;
    assert_eq!(body_of(res).await["enrolled"], json!(false));
    // Deleting again is idempotent.
    let res = app.make_request_with_token(Some(&token), "DELETE", "/api/voice/voiceprint", None).await;
    assert_eq!(res.status(), StatusCode::OK);

    // Sidecar without the voiceprint model → 503 and no enrollment written.
    embed_down.store(true, std::sync::atomic::Ordering::SeqCst);
    let res = app
        .make_request_with_token(
            Some(&admin_token),
            "PUT",
            "/api/admin/voice",
            Some(json!({"local_asr_url": format!("ws://{embed_addr}/asr")})),
        )
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    let res = app
        .make_request_with_token(
            Some(&token),
            "POST",
            "/api/voice/voiceprint",
            Some(json!({"samples": [sample]})),
        )
        .await;
    let status = res.status();
    let err_body = body_of(res).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "body: {err_body}");
    let res = app.make_request_with_token(Some(&token), "GET", "/api/voice/voiceprint", None).await;
    assert_eq!(body_of(res).await["enrolled"], json!(false));

    asr_task.abort();
    serve_task.abort();
    embed_task.abort();
}

// ── Hybrid full-duplex voice (Qwen Omni foreground + daemon background) ──

/// Read voice WS events into `log` until `done(&log)` holds or `timeout`
/// elapses. Binary frames are skipped (the voice channel is JSON-only).
async fn voice_pump<S>(
    ws: &mut S,
    log: &mut Vec<serde_json::Value>,
    timeout: std::time::Duration,
    mut done: impl FnMut(&[serde_json::Value]) -> bool,
) where
    S: futures::Stream<Item = Result<tokio_tungstenite::tungstenite::Message, tokio_tungstenite::tungstenite::Error>>
        + Unpin,
{
    use futures::StreamExt;
    let deadline = tokio::time::Instant::now() + timeout;
    while !done(log) {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(
            !left.is_zero(),
            "timed out waiting for voice event; collected: {log:#?}"
        );
        let msg = tokio::time::timeout(left, ws.next())
            .await
            .expect("voice pump timeout")
            .expect("voice ws closed")
            .expect("voice ws error");
        if let tokio_tungstenite::tungstenite::Message::Text(t) = msg {
            log.push(serde_json::from_str(&t).expect("voice event must be JSON"));
        }
    }
}

/// Poll a shared observation (recorded mock frames / spoken texts) until the
/// predicate holds, panicking with `what` on timeout.
async fn wait_until(what: &str, timeout: std::time::Duration, mut pred: impl FnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if pred() {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}

/// Drive `/api/voice` in hybrid mode against a mock Omni realtime upstream:
/// foreground text/audio streaming, barge-in isolation (cancels only the
/// foreground response), a `task_submit` function call creating a daemon
/// background task, FIFO result announcement through the fallback local TTS,
/// and task events on both the voice WS and a concurrent text chat WS
/// (`/api/ws`).
#[tokio::test]
async fn test_voice_hybrid_full_duplex_with_background_task() {
    use base64::Engine as _;
    use futures::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;
    let _voice_env_guard = VOICE_ENV_LOCK.lock().await;

    // Mock local TTS (announcement fallback): records every spoken sentence,
    // answers with two PCM frames per chunk and `done` on finish.
    let spoken_log = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let spoken_for_tts = spoken_log.clone();
    let tts_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let tts_addr = tts_listener.local_addr().unwrap();
    let tts_task = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = tts_listener.accept().await else { break };
            let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await else { continue };
            while let Some(Ok(msg)) = ws.next().await {
                if let Message::Text(t) = msg {
                    let v: serde_json::Value = serde_json::from_str(&t).unwrap_or(json!({}));
                    match v["type"].as_str().unwrap_or("") {
                        "text" => {
                            spoken_for_tts
                                .lock()
                                .unwrap()
                                .push(v["text"].as_str().unwrap_or("").to_string());
                            for i in 0..2u8 {
                                if ws.send(Message::Binary(vec![i; 1920].into())).await.is_err() {
                                    break;
                                }
                            }
                        }
                        "finish" => {
                            let _ = ws
                                .send(Message::Text(json!({"type": "done"}).to_string().into()))
                                .await;
                        }
                        _ => {}
                    }
                }
            }
        }
    });

    // Mock Omni realtime upstream: records every client frame, answers
    // `session.update` with `session.updated`, and forwards test-scripted
    // server events.
    let rt_frames = std::sync::Arc::new(std::sync::Mutex::new(Vec::<serde_json::Value>::new()));
    let rt_frames_for_server = rt_frames.clone();
    let (rt_cmd_tx, mut rt_cmd_rx) = tokio::sync::mpsc::unbounded_channel::<serde_json::Value>();
    let rt_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let rt_addr = rt_listener.local_addr().unwrap();
    let rt_task = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = rt_listener.accept().await else { break };
            let Ok(ws) = tokio_tungstenite::accept_async(stream).await else { continue };
            let (mut sink, mut source) = ws.split();
            'conn: loop {
                tokio::select! {
                    cmd = rt_cmd_rx.recv() => match cmd {
                        Some(ev) => {
                            if sink.send(Message::Text(ev.to_string().into())).await.is_err() {
                                break 'conn;
                            }
                        }
                        None => return,
                    },
                    msg = source.next() => match msg {
                        Some(Ok(Message::Text(t))) => {
                            let v: serde_json::Value = serde_json::from_str(&t).unwrap_or(json!({}));
                            let ty = v["type"].as_str().unwrap_or("").to_string();
                            rt_frames_for_server.lock().unwrap().push(v);
                            if ty == "session.update"
                                && sink
                                    .send(Message::Text(
                                        json!({"type": "session.updated"}).to_string().into(),
                                    ))
                                    .await
                                    .is_err()
                            {
                                break 'conn;
                            }
                        }
                        Some(Ok(_)) => {}
                        _ => break 'conn,
                    },
                }
            }
        }
    });

    // Hybrid needs cloud credentials + workspace id; the mock realtime
    // endpoint is reached through JCWORK_VOICE_ASR_URL. Cloud TTS points at a
    // dead port so announcements fall back to the local mock sidecar.
    // SAFETY: exclusive via VOICE_ENV_LOCK; env restored right after the
    // AppState snapshot taken by TestApp::new().
    unsafe {
        std::env::set_var("DASHSCOPE_API_KEY", "sk-voice-test");
        std::env::set_var("JCWORK_VOICE_WORKSPACE_ID", "ws-voice-test");
        std::env::set_var("JCWORK_VOICE_ASR_URL", format!("ws://{rt_addr}/realtime"));
        std::env::set_var("JCWORK_VOICE_TTS_URL", "ws://127.0.0.1:1/inference");
        std::env::set_var("JCWORK_VOICE_LOCAL_ASR_URL", "ws://127.0.0.1:1/asr");
        std::env::set_var("JCWORK_VOICE_LOCAL_TTS_URL", format!("ws://{tts_addr}/tts"));
        std::env::remove_var("JCWORK_VOICE_BACKEND");
        std::env::remove_var("JCWORK_VOICE_HYBRID");
        std::env::remove_var("JCWORK_VOICE_REALTIME_VOICE");
    }
    let app = TestApp::new().await;
    // SAFETY: same rationale as above — restoring the process environment.
    unsafe {
        std::env::remove_var("DASHSCOPE_API_KEY");
        std::env::remove_var("JCWORK_VOICE_WORKSPACE_ID");
        std::env::remove_var("JCWORK_VOICE_ASR_URL");
        std::env::remove_var("JCWORK_VOICE_TTS_URL");
        std::env::remove_var("JCWORK_VOICE_LOCAL_ASR_URL");
        std::env::remove_var("JCWORK_VOICE_LOCAL_TTS_URL");
    }
    let token = app.bootstrap_admin().await;
    let new_pass = app.change_admin_password(&token).await;
    let (status, resp) = app
        .login_raw(jcowork_gateway::auth::DEFAULT_ADMIN_USERNAME, &new_pass)
        .await;
    assert_eq!(status, StatusCode::OK);
    let token = resp["token"].as_str().unwrap().to_string();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = app.router.clone();
    let serve_task = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });

    // Concurrent text chat WS on the same conversation: must receive
    // background task notifications/results and serve task_list/task_cancel.
    let (text_ws, _) = tokio_tungstenite::connect_async(format!(
        "ws://{addr}/api/ws?token={token}&conv=voicehybrid1"
    ))
    .await
    .unwrap();
    let (mut text_sink, mut text_source) = text_ws.split();
    let text_events = std::sync::Arc::new(std::sync::Mutex::new(Vec::<serde_json::Value>::new()));
    let text_events_for_task = text_events.clone();
    let text_task = tokio::spawn(async move {
        while let Some(Ok(msg)) = text_source.next().await {
            if let Message::Text(t) = msg {
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(&t) {
                    text_events_for_task.lock().unwrap().push(v);
                }
            }
        }
    });
    // Synchronize: once task_list is answered the daemon subscription (made
    // at handler start) is guaranteed to be live before a task is submitted.
    text_sink
        .send(Message::Text(json!({"type": "task_list"}).to_string().into()))
        .await
        .unwrap();
    wait_until("initial task_list", std::time::Duration::from_secs(5), || {
        text_events
            .lock()
            .unwrap()
            .iter()
            .any(|e| e["type"].as_str() == Some("task_list"))
    })
    .await;

    // ── Phase 1: hybrid session handshake ──
    let (mut ws, _) = tokio_tungstenite::connect_async(format!(
        "ws://{addr}/api/voice?token={token}&conv=voicehybrid1"
    ))
    .await
    .unwrap();
    ws.send(Message::Text(
        json!({"type": "start", "history": [], "model": "mock:test-model"})
            .to_string()
            .into(),
    ))
    .await
    .unwrap();
    let mut events: Vec<serde_json::Value> = Vec::new();
    voice_pump(&mut ws, &mut events, std::time::Duration::from_secs(15), |log| {
        log.iter().any(|e| e["type"].as_str() == Some("voice_ready"))
    })
    .await;
    let ready = events
        .iter()
        .find(|e| e["type"].as_str() == Some("voice_ready"))
        .unwrap();
    assert_eq!(ready["mode"].as_str(), Some("hybrid"), "hybrid voice_ready: {ready}");

    // Host mic audio reaches the realtime upstream.
    ws.send(Message::Binary(vec![0u8; 640].into())).await.unwrap();
    wait_until("input_audio_buffer.append", std::time::Duration::from_secs(5), || {
        rt_frames
            .lock()
            .unwrap()
            .iter()
            .any(|f| f["type"].as_str() == Some("input_audio_buffer.append"))
    })
    .await;

    // Screen-share frames from the call panel (camera button) reach the
    // realtime upstream's image buffer verbatim.
    ws.send(Message::Text(
        json!({"type": "screen_share", "active": true}).to_string().into(),
    ))
    .await
    .unwrap();
    let frame_b64 = base64::engine::general_purpose::STANDARD.encode(b"fake-jpeg-frame");
    ws.send(Message::Text(
        json!({"type": "screen_frame", "data": frame_b64}).to_string().into(),
    ))
    .await
    .unwrap();
    wait_until("input_image_buffer.append", std::time::Duration::from_secs(5), || {
        rt_frames.lock().unwrap().iter().any(|f| {
            f["type"].as_str() == Some("input_image_buffer.append")
                && f["image"].as_str() == Some(frame_b64.as_str())
        })
    })
    .await;

    // Foreground session config: minimal tool surface + full-duplex policy.
    {
        let frames = rt_frames.lock().unwrap();
        let update = frames
            .iter()
            .find(|f| f["type"].as_str() == Some("session.update"))
            .expect("session.update must be sent to the realtime upstream");
        let session = &update["session"];
        assert!(session.get("voice").is_none());
        assert_eq!(session["audio"]["output"]["voice"].as_str(), Some("Tina"));
        assert_eq!(session["turn_detection"]["type"].as_str(), Some("server_vad"));
        assert_eq!(session["modalities"], json!(["text", "audio"]));
        let instructions = session["instructions"].as_str().unwrap_or("");
        assert!(
            instructions.contains("全双工语音前台策略") && instructions.contains("task_submit"),
            "foreground policy missing from instructions"
        );
        let names: Vec<&str> = session["tools"]
            .as_array()
            .expect("tools array")
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect();
        for needed in ["task_cancel", "task_status", "task_submit"] {
            assert!(names.contains(&needed), "missing foreground tool {needed}: {names:?}");
        }
        assert!(
            !names.contains(&"shell") && !names.contains(&"file_write"),
            "heavy tools must not be exposed to the omni foreground: {names:?}"
        );
    }

    // ── Phase 2: foreground reply streaming + barge-in isolation ──
    let reply_pcm = vec![1u8, 2, 3, 4];
    rt_cmd_tx
        .send(json!({"type": "response.created", "response": {"id": "resp_1"}}))
        .unwrap();
    rt_cmd_tx
        .send(json!({"type": "response.audio_transcript.delta", "delta": "好的，"}))
        .unwrap();
    rt_cmd_tx
        .send(json!({
            "type": "response.audio.delta",
            "delta": base64::engine::general_purpose::STANDARD.encode(&reply_pcm),
        }))
        .unwrap();
    let mark = events.len();
    voice_pump(&mut ws, &mut events, std::time::Duration::from_secs(10), |log| {
        log[mark..].iter().any(|e| e["type"].as_str() == Some("text_delta"))
            && log[mark..].iter().any(|e| e["type"].as_str() == Some("tts_audio"))
    })
    .await;
    let slice = &events[mark..];
    let text_delta = slice
        .iter()
        .find(|e| e["type"].as_str() == Some("text_delta"))
        .unwrap();
    assert_eq!(text_delta["content"].as_str(), Some("好的，"));
    let audio_ev = slice
        .iter()
        .find(|e| e["type"].as_str() == Some("tts_audio"))
        .unwrap();
    let pcm = base64::engine::general_purpose::STANDARD
        .decode(audio_ev["data"].as_str().expect("tts_audio.data"))
        .unwrap();
    assert_eq!(pcm, reply_pcm);

    // Server VAD barge-in while the foreground response is active: cancels
    // only the foreground response (response.cancel upstream + tts_cancel /
    // user_speaking to the host).
    rt_cmd_tx
        .send(json!({"type": "input_audio_buffer.speech_started"}))
        .unwrap();
    let mark = events.len();
    voice_pump(&mut ws, &mut events, std::time::Duration::from_secs(10), |log| {
        log[mark..].iter().any(|e| e["type"].as_str() == Some("user_speaking"))
    })
    .await;
    let types: Vec<&str> = events[mark..]
        .iter()
        .filter_map(|e| e["type"].as_str())
        .collect();
    let cancel_idx = types
        .iter()
        .position(|t| *t == "tts_cancel")
        .unwrap_or_else(|| panic!("barge-in must send tts_cancel: {types:?}"));
    let speaking_idx = types
        .iter()
        .position(|t| *t == "user_speaking")
        .unwrap();
    assert!(
        cancel_idx < speaking_idx,
        "tts_cancel must precede user_speaking: {types:?}"
    );
    wait_until("upstream response.cancel", std::time::Duration::from_secs(5), || {
        rt_frames
            .lock()
            .unwrap()
            .iter()
            .any(|f| f["type"].as_str() == Some("response.cancel"))
    })
    .await;

    rt_cmd_tx
        .send(json!({"type": "input_audio_buffer.speech_stopped"}))
        .unwrap();
    let transcript = "帮我深度调研量子计算最新进展";
    rt_cmd_tx
        .send(json!({
            "type": "conversation.item.input_audio_transcription.completed",
            "transcript": transcript,
        }))
        .unwrap();
    let mark = events.len();
    voice_pump(&mut ws, &mut events, std::time::Duration::from_secs(10), |log| {
        log[mark..].iter().any(|e| e["type"].as_str() == Some("asr_final"))
    })
    .await;
    let asr_final = events[mark..]
        .iter()
        .find(|e| e["type"].as_str() == Some("asr_final"))
        .unwrap();
    assert_eq!(asr_final["text"].as_str(), Some(transcript));

    // Close out the cancelled foreground response: the turn ends with `done`.
    rt_cmd_tx
        .send(json!({"type": "response.done", "response": {"id": "resp_1", "output": []}}))
        .unwrap();
    let mark = events.len();
    voice_pump(&mut ws, &mut events, std::time::Duration::from_secs(10), |log| {
        log[mark..].iter().any(|e| e["type"].as_str() == Some("done"))
    })
    .await;

    // ── Phase 3: task_submit function call → daemon background task ──
    let objective = "调研量子计算最新进展";
    let tool_args = json!({"objective": objective, "kind": "research"}).to_string();
    let phase3_mark = events.len();
    rt_cmd_tx
        .send(json!({"type": "response.created", "response": {"id": "resp_2"}}))
        .unwrap();
    rt_cmd_tx
        .send(json!({
            "type": "response.output_item.added",
            "item": {
                "type": "function_call", "id": "item_1", "call_id": "call_1",
                "name": "task_submit", "arguments": "",
            },
        }))
        .unwrap();
    rt_cmd_tx
        .send(json!({
            "type": "response.function_call_arguments.delta",
            "item_id": "item_1", "call_id": "call_1", "delta": tool_args,
        }))
        .unwrap();
    rt_cmd_tx
        .send(json!({
            "type": "response.function_call_arguments.done",
            "item_id": "item_1", "call_id": "call_1", "arguments": tool_args,
        }))
        .unwrap();
    rt_cmd_tx
        .send(json!({
            "type": "response.done",
            "response": {
                "id": "resp_2",
                "output": [{
                    "type": "function_call", "id": "item_1", "call_id": "call_1",
                    "name": "task_submit", "arguments": tool_args,
                }],
            },
        }))
        .unwrap();
    voice_pump(&mut ws, &mut events, std::time::Duration::from_secs(15), |log| {
        log[phase3_mark..]
            .iter()
            .any(|e| e["type"].as_str() == Some("tool_call_start"))
            && log[phase3_mark..]
                .iter()
                .any(|e| e["type"].as_str() == Some("tool_call_end"))
    })
    .await;
    let start_ev = events[phase3_mark..]
        .iter()
        .find(|e| e["type"].as_str() == Some("tool_call_start"))
        .unwrap();
    assert_eq!(start_ev["name"].as_str(), Some("task_submit"));
    assert_eq!(start_ev["call_id"].as_str(), Some("call_1"));
    let end_ev = events[phase3_mark..]
        .iter()
        .find(|e| e["type"].as_str() == Some("tool_call_end"))
        .unwrap();
    assert_eq!(end_ev["name"].as_str(), Some("task_submit"));
    let submit_result: serde_json::Value = serde_json::from_str(
        end_ev["result"].as_str().expect("tool_call_end.result"),
    )
    .expect("task_submit result must be JSON");
    assert_eq!(submit_result["ok"].as_bool(), Some(true), "task_submit failed: {submit_result}");
    assert_eq!(submit_result["status"].as_str(), Some("queued"));
    assert_eq!(submit_result["kind"].as_str(), Some("research"));
    let task_id = submit_result["task_id"].as_str().expect("task_id").to_string();
    assert!(task_id.starts_with("bg_"), "unexpected task id: {task_id}");

    // The daemon routed the tool output back to the realtime session and
    // asked for the follow-up response.
    wait_until(
        "function_call_output + response.create upstream",
        std::time::Duration::from_secs(5),
        || {
            let frames = rt_frames.lock().unwrap();
            let has_output = frames.iter().any(|f| {
                f["type"].as_str() == Some("conversation.item.create")
                    && f["item"]["type"].as_str() == Some("function_call_output")
                    && f["item"]["call_id"].as_str() == Some("call_1")
            });
            let has_create = frames
                .iter()
                .any(|f| f["type"].as_str() == Some("response.create"));
            has_output && has_create
        },
    )
    .await;
    {
        let frames = rt_frames.lock().unwrap();
        let out = frames
            .iter()
            .find(|f| {
                f["type"].as_str() == Some("conversation.item.create")
                    && f["item"]["type"].as_str() == Some("function_call_output")
            })
            .unwrap();
        let payload: serde_json::Value =
            serde_json::from_str(out["item"]["output"].as_str().expect("output string")).unwrap();
        assert_eq!(payload["ok"].as_bool(), Some(true));
        assert_eq!(payload["task_id"].as_str(), Some(task_id.as_str()));
    }

    // Background task events arrive on the voice WS (task_update + task_result
    // with the spoken announcement and the LLM-facing notice).
    voice_pump(&mut ws, &mut events, std::time::Duration::from_secs(15), |log| {
        log[phase3_mark..].iter().any(|e| {
            e["type"].as_str() == Some("task_result")
                && e["id"].as_str() == Some(task_id.as_str())
        })
    })
    .await;
    let slice = &events[phase3_mark..];
    assert!(
        slice.iter().any(|e| {
            e["type"].as_str() == Some("task_update")
                && e["id"].as_str() == Some(task_id.as_str())
                && e["status"].as_str() == Some("succeeded")
        }),
        "voice WS must observe task_update(succeeded): {slice:#?}"
    );
    let result_ev = slice
        .iter()
        .find(|e| {
            e["type"].as_str() == Some("task_result")
                && e["id"].as_str() == Some(task_id.as_str())
        })
        .unwrap();
    assert_eq!(
        result_ev["status"].as_str(),
        Some("succeeded"),
        "task failed: {result_ev}"
    );
    let announcement = result_ev["announcement"].as_str().unwrap_or("");
    assert!(
        announcement.contains("已完成") && announcement.contains(objective),
        "unexpected announcement: {announcement}"
    );
    let notice = result_ev["notice"].as_str().unwrap_or("");
    assert!(
        notice.contains("[后台任务结果]") && notice.contains("状态：已完成"),
        "unexpected notice: {notice}"
    );
    let result_text = result_ev["result"].as_str().unwrap_or("");
    assert!(
        result_text.to_ascii_lowercase().contains("mock response"),
        "unexpected task result: {result_text}"
    );

    // The finished task is announced during an idle gap through the local TTS
    // fallback, and its audio is forwarded to the host.
    voice_pump(&mut ws, &mut events, std::time::Duration::from_secs(15), |log| {
        log[phase3_mark..]
            .iter()
            .any(|e| e["type"].as_str() == Some("tts_audio"))
    })
    .await;
    wait_until(
        "announcement spoken via local TTS fallback",
        std::time::Duration::from_secs(10),
        || {
            spoken_log
                .lock()
                .unwrap()
                .iter()
                .any(|s| s.contains(objective) && s.contains("已完成"))
        },
    )
    .await;

    // ── Text chat WS on the same conversation ──
    wait_until("text WS task_result", std::time::Duration::from_secs(5), || {
        text_events.lock().unwrap().iter().any(|e| {
            e["type"].as_str() == Some("task_result")
                && e["id"].as_str() == Some(task_id.as_str())
                && e["status"].as_str() == Some("succeeded")
        })
    })
    .await;
    {
        let log = text_events.lock().unwrap();
        assert!(
            log.iter().any(|e| {
                e["type"].as_str() == Some("task_update")
                    && e["id"].as_str() == Some(task_id.as_str())
            }),
            "text WS must receive task_update"
        );
        let result_ev = log
            .iter()
            .find(|e| {
                e["type"].as_str() == Some("task_result")
                    && e["id"].as_str() == Some(task_id.as_str())
            })
            .unwrap();
        assert_eq!(result_ev["status"].as_str(), Some("succeeded"));
        assert!(result_ev["announcement"]
            .as_str()
            .unwrap_or("")
            .contains("已完成"));
        assert!(result_ev["notice"]
            .as_str()
            .unwrap_or("")
            .contains("[后台任务结果]"));
    }

    // task_list rehydrates finished tasks; cancelling a terminal task is an
    // idempotent success; unknown ids are rejected.
    text_sink
        .send(Message::Text(json!({"type": "task_list"}).to_string().into()))
        .await
        .unwrap();
    wait_until(
        "text WS task_list containing the task",
        std::time::Duration::from_secs(5),
        || {
            text_events.lock().unwrap().iter().any(|e| {
                e["type"].as_str() == Some("task_list")
                    && e["tasks"]
                        .as_array()
                        .map(|a| {
                            a.iter()
                                .any(|t| t["id"].as_str() == Some(task_id.as_str()))
                        })
                        .unwrap_or(false)
            })
        },
    )
    .await;
    text_sink
        .send(Message::Text(
            json!({"type": "task_cancel", "task_id": task_id})
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
    wait_until(
        "task_cancel_ack for terminal task",
        std::time::Duration::from_secs(5),
        || {
            text_events.lock().unwrap().iter().any(|e| {
                e["type"].as_str() == Some("task_cancel_ack")
                    && e["task_id"].as_str() == Some(task_id.as_str())
                    && e["ok"].as_bool() == Some(true)
            })
        },
    )
    .await;
    {
        let log = text_events.lock().unwrap();
        let ack = log
            .iter()
            .find(|e| {
                e["type"].as_str() == Some("task_cancel_ack")
                    && e["task_id"].as_str() == Some(task_id.as_str())
            })
            .unwrap();
        assert_eq!(
            ack["status"].as_str(),
            Some("succeeded"),
            "terminal task must keep its status: {ack}"
        );
        assert_eq!(ack["task"]["id"].as_str(), Some(task_id.as_str()));
    }
    text_sink
        .send(Message::Text(
            json!({"type": "task_cancel", "task_id": "bg_missing"})
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
    wait_until(
        "task_cancel_ack error for unknown task",
        std::time::Duration::from_secs(5),
        || {
            text_events.lock().unwrap().iter().any(|e| {
                e["type"].as_str() == Some("task_cancel_ack")
                    && e["task_id"].as_str() == Some("bg_missing")
                    && e["ok"].as_bool() == Some(false)
            })
        },
    )
    .await;

    let _ = ws.close(None).await;
    let _ = text_sink.close().await;
    rt_task.abort();
    tts_task.abort();
    text_task.abort();
    serve_task.abort();
}

#[tokio::test]
async fn test_remember_device() {
    use tower::ServiceExt;
    let mut app = TestApp::new().await;
    app.sms_login().await;
    let res = app.make_request("POST", "/api/auth/device", None).await;
    assert_eq!(res.status(), StatusCode::OK);
    let cookie = res.headers()["set-cookie"].to_str().unwrap().split(';').next().unwrap().to_owned();
    let id = json_body(res).await["token"].as_str().unwrap().to_owned();
    let request = |method: &str, path: &str, value: &str| {
        let req = Request::builder().method(method).uri(path)
            .header("authorization", format!("Bearer {id}")).header("cookie", value)
            .body(Body::empty()).unwrap();
        app.router.clone().oneshot(req)
    };
    assert_eq!(request("GET","/api/profile","").await.unwrap().status(), StatusCode::UNAUTHORIZED);
    assert_eq!(request("GET","/api/profile",&cookie).await.unwrap().status(), StatusCode::OK);
    assert_eq!(request("DELETE","/api/auth/device",&cookie).await.unwrap().status(), StatusCode::NO_CONTENT);
    assert_eq!(request("GET","/api/profile",&cookie).await.unwrap().status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn test_project_lifecycle() {
    let mut app = TestApp::new().await;
    app.sms_login().await;
    let url = "/api/projects";
    let p = json_body(app.make_request("POST", url, Some(json!({
        "action":"create", "data":{"name":"Release"}
    }))).await).await;
    let cmd = json!({"id":p["id"],"rev":1,"action":"task",
        "data":{"title":"QA","status":"doing","priority":"P1","progress":25}});
    let saved = json_body(app.make_request("POST", url, Some(cmd.clone())).await).await;
    assert_eq!(saved["tasks"][0]["progress"],25);
    assert_eq!(app.make_request("POST",url,Some(cmd)).await.status(),StatusCode::CONFLICT);
    let path = format!("{url}/{}",p["id"].as_str().unwrap());
    let (_, other) = app.provision_user().await;
    assert!(!app.make_request_with_token(Some(&other),"GET",&path,None).await.status().is_success());
    let mut task = saved["tasks"][0].clone();
    task["status"] = json!("closed");
    let closed = json_body(app.make_request("POST",url,Some(json!({
        "id":p["id"],"rev":2,"action":"task","data":task
    }))).await).await;
    assert_eq!(closed["tasks"][0]["progress"],100);
    assert_eq!(closed["history"].as_array().unwrap().len(),3);
    let reload = json_body(app.make_request("GET",&path,None).await).await;
    assert_eq!(closed,reload);
}
#[tokio::test]
async fn project_documents_are_scoped_and_require_confirmation() {
    let mut app = TestApp::new().await;
    let (user, token) = app.provision_user().await;
    app.token = Some(token);
    let root = std::path::Path::new(&app.data_dir)
        .join(&user)
        .join("workspace");
    for base in ["A", "B"] {
        let dir = root.join("知识库").join(base);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("test.md"), format!("hello {base}")).unwrap();
    }
    let url = "/api/projects";
    let p = json_body(
        app.make_request(
            "POST",
            url,
            Some(json!({"action":"create","data":{"name":"Scope"}})),
        )
        .await,
    )
    .await;
    let id = p["id"].as_str().unwrap();
    let cmd = json!({"id":id,"rev":1,"action":"base","data":{"name":"A"}});
    assert!(app
        .make_request("POST", url, Some(cmd))
        .await
        .status()
        .is_success());
    let reg = app.state.project_tools(id.into(), "c1".into());
    assert_eq!(reg.tool_names(), vec!["project_documents"]);
    let tool = reg.get("project_documents").unwrap();
    let ctx = jcowork_tools::base::ToolContext {
        user_id: user,
        workspace_root: String::new(),
        source_root: None,
        mentioned_public_users: vec![],
        model: None,
    };
    let result = tool
        .execute(r#"{"action":"search","query":"hello"}"#, &ctx)
        .await
        .unwrap();
    assert!(
        result.contains("hello A") && !result.contains("hello B"),
        "{result}"
    );
    #[cfg(unix)]
    std::os::unix::fs::symlink(root.join("知识库/B"), root.join("知识库/A/link")).unwrap();
    for path in [
        "知识库/B/test.md",
        "知识库/A/../B/test.md",
        "知识库/A/link/test.md",
    ] {
        assert!(tool
            .execute(&json!({"action":"read","path":path}).to_string(), &ctx)
            .await
            .is_err());
    }
    let path = "知识库/A/new.md";
    let drafts = format!("{url}/{id}/drafts");
    for (action, content) in [
        ("create", "one"),
        ("replace", "two"),
        ("save", "three"),
        ("delete", ""),
    ] {
        let args = json!({"action":action,"path":path,"old":"one","content":content});
        tool.execute(&args.to_string(), &ctx).await.unwrap();
        if action == "create" {
            assert!(!root.join(path).exists())
        }
        let data = json_body(
            app.make_request("GET", &format!("{drafts}?conv=c1"), None)
                .await,
        )
        .await;
        let key = data["items"][0]["id"].as_str().unwrap();
        for conv in ["other", "c1"] {
            let res = app
                .make_request(
                    "POST",
                    &drafts,
                    Some(json!({"id":key,"conv":conv,"approve":true})),
                )
                .await;
            assert_eq!(res.status().is_success(), conv == "c1");
        }
        if action == "delete" {
            assert!(!root.join(path).exists())
        } else {
            assert_eq!(std::fs::read_to_string(root.join(path)).unwrap(), content)
        }
    }
    let cmd = json!({"id":id,"rev":2,"action":"unlinkBase","data":{"name":"A"}});
    assert!(app
        .make_request("POST", url, Some(cmd))
        .await
        .status()
        .is_success());
    assert!(tool.execute(r#"{"action":"list"}"#, &ctx).await.is_err());
}
#[tokio::test]
async fn project_skills_follow_account_toggles_without_reconnecting() {
    use jcowork_tools::{
        base::ToolContext, bing_search::WebSearchTool, doc_search::DocListTool,
        excel_db::ExcelDbTool, file_ops::*, shell::ShellTool,
    };
    let mut app = TestApp::new().await;
    let (user, token) = app.provision_user().await;
    app.token = Some(token);
    let p = json_body(
        app.make_request(
            "POST",
            "/api/projects",
            Some(json!({"action":"create","data":{"name":"Skills"}})),
        )
        .await,
    )
    .await;
    let id = p["id"].as_str().unwrap();
    let state = &app.state;
    let tools = &state.tool_registry;
    tools.register_dynamic(Arc::new(WebSearchTool::default()));
    tools.register_dynamic(Arc::new(FileReadTool));
    tools.register_dynamic(Arc::new(FileWriteTool));
    tools.register_dynamic(Arc::new(FileSearchTool));
    tools.register_dynamic(Arc::new(ExcelDbTool));
    tools.register_dynamic(Arc::new(ShellTool::default()));
    tools.register_dynamic(Arc::new(DocListTool));
    let ctx = ToolContext {
        user_id: user.clone(),
        workspace_root: String::new(),
        source_root: None,
        mentioned_public_users: vec![],
        model: None,
    };
    let (_, disabled) = state.project_turn(&user, id, "c").await.unwrap();
    assert_eq!(disabled.tool_names(), vec!["project_documents"]);
    let web = state
        .memory_manager
        .save(&user, "builtin:web_search", "skill_enabled")
        .await
        .unwrap();
    let (prompt, active) = state.project_turn(&user, id, "c").await.unwrap();
    assert!(prompt.contains("Web Search & Answer"));
    assert_eq!(active.tool_names(), vec!["project_documents", "web_search"]);
    assert!(active
        .dispatch("web_search", "{}", &ctx)
        .await
        .unwrap_err()
        .to_string()
        .contains("query"));
    assert!(active.dispatch("doc_list", "{}", &ctx).await.is_err());
    state.memory_manager.delete(&user, &web.id).await.unwrap();
    let (skill, _) = state
        .skill_manager
        .import_thirdparty(
            &user,
            "sample",
            None,
            "sample manual",
            Some("skills/sample/SKILL.md"),
        )
        .await
        .unwrap();
    for name in ["builtin:gen_ui", "builtin:excel_data", skill.id.as_str()] {
        state
            .memory_manager
            .save(&user, name, "skill_enabled")
            .await
            .unwrap();
    }
    let (prompt, custom) = state.project_turn(&user, id, "c").await.unwrap();
    assert!(!prompt.contains("Web Search & Answer"));
    assert!(!custom.has("web_search") && custom.has("excel_db") && !custom.has("shell"));
    assert_eq!(
        custom
            .dispatch("file_read", r#"{"path":"skills/sample/SKILL.md"}"#, &ctx)
            .await
            .unwrap(),
        "sample manual"
    );
    assert!(custom
        .dispatch("file_read", r#"{"path":"private.md"}"#, &ctx)
        .await
        .is_err());
    assert!(custom
        .dispatch(
            "excel_db",
            r#"{"action":"list","db":"知识库/其他/工资"}"#,
            &ctx
        )
        .await
        .is_err());
    state
        .memory_manager
        .save(&user, "builtin:code_engineer", "skill_enabled")
        .await
        .unwrap();
    let (_, code) = state.project_turn(&user, id, "c").await.unwrap();
    assert!(code.has("shell"));
    assert!(code
        .dispatch(
            "file_write",
            r#"{"path":"知识库/其他/说明.md","content":"test"}"#,
            &ctx
        )
        .await
        .is_err());
    code.dispatch(
        "file_write",
        r#"{"path":"draft.py","content":"hello"}"#,
        &ctx,
    )
    .await
    .unwrap();
    assert_eq!(
        code.dispatch("file_read", r#"{"path":"draft.py"}"#, &ctx)
            .await
            .unwrap(),
        "hello"
    );
    #[cfg(target_os = "macos")]
    {
        let result = code
            .dispatch("shell", r#"{"command":"cat draft.py"}"#, &ctx)
            .await
            .unwrap();
        assert!(result.contains("hello"), "{result}");
    }
    let (other, _) = app.provision_user().await;
    assert!(state.project_turn(&other, id, "c").await.is_err());
}
#[tokio::test]
async fn provider_keys_are_account_owned_and_survive_edits() {
    let mut app = TestApp::new().await;
    let (a, token) = app.provision_user().await;
    app.token = Some(token);
    let (b, other) = app.provision_user().await;
    let mut entry = json!({"id":"openai","name":"Astra","api_key":"example-test-1111","protocol":"responses","base_url":"https://api.openai.com/v1","default_model":"gpt-6.3-astra","context_length":1050000,"models":[]});
    let save = "/api/providers";
    let list = "/api/providers/entries";
    assert!(app
        .make_request("POST", save, Some(json!({"entries":[entry]})))
        .await
        .status()
        .is_success());
    let empty = json_body(
        app.make_request_with_token(Some(&other), "GET", list, None)
            .await,
    )
    .await;
    assert_eq!(empty["entries"], json!([]));
    assert!(app
        .state
        .llm_router
        .read()
        .unwrap()
        .for_user(&b)
        .get_provider("openai:gpt-6.3-astra")
        .is_err());
    entry["api_key"] = json!("");
    assert!(!app
        .make_request_with_token(Some(&other), "POST", save, Some(json!({"entries":[entry]})))
        .await
        .status()
        .is_success());
    entry["name"] = json!("renamed");
    assert!(app
        .make_request("POST", save, Some(json!({"entries":[entry]})))
        .await
        .status()
        .is_success());
    entry["api_key"] = json!("example-test-2222");
    assert!(app
        .make_request_with_token(Some(&other), "POST", save, Some(json!({"entries":[entry]})))
        .await
        .status()
        .is_success());
    let first = json_body(app.make_request("GET", list, None).await).await;
    let second = json_body(
        app.make_request_with_token(Some(&other), "GET", list, None)
            .await,
    )
    .await;
    assert_eq!(first["entries"][0]["protocol"], "responses");
    assert!(first["entries"][0]["api_key"]
        .as_str()
        .unwrap()
        .ends_with("1111"));
    assert!(second["entries"][0]["api_key"]
        .as_str()
        .unwrap()
        .ends_with("2222"));
    let router = jcowork_llm::LlmRouter::accounts(&app.data_dir);
    assert!(router
        .for_user(&a)
        .model_supports_vision("openai:gpt-6.3-astra"));
    assert!(router.for_user("nobody").available_providers().is_empty());
    entry["api_key"] = json!("");
    entry["base_url"] = json!("https://example.org/v1");
    assert!(!app
        .make_request("POST", save, Some(json!({"entries":[entry]})))
        .await
        .status()
        .is_success());
}

#[tokio::test]
async fn project_notice_persistence_retry_and_close() {
    let mut app = TestApp::new().await;
    let (user, token) = app.provision_user().await;
    app.token = Some(token);
    let url = "/api/projects";
    let p = json_body(
        app.make_request(
            "POST",
            url,
            Some(json!({"action":"create","data":{"name":"Release"}})),
        )
        .await,
    )
    .await;
    let id = &p["id"];
    let add = json!({"id":id,"rev":1,"action":"member","data":{"id":"ou_demo","name":"QA"}});
    assert!(app
        .make_request("POST", url, Some(add))
        .await
        .status()
        .is_success());
    let due = (chrono::Utc::now() + chrono::Duration::days(4))
        .format("%Y-%m-%d")
        .to_string();
    let create = json!({"id":id,"rev":2,"action":"task","data":{"title":"QA","status":"todo","owner":"ou_demo","priority":"P1","due":due}});
    let saved = json_body(app.make_request("POST", url, Some(create.clone())).await).await;
    assert_eq!(saved["notification"], "pending"); // no Feishu config in isolated test account
    assert_eq!(
        app.make_request("POST", url, Some(create)).await.status(),
        StatusCode::CONFLICT
    );
    let db = &app.user_store;
    let soon = chrono::Utc::now().timestamp() + 300;
    let pending = db.ready_project_notices(soon).await.unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].owner, user);
    assert_eq!(pending[0].kind, "assignment");
    let at = chrono::NaiveDate::parse_from_str(&due, "%Y-%m-%d")
        .unwrap()
        .pred_opt()
        .unwrap()
        .and_hms_opt(1, 0, 0)
        .unwrap()
        .and_utc()
        .timestamp();
    assert!(db.ready_project_notices(at - 1).await.unwrap().is_empty());
    let jobs = db.ready_project_notices(at).await.unwrap();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].kind, "reminder");
    assert!(db.claim_project_notice(&jobs[0].id, at).await.unwrap());
    assert!(!db.claim_project_notice(&jobs[0].id, at).await.unwrap());
    let mut t = saved["tasks"][0].clone();
    t["status"] = json!("closed");
    assert!(app
        .make_request(
            "POST",
            url,
            Some(json!({"id":id,"rev":3,"action":"task","data":t}))
        )
        .await
        .status()
        .is_success());
    assert!(db.ready_project_notices(at + 120).await.unwrap().is_empty());
}

#[tokio::test]
async fn astra_routes_user_requests_to_responses_endpoint() {
    use axum::{routing::post, Json};
    use futures::StreamExt;
    use jcowork_llm::provider::{ChatMessage, FunctionDefinition, ToolDefinition};
    let api=Router::new().route("/v1/responses",post(|headers:axum::http::HeaderMap,Json(v):Json<serde_json::Value>|async move{
   assert_eq!(headers["authorization"],"Bearer account-example");
   assert_eq!(v["model"],"gpt-6.3-astra");
   assert_eq!(v["input"][0]["content"][1]["type"],"input_image");
   assert_eq!(v["tools"][0]["name"],"search");
   assert_eq!(v["store"],false);
   let output=json!({"status":"completed","output":[{"type":"message","content":[{"type":"output_text","text":"测试完成"}]}]});
   if v["stream"]==true{
      format!("data: {}\n\n",json!({"type":"response.completed","response":output}))
   }else{output.to_string()}
 }));
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", l.local_addr().unwrap());
    let serve = tokio::spawn(async move { axum::serve(l, api).await.unwrap() });
    let entry=serde_json::from_value(json!({"id":"openai","name":"OpenAI","api_key":"account-example","base_url":base,"default_model":"gpt-6.3-astra","context_length":1050000,"models":[]})).unwrap();
    let mut root = jcowork_llm::LlmRouter::new();
    root.set_account("account", &[entry]);
    let provider = root
        .for_user("account")
        .get_provider("openai:gpt-6.3-astra")
        .unwrap();
    let messages = [ChatMessage {
        role: "user".into(),
        content: "测试".into(),
        tool_calls: None,
        tool_call_id: None,
        reasoning_content: None,
        images: Some(vec!["data:image/png;base64,AA==".into()]),
    }];
    let tools = [ToolDefinition {
        r#type: "function".into(),
        function: FunctionDefinition {
            name: "search".into(),
            description: "test".into(),
            parameters: json!({"type":"object","properties":{}}),
        },
    }];
    let answer = provider.chat(&messages, &tools).await.unwrap();
    assert_eq!(answer.message.content, "测试完成");
    let mut stream = provider.chat_stream(&messages, &tools).await.unwrap();
    assert!(
        matches!(stream.next().await.unwrap().unwrap(),jcowork_llm::provider::StreamChunk::Delta(s) if s=="测试完成")
    );
    serve.abort();
}

#[tokio::test]
async fn delete_knowledge_base_is_scoped() {
    let mut app = TestApp::new().await;
    let (user, token) = app.provision_user().await;
    app.token = Some(token);
    let home = std::path::Path::new(&app.data_dir).join(&user);
    let root = home.join("workspace");
    let index = jcowork_storage::WorkspaceIndex::cached(&app.data_dir, &user)
        .await
        .unwrap();
    for name in ["A_", "A_2", "AB"] {
        let path = format!("知识库/{name}/sub/test.md");
        std::fs::create_dir_all(root.join(&path).parent().unwrap()).unwrap();
        std::fs::write(root.join(&path), "sample").unwrap();
        index
            .add_document(&path, &root.to_string_lossy())
            .await
            .unwrap();
    }
    let src = json!({"kind":"document","token":"fake","paused":true,"last":null,"files":{},"pending":[],"message":""});
    std::fs::write(
        home.join("knowledge.json"),
        json!({"A_":src,"AB":src}).to_string(),
    )
    .unwrap();
    let p = json_body(
        app.make_request(
            "POST",
            "/api/projects",
            Some(json!({"action":"create","data":{"name":"demo"}})),
        )
        .await,
    )
    .await;
    let id = p["id"].as_str().unwrap();
    assert!(app
        .make_request(
            "POST",
            "/api/projects",
            Some(json!({"id":id,"rev":1,"action":"base","data":{"name":"A_"}}))
        )
        .await
        .status()
        .is_success());
    for name in ["..", "A_/sub", "missing"] {
        assert!(!app
            .make_request(
                "POST",
                "/api/knowledge",
                Some(json!({"action":"delete","name":name}))
            )
            .await
            .status()
            .is_success());
    }
    let res = app
        .make_request(
            "POST",
            "/api/knowledge",
            Some(json!({"action":"delete","name":"A_"})),
        )
        .await;
    assert!(res.status().is_success(), "{:?}", json_body(res).await);
    assert!(!root.join("知识库/A_").exists());
    let docs = index.list_all(None).await.unwrap();
    assert_eq!(docs.len(), 2);
    for name in ["A_2", "AB"] {
        let path = format!("知识库/{name}/sub/test.md");
        assert!(root.join(&path).exists() && docs.iter().any(|d| d.file_path == path));
    }
    let sources: serde_json::Value =
        serde_json::from_slice(&std::fs::read(home.join("knowledge.json")).unwrap()).unwrap();
    assert!(sources.get("A_").is_none() && sources.get("AB").is_some());
    let p = json_body(
        app.make_request("GET", &format!("/api/projects/{id}"), None)
            .await,
    )
    .await;
    assert_eq!(p["bases"], json!([]));
    assert_eq!(p["rev"], 3);
    assert!(app
        .make_request(
            "POST",
            "/api/knowledge",
            Some(json!({"action":"delete","name":"A_2"}))
        )
        .await
        .status()
        .is_success());
    assert!(!root.join("知识库/A_2").exists());
}
#[tokio::test]
async fn project_chat_tasks_use_the_board_and_exact_user_scope() {
    let mut app = TestApp::new().await;
    let (user, token) = app.provision_user().await;
    app.token = Some(token);
    let mut ids = vec![];
    for name in ["星河", "星河二期", "同名", "同名"] {
        let project = json_body(
            app.make_request(
                "POST",
                "/api/projects",
                Some(json!({"action":"create","data":{"name":name}})),
            )
            .await,
        )
        .await;
        ids.push(project["id"].as_str().unwrap().to_owned());
    }
    let ctx = jcowork_tools::base::ToolContext {
        user_id: user,
        workspace_root: String::new(),
        source_root: None,
        mentioned_public_users: vec![],
        model: None,
    };
    let board =
        |scope: Option<&str>, text: &str| app.state.project_task_tool("tester", scope, text, &[]);
    let create = json!({"action":"create","project":"星河二期",
        "changes":{"title":"准备验收","priority":"P1","due":"2030-01-01"}})
    .to_string();
    let text = "给星河二期项目添加代办项准备验收，P1，2030年1月1日截止";
    assert!(board(Some(&ids[0]), text)
        .execute(&create, &ctx)
        .await
        .is_err());
    for ambiguous in ["星河和星河二期", "另一个项目", "同名项目", ""] {
        assert!(board(None, ambiguous)
            .execute(r#"{"action":"create","changes":{"title":"错项"}}"#, &ctx)
            .await
            .is_err());
    }
    assert!(board(None, text)
        .execute(&create.replace("星河二期", "星河"), &ctx)
        .await
        .is_err());
    let (prompt, _) = app.state.project_turn(&ctx.user_id, &ids[2], "test").await.unwrap();
    assert!(prompt.contains("当前对话已选中项目 \"同名\""));
    board(Some(&ids[2]), "添加待办准备验收")
        .execute(r#"{"action":"create","changes":{"title":"准备验收"}}"#, &ctx).await.unwrap();
    let previous = [jcowork_llm::provider::ChatMessage { role:"user".into(), content:"星河二期项目修改任务".into(), tool_calls:None,tool_call_id:None,reasoning_content:None,images:None }];
    app.state.project_task_tool("tester", Some(&ids[2]), "准备验收进度改成30%", &previous)
        .execute(r#"{"action":"update","target":"准备验收","changes":{"progress":30}}"#, &ctx).await.unwrap();
    let scoped = board(Some(&ids[2]), "查看本项目待办")
        .execute(r#"{"action":"list","project":"本项目"}"#, &ctx).await.unwrap();
    assert_eq!(serde_json::from_str::<serde_json::Value>(&scoped).unwrap()["tasks"][0]["progress"], 30);
    board(Some(&ids[2]), "删除准备验收")
        .execute(r#"{"action":"delete","target":"准备验收"}"#, &ctx).await.unwrap();
    let registry = app.state.tool_registry.with_tool(board(None, text));
    assert!(!app.state.tool_registry.has("project_tasks"));
    assert!(registry
        .dispatch("project_tasks", &create, &ctx)
        .await
        .unwrap()
        .contains("准备验收"));
    assert!(registry
        .dispatch("project_tasks", &create, &ctx)
        .await
        .is_err());
    let list = r#"{"action":"list"}"#;
    let update =
        json!({"action":"update","target":"准备验收","changes":{"progress":50}}).to_string();
    board(Some(&ids[1]), "准备验收进度改成50%")
        .execute(&update, &ctx)
        .await
        .unwrap();
    let read = |i: usize| format!("/api/projects/{}", ids[i]);
    let p = json_body(app.make_request("GET", &read(1), None).await).await;
    assert_eq!(p["rev"], 3);
    assert_eq!(p["tasks"][0]["status"], "doing");
    assert_eq!(p["tasks"][0]["progress"], 50);
    assert_eq!(p["tasks"][0]["priority"], "P1");
    assert_eq!(p["tasks"][0]["due"], "2030-01-01");
    assert_eq!(p["history"][2]["actor"], "tester");
    let delete = r#"{"action":"delete","target":"准备验收"}"#;
    for text in [
        "星河二期不要删除准备验收",
        "星河二期删除其他任务",
        "星河二期查看准备验收",
        "星河二期如何删除准备验收",
        "星河二期删除准备验收资料",
        "星河二期删除「准备验收资料」",
        "从「星河三期」删除准备验收",
    ] {
        assert!(board(None, text).execute(delete, &ctx).await.is_err());
    }
    let mut other = ctx.clone();
    other.user_id = "different".into();
    assert!(board(Some(&ids[1]), "查看任务")
        .execute(list, &other)
        .await
        .is_err());
    board(None, "从星河二期删除准备验收")
        .execute(delete, &ctx)
        .await
        .unwrap();
    let p = json_body(app.make_request("GET", &read(1), None).await).await;
    assert_eq!(p["tasks"], json!([]));
    assert_eq!(p["rev"], 4);
    assert_eq!(
        json_body(app.make_request("GET", &read(0), None).await).await["rev"],
        1
    );
}
#[tokio::test]
async fn project_chat_followup_and_confirmation() {
    let mut app = TestApp::new().await;
    let (user, token) = app.provision_user().await;
    app.token = Some(token);
    let ctx = jcowork_tools::base::ToolContext {
        user_id: user,
        workspace_root: String::new(),
        source_root: None,
        mentioned_public_users: vec![],
        model: None,
    };
    let project = json_body(
        app.make_request(
            "POST",
            "/api/projects",
            Some(json!({"action":"create","data":{"name":"初中学习"}})),
        )
        .await,
    )
    .await;
    let id = &project["id"];
    let member = json!({"id":id,"rev":1,"action":"member","data":{"id":"ou_test","name":"江博"}});
    assert!(app
        .make_request("POST", "/api/projects", Some(member))
        .await
        .status()
        .is_success());
    let first = "在初中学习项目里添加代办项，整理英语提升计划，P0";
    let follow = "负责人为江博，截止日期为本周六";
    let tool = |text: &str, history: &[jcowork_llm::provider::ChatMessage]| {
        app.state.project_task_tool("tester", None, text, history)
    };
    let create = r#"{"action":"create","project":"初中学习","changes":{"title":"整理英语提升计划","priority":"P0"}}"#;
    let saved = tool(first, &[]).execute(create, &ctx).await.unwrap();
    let update = r#"{"action":"update","project":"初中学习","target":"整理英语提升计划","changes":{"owner":"江博","due":"2027-01-02"}}"#;
    let mut history:Vec<jcowork_llm::provider::ChatMessage>=serde_json::from_value(json!([
        {"role":"user","content":first},
        {"role":"assistant","content":"","tool_calls":[{"id":"t","type":"function","function":{"name":"project_tasks","arguments":create}}]},
        {"role":"tool","content":saved,"tool_call_id":"t"},
        {"role":"assistant","content":"已添加"}
    ])).unwrap();
    assert!(tool(follow, &[]).execute(update, &ctx).await.is_err());
    assert!(tool("是的", &history).execute(update, &ctx).await.is_err());
    assert!(tool(follow, &history)
        .execute(&update.replace("整理英语提升计划", "另一条任务"), &ctx)
        .await
        .is_err());
    let result = tool(follow, &history).execute(update, &ctx).await.unwrap();
    assert!(result.contains("ou_test") && result.contains("2027-01-02"));
    history=serde_json::from_value(json!([
        {"role":"user","content":first},{"role":"assistant","content":"已添加"},
        {"role":"user","content":follow},{"role":"assistant","content":"请确认，是修改初中学习项目里的整理英语提升计划吗？"}
    ])).unwrap();
    tool("是的", &history).execute(update, &ctx).await.unwrap();
    assert!(tool("是的", &history)
        .execute(r#"{"action":"delete","target":"整理英语提升计划"}"#, &ctx)
        .await
        .is_err());
    history
        .push(serde_json::from_value(json!({"role":"user","content":"北京今天的天气"})).unwrap());
    assert!(tool(follow, &history).execute(update, &ctx).await.is_err());
    let board = json_body(
        app.make_request(
            "GET",
            &format!("/api/projects/{}", id.as_str().unwrap()),
            None,
        )
        .await,
    )
    .await;
    assert_eq!(board["rev"], 5);
    assert_eq!(board["tasks"][0]["owner"], "ou_test");
    assert_eq!(board["tasks"][0]["priority"], "P0");
    assert_eq!(board["tasks"][0]["due"], "2027-01-02");
}

#[tokio::test]
async fn project_sharing_permissions_and_revocation() {
    let mut app = TestApp::new().await;
    let (owner, token) = app.provision_user().await;
    let (alice, at) = app.provision_user().await;
    let (bob, bt) = app.provision_user().await;
    let (_, outsider) = app.provision_user().await;
    app.token = Some(token.clone());
    let url = "/api/projects";
    let p = json_body(
        app.make_request(
            "POST",
            url,
            Some(json!({"action":"create","data":{"name":"共享开发"}})),
        )
        .await,
    )
    .await;
    let id = p["id"].as_str().unwrap();
    let path = format!("{url}/{id}");
    let cmd = |action: &str, rev: i64, data: serde_json::Value| {
        Some(json!({"action":action,"rev":rev,"id":id,"data":data}))
    };
    let get = |who, path| app.make_request_with_token(Some(who), "GET", path, None);
    let post = |who, data| app.make_request_with_token(Some(who), "POST", url, data);
    let candidates = format!("{path}/candidates?q={alice}");
    assert_eq!(
        json_body(get(&token, &candidates).await).await[0]["id"],
        alice
    );
    for base in ["公开资料", "私人资料"] {
        let folder = std::path::Path::new(&app.data_dir)
            .join(&owner)
            .join("workspace/知识库")
            .join(base);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("note.md"), base).unwrap();
    }
    assert!(
        post(&token, cmd("base", 1, json!({"name":"公开资料"})))
            .await
            .status()
            .is_success()
    );
    assert!(
        !post(&token, cmd("share", 2, json!({"users":[alice,"missing"]})))
            .await
            .status()
            .is_success()
    );
    assert!(!get(&at, &path).await.status().is_success());
    use futures::StreamExt;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = app.router.clone();
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let (mut updates, _) =
        tokio_tungstenite::connect_async(format!("ws://{addr}/api/ws/projects?token={at}"))
            .await
            .unwrap();
    let shared = json_body(post(&token, cmd("share", 2, json!({"users":[alice,bob]}))).await).await;
    let refresh = tokio::time::timeout(std::time::Duration::from_secs(2), updates.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(refresh.to_text().unwrap(), "refresh");
    assert_eq!(shared["sharedCount"], 2, "{shared}");
    assert_eq!(shared["role"], "owner");
    assert!(!get(&outsider, &path).await.status().is_success());
    assert_eq!(
        json_body(get(&at, url).await).await[0]["role"],
        "collaborator"
    );
    assert!(
        json_body(get(&bt, &path).await)
            .await
            .get("collaborators")
            .is_none()
    );
    assert_eq!(get(&at, &candidates).await.status(), StatusCode::FORBIDDEN);
    for action in [
        "member",
        "removeMember",
        "group",
        "syncGroup",
        "unlinkGroup",
        "base",
        "unlinkBase",
        "share",
        "unshare",
        "archive",
        "restore",
        "delete",
        "delegate",
        "report",
        "remind",
        "sync",
    ] {
        assert_eq!(
            post(&at, cmd(action, 3, json!({"user":bob,"users":[bob]})))
                .await
                .status(),
            StatusCode::FORBIDDEN,
            "{action}"
        );
    }
    let ctx = jcowork_tools::base::ToolContext {
        user_id: alice.clone(),
        workspace_root: String::new(),
        source_root: None,
        mentioned_public_users: vec![],
        model: None,
    };
    let docs = app
        .state
        .project_tools(id.into(), "c".into())
        .get("project_documents")
        .unwrap();
    let doc = |action: &str, base: &str| {
        json!({"action":action,"path":format!("知识库/{base}/note.md"),"content":"x"}).to_string()
    };
    assert!(
        docs.execute(&doc("read", "公开资料"), &ctx)
            .await
            .unwrap()
            .contains("公开资料")
    );
    assert!(docs.execute(&doc("read", "私人资料"), &ctx).await.is_err());
    for action in ["save", "delete", "create", "replace", "append"] {
        assert!(docs.execute(&doc(action, "公开资料"), &ctx).await.is_err());
    }
    let preview =
        format!("{path}/documents?base=%E5%85%AC%E5%BC%80%E8%B5%84%E6%96%99&file=note.md");
    assert_eq!(
        json_body(get(&at, &preview).await).await["text"],
        "公开资料"
    );
    let tool = app
        .state
        .project_task_tool("Alice", Some(id), "添加待办测试共享", &[]);
    tool.execute(
        r#"{"action":"create","changes":{"title":"测试共享"}}"#,
        &ctx,
    )
    .await
    .unwrap();
    let updated = json_body(get(&token, &path).await).await;
    assert_eq!(updated["tasks"][0]["title"], "测试共享");
    assert_eq!(updated["history"][3]["actor"], "Alice");
    assert_eq!(
        post(&bt, cmd("note", 3, json!({"note":"过期"})))
            .await
            .status(),
        StatusCode::CONFLICT
    );
    assert!(
        post(&bt, cmd("edit", 4, json!({"name":"新名称"})))
            .await
            .status()
            .is_success()
    );
    assert!(
        post(&bt, cmd("note", 5, json!({"note":"进展"})))
            .await
            .status()
            .is_success()
    );
    assert!(
        post(&token, cmd("unshare", 6, json!({"user":alice})))
            .await
            .status()
            .is_success()
    );
    assert!(
        tokio_tungstenite::connect_async(format!(
            "ws://{addr}/api/ws?token={at}&project={id}&conv=test"
        ))
        .await
        .is_err()
    );
    server.abort();
    assert!(!get(&at, &preview).await.status().is_success());
    assert!(docs.execute(&doc("read", "公开资料"), &ctx).await.is_err());
    assert!(tool.execute(r#"{"action":"list"}"#, &ctx).await.is_err());
    assert!(
        !post(&at, cmd("edit", 7, json!({"name":"拒绝"})))
            .await
            .status()
            .is_success()
    );
    assert_eq!(json_body(get(&at, url).await).await, json!([]));
    assert!(
        post(&bt, cmd("leave", 7, json!({"user":owner})))
            .await
            .status()
            .is_success()
    );
    assert!(!get(&bt, &path).await.status().is_success());
    assert_eq!(json_body(get(&token, &path).await).await["sharedCount"], 0);
    let task_id = &updated["tasks"][0]["id"];
    assert!(
        post(&token, cmd("deleteTask", 8, json!({"id":task_id})))
            .await
            .status()
            .is_success()
    );
    assert!(
        post(&token, cmd("share", 9, json!({"users":[alice]})))
            .await
            .status()
            .is_success()
    );
    assert!(
        post(&token, cmd("archive", 10, json!({})))
            .await
            .status()
            .is_success()
    );
    assert!(
        !post(&at, cmd("edit", 11, json!({"name":"无效"})))
            .await
            .status()
            .is_success()
    );
    assert!(
        !post(&token, cmd("delete", 11, json!({"name":"错误"})))
            .await
            .status()
            .is_success()
    );
    assert!(
        post(&token, cmd("delete", 11, json!({"name":"新名称"})))
            .await
            .status()
            .is_success()
    );
    assert!(
        app.state
            .user_store
            .project_collaborators(&owner, id)
            .await
            .unwrap()
            .is_empty()
    );
}

/// Run with a local text-layer PDF and either Docling or the pdftext fallback.
#[tokio::test]
#[ignore = "requires JCOWORK_TEST_PDF and local PDF parsing dependencies"]
async fn test_workspace_pdf_upload_and_index() {
    use tower::ServiceExt;
    let app = TestApp::new().await;
    let (user, token) = app.provision_user().await;
    let bytes = std::fs::read(std::env::var("JCOWORK_TEST_PDF").unwrap()).unwrap();
    let mut body = b"--boundary\r\nContent-Disposition: form-data; name=\"path\"\r\n\r\npdf\r\n--boundary\r\nContent-Disposition: form-data; name=\"files\"; filename=\"sample.PDF\"\r\nContent-Type: application/pdf\r\n\r\n".to_vec();
    body.extend_from_slice(&bytes);
    body.extend_from_slice(b"\r\n--boundary--\r\n");
    let request = Request::post("/api/workspace/upload")
        .header("Authorization", format!("Bearer {token}"))
        .header("Content-Type", "multipart/form-data; boundary=boundary")
        .body(Body::from(body))
        .unwrap();
    let response = app.router.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let result: serde_json::Value = serde_json::from_slice(
        &axum::body::to_bytes(response.into_body(), 1024 * 1024).await.unwrap(),
    ).unwrap();
    let path = "pdf/sample.PDF";
    assert_eq!(std::fs::read(format!("{}/{user}/workspace/{path}", app.data_dir)).unwrap(), bytes);
    assert_eq!(result["files"][0]["indexed"], true, "{result}");
    let index = jcowork_storage::WorkspaceIndex::cached(&app.data_dir, &user).await.unwrap();
    assert!(!index.needs_index(path).await.unwrap());
    assert!(!index.get_file_chunks(path).await.unwrap().is_empty());
    if let Ok(term) = std::env::var("JCOWORK_TEST_PDF_TERM") {
        assert!(!index.search(&term, 10).await.unwrap().is_empty());
    }
    eprintln!("Structured extraction: {}", index.get_doc_hash(path).await.unwrap().is_some_and(|s| !s.is_empty()));
}

#[tokio::test]
async fn test_chat_title_is_private_and_rejects_verbose_output() {
    let app = TestApp::new().await;
    let prompts = json!(["你帮我看下今天北京有什么重要活动"]);
    let res = app.make_request_with_token(None, "POST", "/api/chat/title", Some(prompts.clone())).await;
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);

    let (_, token) = app.provision_user().await;
    let res = app.make_request_with_token(Some(&token), "POST", "/api/chat/title", Some(prompts)).await;
    assert_eq!(res.status(), StatusCode::OK);
    let body = axum::body::to_bytes(res.into_body(), 1024).await.unwrap();
    // The provider's generic mock reply exceeds the title limit.
    assert_eq!(serde_json::from_slice::<serde_json::Value>(&body).unwrap(), json!({"title": null}));
}
