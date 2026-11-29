use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Context;
use axum::body::Body;
use axum::extract::{ConnectInfo, Path, Query, State};
use axum::http::header::{CACHE_CONTROL, CONTENT_SECURITY_POLICY, REFERRER_POLICY};
use axum::http::{HeaderMap, HeaderValue, Request};
use axum::middleware::{self, Next};
use axum::response::Response;
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use axum_extra::extract::CookieJar;
use axum_extra::extract::cookie::{Cookie, SameSite};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::Duration;
use tokio::sync::{Mutex, Semaphore};
use tower_http::services::{ServeDir, ServeFile};
use tower_http::trace::TraceLayer;

const OVERVIEW_SNAPSHOT_KEY: &str = "overview_snapshot_v1";
const STATS_SNAPSHOT_1H_KEY: &str = "stats_snapshot_1h_v1";
const STATS_SNAPSHOT_6H_KEY: &str = "stats_snapshot_6h_v1";
const STATS_SNAPSHOT_24H_KEY: &str = "stats_snapshot_24h_v1";

mod blocklist;
mod diagnostics;
mod geo;
mod querylog;
mod restart;
mod updates;

use geo::{
    cleanup_geo_data, get_builtin_geosite, get_geo_data, get_geo_data_schedule,
    get_geosite_categories, get_ip_regions, import_builtin_geosite, save_geo_data_schedule,
    spawn_builtin_geosite_seed, sync_geo_data,
};

use crate::auth::{
    CSRF_COOKIE, LoginLimiter, SESSION_COOKIE, SESSION_SECONDS, TrustedProxies, authenticate,
    hash_password, issue_session, token_hash, unix_timestamp, validate_password, validate_username,
    verify_csrf, verify_password,
};
use crate::blocklist_data::BlocklistManager;
use crate::config_capabilities::ensure_config_supported;
use crate::config_store::{ConfigDocument, ConfigError, ConfigStore, MAX_CONFIG_BYTES, SaveResult};
use crate::container::{Container, ContainerSettings};
use crate::control::{
    ActiveConfig, CacheFlushResult, ControlClient, ControlError, Health, MetricsSnapshot,
    QueryStatsSnapshot, StatsClearResult, ValidationResult,
};
use crate::db::{
    CONFIG_APPLY_APPLIED, CONFIG_APPLY_FAILED, CONFIG_APPLY_PENDING, ConfigVersionSummary,
    Database, MetricSample, SessionRecord, UserRecord, ensure_database_parent,
};
use crate::error::{AppError, AppResult};
use crate::geo_data::{GeoDataError, GeoDataManager};
use crate::geosite_catalog::CatalogCache;
use crate::operations::{OperationError, Operations};
use crate::recent_window::RecentHistory;
use crate::updates::{UpdateError, UpdateManager, UpdateSettings};

#[derive(Debug, Clone)]
pub struct AppSettings {
    /// 读服务状态用的 systemctl，不给就是系统里的那个（测试用） / The systemctl that reads the service state; the system's one
    /// when not given (for tests)
    pub systemctl: Option<PathBuf>,
    pub bind: SocketAddr,
    pub database_path: PathBuf,
    /// 查询日志的目录；None 时在数据库旁边 / The query log's directory; next to the database when None
    pub querylog_dir: Option<PathBuf>,
    pub config_path: PathBuf,
    pub control_socket: PathBuf,
    pub service_unit: String,
    pub service_helper_socket: PathBuf,
    /// procd 后端：服务 pid 文件；Some 时状态不再问 systemctl
    pub service_pidfile: Option<PathBuf>,
    /// procd 后端：服务日志文件；Some 时日志页不再问 journalctl
    pub service_log: Option<PathBuf>,
    /// 容器里（看管进程给的）；Some 时内核由看管进程管、状态问它，面板自己在线更新 / In a container (given by the
    /// supervisor); when Some the supervisor runs the kernel and is asked for its state, and the panel updates itself
    pub container: Option<ContainerSettings>,
    /// 面板最新发布的接口地址，见 `UpdateSettings::panel_release_api` / Where the panel's latest release is read, see
    /// `UpdateSettings::panel_release_api`
    pub panel_release_api: Option<String>,
    pub diagnostic_server: SocketAddr,
    pub kernel_repository: String,
    pub installed_source: Option<String>,
    pub installed_commit: Option<String>,
    pub installed_source_id: Option<u64>,
    pub panel_installed_commit: Option<String>,
    pub panel_installed_release: Option<String>,
    pub kixdns_binary: PathBuf,
    pub kixdns_versions: PathBuf,
    pub bundled_metadata: PathBuf,
    pub github_token_path: PathBuf,
    pub geo_data_path: PathBuf,
    /// 安装包内置 `GeoSite` 的说明文件；开发构建里不存在。 / The package's built-in `GeoSite` descriptor; absent in development builds.
    pub builtin_geosite: Option<PathBuf>,
    pub web_root: PathBuf,
    pub secure_cookie: bool,
    pub trusted_proxies: TrustedProxies,
}

#[derive(Clone)]
pub struct AppState {
    database: Database,
    config: ConfigStore,
    control: ControlClient,
    operations: Operations,
    updates: UpdateManager,
    geo_data: GeoDataManager,
    blocklists: BlocklistManager,
    geosite_catalog: Arc<CatalogCache>,
    secure_cookie: bool,
    trusted_proxies: TrustedProxies,
    login_limiter: Arc<LoginLimiter>,
    password_slots: Arc<Semaphore>,
    regex_slots: Arc<Semaphore>,
    config_apply_lock: Arc<Mutex<()>>,
    dummy_password_hash: Arc<str>,
    recent_history: Arc<std::sync::Mutex<RecentHistory>>,
    querylog: querylog::QueryLog,
    container: Option<Arc<Container>>,
}

#[derive(Debug, Deserialize)]
struct Credentials {
    username: String,
    password: String,
}

#[derive(Debug, Serialize)]
struct SetupStatus {
    required: bool,
}

#[derive(Debug, Serialize)]
struct UserView {
    id: i64,
    username: String,
}

#[derive(Debug, Serialize)]
struct AuthResponse {
    user: UserView,
    csrf_token: String,
    expires_at: i64,
}

#[derive(Debug, Deserialize)]
struct SaveConfigRequest {
    content: Value,
    expected_sha256: String,
    #[serde(default)]
    message: String,
}

#[derive(Debug, Deserialize)]
struct ExpectedConfigRequest {
    expected_sha256: String,
}

#[derive(Debug, Serialize)]
struct VersionsResponse {
    versions: Vec<ConfigVersionSummary>,
}

#[derive(Debug, Serialize)]
struct DeleteConfigVersionResponse {
    deleted_id: i64,
}

#[derive(Debug, Deserialize)]
struct DeleteConfigVersionsRequest {
    ids: Vec<i64>,
    expected_sha256: String,
}

#[derive(Debug, Serialize)]
struct DeleteConfigVersionsResponse {
    deleted_ids: Vec<i64>,
}

#[derive(Debug, Serialize)]
struct ConfigDocumentResponse {
    content: Value,
    sha256: String,
    modified_at: i64,
    version_id: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pending: Option<PendingConfigResponse>,
    runtime: ConfigRuntimeState,
}

#[derive(Debug, Serialize)]
struct PendingConfigResponse {
    version_id: i64,
    sha256: String,
    message: String,
    actor: String,
    created_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    /// 退回写下的版本：页面不报它的编号 / A version a rollback wrote: pages give no number for it
    #[serde(skip_serializing_if = "Option::is_none")]
    from_rollback: Option<restart::RollbackOrigin>,
}

#[derive(Debug, Serialize)]
struct ConfigRuntimeState {
    status: &'static str,
    active_sha256: Option<String>,
    generation: Option<u64>,
    apply_state: String,
    declared_capabilities: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pending_error: Option<String>,
    /// 改过、要重启 `KixDNS` 才生效的设置；没有、或者内核不报告时省略
    ///
    /// The settings changed that take a restart of `KixDNS` to apply; left out when
    /// there are none or the kernel does not report them
    #[serde(skip_serializing_if = "Vec::is_empty")]
    restart_pending: Vec<String>,
    /// 重启后 `KixDNS` 没回来时，可以退回的设置和它们上次启动时的值（`null` 是没写、用默认值）；其余时候省略
    ///
    /// When `KixDNS` has not come back from a restart, the settings that can be put back and the values they last
    /// started with (`null` for unset, on the default); left out otherwise
    #[serde(skip_serializing_if = "Option::is_none")]
    restart_rollback: Option<std::collections::BTreeMap<String, Value>>,
    /// 连不上时 `KixDNS` 起不来（不看能不能退回）；各页据此说「启动失败」，等重启的页面据此不再等
    ///
    /// While unreachable, `KixDNS` is not coming up (whether or not anything can go back); pages say 启动失败 by it and a
    /// page waiting on a restart stops waiting
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    did_not_come_up: bool,
    /// 起不来、不能退回时，可以写进配置文件的待应用版本；已经在文件里、退回时带上的修改都不算（见
    /// `restart::writable_pending`）；其余时候省略
    ///
    /// While it does not come up with nothing to put back, the pending version that can be written into the config file;
    /// one in the file already or edits a rollback carried along do not count (see `restart::writable_pending`); left
    /// out otherwise
    #[serde(skip_serializing_if = "Option::is_none")]
    pending_writable: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct OverviewResponse {
    health: Health,
    active_config: ActiveConfig,
    metrics: MetricsSnapshot,
    live: bool,
    #[serde(default)]
    service_active: Option<bool>,
    captured_at_unix: u64,
    /// 请求量趋势。快照里也会带上一份，但读取时总是用当前采样覆盖——
    /// 内核不可用时计数器停在原地，采样库却仍然是最新的。
    ///
    /// The request trend. A copy lands in the snapshot as well, but a read
    /// always overwrites it from the sample store: when the kernel is
    /// unreachable its counters are frozen while the samples are still current.
    #[serde(default)]
    trend: RequestTrend,
}

/// 一个整点桶内的请求数。
///
/// The number of requests inside one hourly bucket.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct TrendPoint {
    start_unix: i64,
    requests: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct RequestTrend {
    bucket_seconds: i64,
    /// 只包含采样真正覆盖到的桶，按时间升序。面板刚装上时这里比 24 条短，
    /// 补零会把「还没有数据」画成「那时没有请求」。
    ///
    /// Only the buckets the samples actually cover, oldest first. This is
    /// shorter than 24 entries on a freshly installed panel: padding with
    /// zeros would draw "no data yet" as "no requests then".
    points: Vec<TrendPoint>,
    /// 上列各桶之和，也就是覆盖到的那段时间里的请求总数。
    ///
    /// The sum of the buckets above: requests over the covered period.
    total: u64,
    /// 画出来的数据采到哪一刻（最后一次用上的采样）；没有数据点时为空。桶是从读取那一刻往回切的，
    /// 最后一个桶的末尾总是「现在」：采样停了以后（KixDNS 停了、读不到），页面要按这一刻说「截至」，
    /// 不能按桶的末尾，否则每分钟往后挪一格，说出并不存在的数据。
    ///
    /// The moment the drawn data runs to (the last sample used); none without
    /// points. Buckets are cut back from the moment of the read, so the last
    /// bucket always ends "now": once sampling has stopped (the kernel stopped or
    /// unreadable) the page names this moment as 截至, never the bucket's end,
    /// which would move forward every minute and claim data that do not exist.
    #[serde(default)]
    sampled_until_unix: Option<i64>,
}

#[derive(Debug, Serialize)]
struct ConfigApplyResponse {
    version_id: i64,
    sha256: String,
    apply_state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    apply_error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    active_config: Option<ActiveConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    validation: Option<ValidationResult>,
}

#[derive(Debug, Deserialize)]
struct QueryStatsQuery {
    #[serde(default = "default_stats_window")]
    window: u64,
    #[serde(default = "default_stats_limit")]
    limit: usize,
}

/// 启动面板 HTTP 服务并等待关闭信号。
///
/// # Errors
///
/// 数据库初始化、配置导入、监听或 HTTP 服务失败时返回错误。
pub async fn run(settings: AppSettings) -> anyhow::Result<()> {
    let bind = settings.bind;
    let app = build_app(settings).await?;
    let listener = tokio::net::TcpListener::bind(bind)
        .await
        .with_context(|| format!("监听面板地址失败：{bind}"))?;
    tracing::info!(address = %bind, "KixDNS Panel 已启动");
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await
    .context("HTTP 服务失败")
}

/// 初始化持久化状态并构建面板路由。
///
/// # Errors
///
/// 数据库、密码哈希或初始配置历史初始化失败时返回错误。
pub async fn build_app(settings: AppSettings) -> anyhow::Result<Router> {
    let operations = operations(&settings)?;
    let container = open_container(settings.container.clone()).await?;
    ensure_database_parent(&settings.database_path)?;
    let database = Database::open(settings.database_path.clone()).await?;
    let querylog = querylog::QueryLog::open(
        &settings.database_path,
        settings.querylog_dir.as_deref(),
        &database,
    )
    .await?;
    let config = ConfigStore::new(settings.config_path, database.clone());
    config.initialize_history().await?;
    let dummy_password_hash = hash_password("dummy-password-for-timing".to_owned()).await?;
    let updates = UpdateManager::new(
        database.clone(),
        UpdateSettings {
            kernel_repository: settings.kernel_repository,
            installed_source: settings.installed_source,
            installed_commit: settings.installed_commit,
            installed_source_id: settings.installed_source_id,
            panel_installed_commit: settings.panel_installed_commit,
            panel_installed_release: settings.panel_installed_release,
            binary_path: settings.kixdns_binary,
            versions_path: settings.kixdns_versions,
            bundled_metadata: settings.bundled_metadata,
            github_token_path: settings.github_token_path,
            panel_release_api: settings.panel_release_api,
        },
    )
    .map_err(|error| anyhow::anyhow!(error))?;
    // 读不出本机内核库存不挡面板启动：系统页再说哪里不对，不在这里退出、被 systemd 一遍遍重启
    // An unreadable local kernel inventory does not stop the panel: the system page says what is wrong, instead of the
    // panel exiting here and being restarted by systemd over and over
    if let Err(error) = updates.initialize_installed_version().await {
        tracing::warn!(%error, "启动时整理本机内核版本失败");
    }
    let mut geo_data = GeoDataManager::new(database.clone(), &settings.geo_data_path)
        .map_err(|error| anyhow::anyhow!(error))?;
    if let Some(descriptor) = settings.builtin_geosite {
        geo_data = geo_data.with_builtin_geosite(descriptor);
    }
    let blocklists = BlocklistManager::new(geo_data.clone(), database.clone());
    let state = AppState {
        database,
        config,
        control: ControlClient::new(settings.control_socket),
        operations,
        updates,
        geo_data,
        blocklists,
        geosite_catalog: Arc::default(),
        secure_cookie: settings.secure_cookie,
        trusted_proxies: settings.trusted_proxies,
        login_limiter: Arc::new(LoginLimiter::default()),
        password_slots: Arc::new(Semaphore::new(4)),
        regex_slots: Arc::new(Semaphore::new(REGEX_CHECK_SLOTS)),
        config_apply_lock: Arc::new(Mutex::new(())),
        dummy_password_hash: Arc::from(dummy_password_hash),
        recent_history: Arc::default(),
        querylog,
        container,
    };
    spawn_update_scheduler(state.clone());
    spawn_builtin_geosite_seed(state.clone());
    // 面板自己启动（包括主机重启）也是一次新的尝试：重启前留下的「起不来」不算 / The panel's own start (a host reboot
    // included) is a new attempt too: a failure left from before does not count
    restart::new_attempt(&state).await;
    spawn_config_reconciler(state.clone());
    spawn_metrics_sampler(state.clone());
    querylog::spawn_querylog_collector(state.clone());
    updates::spawn_kernel_replacement(state.clone());
    // procd 后端（OpenWrt）的内核日志写在内存盘上：一直跑着时也按大小滚 / The procd backend's (`OpenWrt`'s) kernel log lives on
    // a RAM disk: it rolls by size while the kernel keeps running too
    #[cfg(unix)]
    if let Some(logfile) = settings.service_log.clone() {
        crate::operations::spawn_service_log_rollover(logfile);
    }
    let api = api_router(state);

    let index_file = settings.web_root.join("index.html");
    let web = ServeDir::new(settings.web_root)
        .append_index_html_on_directories(true)
        .fallback(ServeFile::new(index_file));

    Ok(Router::new()
        .nest("/api/v1", api)
        .fallback_service(web)
        .layer(axum::extract::DefaultBodyLimit::max(
            MAX_CONFIG_BYTES + 64 * 1024,
        ))
        .layer(TraceLayer::new_for_http())
        .layer(middleware::from_fn(security_headers)))
}

/// 在容器里：认出正在跑的是哪一份面板（程序在它的 bin/ 下），整理上次在线更新的状态
/// In a container: tells which panel copy runs (its program sits in bin/) and settles the last online update's state
async fn open_container(
    settings: Option<ContainerSettings>,
) -> anyhow::Result<Option<Arc<Container>>> {
    let Some(settings) = settings else {
        return Ok(None);
    };
    let running = std::env::current_exe()?
        .parent()
        .and_then(std::path::Path::parent)
        .map(std::path::Path::to_path_buf)
        .context("找不到面板程序所在的目录")?;
    let container = Container::new(settings, running)?;
    if let Err(error) = container.settle_update().await {
        tracing::warn!(error = ?error, "整理面板在线更新的状态失败");
    }
    Ok(Some(Arc::new(container)))
}

/// 服务后端：systemd（默认）、procd（给了 pid 文件）、看管进程（在容器里）；日志给了日志文件就读它
/// The service backend: systemd (the default), procd (a pid file given) or the supervisor (in a container); logs come
/// from the log file when one is given
fn operations(settings: &AppSettings) -> anyhow::Result<Operations> {
    let operations = Operations::new(
        settings.service_unit.clone(),
        settings.service_helper_socket.clone(),
        settings.diagnostic_server,
    )
    .map_err(|error| anyhow::anyhow!(error))?
    .with_procd_service(
        settings.service_pidfile.clone(),
        settings.service_log.clone(),
    );
    let operations = if settings.container.is_some() {
        operations.with_supervisor()
    } else {
        operations
    };
    Ok(match &settings.systemctl {
        Some(program) => operations.with_systemctl(&program.to_string_lossy()),
        None => operations,
    })
}

fn api_router(state: AppState) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/setup", get(setup_status).post(setup))
        .route("/auth/login", post(login))
        .route("/auth/logout", post(logout))
        .route("/auth/session", get(session))
        .route("/overview", get(overview))
        .route("/stats/top", get(query_stats))
        .route("/stats/clear", post(clear_query_stats))
        .route("/config", get(get_config).put(save_config))
        .route("/config/validate", post(validate_config))
        .route(
            "/config/regex-check",
            post(check_regexes).layer(axum::extract::DefaultBodyLimit::max(REGEX_CHECK_BODY_BYTES)),
        )
        .route("/config/geo-data", get(get_geo_data))
        .route("/config/geo-data/sync", post(sync_geo_data))
        .route(
            "/config/geo-data/builtin",
            get(get_builtin_geosite).post(import_builtin_geosite),
        )
        .route("/config/geo-data/cleanup", post(cleanup_geo_data))
        .route(
            "/config/geo-data/geosite-categories",
            get(get_geosite_categories),
        )
        .route(
            "/config/geo-data/schedule",
            get(get_geo_data_schedule).put(save_geo_data_schedule),
        )
        .route("/geoip/regions", get(get_ip_regions))
        .route("/config/versions", get(config_versions))
        .route("/config/versions/bulk", delete(delete_config_versions))
        .route(
            "/config/versions/{id}",
            get(config_version).delete(delete_config_version),
        )
        .route("/config/versions/{id}/restore", post(restore_config))
        .route("/config/versions/{id}/apply", post(apply_pending_config))
        .route("/config/restart-rollback", post(restart::roll_back))
        .route(
            "/config/restart-with-pending",
            post(restart::restart_with_pending),
        )
        .route("/cache/flush", post(flush_cache))
        .merge(blocklist::routes())
        .merge(diagnostics::routes())
        .merge(querylog::routes())
        .merge(updates::routes())
        .fallback(not_found)
        .with_state(state)
}

async fn health() -> Json<Value> {
    Json(json!({"status": "ok", "version": env!("CARGO_PKG_VERSION")}))
}

async fn setup_status(State(state): State<AppState>) -> AppResult<Json<SetupStatus>> {
    Ok(Json(SetupStatus {
        required: !state
            .database
            .has_users()
            .await
            .map_err(AppError::Internal)?,
    }))
}

async fn setup(
    State(state): State<AppState>,
    ConnectInfo(address): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    jar: CookieJar,
    Json(request): Json<Credentials>,
) -> AppResult<(CookieJar, Json<AuthResponse>)> {
    let client_ip = state.trusted_proxies.client_ip(address.ip(), &headers);
    state.login_limiter.check(client_ip, &request.username)?;
    if state
        .database
        .has_users()
        .await
        .map_err(AppError::Internal)?
    {
        return Err(AppError::Conflict(
            "setup_completed",
            "初始管理员已经创建".to_owned(),
        ));
    }
    let username = validate_username(&request.username)?;
    validate_password(&request.password)?;
    let _permit = state
        .password_slots
        .acquire()
        .await
        .map_err(|_| AppError::Internal(anyhow::anyhow!("密码任务池已关闭")))?;
    let password_hash = hash_password(request.password)
        .await
        .map_err(AppError::Internal)?;
    let user = state
        .database
        .create_first_user(username.clone(), password_hash, unix_timestamp())
        .await
        .map_err(|error| {
            if error.to_string().contains("setup_already_completed") {
                AppError::Conflict("setup_completed", "初始管理员已经创建".to_owned())
            } else {
                AppError::Internal(error)
            }
        })?;
    state.login_limiter.clear(client_ip, &username);
    state
        .database
        .audit(
            Some(username),
            "auth.setup".to_owned(),
            String::new(),
            unix_timestamp(),
        )
        .await
        .map_err(AppError::Internal)?;
    create_authenticated_response(&state, jar, &user).await
}

async fn login(
    State(state): State<AppState>,
    ConnectInfo(address): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    jar: CookieJar,
    Json(request): Json<Credentials>,
) -> AppResult<(CookieJar, Json<AuthResponse>)> {
    let client_ip = state.trusted_proxies.client_ip(address.ip(), &headers);
    // 进入密码校验之前就占住一次尝试；失败时不归还，成功时下面的 clear 归还。
    // Take one attempt before password verification; a failure keeps it and a
    // success returns it through clear below.
    state.login_limiter.reserve(client_ip, &request.username)?;
    let username = validate_username(&request.username).ok();
    let user = match username {
        Some(username) => state
            .database
            .find_user(username)
            .await
            .map_err(AppError::Internal)?,
        None => None,
    };
    let _permit = state
        .password_slots
        .acquire()
        .await
        .map_err(|_| AppError::Internal(anyhow::anyhow!("密码任务池已关闭")))?;
    let encoded = match &user {
        Some(user) => user.password_hash.clone(),
        None => state.dummy_password_hash.to_string(),
    };
    let password_allowed = request.password.len() <= 256;
    let candidate = if password_allowed {
        request.password
    } else {
        "invalid-password-shape".to_owned()
    };
    let password_valid = verify_password(candidate, encoded)
        .await
        .map_err(AppError::Internal)?;
    let Some(user) = user.filter(|_| password_valid && password_allowed) else {
        return Err(AppError::InvalidCredentials);
    };
    state.login_limiter.clear(client_ip, &user.username);
    state
        .database
        .audit(
            Some(user.username.clone()),
            "auth.login".to_owned(),
            String::new(),
            unix_timestamp(),
        )
        .await
        .map_err(AppError::Internal)?;
    create_authenticated_response(&state, jar, &user).await
}

async fn logout(
    State(state): State<AppState>,
    jar: CookieJar,
    headers: HeaderMap,
) -> AppResult<(CookieJar, Json<Value>)> {
    let session = authenticate(&state.database, &jar).await?;
    verify_csrf(&session, &jar, &headers)?;
    if let Some(cookie) = jar.get(SESSION_COOKIE) {
        state
            .database
            .delete_session(token_hash(cookie.value()))
            .await
            .map_err(AppError::Internal)?;
    }
    let jar = clear_auth_cookies(jar, state.secure_cookie);
    Ok((jar, Json(json!({"ok": true}))))
}

async fn session(State(state): State<AppState>, jar: CookieJar) -> AppResult<Json<AuthResponse>> {
    let session = authenticate(&state.database, &jar).await?;
    let csrf_token = jar
        .get(CSRF_COOKIE)
        .map(|cookie| cookie.value().to_owned())
        .filter(|token| token_hash(token) == session.csrf_hash)
        .ok_or(AppError::Unauthorized)?;
    Ok(Json(AuthResponse {
        user: session_user_view(&session),
        csrf_token,
        expires_at: session.expires_at,
    }))
}

async fn get_config(
    State(state): State<AppState>,
    jar: CookieJar,
) -> AppResult<Json<ConfigDocumentResponse>> {
    authenticate(&state.database, &jar).await?;
    let document = state.config.desired().await.map_err(map_config_error)?;
    let pending = state.config.pending().await.map_err(AppError::Internal)?;
    let declared_capabilities = state
        .updates
        .active_capabilities()
        .await
        .unwrap_or_default();
    let pending_status = pending
        .as_ref()
        .map(|summary| match summary.apply_state.as_str() {
            CONFIG_APPLY_FAILED => "failed",
            _ => "pending",
        });
    let (health, active) = tokio::join!(state.control.health(), state.control.active_config());
    if let (Ok(health), Ok(active)) = (&health, &active) {
        restart::note_alive(&state, health, active).await;
    }
    // 连不上时退回看的是正式文件：有待应用版本时它不是这里读到的那份 / While unreachable the rollback looks at the formal
    // file, which is not the document read here when a version is pending
    let (did_not_come_up, rollback, pending_writable) = match (&active, &pending) {
        (Ok(_), _) => (false, None, None),
        (Err(_), None) => {
            let (down, rollback) = restart::unreachable(&state, &document.content).await;
            (down, rollback, None)
        }
        (Err(_), Some(_)) => match state.config.current().await {
            Ok(formal) => {
                let (down, rollback) = restart::unreachable(&state, &formal.content).await;
                let writable = if down && rollback.is_none() {
                    restart::writable_pending(&state, &formal).await.ok()
                } else {
                    None
                };
                (down, rollback, writable)
            }
            Err(_) => (false, None, None),
        },
    };
    let runtime = match active {
        Ok(active) => ConfigRuntimeState {
            restart_rollback: None,
            did_not_come_up: false,
            pending_writable: None,
            restart_pending: active.restart_pending.clone().unwrap_or_default(),
            status: pending_status.unwrap_or(if active.sha256 == document.sha256 {
                "active"
            } else {
                "different"
            }),
            active_sha256: Some(active.sha256),
            generation: Some(active.generation),
            apply_state: pending.as_ref().map_or_else(
                || "active".to_owned(),
                |summary| summary.apply_state.clone(),
            ),
            declared_capabilities: declared_capabilities.clone(),
            pending_error: pending
                .as_ref()
                .and_then(|summary| summary.apply_error.clone()),
        },
        Err(_) => ConfigRuntimeState {
            status: pending_status.unwrap_or("unavailable"),
            active_sha256: None,
            generation: None,
            apply_state: pending.as_ref().map_or_else(
                || "unavailable".to_owned(),
                |summary| summary.apply_state.clone(),
            ),
            declared_capabilities,
            pending_error: pending
                .as_ref()
                .and_then(|summary| summary.apply_error.clone()),
            restart_pending: Vec::new(),
            restart_rollback: rollback,
            did_not_come_up,
            pending_writable,
        },
    };
    let from_rollback = match &pending {
        Some(summary) => restart::rollback_origin(&state, summary.id, &summary.sha256).await,
        None => None,
    };
    Ok(Json(ConfigDocumentResponse {
        content: document.content,
        sha256: document.sha256,
        modified_at: document.modified_at,
        version_id: document.version_id,
        pending: pending.map(|summary| PendingConfigResponse {
            version_id: summary.id,
            sha256: summary.sha256,
            message: summary.message,
            actor: summary.actor,
            created_at: summary.created_at,
            error: summary.apply_error,
            from_rollback,
        }),
        runtime,
    }))
}

async fn overview(
    State(state): State<AppState>,
    jar: CookieJar,
) -> AppResult<Json<OverviewResponse>> {
    authenticate(&state.database, &jar).await?;
    let results = tokio::join!(
        state.control.health(),
        state.control.active_config(),
        state.control.metrics(),
    );
    match results {
        (Ok(health), Ok(active_config), Ok(mut metrics)) => {
            restart::note_alive(&state, &health, &active_config).await;
            state
                .recent_history
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .attach(
                    &mut metrics,
                    unix_timestamp(),
                    i64::try_from(health.started_at_unix).unwrap_or(i64::MAX),
                );
            let snapshot = OverviewResponse {
                health,
                active_config,
                metrics,
                live: true,
                service_active: Some(true),
                captured_at_unix: u64::try_from(unix_timestamp()).unwrap_or_default(),
                trend: load_request_trend(&state).await,
            };
            if let Ok(serialized) = serde_json::to_string(&snapshot)
                && let Err(error) = state
                    .database
                    .set_setting(OVERVIEW_SNAPSHOT_KEY, serialized, unix_timestamp())
                    .await
            {
                tracing::warn!(%error, "无法保存概览运行快照");
            }
            Ok(Json(snapshot))
        }
        (health, active_config, metrics) => {
            if let Ok(Some(serialized)) = state.database.get_setting(OVERVIEW_SNAPSHOT_KEY).await {
                match serde_json::from_str::<OverviewResponse>(&serialized) {
                    Ok(mut snapshot) => {
                        snapshot.live = false;
                        snapshot.service_active = state
                            .operations
                            .service_status()
                            .await
                            .ok()
                            .map(|status| status.active_state == "active");
                        snapshot.trend = load_request_trend(&state).await;
                        return Ok(Json(snapshot));
                    }
                    Err(error) => tracing::warn!(%error, "忽略损坏的概览运行快照"),
                }
            }
            let error = health
                .err()
                .or_else(|| active_config.err())
                .or_else(|| metrics.err())
                .expect("失败分支至少包含一个控制接口错误");
            Err(map_control_error(error))
        }
    }
}

async fn query_stats(
    State(state): State<AppState>,
    jar: CookieJar,
    Query(query): Query<QueryStatsQuery>,
) -> AppResult<Json<QueryStatsSnapshot>> {
    authenticate(&state.database, &jar).await?;
    if !matches!(query.window, 3_600 | 21_600 | 86_400) {
        return Err(AppError::BadRequest(
            "stats_window_invalid",
            "统计窗口仅支持 1、6 或 24 小时".to_owned(),
        ));
    }
    if !(1..=50).contains(&query.limit) {
        return Err(AppError::BadRequest(
            "stats_limit_invalid",
            "排行数量必须在 1 到 50 之间".to_owned(),
        ));
    }
    let snapshot_key = match query.window {
        3_600 => STATS_SNAPSHOT_1H_KEY,
        21_600 => STATS_SNAPSHOT_6H_KEY,
        86_400 => STATS_SNAPSHOT_24H_KEY,
        _ => unreachable!("统计窗口已经验证"),
    };
    match state.control.top_stats(query.window, query.limit).await {
        Ok(mut snapshot) => {
            snapshot.live = true;
            snapshot.captured_at_unix = Some(u64::try_from(unix_timestamp()).unwrap_or_default());
            if let Ok(serialized) = serde_json::to_string(&snapshot)
                && let Err(error) = state
                    .database
                    .set_setting(snapshot_key, serialized, unix_timestamp())
                    .await
            {
                tracing::warn!(%error, "无法保存查询排行快照");
            }
            Ok(Json(snapshot))
        }
        Err(error) => {
            if let Ok(Some(serialized)) = state.database.get_setting(snapshot_key).await {
                match serde_json::from_str::<QueryStatsSnapshot>(&serialized) {
                    Ok(mut snapshot) => {
                        snapshot.live = false;
                        return Ok(Json(snapshot));
                    }
                    Err(snapshot_error) => {
                        tracing::warn!(%snapshot_error, "忽略损坏的查询排行快照");
                    }
                }
            }
            Err(map_control_error(error))
        }
    }
}

async fn clear_query_stats(
    State(state): State<AppState>,
    jar: CookieJar,
    headers: HeaderMap,
) -> AppResult<Json<StatsClearResult>> {
    let session = authenticate(&state.database, &jar).await?;
    verify_csrf(&session, &jar, &headers)?;
    let result = state
        .control
        .clear_stats()
        .await
        .map_err(map_control_error)?;
    // 和清空缓存一样记一条；KixDNS 没清成时上面已经返回，不记 / Recorded as flushing the cache is; when KixDNS did not
    // clear it the handler returned above and nothing is recorded
    state
        .database
        .audit(
            Some(session.username),
            "stats.clear".to_owned(),
            String::new(),
            unix_timestamp(),
        )
        .await
        .map_err(AppError::Internal)?;
    Ok(Json(result))
}

async fn validate_config(
    State(state): State<AppState>,
    jar: CookieJar,
    headers: HeaderMap,
    Json(content): Json<Value>,
) -> AppResult<Json<ValidationResult>> {
    let session = authenticate(&state.database, &jar).await?;
    verify_csrf(&session, &jar, &headers)?;
    let _apply_guard = state.config_apply_lock.lock().await;
    ensure_running_config_supported(&state, &content).await?;
    state
        .control
        .validate(&content)
        .await
        .map(Json)
        .map_err(map_control_error)
}

/// 一次最多查几个正则：页面按这个分批 / At most this many regexes per request; the page batches by it
const MAX_REGEX_CHECKS: usize = 200;
/// 正则检查的请求体上限：200 个内核长度上限（16384 字节）的正则，外加 64 KiB 的 JSON 外壳；页面按它分批，再大的整个不收（413）
/// The body limit of a regex check: 200 regexes at the kernel's length limit (16384 bytes) plus 64 KiB of JSON around them; the
/// page batches by it, and anything larger is refused whole (413)
const REGEX_CHECK_BODY_BYTES: usize =
    MAX_REGEX_CHECKS * crate::regex_check::MAX_REGEX_BYTES + 64 * 1024;
/// 同时最多几个请求在编译正则：别的排队。每个请求一次只编译一个正则，所以占的 CPU 不超过这么多个核，内存不超过这么多个正则展开的大小
/// At most this many requests compile regexes at once, the rest waiting their turn. Each request compiles one regex at a time, so
/// no more cores are busy than this, and no more memory is taken than this many regexes spelled out
const REGEX_CHECK_SLOTS: usize = 2;

#[derive(Debug, Deserialize)]
struct RegexCheckItem {
    kind: crate::regex_check::Kind,
    pattern: String,
}

#[derive(Debug, Deserialize)]
struct RegexCheckRequest {
    patterns: Vec<RegexCheckItem>,
}

/// 和请求里的正则一一对应：内核编得出、编不出（原因和内核的原话，太长的也是） / One per regex of the request: the kernel compiles
/// it, or does not (why, and the kernel's words, one too long included)
#[derive(Debug, Serialize)]
struct RegexCheckResponse {
    answers: Vec<crate::regex_check::Answer>,
}

/// 编辑器里的正则照内核编译一遍（见 `regex_check.rs`）。只读，和「校验」一样要登录、要 CSRF；编译放到阻塞线程上，几个大的不卡住别的请求
/// The editor's regexes compiled as the kernel compiles them (see `regex_check.rs`). Read-only, it takes a session and CSRF as 校验 does;
/// compiling runs on a blocking thread, so a few large ones hold up no other request
async fn check_regexes(
    State(state): State<AppState>,
    jar: CookieJar,
    headers: HeaderMap,
    Json(request): Json<RegexCheckRequest>,
) -> AppResult<Json<RegexCheckResponse>> {
    let session = authenticate(&state.database, &jar).await?;
    verify_csrf(&session, &jar, &headers)?;
    if request.patterns.len() > MAX_REGEX_CHECKS {
        return Err(AppError::BadRequest(
            "regex_check_invalid",
            format!("一次最多查 {MAX_REGEX_CHECKS}\u{a0}个正则"),
        ));
    }
    let items = request
        .patterns
        .into_iter()
        .map(|item| (item.kind, item.pattern))
        .collect();
    let answers = check_patterns(&state.regex_slots, items).await?;
    Ok(Json(RegexCheckResponse { answers }))
}

/// 等到一个位子再编译这一批正则 / Waits for a slot, then compiles this batch of regexes
async fn check_patterns(
    slots: &Semaphore,
    items: Vec<(crate::regex_check::Kind, String)>,
) -> anyhow::Result<Vec<crate::regex_check::Answer>> {
    let _slot = slots.acquire().await.context("正则检查的位子已关闭")?;
    tokio::task::spawn_blocking(move || {
        items
            .iter()
            .map(|(kind, pattern)| crate::regex_check::answer(*kind, pattern))
            .collect()
    })
    .await
    .context("正则检查任务异常结束")
}

async fn save_config(
    State(state): State<AppState>,
    jar: CookieJar,
    headers: HeaderMap,
    Json(request): Json<SaveConfigRequest>,
) -> AppResult<Json<ConfigApplyResponse>> {
    let session = authenticate(&state.database, &jar).await?;
    verify_csrf(&session, &jar, &headers)?;
    let _apply_guard = state.config_apply_lock.lock().await;
    let result = save_candidate(
        &state,
        request.content,
        &request.expected_sha256,
        request.message,
        session.username.clone(),
    )
    .await?;
    state
        .database
        .audit(
            Some(session.username),
            "config.save".to_owned(),
            format!("版本 #{}", result.version_id),
            unix_timestamp(),
        )
        .await
        .map_err(AppError::Internal)?;
    Ok(Json(result))
}

async fn config_versions(
    State(state): State<AppState>,
    jar: CookieJar,
) -> AppResult<Json<VersionsResponse>> {
    authenticate(&state.database, &jar).await?;
    let versions = state.config.versions().await.map_err(AppError::Internal)?;
    Ok(Json(VersionsResponse { versions }))
}

async fn config_version(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    jar: CookieJar,
) -> AppResult<Json<crate::config_store::ConfigVersionDetail>> {
    authenticate(&state.database, &jar).await?;
    state
        .config
        .version(id)
        .await
        .map(Json)
        .map_err(map_config_error)
}

async fn restore_config(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    jar: CookieJar,
    headers: HeaderMap,
    Json(request): Json<ExpectedConfigRequest>,
) -> AppResult<Json<ConfigApplyResponse>> {
    let session = authenticate(&state.database, &jar).await?;
    verify_csrf(&session, &jar, &headers)?;
    let _apply_guard = state.config_apply_lock.lock().await;
    let candidate = state
        .config
        .version_content(id)
        .await
        .map_err(map_config_error)?;
    let result = save_candidate(
        &state,
        candidate,
        &request.expected_sha256,
        format!("恢复为版本 #{id}"),
        session.username.clone(),
    )
    .await?;
    state
        .database
        .audit(
            Some(session.username),
            "config.restore".to_owned(),
            format!("#{id}，生成版本 #{}", result.version_id),
            unix_timestamp(),
        )
        .await
        .map_err(AppError::Internal)?;
    Ok(Json(result))
}

/// 让待应用的版本原地生效：和后台每 5 秒、启动 `KixDNS` 时做的一样，不新建版本，编号和备注都不变。
/// 后台已经让它生效了就照实回「已生效」，不再重载一次；待应用的已经换成别的版本时回冲突。
///
/// Put the pending version into effect in place, as the background reconciler (every 5 seconds and on
/// start) does: no new version, so its number and note stay. When the background already applied it,
/// the answer says so without reloading again; when the pending version is no longer this one, it is a
/// conflict.
async fn apply_pending_config(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    jar: CookieJar,
    headers: HeaderMap,
) -> AppResult<Json<ConfigApplyResponse>> {
    let session = authenticate(&state.database, &jar).await?;
    verify_csrf(&session, &jar, &headers)?;
    let _apply_guard = state.config_apply_lock.lock().await;
    let pending = state.config.pending().await.map_err(AppError::Internal)?;
    let result = match pending {
        Some(summary) if summary.id == id && summary.apply_state == CONFIG_APPLY_PENDING => {
            let content = state
                .config
                .version_content(id)
                .await
                .map_err(map_config_error)?;
            let saved = SaveResult {
                version_id: summary.id,
                sha256: summary.sha256,
            };
            apply_pending_candidate(&state, &content, saved).await?
        }
        None => already_applied(&state, id).await?,
        // 后台刚让这一版试过、没有生效：照它记下的原因说，和应用被拒一样（版本没换，是失败了）
        // The background just tried this version and it did not take: say so with the reason it recorded, as a refusal
        // (the version did not change; it failed)
        Some(summary) if summary.id == id && summary.apply_state == CONFIG_APPLY_FAILED => {
            return Err(AppError::Unprocessable(
                "reload_failed",
                summary
                    .apply_error
                    .unwrap_or_else(|| "KixDNS 没有接受这份配置".to_owned()),
            ));
        }
        Some(_) => return Err(changed_elsewhere()),
    };
    // 只记真的生效了的：KixDNS 连不上、先存着的那次什么都没做，不记
    // Only an apply that took effect is recorded: one deferred because KixDNS was unreachable did nothing
    if result.apply_state == CONFIG_APPLY_APPLIED {
        state
            .database
            .audit(
                Some(session.username),
                "config.apply".to_owned(),
                format!("版本 #{id}"),
                unix_timestamp(),
            )
            .await
            .map_err(AppError::Internal)?;
    }
    Ok(Json(result))
}

/// 和保存撞上别处的版本时同一句话 / The same words as a save that meets another writer's version
fn changed_elsewhere() -> AppError {
    AppError::Conflict(
        "config_conflict",
        "这份配置在别处改过了，先重新读取".to_owned(),
    )
}

/// 没有待应用的版本了：正在用的就是这一版（后台先一步让它生效了）才算已生效，否则是别处换过了。
/// No pending version left: it counts as applied only if the file in use is this version (the background
/// got there first); otherwise the config was changed elsewhere.
async fn already_applied(state: &AppState, id: i64) -> AppResult<ConfigApplyResponse> {
    let current = state.config.current().await.map_err(map_config_error)?;
    if current.version_id != Some(id) {
        return Err(changed_elsewhere());
    }
    // 这一版已经生效了；KixDNS 这会儿连不上也不改变这件事，只是给不出它正在用的配置
    // This version is in effect; KixDNS being unreachable right now does not change that, it only leaves the active config unknown
    Ok(ConfigApplyResponse {
        version_id: id,
        sha256: current.sha256,
        apply_state: CONFIG_APPLY_APPLIED,
        apply_error: None,
        active_config: state.control.active_config().await.ok(),
        validation: None,
    })
}

/// 删了版本以后在后台清掉只有它们在用的数据文件：不拖慢这次删除，等这次请求放开配置锁再读保留的版本
/// After versions are deleted, the data files only they used are removed in the background: the delete is not slowed
/// down, and the retained versions are read once this request lets go of the config lock
fn spawn_clean_up_after_delete(state: &AppState) {
    let state = state.clone();
    tokio::spawn(async move { geo::clean_up_unreferenced(&state, "删除配置版本后").await });
}

async fn delete_config_version(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    jar: CookieJar,
    headers: HeaderMap,
    Json(request): Json<ExpectedConfigRequest>,
) -> AppResult<Json<DeleteConfigVersionResponse>> {
    let session = authenticate(&state.database, &jar).await?;
    verify_csrf(&session, &jar, &headers)?;
    let _apply_guard = state.config_apply_lock.lock().await;
    state
        .config
        .delete_version(id, &request.expected_sha256)
        .await
        .map_err(map_config_error)?;
    spawn_clean_up_after_delete(&state);
    state
        .database
        .audit(
            Some(session.username),
            "config.version.delete".to_owned(),
            format!("版本 #{id}"),
            unix_timestamp(),
        )
        .await
        .map_err(AppError::Internal)?;
    Ok(Json(DeleteConfigVersionResponse { deleted_id: id }))
}

async fn delete_config_versions(
    State(state): State<AppState>,
    jar: CookieJar,
    headers: HeaderMap,
    Json(request): Json<DeleteConfigVersionsRequest>,
) -> AppResult<Json<DeleteConfigVersionsResponse>> {
    let session = authenticate(&state.database, &jar).await?;
    verify_csrf(&session, &jar, &headers)?;
    let _apply_guard = state.config_apply_lock.lock().await;
    let deleted_ids = state
        .config
        .delete_versions(request.ids, &request.expected_sha256)
        .await
        .map_err(map_config_error)?;
    spawn_clean_up_after_delete(&state);
    state
        .database
        .audit(
            Some(session.username),
            "config.version.bulk_delete".to_owned(),
            format!("{} 个版本", deleted_ids.len()),
            unix_timestamp(),
        )
        .await
        .map_err(AppError::Internal)?;
    Ok(Json(DeleteConfigVersionsResponse { deleted_ids }))
}

async fn flush_cache(
    State(state): State<AppState>,
    jar: CookieJar,
    headers: HeaderMap,
) -> AppResult<Json<CacheFlushResult>> {
    let session = authenticate(&state.database, &jar).await?;
    verify_csrf(&session, &jar, &headers)?;
    let result = state
        .control
        .flush_cache()
        .await
        .map_err(map_control_error)?;
    state
        .database
        .audit(
            Some(session.username),
            "cache.flush".to_owned(),
            format!(
                "响应缓存 {} 条、规则缓存 {} 条",
                result.response_entries_before, result.rule_entries_before
            ),
            unix_timestamp(),
        )
        .await
        .map_err(AppError::Internal)?;
    Ok(Json(result))
}

/// 面板自己改配置时以哪份为底：KixDNS 在运行时是当前的配置，没运行时是待应用的那份（没有就是当前的）。
/// 同时给出 `KixDNS` 运行的情况。
/// The config the panel changes on its own: the current one with `KixDNS` running, otherwise the
/// pending one (or the current one without it). `KixDNS`'s running state comes along.
async fn system_config_base(
    state: &AppState,
) -> anyhow::Result<(Result<ActiveConfig, ControlError>, ConfigDocument)> {
    let runtime = state.control.active_config().await;
    let base = if matches!(&runtime, Err(ControlError::Unavailable(_))) {
        state.config.desired().await?
    } else {
        state.config.current().await?
    };
    Ok((runtime, base))
}

/// 面板自己改配置时的说法：改的是什么、配置版本的备注、审计动作和审计详情的开头。
/// How the panel describes a config change it makes on its own: what changed, the version note,
/// the audit action and the start of the audit detail.
struct SystemConfigWrite<'a> {
    /// 内核没接受时说它没接受什么 / What the kernel is said to have refused, when it refuses
    subject: &'a str,
    message: &'a str,
    audit_action: &'a str,
    audit_note: Option<String>,
}

/// 面板自己改一次配置（Geo 数据、拦截列表的更新）：`edit` 改好一份副本并说改没改。KixDNS 在运行时等它热加载，
/// 不接受就退回上一版；没运行时存成待应用的版本。在等的版本（待应用、没有生效的）是用户的，不被顶掉：改动生效以后
/// 同样改在它里面、另存一版顶替它，备注、是谁存的、没有生效的原因照旧；KixDNS 连不上时底本来就是它，改好的就是它的
/// 下一版。调用的一方拿着 `config_apply_lock`。
/// A config change the panel makes on its own (Geo data and blocklist updates): `edit` changes a copy
/// and says whether anything changed. With `KixDNS` running the change waits for its reload and is
/// rolled back when refused; otherwise it is saved as a pending version. The version waiting (pending or refused) is
/// the user's and is not pushed aside: once the change is in effect it is made in that version too, stored as a new one
/// in its place with its note, author and reason for refusal; with `KixDNS` unreachable it is the base already, and the
/// edited copy is its next version. The caller holds `config_apply_lock`.
async fn write_system_config(
    state: &AppState,
    write: &SystemConfigWrite<'_>,
    edit: impl Fn(&mut Value) -> anyhow::Result<bool>,
) -> anyhow::Result<()> {
    let (runtime, previous) = system_config_base(state).await?;
    let mut candidate = previous.content.clone();
    if !edit(&mut candidate)? {
        return Ok(());
    }
    let waiting = match state.config.pending().await? {
        Some(summary) => Some(state.config.version(summary.id).await?),
        None => None,
    };
    let refused = waiting
        .as_ref()
        .is_some_and(|waiting| waiting.summary.apply_state == CONFIG_APPLY_FAILED);

    let (result, carried) = match runtime {
        Ok(before_reload) => {
            let result =
                apply_system_config(state, write, previous, candidate, &before_reload).await?;
            // 改动生效了才带上在等的版本；没生效时它原样留着 / The version waiting is carried along only once the change
            // took; when it did not, the version stays as it was
            let mut carried = None;
            if let Some(mut waiting) = waiting
                && edit(&mut waiting.content)?
            {
                carried = Some(
                    state
                        .config
                        .save_waiting(waiting.content, &waiting.summary)
                        .await?,
                );
            }
            (Some(result), carried)
        }
        // 连不上时底就是在等的版本（见 `system_config_base`），改好的副本就是它的下一版 / Unreachable, the base is the
        // version waiting (see `system_config_base`), and the edited copy is its next version
        Err(ControlError::Unavailable(_)) => match waiting {
            Some(waiting) => (
                None,
                Some(
                    state
                        .config
                        .save_waiting(candidate, &waiting.summary)
                        .await?,
                ),
            ),
            None => (
                Some(
                    state
                        .config
                        .save_pending(
                            candidate,
                            &previous.sha256,
                            format!("{}（待 KixDNS 启动）", write.message),
                            "system".to_owned(),
                        )
                        .await?,
                ),
                None,
            ),
        },
        Err(error) => return Err(anyhow::Error::new(error)),
    };
    let detail = write
        .audit_note
        .iter()
        .cloned()
        .chain(result.map(|result| format!("生成配置版本 #{}", result.version_id)))
        .chain(carried.map(|carried| {
            format!(
                "{}的修改另存为版本 #{}",
                if refused { "没有生效" } else { "待应用" },
                carried.version_id
            )
        }))
        .collect::<Vec<_>>()
        .join("，");
    state
        .database
        .audit(
            None,
            write.audit_action.to_owned(),
            detail,
            unix_timestamp(),
        )
        .await?;
    Ok(())
}

/// `KixDNS` 在运行时让面板自己的改动生效：先校验，写进正式文件、记成已生效，等它热加载；不接受就退回上一版
/// With `KixDNS` running, put the panel's own change into effect: validate, write the formal file and record it as
/// applied, then wait for the reload; when refused, roll back to the previous version
async fn apply_system_config(
    state: &AppState,
    write: &SystemConfigWrite<'_>,
    previous: ConfigDocument,
    candidate: Value,
    before_reload: &ActiveConfig,
) -> anyhow::Result<SaveResult> {
    ensure_running_config_supported(state, &candidate).await?;
    let validation = state.control.validate(&candidate).await?;
    if !validation.valid {
        anyhow::bail!("KixDNS 没有接受{}，仍在用之前的配置", write.subject);
    }
    let result = state
        .config
        .save(
            candidate,
            &previous.sha256,
            write.message.to_owned(),
            "system".to_owned(),
        )
        .await?;
    if let Err(error) = state
        .control
        .wait_for_config(&result.sha256, before_reload.reload_sequence)
        .await
    {
        rollback_config(state, previous.content, &result.sha256, "system").await?;
        anyhow::bail!(
            "KixDNS 没有接受{}，仍在用之前的配置：{}",
            write.subject,
            match &error {
                ControlError::Rejected(refusal) => refusal.to_string(),
                other => reload_failure(other),
            }
        );
    }
    Ok(result)
}

async fn rollback_config(
    state: &AppState,
    previous_content: Value,
    failed_sha256: &str,
    actor: &str,
) -> AppResult<()> {
    let current_sequence = state
        .control
        .active_config()
        .await
        .map_or(0, |active| active.reload_sequence);
    let rollback = state
        .config
        .save(
            previous_content,
            failed_sha256,
            // 和定时更新的版本一起只留最近几个（见 `db.rs` 的 `SCHEDULED_VERSION`） / Kept, like the scheduled updates'
            // versions, only as the latest few (see `SCHEDULED_VERSION` in `db.rs`)
            "应用失败，自动退回上一版".to_owned(),
            actor.to_owned(),
        )
        .await
        .map_err(map_config_error)?;
    state
        .control
        .wait_for_config(&rollback.sha256, current_sequence)
        .await
        .map_err(|error| {
            AppError::Internal(anyhow::anyhow!("自动回滚后 KixDNS 未恢复：{error}"))
        })?;
    state
        .database
        .audit(
            Some(actor.to_owned()),
            "config.auto_rollback".to_owned(),
            format!("生成配置版本 #{}", rollback.version_id),
            unix_timestamp(),
        )
        .await
        .map_err(AppError::Internal)
}

async fn save_candidate(
    state: &AppState,
    content: Value,
    expected_sha256: &str,
    message: String,
    actor: String,
) -> AppResult<ConfigApplyResponse> {
    let result = state
        .config
        .save_pending(content.clone(), expected_sha256, message, actor)
        .await
        .map_err(map_config_error)?;
    apply_pending_candidate(state, &content, result).await
}

async fn apply_pending_candidate(
    state: &AppState,
    content: &Value,
    result: SaveResult,
) -> AppResult<ConfigApplyResponse> {
    let Some(validation) = validate_candidate(state, content, &result).await? else {
        return Ok(pending_response(result.version_id, result.sha256, None));
    };
    activate_candidate(state, result, validation).await
}

async fn validate_candidate(
    state: &AppState,
    content: &Value,
    result: &SaveResult,
) -> AppResult<Option<ValidationResult>> {
    let health = match state.control.health().await {
        Ok(health) => health,
        Err(error) if should_defer_control(&error) => return Ok(None),
        Err(error) => {
            mark_candidate_failed(state, result.version_id, error.to_string()).await?;
            return Err(map_control_error(error));
        }
    };
    if let Err(error) = ensure_config_supported(content, &health.capabilities) {
        let message = error.to_string();
        mark_candidate_failed(state, result.version_id, message.clone()).await?;
        return Err(AppError::Unprocessable(
            "unsupported_config_fields",
            message,
        ));
    }
    let validation = match state.control.validate(content).await {
        Ok(validation) => validation,
        Err(error) if should_defer_control(&error) => return Ok(None),
        Err(error) => {
            mark_candidate_failed(state, result.version_id, error.to_string()).await?;
            return Err(map_control_error(error));
        }
    };
    if !validation.valid {
        mark_candidate_failed(
            state,
            result.version_id,
            "KixDNS 没有接受这份配置，先改好校验里列出的问题",
        )
        .await?;
        ensure_validation_accepted(&validation)?;
    }
    Ok(Some(validation))
}

async fn mark_candidate_failed(
    state: &AppState,
    version_id: i64,
    error: impl Into<String>,
) -> AppResult<()> {
    state
        .config
        .mark_pending_failed(version_id, error)
        .await
        .map_err(AppError::Internal)
}

async fn activate_candidate(
    state: &AppState,
    result: SaveResult,
    validation: ValidationResult,
) -> AppResult<ConfigApplyResponse> {
    let previous = match state.config.current().await {
        Ok(previous) => previous,
        Err(error) => {
            mark_candidate_failed(state, result.version_id, error.to_string()).await?;
            return Err(map_config_error(error));
        }
    };
    let before_reload = match state.control.active_config().await {
        Ok(active) => active,
        Err(error) if should_defer_control(&error) => {
            return Ok(pending_response(
                result.version_id,
                result.sha256,
                Some(validation),
            ));
        }
        Err(error) => {
            mark_candidate_failed(state, result.version_id, error.to_string()).await?;
            return Err(map_control_error(error));
        }
    };
    // 重载是要重启的名单从空变成不空的唯一入口：重载前先记一笔，刚起来的进程启动时的值不会被这次重载盖过去
    // A reload is the only way the list of settings waiting for a restart goes from empty to not: noting the moment before it
    // keeps a freshly started process's starting values from being overtaken by this reload
    if let Ok(health) = state.control.health().await {
        restart::note_alive(state, &health, &before_reload).await;
    }
    // 没被接受时换回的是 KixDNS 正在用的那份 / A refusal puts back the config KixDNS runs
    let running_sha256 = before_reload.sha256.clone();
    state
        .config
        .write_pending(result.version_id)
        .await
        .map_err(map_config_error)?;
    let active_config =
        if before_reload.sha256 == result.sha256 && before_reload.last_reload.success {
            Ok(before_reload)
        } else {
            state
                .control
                .wait_for_config(&result.sha256, before_reload.reload_sequence)
                .await
        };
    let active_config = match active_config {
        Ok(active) => active,
        Err(error) => {
            state
                .config
                .restore_formal(&running_sha256, &previous)
                .await
                .map_err(map_config_error)?;
            let message = format!("{}，仍在用之前的配置", reload_failure(&error));
            mark_candidate_failed(state, result.version_id, message.clone()).await?;
            let (reasons, coded) = match error {
                ControlError::Rejected(refusal) => (refusal.problems, refusal.coded_problems),
                _ => Default::default(),
            };
            return Err(AppError::Refused("reload_failed", message, reasons, coded));
        }
    };
    state
        .config
        .mark_applied(result.version_id)
        .await
        .map_err(map_config_error)?;
    Ok(ConfigApplyResponse {
        version_id: result.version_id,
        sha256: result.sha256,
        apply_state: CONFIG_APPLY_APPLIED,
        apply_error: None,
        active_config: Some(active_config),
        validation: Some(validation),
    })
}

fn pending_response(
    version_id: i64,
    sha256: String,
    validation: Option<ValidationResult>,
) -> ConfigApplyResponse {
    ConfigApplyResponse {
        version_id,
        sha256,
        apply_state: CONFIG_APPLY_PENDING,
        apply_error: None,
        active_config: None,
        validation,
    }
}

fn should_defer_control(error: &ControlError) -> bool {
    matches!(
        error,
        ControlError::Unavailable(_) | ControlError::Unsupported(_)
    )
}

/// 采样间隔。一分钟一次，24 小时约 1440 行，按整点聚合成趋势。
///
/// The sampling interval: once a minute, about 1440 rows a day, aggregated
/// into hourly buckets for the trend.
const METRIC_SAMPLE_INTERVAL_SECONDS: u64 = 60;
/// 趋势最多给 24 个点；桶宽跟着已经采到的时长走，不写死。
///
/// 写死一小时一格是错的：面板刚跑 25 分钟时全部采样落进同一个桶，只有一个点，
/// 连不成线，页面于是一直说「趋势需要至少两次采样」——而采样其实有二十几次，
/// 缺的是第二个桶。桶宽随时长自适应之后，跑满一小时之前也画得出曲线。
///
/// At most 24 points, with the bucket width following the period actually
/// collected rather than being fixed. A fixed hour is wrong: 25 minutes after
/// start every sample lands in one bucket, leaving a single point that cannot
/// form a line, so the page keeps saying the trend needs two samples — when
/// there are two dozen and what is missing is a second bucket. Adapting the
/// width draws a curve well before the first hour is up.
const TREND_BUCKETS: i64 = 24;
/// 桶宽下限就是采样间隔：再细也没有第二个数据点可填。
const MIN_TREND_BUCKET_SECONDS: i64 = METRIC_SAMPLE_INTERVAL_SECONDS.cast_signed();
/// 桶宽上限一小时，对应攒满 24 小时之后的那张图。
const MAX_TREND_BUCKET_SECONDS: i64 = 60 * 60;

/// 按采样覆盖的时长挑一个桶宽，目标是刚好铺满 24 格。
fn trend_bucket_seconds(covered_seconds: i64) -> i64 {
    if covered_seconds <= 0 {
        return MIN_TREND_BUCKET_SECONDS;
    }
    let ideal = (covered_seconds + TREND_BUCKETS - 1) / TREND_BUCKETS;
    ideal.clamp(MIN_TREND_BUCKET_SECONDS, MAX_TREND_BUCKET_SECONDS)
}

fn spawn_metrics_sampler(state: AppState) {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(std::time::Duration::from_secs(
            METRIC_SAMPLE_INTERVAL_SECONDS,
        ));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            ticker.tick().await;
            if let Err(error) = sample_metrics(&state).await {
                // 内核没在跑的时候这里每分钟都会失败，用 debug 免得刷满日志。
                // This fails once a minute while the kernel is down; debug keeps
                // it out of the log.
                tracing::debug!(error = ?error, "指标采样跳过");
            }
        }
    });
}

async fn sample_metrics(state: &AppState) -> anyhow::Result<()> {
    let (health, metrics) = tokio::try_join!(state.control.health(), state.control.metrics())?;
    let captured_at = unix_timestamp();
    let kernel_started_at = i64::try_from(health.started_at_unix).unwrap_or(i64::MAX);
    state
        .recent_history
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .record(captured_at, kernel_started_at, &metrics);
    state
        .database
        .record_metric_sample(MetricSample {
            captured_at,
            kernel_started_at,
            requests_total: i64::try_from(metrics.requests_total).unwrap_or(i64::MAX),
        })
        .await
}

async fn load_request_trend(state: &AppState) -> RequestTrend {
    let now = unix_timestamp();
    // 桶宽要等读到采样才定得下来，所以这里按最宽的情况取数：24 个一小时的桶，
    // 外加左端多读一格——窗口左端那个桶需要一个更早的样本才能求差。多读的部分
    // 落在窗口外时不会产生数据点。
    //
    // The bucket width cannot be known before the samples are read, so this
    // fetches for the widest case — 24 hourly buckets — plus one bucket further
    // back, because the leftmost bucket needs an earlier sample to take a
    // difference against. Anything outside the window yields no point.
    let widest = MAX_TREND_BUCKET_SECONDS * (TREND_BUCKETS + 1);
    match state.database.metric_samples_since(now - widest).await {
        Ok(samples) => build_request_trend(&samples, now),
        Err(error) => {
            tracing::warn!(%error, "无法读取指标采样，趋势留空");
            RequestTrend::default()
        }
    }
}

/// 把累计计数器折算成每个整点桶的请求数。
///
/// 两处必须照顾到，否则画出来的曲线会骗人：
/// 一是内核重启会让计数器归零，靠 `kernel_started_at` 变化识别，
/// 这时只能拿重启后的累计值当本段增量，重启前那一截无从得知；
/// 二是面板自己停过一段时间的话，两次采样之间会跨过好几个桶，
/// 增量按覆盖时长摊到每个桶上，而不是全算在结束的那个桶里——
/// 后者会在图上凭空造出一根尖峰。
///
/// Folds the cumulative counter into per-hour request counts.
///
/// Two cases have to be handled or the curve lies. A kernel restart resets the
/// counter; it is identified by a change in `kernel_started_at`, and the only
/// available estimate for that interval is the post-restart total, with the
/// pre-restart tail unknowable. And when the panel itself was down, one
/// interval spans several buckets; its delta is spread across them in
/// proportion to the time covered rather than charged to the closing bucket,
/// which would invent a spike.
fn build_request_trend(samples: &[MetricSample], now: i64) -> RequestTrend {
    // 覆盖时长从最早那次采样算到现在。第一次采样本身不产生增量，所以真正
    // 能画出来的那段从它开始。
    // The covered period runs from the earliest sample to now. That first sample
    // yields no delta of its own, so the drawable span begins there.
    let covered = samples.first().map_or(0, |first| now - first.captured_at);
    let bucket_seconds = trend_bucket_seconds(covered);
    let window_start = now - bucket_seconds * TREND_BUCKETS;
    let mut buckets = vec![0u64; usize::try_from(TREND_BUCKETS).unwrap_or_default()];
    let mut covered_buckets = vec![false; buckets.len()];
    // 画出来的数据采到哪一刻：落进窗口的最后一段的末尾（窗口到现在为止） / The moment the drawn data runs to: the end of the last
    // interval that lands in the window (which ends now)
    let mut sampled_until = None;

    for pair in samples.windows(2) {
        let (previous, current) = (pair[0], pair[1]);
        if current.captured_at <= previous.captured_at {
            continue;
        }
        let delta = interval_delta(previous, current);
        if spread_interval(
            delta,
            previous.captured_at,
            current.captured_at,
            window_start,
            bucket_seconds,
            &mut buckets,
            &mut covered_buckets,
        ) {
            sampled_until = sampled_until.max(Some(current.captured_at.min(now)));
        }
    }

    let points: Vec<TrendPoint> = buckets
        .iter()
        .enumerate()
        .filter(|(index, _)| covered_buckets[*index])
        .map(|(index, requests)| TrendPoint {
            start_unix: window_start + bucket_seconds * i64::try_from(index).unwrap_or(0),
            requests: *requests,
        })
        .collect();
    let total = points.iter().map(|point| point.requests).sum();
    RequestTrend {
        bucket_seconds,
        points,
        total,
        sampled_until_unix: sampled_until,
    }
}

fn interval_delta(previous: MetricSample, current: MetricSample) -> u64 {
    if current.kernel_started_at != previous.kernel_started_at {
        // 内核重启过，计数器从零重新开始；重启前那一截丢了，只能报重启后的部分。
        // The kernel restarted and the counter began again from zero; the tail
        // before the restart is lost, so only the part after it is reported.
        return u64::try_from(current.requests_total).unwrap_or_default();
    }
    u64::try_from(
        current
            .requests_total
            .saturating_sub(previous.requests_total),
    )
    .unwrap_or_default()
}

/// 返回这一段有没有落进窗口里的哪个桶 / Returns whether the interval landed in any bucket of the window
fn spread_interval(
    delta: u64,
    start: i64,
    end: i64,
    window_start: i64,
    bucket_seconds: i64,
    buckets: &mut [u64],
    covered: &mut [bool],
) -> bool {
    let span = end - start;
    if span <= 0 {
        return false;
    }
    let mut landed = false;
    for (index, bucket) in buckets.iter_mut().enumerate() {
        let offset = bucket_seconds * i64::try_from(index).unwrap_or(0);
        let bucket_start = window_start + offset;
        let bucket_end = bucket_start + bucket_seconds;
        let from = start.max(bucket_start);
        let to = end.min(bucket_end);
        if to <= from {
            continue;
        }
        covered[index] = true;
        landed = true;
        // 按「到这一格为止的累计份额」相减，而不是各算各的再取整。
        //
        // 每格单独 floor(delta * overlap / span) 会各丢一点零头，桶一多就积成
        // 可观的缺口：一段 120 次的增量摊到 16 个格里，每格 7.5 取整成 7，
        // 合计只剩 112。用累计值相减，零头自然落到下一格，合计始终等于 delta。
        //
        // Each bucket's share is the difference of two running totals rather
        // than its own independently floored quotient. Flooring per bucket
        // loses a fraction each time, and with many buckets that accumulates
        // into a visible shortfall: a delta of 120 spread over 16 buckets gives
        // 7.5 each, floors to 7, and totals 112. Taking differences carries the
        // remainder into the next bucket, so the parts always sum to delta.
        let share = scaled(delta, to - start, span) - scaled(delta, from - start, span);
        *bucket = bucket.saturating_add(share);
    }
    landed
}

/// `delta * position / span`，用 128 位算避免中途溢出。
fn scaled(delta: u64, position: i64, span: i64) -> u64 {
    let position = position.clamp(0, span);
    u64::try_from(
        u128::from(delta) * u128::try_from(position).unwrap_or_default()
            / u128::try_from(span).unwrap_or(1),
    )
    .unwrap_or_default()
}

/// Geo 数据和拦截列表的自动更新：每 15 分钟看一次到没到时间，两样一前一后，不同时改配置；每一轮只读一次钟
/// The automatic update of Geo data and blocklists: every 15 minutes it checks whether one is due,
/// running them one after the other so they never change the config at the same time; each round reads the clock once
fn spawn_update_scheduler(state: AppState) {
    tokio::spawn(async move {
        let start = tokio::time::Instant::now() + std::time::Duration::from_mins(1);
        let mut ticker = tokio::time::interval_at(start, std::time::Duration::from_mins(15));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        ticker.tick().await;
        // 第一轮以前先清一次旧数据文件 / Old data files are cleaned up once before the first round
        geo::clean_up_unreferenced(&state, "面板启动后").await;
        loop {
            run_due_schedules(&state, unix_timestamp()).await;
            ticker.tick().await;
        }
    });
}

/// 一轮自动更新：Geo 数据和拦截列表都拿这一轮读到的同一个时间 `now` 判断到没到点，跑了也都记下它。拦截列表要是等 Geo
/// 更新跑完再自己读钟，记下的时间就晚了 Geo 下载花的工夫，第二天同一轮还差这几十秒不到点，又要等下一轮
/// One round of automatic updates: Geo data and blocklists are both checked against the one time `now` this round read,
/// and both record it when they run. Had the blocklists read the clock themselves after the Geo update finished, the time
/// recorded would be later by however long the Geo download took, and the same round the next day would fall those
/// seconds short and wait for the round after
async fn run_due_schedules(state: &AppState, now: i64) {
    if let Err(error) = geo::run_due_geo_schedule(state, now).await {
        tracing::warn!(error = ?error, "Geo 定时更新失败");
    }
    if let Err(error) = blocklist::run_due_blocklist_schedule(state, now).await {
        tracing::warn!(error = ?error, "拦截列表定时更新失败");
    }
}

fn spawn_config_reconciler(state: AppState) {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(std::time::Duration::from_secs(5));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            ticker.tick().await;
            // 没有人开着页面时也记 KixDNS 启动时的设置、起没起来；先看再应用，刚起来的进程启动时的值先记下
            // Record KixDNS's starting settings and whether it came up even with no page open; looked at before applying, so a
            // freshly started process's starting values are noted first
            restart::observe(&state).await;
            if let Err(error) = reconcile_pending(&state).await {
                tracing::warn!(error = ?error, "待应用配置收敛失败");
            }
        }
    });
}

async fn reconcile_pending(state: &AppState) -> anyhow::Result<()> {
    let Some(pending) = state.config.pending().await? else {
        return Ok(());
    };
    if pending.apply_state != CONFIG_APPLY_PENDING {
        return Ok(());
    }
    let _apply_guard = state.config_apply_lock.lock().await;
    apply_waiting_locked(state).await.map(|_| ())
}

/// 拿着配置锁时那一下应用了哪个版本、结果怎样（`applied`、`pending`、`failed`）；重启回来时系统页照它说
///
/// Which version an apply under the config lock took up and how it went (`applied`, `pending`, `failed`); the system page
/// says so on return from a restart
#[derive(Debug, Serialize)]
pub(crate) struct WaitingApplied {
    version_id: i64,
    apply_state: &'static str,
    /// 退回写下的版本：页面不报它的编号 / A version a rollback wrote: pages give no number for it
    #[serde(skip_serializing_if = "Option::is_none")]
    from_rollback: Option<restart::RollbackOrigin>,
}

/// 拿着配置锁时应用还在等的待应用版本（重启前那一下也用它） / Apply the version still pending while the config lock is held
/// (also used just before a restart)
async fn apply_waiting_locked(state: &AppState) -> anyhow::Result<Option<WaitingApplied>> {
    let Some(pending) = state.config.pending().await? else {
        return Ok(None);
    };
    if pending.apply_state != CONFIG_APPLY_PENDING {
        return Ok(None);
    }
    let content = state.config.version(pending.id).await?.content;
    let from_rollback = restart::rollback_origin(state, pending.id, &pending.sha256).await;
    let result = SaveResult {
        version_id: pending.id,
        sha256: pending.sha256,
    };
    let apply_state = match apply_pending_candidate(state, &content, result).await {
        Ok(response) => response.apply_state,
        Err(error) => {
            tracing::warn!(error = ?error, "待应用配置应用失败");
            // 只有记成没有生效的才报没有生效；别的出错它还在等，之后照常应用 / Reported as refused only when recorded
            // so; on any other error it is still waiting and is applied later as usual
            let recorded = state.config.pending().await.ok().flatten();
            if recorded.is_some_and(|summary| {
                summary.id == pending.id && summary.apply_state == CONFIG_APPLY_FAILED
            }) {
                CONFIG_APPLY_FAILED
            } else {
                CONFIG_APPLY_PENDING
            }
        }
    };
    Ok(Some(WaitingApplied {
        version_id: pending.id,
        apply_state,
        from_rollback,
    }))
}

async fn ensure_running_config_supported(state: &AppState, content: &Value) -> AppResult<()> {
    let health = state.control.health().await.map_err(map_control_error)?;
    ensure_config_supported(content, &health.capabilities)
        .map_err(|error| AppError::Unprocessable("unsupported_config_fields", error.to_string()))
}

fn ensure_validation_accepted(validation: &ValidationResult) -> AppResult<()> {
    if validation.valid {
        Ok(())
    } else {
        Err(AppError::Unprocessable(
            "config_validation_failed",
            "KixDNS 没有接受这份配置，先改好校验里列出的问题".to_owned(),
        ))
    }
}

async fn create_authenticated_response(
    state: &AppState,
    jar: CookieJar,
    user: &UserRecord,
) -> AppResult<(CookieJar, Json<AuthResponse>)> {
    let (session_token, csrf_token, expires_at) = issue_session(&state.database, user)
        .await
        .map_err(AppError::Internal)?;
    let jar = jar
        .add(auth_cookie(
            SESSION_COOKIE,
            session_token,
            true,
            state.secure_cookie,
        ))
        .add(auth_cookie(
            CSRF_COOKIE,
            csrf_token.clone(),
            false,
            state.secure_cookie,
        ));
    Ok((
        jar,
        Json(AuthResponse {
            user: UserView {
                id: user.id,
                username: user.username.clone(),
            },
            csrf_token,
            expires_at,
        }),
    ))
}

fn auth_cookie(
    name: &'static str,
    value: String,
    http_only: bool,
    secure: bool,
) -> Cookie<'static> {
    Cookie::build((name, value))
        .path("/")
        .http_only(http_only)
        .same_site(SameSite::Strict)
        .secure(secure)
        .max_age(Duration::seconds(SESSION_SECONDS))
        .build()
}

fn clear_auth_cookies(jar: CookieJar, secure: bool) -> CookieJar {
    [SESSION_COOKIE, CSRF_COOKIE]
        .into_iter()
        .fold(jar, |jar, name| {
            jar.remove(
                Cookie::build((name, ""))
                    .path("/")
                    .secure(secure)
                    .max_age(Duration::ZERO)
                    .build(),
            )
        })
}

fn session_user_view(session: &SessionRecord) -> UserView {
    UserView {
        id: session.user_id,
        username: session.username.clone(),
    }
}

fn map_config_error(error: ConfigError) -> AppError {
    match error {
        ConfigError::NotFound => {
            AppError::NotFound("config_not_found", "配置文件不存在".to_owned())
        }
        ConfigError::Conflict => AppError::Conflict(
            "config_conflict",
            "这份配置在别处改过了，先重新读取".to_owned(),
        ),
        ConfigError::ActiveVersion => AppError::Conflict(
            "config_version_active",
            "正在用的版本不能删除：先恢复别的版本".to_owned(),
        ),
        ConfigError::Invalid(message) => AppError::BadRequest("config_invalid", message),
        ConfigError::Internal(error) => AppError::Internal(error),
    }
}

fn map_control_error(error: ControlError) -> AppError {
    match error {
        ControlError::Rejected(refusal) => AppError::Refused(
            "kixdns_rejected",
            refusal.message,
            refusal.problems,
            refusal.coded_problems,
        ),
        ControlError::Unavailable(message) => AppError::ServiceUnavailable(
            "kixdns_unavailable",
            normalize_control_unavailable_message(&message),
        ),
        ControlError::Protocol(message) | ControlError::TooLarge(message) => {
            AppError::ServiceUnavailable("kixdns_protocol_error", message)
        }
        ControlError::Unsupported(message) => {
            AppError::NotFound("kixdns_capability_unsupported", message)
        }
        ControlError::NotReloaded(message) => {
            AppError::ServiceUnavailable("kixdns_not_reloaded", message)
        }
    }
}

/// 新配置没生效的原因，一句话：没接受（带内核给的原因）、没及时确认、已停止，其余照错误本身说。
/// Why a new config did not take, in one phrase: not accepted (with the kernel's reason), not
/// confirmed in time, stopped; anything else as the error itself says.
fn reload_failure(error: &ControlError) -> String {
    match error {
        ControlError::Rejected(reason) => format!("KixDNS 没有接受这份配置：{reason}"),
        ControlError::Unavailable(message) => normalize_control_unavailable_message(message),
        other => other.to_string(),
    }
}

// 控制接口的套接字不在就是 KixDNS 停了（错误号正好是 2，不是 24、28 这样开头是 2 的）；已经以 KixDNS 开头的句子照原样；其余说连不上。
// A missing control socket means KixDNS has stopped (error number exactly 2, not 24, 28 or another starting with 2);
// sentences already naming KixDNS stay as they are; anything else says it could not be reached.
fn normalize_control_unavailable_message(message: &str) -> String {
    if message.contains("No such file")
        || message.contains("(os error 2)")
        || message.contains("找不到指定的文件")
    {
        "KixDNS 已停止".to_owned()
    } else if message.starts_with("KixDNS") {
        message.to_owned()
    } else {
        format!("连不上 KixDNS：{message}")
    }
}

fn default_stats_window() -> u64 {
    86_400
}

fn default_stats_limit() -> usize {
    20
}

fn map_geo_data_error(error: GeoDataError) -> AppError {
    match error {
        GeoDataError::Invalid(message) => AppError::BadRequest("geo_data_invalid", message),
        error @ GeoDataError::Download { .. } => {
            AppError::Unprocessable("geo_data_download_failed", error.to_string())
        }
        GeoDataError::Internal(error) => AppError::Internal(error),
    }
}

fn map_blocklist_error(error: GeoDataError) -> AppError {
    match error {
        GeoDataError::Invalid(message) => AppError::BadRequest("blocklist_invalid", message),
        error @ GeoDataError::Download { .. } => {
            AppError::Unprocessable("blocklist_download_failed", error.to_string())
        }
        GeoDataError::Internal(error) => AppError::Internal(error),
    }
}

fn map_operation_error(error: OperationError) -> AppError {
    match error {
        OperationError::Invalid(message) => AppError::BadRequest("operation_invalid", message),
        #[cfg(not(unix))]
        OperationError::Unsupported => {
            AppError::ServiceUnavailable("operation_unsupported", "当前平台不支持此操作".to_owned())
        }
        OperationError::Failed(message) => {
            AppError::ServiceUnavailable("operation_failed", message)
        }
    }
}

fn map_update_error(error: UpdateError) -> AppError {
    match error {
        UpdateError::Invalid(message) => AppError::BadRequest("update_invalid", message),
        UpdateError::Network(message) => {
            AppError::ServiceUnavailable("update_network_error", message)
        }
        // 带上「更新包没通过校验：」的开头：里面的原因（「超过 128 MiB」「校验值不对…」）单独读不出是哪件事
        // Keep the 更新包没通过校验 opening: the reasons inside (超过 128 MiB, 校验值不对…) do not say on their own what failed
        error @ UpdateError::Verification(_) => {
            AppError::Unprocessable("update_verification_failed", error.to_string())
        }
        UpdateError::Install(message) => {
            AppError::ServiceUnavailable("update_install_failed", message)
        }
        UpdateError::IncompatibleConfig(message) => {
            AppError::Unprocessable("unsupported_config_fields", message)
        }
        UpdateError::Conflict(message) => AppError::Conflict("update_conflict", message),
        UpdateError::Unsupported => {
            AppError::ServiceUnavailable("update_unsupported", "当前平台不支持自动更新".to_owned())
        }
    }
}

async fn not_found() -> AppError {
    AppError::NotFound("not_found", "端点不存在".to_owned())
}

async fn security_headers(request: Request<Body>, next: Next) -> Response {
    let is_api = request.uri().path().starts_with("/api/");
    let is_asset = request.uri().path().starts_with("/assets/");
    let mut response = next.run(request).await;
    let is_html = response
        .headers()
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.starts_with("text/html"));
    let headers = response.headers_mut();
    headers.insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    headers.insert("x-frame-options", HeaderValue::from_static("DENY"));
    headers.insert(REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    headers.insert(
        CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(
            "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; connect-src 'self'; frame-ancestors 'none'; base-uri 'self'; form-action 'self'",
        ),
    );
    if is_api {
        headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    } else if is_asset && !is_html {
        // Vite 输出到 assets/ 的文件名带内容哈希，内容一变名字就变，可以永久缓存。
        // Vite names everything under assets/ by content hash, so a changed file
        // gets a new name and the old one can be cached for good.
        headers.insert(
            CACHE_CONTROL,
            HeaderValue::from_static("public, max-age=31536000, immutable"),
        );
    } else {
        // index.html 和 SPA 回退每次都要回服务端确认。更新会整目录换掉静态文件，
        // 旧分块随之删除；缓存住的旧 index.html 会让页面去加载已不存在的分块。
        // assets/ 下找不到的文件也走到这里：回退给的是 index.html，不能当成资源长期缓存。
        // index.html and the SPA fallback are revalidated on every load. An
        // update swaps the whole static directory and deletes the old chunks, so
        // a cached old index.html would send the page after chunks that are gone.
        // A missing file under assets/ lands here too: the fallback answers with
        // index.html, which must not be cached as though it were the asset.
        headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    }
    response
}

async fn shutdown_signal() {
    let ctrl_c = async {
        if let Err(error) = tokio::signal::ctrl_c().await {
            tracing::error!(%error, "监听 Ctrl+C 失败");
        }
    };

    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(error) => tracing::error!(%error, "监听 SIGTERM 失败"),
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = ctrl_c => {},
        () = terminate => {},
    }
}

#[cfg(test)]
#[path = "app/tests.rs"]
mod tests;
