use std::net::{Ipv4Addr, SocketAddr};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::ConnectInfo;
use axum::http::header::{
    CACHE_CONTROL, CONTENT_SECURITY_POLICY, CONTENT_TYPE, COOKIE, SET_COOKIE,
};
use axum::http::{Request, StatusCode};
use futures_util::future::BoxFuture;
use serde_json::Value;
use tempfile::{TempDir, tempdir};
use tower::ServiceExt;

use super::{
    AppSettings, MetricSample, build_app, build_request_trend, ensure_validation_accepted,
    trend_bucket_seconds,
};
use crate::control::ValidationResult;

struct AuthenticatedApp {
    directory: TempDir,
    app: Router,
    cookies: String,
    csrf_token: String,
}

async fn test_app() -> (TempDir, Router) {
    let directory = tempdir().unwrap();
    let app = build_app(app_settings(&directory)).await.unwrap();
    (directory, app)
}

/// 测试面板的设置：路径都在给定目录下，配置文件、网页和假的 systemctl 已经备好
/// A test panel's settings: every path under the given directory, with the config file, the web root and a fake
/// systemctl in place
fn app_settings(directory: &TempDir) -> AppSettings {
    let config_path = directory.path().join("pipeline.json");
    std::fs::write(&config_path, "{\"pipelines\":[]}").unwrap();
    let web_root = directory.path().join("web");
    std::fs::create_dir(&web_root).unwrap();
    std::fs::write(web_root.join("index.html"), "<main>KixDNS Panel</main>").unwrap();
    // 假的 systemctl：照目录里的 unit-state 回答，没有就是停着 / A fake systemctl: answers from unit-state in the directory,
    // stopped when there is none
    let systemctl = directory.path().join("systemctl");
    std::fs::write(
        &systemctl,
        "#!/bin/sh\ncat \"$(dirname \"$0\")/unit-state\" 2>/dev/null || printf 'ActiveState=inactive\\nSubState=dead\\nMainPID=0\\n'\n",
    )
    .unwrap();
    std::fs::set_permissions(
        &systemctl,
        std::os::unix::fs::PermissionsExt::from_mode(0o755),
    )
    .unwrap();
    AppSettings {
        systemctl: Some(systemctl),
        bind: "127.0.0.1:0".parse().unwrap(),
        database_path: directory.path().join("panel.db"),
        querylog_dir: None,
        config_path,
        control_socket: directory.path().join("admin.sock"),
        service_unit: "kixdns.service".to_owned(),
        service_helper_socket: directory.path().join("helper.sock"),
        service_pidfile: None,
        service_log: None,
        container: None,
        panel_release_api: None,
        diagnostic_server: "127.0.0.1:53".parse().unwrap(),
        kernel_repository: "tuoro/kixdns".to_owned(),
        installed_source: None,
        installed_commit: None,
        installed_source_id: None,
        panel_installed_commit: None,
        panel_installed_release: None,
        kixdns_binary: directory.path().join("kixdns"),
        kixdns_versions: directory.path().join("versions"),
        bundled_metadata: directory.path().join("bundle"),
        github_token_path: directory.path().join("github-token"),
        geo_data_path: directory.path().join("geo"),
        builtin_geosite: None,
        web_root,
        secure_cookie: false,
        // 面板在本机反向代理后面的部署：回环地址是可信代理 / A deployment behind a local reverse proxy: loopback is trusted
        trusted_proxies: "127.0.0.1/32,::1/128".parse().unwrap(),
    }
}

async fn authenticated_app() -> AuthenticatedApp {
    let (directory, app) = test_app().await;
    let mut request = Request::post("/api/v1/setup")
        .header(CONTENT_TYPE, "application/json")
        .body(Body::from(
            r#"{"username":"admin","password":"a-secure-password"}"#,
        ))
        .unwrap();
    request
        .extensions_mut()
        .insert(ConnectInfo(SocketAddr::from((Ipv4Addr::LOCALHOST, 42_000))));
    let response = app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers().get(CACHE_CONTROL).unwrap(), "no-store");
    assert!(
        response
            .headers()
            .get(CONTENT_SECURITY_POLICY)
            .unwrap()
            .to_str()
            .unwrap()
            .contains("frame-ancestors 'none'")
    );
    let set_cookies = response
        .headers()
        .get_all(SET_COOKIE)
        .iter()
        .map(|value| value.to_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    let cookies = set_cookies
        .iter()
        .map(|value| value.split(';').next().unwrap())
        .collect::<Vec<_>>()
        .join("; ");
    assert!(cookies.contains("kixdns_session="));
    assert!(cookies.contains("kixdns_csrf="));
    let session_cookie = set_cookies
        .iter()
        .find(|value| value.starts_with("kixdns_session="))
        .unwrap();
    let csrf_cookie = set_cookies
        .iter()
        .find(|value| value.starts_with("kixdns_csrf="))
        .unwrap();
    assert!(session_cookie.contains("HttpOnly"));
    assert!(session_cookie.contains("SameSite=Strict"));
    assert!(csrf_cookie.contains("SameSite=Strict"));
    assert!(!csrf_cookie.contains("HttpOnly"));
    let payload: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let csrf_token = payload["csrf_token"].as_str().unwrap().to_owned();
    AuthenticatedApp {
        directory,
        app,
        cookies,
        csrf_token,
    }
}

#[tokio::test]
async fn login_rejects_invalid_credentials_without_session_cookie() {
    let context = authenticated_app().await;

    for credentials in [
        r#"{"username":"missing-user","password":"a-secure-password"}"#,
        r#"{"username":"admin","password":"wrong-password"}"#,
    ] {
        let mut request = Request::post("/api/v1/auth/login")
            .header(CONTENT_TYPE, "application/json")
            .body(Body::from(credentials))
            .unwrap();
        request
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::from((Ipv4Addr::LOCALHOST, 42_001))));

        let response = context.app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(response.headers().get_all(SET_COOKIE).iter().count(), 0);

        let payload: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 64 * 1024).await.unwrap())
                .unwrap();
        assert_eq!(payload["error"]["code"], "invalid_credentials");
        assert_eq!(payload["error"]["message"], "用户名或密码错误");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn parallel_wrong_logins_cannot_outrun_the_rate_limit() {
    let context = authenticated_app().await;
    let mut attempts = tokio::task::JoinSet::new();
    for _ in 0..40 {
        let app = context.app.clone();
        attempts.spawn(async move {
            let mut request = Request::post("/api/v1/auth/login")
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(
                    r#"{"username":"admin","password":"wrong-password"}"#,
                ))
                .unwrap();
            request
                .extensions_mut()
                .insert(ConnectInfo(SocketAddr::from((Ipv4Addr::LOCALHOST, 42_002))));
            app.oneshot(request).await.unwrap().status()
        });
    }
    let mut verified = 0;
    let mut limited = 0;
    while let Some(status) = attempts.join_next().await {
        match status.unwrap() {
            StatusCode::UNAUTHORIZED => verified += 1,
            StatusCode::TOO_MANY_REQUESTS => limited += 1,
            other => panic!("unexpected status {other}"),
        }
    }

    // 五次预算必须在进入密码校验前就占住，并发请求不能一起挤过检查。
    // The five-attempt budget is reserved before password verification, so
    // parallel requests cannot all slip past the check together.
    assert_eq!(
        verified, 5,
        "{verified} guesses reached password verification"
    );
    assert_eq!(limited, 35);
}

#[tokio::test]
async fn ipv6_clients_in_one_slash_64_share_one_login_budget() {
    let context = authenticated_app().await;
    let mut statuses = Vec::new();
    for host in 1..=6_u16 {
        let mut request = Request::post("/api/v1/auth/login")
            .header(CONTENT_TYPE, "application/json")
            .body(Body::from(
                r#"{"username":"admin","password":"wrong-password"}"#,
            ))
            .unwrap();
        let address = std::net::Ipv6Addr::new(0x2001, 0xdb8, 0, 1, 0, 0, 0, host);
        request
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::from((address, 42_003))));
        statuses.push(context.app.clone().oneshot(request).await.unwrap().status());
    }

    assert_eq!(statuses[..5], [StatusCode::UNAUTHORIZED; 5]);
    assert_eq!(statuses[5], StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
async fn a_username_spray_from_one_address_does_not_lock_out_the_admin() {
    let context = authenticated_app().await;
    let login = |username: String, password: &str, octet: u8| {
        let mut request = Request::post("/api/v1/auth/login")
            .header(CONTENT_TYPE, "application/json")
            .body(Body::from(
                serde_json::json!({"username": username, "password": password}).to_string(),
            ))
            .unwrap();
        request
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::from((
                Ipv4Addr::new(203, 0, 113, octet),
                42_004,
            ))));
        context.app.clone().oneshot(request)
    };

    let mut statuses = Vec::new();
    for index in 0..21 {
        statuses.push(
            login(format!("guess-{index}"), "wrong-password", 9)
                .await
                .unwrap()
                .status(),
        );
    }
    // 喷洒的那个地址用完自己的用户名预算后被拒绝。
    // The spraying address is refused once its username budget is spent.
    assert_eq!(statuses[..20], [StatusCode::UNAUTHORIZED; 20]);
    assert_eq!(statuses[20], StatusCode::TOO_MANY_REQUESTS);

    // 别的地址上的管理员照常登录。
    // The admin on another address still logs in.
    let response = login("admin".to_owned(), "a-secure-password", 10)
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
}

/// 经可信代理登录一次：`forwarded` 为 `None` 时不带 X-Forwarded-For / One login through a trusted proxy; no X-Forwarded-For
/// when `forwarded` is `None`
async fn login_from(
    context: &AuthenticatedApp,
    peer: SocketAddr,
    forwarded: Option<&[u8]>,
    password: &str,
) -> StatusCode {
    let mut request = Request::post("/api/v1/auth/login").header(CONTENT_TYPE, "application/json");
    if let Some(forwarded) = forwarded {
        request = request.header(
            "x-forwarded-for",
            axum::http::HeaderValue::from_bytes(forwarded).unwrap(),
        );
    }
    let mut request = request
        .body(Body::from(
            serde_json::json!({"username": "admin", "password": password}).to_string(),
        ))
        .unwrap();
    request.extensions_mut().insert(ConnectInfo(peer));
    context.app.clone().oneshot(request).await.unwrap().status()
}

// 双栈监听、nginx 从 127.0.0.1 连进来时，对端是 ::ffff:127.0.0.1：它照样是可信代理，攻击者五次错误密码锁不住同一个
// 代理后面的管理员
// On a dual-stack bind with nginx connecting from 127.0.0.1, the peer is ::ffff:127.0.0.1: it is still a trusted proxy,
// and an attacker's five wrong passwords cannot lock out the admin behind the same proxy
#[tokio::test]
async fn a_lockout_through_a_mapped_proxy_address_stays_with_the_attacker() {
    let context = authenticated_app().await;
    let proxy = SocketAddr::from((Ipv4Addr::LOCALHOST.to_ipv6_mapped(), 42_005));
    let attacker = Some(&b"203.0.113.9"[..]);
    for _ in 0..5 {
        let status = login_from(&context, proxy, attacker, "wrong-password").await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }
    let status = login_from(&context, proxy, attacker, "wrong-password").await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    let status = login_from(&context, proxy, Some(b"198.51.100.7"), "a-secure-password").await;
    assert_eq!(status, StatusCode::OK);
}

// 攻击者在 X-Forwarded-For 左边塞一个非 ASCII 字节：仍然算它自己的地址，既换不来一份新的五次预算，也锁不住直接从
// 本机登录的人
// An attacker putting a non-ASCII byte on the left of X-Forwarded-For is still counted under its own address: that
// neither buys a fresh five-attempt budget nor locks out someone signing in on the host itself
#[tokio::test]
async fn a_non_ascii_byte_in_forwarded_for_stays_with_the_attacker() {
    let context = authenticated_app().await;
    let proxy = SocketAddr::from((Ipv4Addr::LOCALHOST, 42_006));
    let junk = Some(&b"\xff, 203.0.113.9"[..]);
    for _ in 0..5 {
        let status = login_from(&context, proxy, junk, "wrong-password").await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }
    let status = login_from(&context, proxy, Some(b"203.0.113.9"), "wrong-password").await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    let status = login_from(&context, proxy, None, "a-secure-password").await;
    assert_eq!(status, StatusCode::OK);
}

/// 把一组用户名和密码发到 `path`（setup 或 login），返回状态码 / Posts a username and password to `path` (setup or login)
/// and returns the status
async fn post_credentials(app: &Router, path: &str, username: &str, password: &str) -> StatusCode {
    let mut request = Request::post(path)
        .header(CONTENT_TYPE, "application/json")
        .body(Body::from(
            serde_json::json!({"username": username, "password": password}).to_string(),
        ))
        .unwrap();
    request
        .extensions_mut()
        .insert(ConnectInfo(SocketAddr::from((Ipv4Addr::LOCALHOST, 42_005))));
    app.clone().oneshot(request).await.unwrap().status()
}

/// argon2 0.5 写进数据库的管理员照样登录、错的密码照样不行；忘记密码时 reset-admin 之后重新创建的管理员也能登录
/// An administrator written to the database by argon2 0.5 still logs in and a wrong password still fails; after a
/// forgotten password, the administrator created again after reset-admin logs in too
#[tokio::test]
async fn an_admin_hashed_by_argon2_0_5_logs_in_and_reset_admin_starts_over() {
    // origin/main 上 argon2 0.5.3 的 auth::hash_password 算出的，密码是 a-password-from-argon2-0.5
    // Computed by auth::hash_password with argon2 0.5.3 on origin/main; the password is a-password-from-argon2-0.5
    const ARGON2_0_5_HASH: &str = "$argon2id$v=19$m=19456,t=2,p=1$yJd0E76PaV6hxRi9Vnnr5w$siGoi+oTw0WtXtZUkLpOBpl7jwcmOoB5EWatuvKf4k8";
    let (directory, app) = test_app().await;
    let database_path = directory.path().join("panel.db");
    crate::db::Database::open(database_path.clone())
        .await
        .unwrap()
        .create_first_user("admin".to_owned(), ARGON2_0_5_HASH.to_owned(), 1)
        .await
        .unwrap();
    let login =
        |username, password| post_credentials(&app, "/api/v1/auth/login", username, password);

    assert_eq!(
        login("admin", "a-password-from-argon2-0.5").await,
        StatusCode::OK
    );
    assert_eq!(
        login("admin", "a-password-from-argon2-0.6").await,
        StatusCode::UNAUTHORIZED
    );

    assert_eq!(crate::reset_admins(database_path).await.unwrap(), 1);
    assert_eq!(
        login("admin", "a-password-from-argon2-0.5").await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        post_credentials(&app, "/api/v1/setup", "admin", "a-fresh-password").await,
        StatusCode::OK
    );
    assert_eq!(login("admin", "a-fresh-password").await, StatusCode::OK);
    assert_eq!(
        login("admin", "a-password-from-argon2-0.5").await,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn setup_issues_session_and_write_requires_csrf() {
    let context = authenticated_app().await;

    let unauthorized = context
        .app
        .clone()
        .oneshot(Request::get("/api/v1/config").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);

    let updates = context
        .app
        .clone()
        .oneshot(
            Request::get("/api/v1/updates/status")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(updates.status(), StatusCode::UNAUTHORIZED);

    let panel_update_status = context
        .app
        .clone()
        .oneshot(
            Request::get("/api/v1/panel-update")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(panel_update_status.status(), StatusCode::UNAUTHORIZED);

    let panel_update_without_csrf = context
        .app
        .clone()
        .oneshot(
            Request::post("/api/v1/panel-update")
                .header(COOKIE, context.cookies.clone())
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(panel_update_without_csrf.status(), StatusCode::FORBIDDEN);

    let forbidden = context
        .app
        .clone()
        .oneshot(
            Request::put("/api/v1/config")
                .header(CONTENT_TYPE, "application/json")
                .header(COOKIE, context.cookies.clone())
                .body(Body::from(
                    r#"{"content":{"pipelines":[]},"expected_sha256":"invalid"}"#,
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(forbidden.status(), StatusCode::FORBIDDEN);

    let logout = context
        .app
        .clone()
        .oneshot(
            Request::post("/api/v1/auth/logout")
                .header(COOKIE, context.cookies)
                .header("x-csrf-token", context.csrf_token)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(logout.status(), StatusCode::OK);
    assert_eq!(logout.headers().get_all(SET_COOKIE).iter().count(), 2);

    let deep_link = context
        .app
        .clone()
        .oneshot(Request::get("/config").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(deep_link.status(), StatusCode::OK);
    assert!(deep_link.headers().contains_key(CONTENT_SECURITY_POLICY));
    let body = to_bytes(deep_link.into_body(), 64 * 1024).await.unwrap();
    assert_eq!(body.as_ref(), b"<main>KixDNS Panel</main>");

    let unknown_api = context
        .app
        .oneshot(
            Request::get("/api/v1/not-an-endpoint")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unknown_api.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        unknown_api.headers().get(CONTENT_TYPE).unwrap(),
        "application/json"
    );
}

#[tokio::test]
async fn index_is_revalidated_while_hashed_assets_stay_cached() {
    // 更新会整目录换掉静态文件，旧的带哈希分块随之消失。index.html 被缓存的话，
    // 开着的标签页会继续引用已经不存在的分块，下一次切换页面就加载失败。
    // An update swaps the whole static directory and the old hashed chunks go
    // with it. A cached index.html keeps an open tab pointing at chunks that no
    // longer exist, and its next route change fails to load.
    let (directory, app) = test_app().await;
    let assets = directory.path().join("web/assets");
    std::fs::create_dir(&assets).unwrap();
    std::fs::write(assets.join("index-3f9a1c.js"), "export {}").unwrap();

    for path in ["/", "/index.html", "/config"] {
        let response = app
            .clone()
            .oneshot(Request::get(path).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        assert_eq!(
            response.headers().get(CACHE_CONTROL).unwrap(),
            "no-cache",
            "{path} 每次都要向服务端确认 / must be revalidated every time"
        );
    }

    let response = app
        .clone()
        .oneshot(
            Request::get("/assets/index-3f9a1c.js")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    // 文件名带内容哈希，内容变了名字就变，可以长期缓存。
    // The name carries a content hash and changes with the content, so it may be cached for good.
    assert_eq!(
        response.headers().get(CACHE_CONTROL).unwrap(),
        "public, max-age=31536000, immutable"
    );

    // 已被删掉的分块落到 SPA 回退上拿到的是 index.html，绝不能被当成资源长期缓存。
    // A deleted chunk falls through to the SPA fallback and gets index.html,
    // which must never be cached as if it were the asset.
    let response = app
        .oneshot(
            Request::get("/assets/index-0ld000.js")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.headers().get(CACHE_CONTROL).unwrap(), "no-cache");
}

#[tokio::test]
async fn github_token_settings_require_authentication_and_csrf() {
    let context = authenticated_app().await;
    let unauthorized = context
        .app
        .clone()
        .oneshot(
            Request::get("/api/v1/settings/github-token")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);

    let forbidden = context
        .app
        .clone()
        .oneshot(
            Request::put("/api/v1/settings/github-token")
                .header(CONTENT_TYPE, "application/json")
                .header(COOKIE, context.cookies.clone())
                .body(Body::from(r#"{"token":"github_pat_example"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(forbidden.status(), StatusCode::FORBIDDEN);

    let status = context
        .app
        .oneshot(
            Request::get("/api/v1/settings/github-token")
                .header(COOKIE, context.cookies)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(status.status(), StatusCode::OK);
    let payload: Value =
        serde_json::from_slice(&to_bytes(status.into_body(), 64 * 1024).await.unwrap()).unwrap();
    assert_eq!(
        payload,
        serde_json::json!({"configured": false, "rate_limit": null})
    );
}

#[tokio::test]
async fn geo_data_api_requires_auth_and_rejects_insecure_urls() {
    let context = authenticated_app().await;
    let unauthorized = context
        .app
        .clone()
        .oneshot(
            Request::get("/api/v1/config/geo-data")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);

    let current = context
        .app
        .clone()
        .oneshot(
            Request::get("/api/v1/config/geo-data")
                .header(COOKIE, context.cookies.clone())
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(current.status(), StatusCode::OK);
    let payload: Value =
        serde_json::from_slice(&to_bytes(current.into_body(), 64 * 1024).await.unwrap()).unwrap();
    assert!(payload["geoip_mmdb"].is_null());
    assert_eq!(payload["geosite"], serde_json::json!([]));

    let rejected = context
        .app
        .oneshot(
            Request::post("/api/v1/config/geo-data/sync")
                .header(CONTENT_TYPE, "application/json")
                .header(COOKIE, context.cookies)
                .header("x-csrf-token", context.csrf_token)
                .body(Body::from(
                    r#"{"geoip_mmdb_url":"http://127.0.0.1/geo.mmdb","geosite_urls":[]}"#,
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(rejected.status(), StatusCode::BAD_REQUEST);
}

/// 定时更新拦截列表：配置里在用的文件换成新合成的（KixDNS 没运行时存成待应用的版本），换下的旧文件还被当前配置
/// 引用，回滚时用得上，所以留着
/// A scheduled blocklist update swaps the file the config uses for the newly built one (as a pending version while
/// `KixDNS` is not running); the old file is still referenced by the current config, which a rollback needs, so it stays
#[tokio::test]
async fn a_scheduled_blocklist_update_swaps_the_file_in_the_config() {
    use crate::blocklist_data::{BuildRequest, Subscription};

    let directory = tempdir().unwrap();
    std::fs::write(
        directory.path().join("pipeline.json"),
        r#"{"pipelines":[]}"#,
    )
    .unwrap();
    let state = test_state(&directory).await;
    // 指向本机的链接下载前就被拒，正好当作下载失败 / A link to this machine is refused before downloading, which stands
    // in for a failed download
    let url = "https://127.0.0.1/a.txt";
    state
        .blocklists
        .hold_for_tests(url, "||ads.example^\n")
        .await;
    let old = state
        .blocklists
        .build(BuildRequest {
            subscriptions: vec![Subscription {
                url: url.to_owned(),
                enabled: true,
                allow: false,
                group: String::new(),
            }],
            refresh: Vec::new(),
        })
        .await
        .unwrap()
        .path
        .unwrap();
    std::fs::write(
        directory.path().join("pipeline.json"),
        serde_json::json!({ "pipelines": [], "settings": { "geosite_data_paths": [old] } })
            .to_string(),
    )
    .unwrap();
    state
        .blocklists
        .hold_for_tests(url, "||ads.example^\n||more.example^\n")
        .await;

    let failed = super::blocklist::apply_scheduled_blocklist_update(&state)
        .await
        .unwrap();
    assert_eq!(failed, 1);
    let pending = state.config.desired().await.unwrap().content;
    let new = pending["settings"]["geosite_data_paths"][0]
        .as_str()
        .unwrap();
    assert_ne!(new, old);
    assert!(
        std::fs::read_to_string(new)
            .unwrap()
            .contains("domain:more.example")
    );
    assert!(
        std::path::Path::new(&old).exists(),
        "the current config still uses it"
    );
    let events = state
        .database
        .list_audit_events(
            10,
            None,
            Some("config.blocklists.schedule.apply".to_owned()),
        )
        .await
        .unwrap();
    assert_eq!(events.events.len(), 1);
}

/// 拦截列表的接口：不登录不给，改东西要带 CSRF，链接和自动更新的间隔写错了不收
/// The blocklist endpoints: nothing without signing in, changes need the CSRF token, and bad links or intervals are
/// refused
#[tokio::test]
async fn blocklist_api_requires_auth_and_checks_what_it_gets() {
    let context = authenticated_app().await;
    let send = |request: Request<Body>| context.app.clone().oneshot(request);
    let json_body = |response: axum::response::Response| async move {
        serde_json::from_slice::<Value>(&to_bytes(response.into_body(), 64 * 1024).await.unwrap())
            .unwrap()
    };

    let unauthorized = send(
        Request::get("/api/v1/config/blocklists")
            .body(Body::empty())
            .unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);
    let current = send(
        Request::get("/api/v1/config/blocklists")
            .header(COOKIE, context.cookies.clone())
            .body(Body::empty())
            .unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(current.status(), StatusCode::OK);
    let current = json_body(current).await;
    assert_eq!(current["sources"], serde_json::json!({}));
    assert!(current["schedule"]["interval_hours"].is_null());

    let build = |csrf: Option<&str>, body: &'static str| {
        let mut request = Request::post("/api/v1/config/blocklists/build")
            .header(CONTENT_TYPE, "application/json")
            .header(COOKIE, context.cookies.clone());
        if let Some(csrf) = csrf {
            request = request.header("x-csrf-token", csrf);
        }
        request.body(Body::from(body)).unwrap()
    };
    let forbidden = send(build(None, r#"{"subscriptions":[]}"#)).await.unwrap();
    assert_eq!(forbidden.status(), StatusCode::FORBIDDEN);
    let insecure = send(build(
        Some(&context.csrf_token),
        r#"{"subscriptions":[{"url":"http://lists.example/a.txt","enabled":true}]}"#,
    ))
    .await
    .unwrap();
    assert_eq!(insecure.status(), StatusCode::BAD_REQUEST);
    let insecure = json_body(insecure).await;
    assert_eq!(insecure["error"]["code"], "blocklist_invalid");
    assert_eq!(
        insecure["error"]["message"],
        "拦截列表「http://lists.example/a.txt」：链接只能用 https://"
    );
    let empty = send(build(Some(&context.csrf_token), r#"{"subscriptions":[]}"#))
        .await
        .unwrap();
    assert_eq!(empty.status(), StatusCode::OK);
    assert_eq!(
        json_body(empty).await,
        serde_json::json!({ "path": null, "sources": {}, "failed": 0 })
    );

    let schedule = |interval: &'static str| {
        Request::put("/api/v1/config/blocklists/schedule")
            .header(CONTENT_TYPE, "application/json")
            .header(COOKIE, context.cookies.clone())
            .header("x-csrf-token", context.csrf_token.clone())
            .body(Body::from(interval))
            .unwrap()
    };
    let rejected = send(schedule(r#"{"interval_hours":12}"#)).await.unwrap();
    assert_eq!(rejected.status(), StatusCode::BAD_REQUEST);
    let daily = send(schedule(r#"{"interval_hours":24}"#)).await.unwrap();
    assert_eq!(daily.status(), StatusCode::OK);
    assert_eq!(json_body(daily).await["interval_hours"], 24);
    let audit = send(
        Request::get("/api/v1/audit?action_prefix=config.blocklists")
            .header(COOKIE, context.cookies.clone())
            .body(Body::empty())
            .unwrap(),
    )
    .await
    .unwrap();
    let audit = json_body(audit).await;
    let events: Vec<(&str, &str)> = audit["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|event| {
            (
                event["action"].as_str().unwrap(),
                event["detail"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        events,
        [
            ("config.blocklists.schedule", "每天"),
            ("config.blocklists.build", "0\u{a0}个列表"),
        ]
    );
}

#[tokio::test]
async fn geo_cleanup_requires_csrf_and_removes_unreferenced_files() {
    let context = authenticated_app().await;
    let digest = "c".repeat(64);
    let removable = context
        .directory
        .path()
        .join("geo")
        .join(format!("geosite-{digest}.dat"));
    std::fs::write(&removable, b"obsolete").unwrap();

    let forbidden = context
        .app
        .clone()
        .oneshot(
            Request::post("/api/v1/config/geo-data/cleanup")
                .header(COOKIE, context.cookies.clone())
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(forbidden.status(), StatusCode::FORBIDDEN);
    assert!(removable.exists());

    let cleaned = context
        .app
        .oneshot(
            Request::post("/api/v1/config/geo-data/cleanup")
                .header(COOKIE, context.cookies)
                .header("x-csrf-token", context.csrf_token)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(cleaned.status(), StatusCode::OK);
    let payload: Value =
        serde_json::from_slice(&to_bytes(cleaned.into_body(), 64 * 1024).await.unwrap()).unwrap();
    assert_eq!(payload["scanned_files"], 1);
    assert_eq!(payload["removed_files"], 1);
    assert_eq!(payload["reclaimed_bytes"], 8);
    assert!(!removable.exists());
}

/// 直接组装 `AppState`：定时 Geo 更新不经过 HTTP 路由，测试需要拿到状态本身。
/// Assemble an `AppState` directly: scheduled Geo updates bypass the HTTP routes, so the test needs the state.
async fn test_state(directory: &TempDir) -> super::AppState {
    use std::sync::Arc;

    let database = crate::db::Database::open(directory.path().join("panel.db"))
        .await
        .unwrap();
    let config = crate::config_store::ConfigStore::new(
        directory.path().join("pipeline.json"),
        database.clone(),
    );
    config.initialize_history().await.unwrap();
    let updates = crate::updates::UpdateManager::new(
        database.clone(),
        crate::updates::UpdateSettings {
            kernel_repository: "tuoro/kixdns".to_owned(),
            installed_source: None,
            installed_commit: None,
            installed_source_id: None,
            panel_installed_commit: None,
            panel_installed_release: None,
            binary_path: directory.path().join("kixdns"),
            versions_path: directory.path().join("versions"),
            bundled_metadata: directory.path().join("bundle"),
            github_token_path: directory.path().join("github-token"),
            panel_release_api: None,
        },
    )
    .unwrap();
    let geo_data =
        crate::geo_data::GeoDataManager::new(database.clone(), &directory.path().join("geo"))
            .unwrap();
    let blocklists =
        crate::blocklist_data::BlocklistManager::new(geo_data.clone(), database.clone());
    let database_for_querylog = database.clone();
    super::AppState {
        database,
        config,
        control: crate::control::ControlClient::new(directory.path().join("admin.sock")),
        operations: crate::operations::Operations::new(
            "kixdns.service".to_owned(),
            "/run/kixdns-panel/control.sock".into(),
            "127.0.0.1:53".parse().unwrap(),
        )
        .unwrap(),
        updates,
        geo_data,
        blocklists,
        geosite_catalog: Arc::default(),
        secure_cookie: false,
        // 面板在本机反向代理后面的部署：回环地址是可信代理 / A deployment behind a local reverse proxy: loopback is trusted
        trusted_proxies: "127.0.0.1/32,::1/128".parse().unwrap(),
        login_limiter: Arc::new(crate::auth::LoginLimiter::default()),
        password_slots: Arc::new(tokio::sync::Semaphore::new(1)),
        regex_slots: Arc::new(tokio::sync::Semaphore::new(super::REGEX_CHECK_SLOTS)),
        config_apply_lock: Arc::new(tokio::sync::Mutex::new(())),
        dummy_password_hash: Arc::from("unused"),
        recent_history: Arc::default(),
        querylog: super::querylog::QueryLog::open(
            &directory.path().join("panel.db"),
            None,
            &database_for_querylog,
        )
        .await
        .unwrap(),
        container: None,
    }
}

/// 一份测试用的内置 GeoSite：只有 `cn` 分类的数据文件和它的说明。
/// A test built-in `GeoSite`: a data file holding only the `cn` category, and its descriptor.
fn write_builtin_geosite(directory: &std::path::Path) -> (std::path::PathBuf, Vec<u8>) {
    let builtin = directory.join("builtin");
    std::fs::create_dir_all(&builtin).unwrap();
    let data = b"\x0a\x04\x0a\x02cn".to_vec();
    std::fs::write(builtin.join("geosite.dat"), &data).unwrap();
    let descriptor = builtin.join("geosite.json");
    std::fs::write(
        &descriptor,
        serde_json::json!({
            "schema_version": 1,
            "file": "geosite.dat",
            "url": "https://github.com/Loyalsoldier/v2ray-rules-dat/releases/latest/download/geosite.dat",
            "release": "202610122207",
            "release_url": "https://github.com/Loyalsoldier/v2ray-rules-dat/releases/tag/202610122207",
            "sha256": crate::digest::sha256_hex(&data),
            "size": data.len(),
        })
        .to_string(),
    )
    .unwrap();
    (descriptor, data)
}

async fn builtin_geosite_state(
    directory: &TempDir,
    settings: serde_json::Value,
) -> super::AppState {
    std::fs::write(
        directory.path().join("pipeline.json"),
        serde_json::json!({ "pipelines": [], "settings": settings }).to_string(),
    )
    .unwrap();
    let mut state = test_state(directory).await;
    let (descriptor, _) = write_builtin_geosite(directory.path());
    state.geo_data = state.geo_data.clone().with_builtin_geosite(descriptor);
    state
}

/// 全新安装的首次启动：配置里没有 `GeoSite` 时导入内置的那份，写进配置（KixDNS 还没启动，存成待应用
/// 的版本），记进审计，标记用掉就删；之后再启动不会再导入。
/// A fresh install's first start: with no `GeoSite` in the config the built-in copy is imported and
/// written into the config (a pending version, `KixDNS` has not started), audited, and the marker is
/// spent; later starts import nothing again.
#[tokio::test]
async fn a_fresh_install_imports_the_builtin_geosite_once() {
    let directory = tempdir().unwrap();
    let state = builtin_geosite_state(&directory, serde_json::json!({})).await;
    let marker = directory.path().join("geo/.import-builtin-geosite");
    std::fs::write(&marker, b"").unwrap();

    super::geo::seed_builtin_geosite(&state).await.unwrap();

    assert!(!marker.exists(), "the marker is spent");
    let manifest = state.geo_data.current().await.unwrap();
    assert_eq!(manifest.geosite.len(), 1);
    let desired = state.config.desired().await.unwrap();
    assert_eq!(
        desired.content["settings"]["geosite_data_paths"],
        serde_json::json!([manifest.geosite[0].path])
    );
    assert!(
        state.config.pending().await.unwrap().is_some(),
        "waits for KixDNS to start"
    );
    let audit = state
        .database
        .list_audit_events(10, None, Some("config.geo_data.import_builtin".to_owned()))
        .await
        .unwrap();
    assert_eq!(audit.events.len(), 1);
    assert!(audit.events[0].actor.is_none());
    assert!(
        audit.events[0].detail.contains("202610122207"),
        "{}",
        audit.events[0].detail
    );

    // 没有标记就什么都不做：用户删掉 GeoSite 以后，重启不会把它塞回来
    // Without the marker nothing happens: once the user removes GeoSite, a restart does not put it back
    super::geo::seed_builtin_geosite(&state).await.unwrap();
    assert_eq!(
        state
            .database
            .list_audit_events(10, None, Some("config.geo_data.import_builtin".to_owned()))
            .await
            .unwrap()
            .events
            .len(),
        1
    );
}

/// 配置里已经写着 GeoSite（比如迁移来的 `KixDNS` 配置）：不导入，不改配置，只用掉标记。
/// A config that already names `GeoSite` files (such as a migrated `KixDNS` config): nothing is imported
/// and the config is untouched; the marker is just spent.
#[tokio::test]
async fn the_builtin_geosite_never_replaces_a_configured_source() {
    let directory = tempdir().unwrap();
    let own = serde_json::json!({ "geosite_data_paths": ["/srv/geo/my-geosite.dat"] });
    let state = builtin_geosite_state(&directory, own.clone()).await;
    let marker = directory.path().join("geo/.import-builtin-geosite");
    std::fs::write(&marker, b"").unwrap();

    super::geo::seed_builtin_geosite(&state).await.unwrap();

    assert!(!marker.exists());
    assert!(state.geo_data.current().await.unwrap().geosite.is_empty());
    let desired = state.config.desired().await.unwrap();
    assert_eq!(desired.content["settings"], own);
    assert!(state.config.pending().await.unwrap().is_none());
}

/// 只更新过面板的主机没有标记：不自动导入，由用户在 Geo 设置里自己点。
/// A host that only updated the panel has no marker: nothing is imported until the user asks.
#[tokio::test]
async fn an_upgraded_host_is_not_seeded() {
    let directory = tempdir().unwrap();
    let state = builtin_geosite_state(&directory, serde_json::json!({})).await;

    super::geo::seed_builtin_geosite(&state).await.unwrap();

    assert!(state.geo_data.current().await.unwrap().geosite.is_empty());
    assert!(state.config.pending().await.unwrap().is_none());
}

#[tokio::test]
async fn scheduled_geo_update_removes_unreferenced_files_and_keeps_rollback_targets() {
    // 回归：定时更新每次下载到新的内容寻址文件，却只有手动清理会删旧文件，磁盘只增不减。
    // Regression: every scheduled run downloads new content-addressed files, but only the manual
    // cleanup deleted old ones, so the disk only ever grew.
    let directory = tempdir().unwrap();
    let geo_root = directory.path().join("geo");
    std::fs::create_dir(&geo_root).unwrap();
    let geo_root = std::fs::canonicalize(geo_root).unwrap();
    let previous = geo_root.join(format!("geoip-mmdb-{}.mmdb", "a".repeat(64)));
    let current = geo_root.join(format!("geoip-mmdb-{}.mmdb", "b".repeat(64)));
    let orphan = geo_root.join(format!("geosite-{}.dat", "c".repeat(64)));
    for path in [&previous, &current, &orphan] {
        std::fs::write(path, b"geo").unwrap();
    }
    std::fs::write(
        directory.path().join("pipeline.json"),
        serde_json::json!({
            "pipelines": [],
            "settings": { "geoip_db_path": previous.to_string_lossy() },
        })
        .to_string(),
    )
    .unwrap();
    let state = test_state(&directory).await;
    let manifest = crate::geo_data::GeoDataManifest {
        geoip_mmdb: Some(crate::geo_data::GeoDataResource {
            url: "https://example.com/geo.mmdb".to_owned(),
            path: current.to_string_lossy().into_owned(),
            sha256: "b".repeat(64),
            size: 3,
            downloaded_at: 1,
        }),
        geoip_dat: None,
        geosite: Vec::new(),
    };

    // 更新前的清单指着配置里正用的那份 / The manifest before the update names the file the config uses
    let before = crate::geo_data::GeoDataManifest {
        geoip_mmdb: manifest
            .geoip_mmdb
            .clone()
            .map(|resource| crate::geo_data::GeoDataResource {
                path: previous.to_string_lossy().into_owned(),
                sha256: "a".repeat(64),
                ..resource
            }),
        ..manifest.clone()
    };
    super::geo::apply_synced_geo_data(&state, &before, &manifest)
        .await
        .unwrap();

    assert!(current.exists(), "新配置引用的文件必须保留");
    assert!(previous.exists(), "历史版本引用的文件必须保留，回滚才能用");
    assert!(!orphan.exists(), "没有任何版本引用的旧文件应被清理");

    // 源文件没变、配置无需改写的那次运行也要清理，否则此前积下的旧文件永远留着。
    // A run whose sources did not change and left the config alone still cleans up, or files
    // left over from earlier runs would stay forever.
    std::fs::write(&orphan, b"geo").unwrap();
    super::geo::apply_synced_geo_data(&state, &manifest, &manifest)
        .await
        .unwrap();
    assert!(current.exists() && previous.exists());
    assert!(!orphan.exists(), "配置未变的定时更新也应清理未引用的旧文件");
}

/// 定时更新天天都换新文件：历史里它存的版本只留最近 5 个，挤出去的版本用的旧文件当场清掉；用户自己的版本不被挤掉，
/// 删了它以后它用的文件也清掉
/// Scheduled updates swap in new files day after day: the history keeps only the latest 5 of their versions, and the old
/// files of the versions pushed out go at once; the user's own version is not pushed out, and once it is deleted its
/// files go too
#[tokio::test]
async fn scheduled_updates_keep_their_latest_versions_and_the_files_of_the_rest_go() {
    let directory = tempdir().unwrap();
    let root = directory.path().join("geo");
    std::fs::create_dir(&root).unwrap();
    let root = std::fs::canonicalize(root).unwrap();
    let files = (0..8)
        .map(|day: u8| {
            root.join(format!(
                "geoip-mmdb-{}.mmdb",
                char::from(b'0' + day).to_string().repeat(64)
            ))
            .to_string_lossy()
            .into_owned()
        })
        .collect::<Vec<_>>();
    std::fs::write(&files[0], b"geo").unwrap();
    write_settings(
        &directory,
        &serde_json::json!({ "geoip_db_path": files[0] }),
    );
    let state = test_state(&directory).await;
    let _kixdns = start_fake_kixdns_refusing(directory.path(), "never-in-the-config", None);

    for day in 1..files.len() {
        // 每天先下载好新的一份，再换进配置 / Each day the new copy is downloaded first, then swapped into the config
        std::fs::write(&files[day], b"geo").unwrap();
        super::geo::apply_synced_geo_data(
            &state,
            &geo_manifest(Some(&files[day - 1]), None, &[]),
            &geo_manifest(Some(&files[day]), None, &[]),
        )
        .await
        .unwrap();
    }

    let versions = state.config.versions().await.unwrap();
    let notes = versions
        .iter()
        .map(|version| version.message.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        notes,
        [
            "定时更新 Geo 数据",
            "定时更新 Geo 数据",
            "定时更新 Geo 数据",
            "定时更新 Geo 数据",
            "定时更新 Geo 数据",
            "导入启动时配置",
        ]
    );
    let gone = |day: usize| !std::path::Path::new(&files[day]).exists();
    let missing = (0..files.len())
        .filter(|day| gone(*day))
        .collect::<Vec<_>>();
    assert_eq!(
        missing,
        [1, 2],
        "挤出去的定时更新版本用的文件当场清掉，留着的版本用的都在"
    );

    let imported = versions.last().unwrap().id;
    let desired = state.config.desired().await.unwrap();
    state
        .config
        .delete_versions(vec![imported], &desired.sha256)
        .await
        .unwrap();
    super::geo::clean_up_unreferenced(&state, "删除配置版本后").await;
    let missing = (0..files.len())
        .filter(|day| gone(*day))
        .collect::<Vec<_>>();
    assert_eq!(missing, [0, 1, 2], "删了版本，只有它用的文件跟着清掉");
}

/// 面板自己下载进测试目录的几份 Geo 文件（按摘要起名，和真的一样认得出是面板的）：更新前、更新后各一套，外加一份更早的和
/// 一份 `KixDNS` 不接受的
/// Geo files the panel itself downloaded into the test's directory (named by digest, so they read as the panel's as
/// real ones do): one set before the update and one after, plus an older one and one `KixDNS` refuses
struct Downloads {
    older_mmdb: &'static str,
    old_mmdb: &'static str,
    new_mmdb: &'static str,
    refused_mmdb: &'static str,
    old_dat: &'static str,
    new_dat: &'static str,
    older_site: &'static str,
    old_site_a: &'static str,
    new_site_a: &'static str,
    old_site_b: &'static str,
    new_site_b: &'static str,
}

fn downloads(directory: &TempDir) -> Downloads {
    let root = directory.path().join("geo");
    std::fs::create_dir_all(&root).unwrap();
    let root = std::fs::canonicalize(root).unwrap();
    let file = |prefix: &str, digit: char, extension: &str| -> &'static str {
        root.join(format!(
            "{prefix}{}.{extension}",
            digit.to_string().repeat(64)
        ))
        .to_string_lossy()
        .into_owned()
        .leak()
    };
    Downloads {
        older_mmdb: file("geoip-mmdb-", '0', "mmdb"),
        old_mmdb: file("geoip-mmdb-", '1', "mmdb"),
        new_mmdb: file("geoip-mmdb-", '2', "mmdb"),
        refused_mmdb: file("geoip-mmdb-", 'e', "mmdb"),
        old_dat: file("geoip-dat-", '1', "dat"),
        new_dat: file("geoip-dat-", '2', "dat"),
        older_site: file("geosite-", '0', "dat"),
        old_site_a: file("geosite-", '1', "dat"),
        new_site_a: file("geosite-", '2', "dat"),
        old_site_b: file("geosite-", 'b', "dat"),
        new_site_b: file("geosite-", 'c', "dat"),
    }
}

const BLOCKLIST_FILE: &str = "/var/lib/kixdns-panel/geo/blocklist-eeee.json";
const REFUSED: &str = "KixDNS 没有接受这份配置，先改好校验里列出的问题";

/// 一份 Geo 清单，给了的几项各指向一个文件；链接指向本机，测试不联网 / A Geo manifest naming one file for each item
/// given; the links point at this machine, so tests stay offline
fn geo_manifest(
    mmdb: Option<&str>,
    dat: Option<&str>,
    geosite: &[&str],
) -> crate::geo_data::GeoDataManifest {
    let resource = |path: &str| crate::geo_data::GeoDataResource {
        url: format!("https://127.0.0.1/{}", path.rsplit('/').next().unwrap()),
        path: path.to_owned(),
        sha256: "a".repeat(64),
        size: 3,
        downloaded_at: 1,
    };
    crate::geo_data::GeoDataManifest {
        geoip_mmdb: mmdb.map(resource),
        geoip_dat: dat.map(resource),
        geosite: geosite.iter().map(|path| resource(path)).collect(),
    }
}

/// 配置文件写成 `settings` 这些设置，不是面板的排版（压成一行） / Writes the config file with these `settings`, not in
/// the panel's layout (on one line)
fn write_settings(directory: &TempDir, settings: &Value) {
    std::fs::write(
        directory.path().join("pipeline.json"),
        serde_json::json!({ "pipelines": [], "settings": settings }).to_string(),
    )
    .unwrap();
}

/// 用户把 Geo 设置换成了自己的文件，自动更新还开着：更新只换它自己下载的文件，配置里用户的路径一个不动
/// The user switched the Geo settings to files of their own with the schedule still on: an update swaps only the files
/// it downloaded itself, and no path of the user's in the config changes
#[tokio::test]
async fn a_scheduled_geo_update_leaves_the_users_own_files_alone() {
    let directory = tempdir().unwrap();
    let d = downloads(&directory);
    let own = serde_json::json!({
        "geoip_db_path": "/srv/geo/my.mmdb",
        "geosite_data_paths": ["/srv/geo/my-geosite.dat", BLOCKLIST_FILE],
    });
    write_settings(&directory, &own);
    let state = test_state(&directory).await;
    let before = geo_manifest(Some(d.old_mmdb), None, &[d.old_site_a]);
    let updated = geo_manifest(Some(d.new_mmdb), None, &[d.new_site_a]);

    super::geo::apply_synced_geo_data(&state, &before, &updated)
        .await
        .unwrap();

    assert_eq!(
        state.config.desired().await.unwrap().content["settings"],
        own
    );
    assert!(state.config.pending().await.unwrap().is_none());
}

/// 配置里还用着面板下载的 MMDB 和第二个 `GeoSite`，DAT 和第一个 `GeoSite` 换成了用户自己的：只把面板的那两份换成新下载的，
/// 各在原来的位置
/// The config still uses the panel's MMDB and second `GeoSite`, with the DAT and the first `GeoSite` switched to the
/// user's own: only the panel's two are swapped for the new downloads, each where it was
#[tokio::test]
async fn a_scheduled_geo_update_swaps_each_file_it_downloaded_in_place() {
    let directory = tempdir().unwrap();
    let d = downloads(&directory);
    write_settings(
        &directory,
        &serde_json::json!({
            "geoip_db_path": d.old_mmdb,
            "geoip_dat_path": "/srv/geo/my.dat",
            "geosite_data_paths": ["/srv/geo/my-geosite.dat", d.old_site_b, BLOCKLIST_FILE],
        }),
    );
    let state = test_state(&directory).await;
    let before = geo_manifest(
        Some(d.old_mmdb),
        Some(d.old_dat),
        &[d.old_site_a, d.old_site_b],
    );
    let updated = geo_manifest(
        Some(d.new_mmdb),
        Some(d.new_dat),
        &[d.new_site_a, d.new_site_b],
    );

    super::geo::apply_synced_geo_data(&state, &before, &updated)
        .await
        .unwrap();

    assert_eq!(
        state.config.desired().await.unwrap().content["settings"],
        serde_json::json!({
            "geoip_db_path": d.new_mmdb,
            "geoip_dat_path": "/srv/geo/my.dat",
            "geosite_data_paths": ["/srv/geo/my-geosite.dat", d.new_site_b, BLOCKLIST_FILE],
        })
    );
}

/// 配置里是面板更早下载的那几份（退回了更早的版本，或者上一次更新没被接受、退回了上一版）：照样换成新下载的，自动更新
/// 不会从此卡住
/// The config names older downloads of the panel's (an older version restored, or the last update refused and put
/// back): they are swapped for the new downloads all the same, so the schedule never gets stuck
#[tokio::test]
async fn a_scheduled_geo_update_also_swaps_older_downloads_it_made() {
    let directory = tempdir().unwrap();
    let d = downloads(&directory);
    write_settings(
        &directory,
        &serde_json::json!({ "geoip_db_path": d.older_mmdb, "geosite_data_paths": [d.older_site] }),
    );
    let state = test_state(&directory).await;
    let before = geo_manifest(Some(d.old_mmdb), None, &[d.old_site_a]);
    let updated = geo_manifest(Some(d.new_mmdb), None, &[d.new_site_a]);
    let base = state.config.current().await.unwrap().content;
    assert!(state.geo_data.uses_downloads(&base, &before));

    super::geo::apply_synced_geo_data(&state, &before, &updated)
        .await
        .unwrap();

    assert_eq!(
        state.config.desired().await.unwrap().content["settings"],
        serde_json::json!({ "geoip_db_path": d.new_mmdb, "geosite_data_paths": [d.new_site_a] })
    );
}

/// 配置里有两个 `GeoSite`：一个是清单里那份，另一个是更早下载的别的链接。清单只剩一个 `GeoSite` 时，对上号的换成新的，对不上的
/// 那份不能也换成它：两项会成了同一个文件，那份旧文件里的分类悄悄没了
/// The config names two `GeoSite` files: the manifest's, and an older download of another link. With one `GeoSite` left in the
/// manifest, the one that pairs up is swapped for the new download, and the unpaired one must not become it too: both entries would
/// be one file, and the categories of the older file would quietly be gone
#[tokio::test]
async fn a_geo_update_never_turns_two_geosite_files_into_one() {
    let directory = tempdir().unwrap();
    let d = downloads(&directory);
    write_settings(
        &directory,
        &serde_json::json!({ "geosite_data_paths": [d.old_site_a, d.old_site_b] }),
    );
    let state = test_state(&directory).await;
    let before = geo_manifest(None, None, &[d.old_site_a]);
    let updated = geo_manifest(None, None, &[d.new_site_a]);

    super::geo::apply_synced_geo_data(&state, &before, &updated)
        .await
        .unwrap();

    assert_eq!(
        state.config.desired().await.unwrap().content["settings"]["geosite_data_paths"],
        serde_json::json!([d.new_site_a, d.old_site_b])
    );
}

/// 全新安装的首次启动只添上 `GeoSite`：配置里已经写着的 `GeoIP` 文件留着
/// A fresh install's first start only adds `GeoSite`: a `GeoIP` file the config already names stays
#[tokio::test]
async fn the_builtin_geosite_seed_only_adds_geosite() {
    let directory = tempdir().unwrap();
    let state = builtin_geosite_state(
        &directory,
        serde_json::json!({ "geoip_db_path": "/srv/geo/my.mmdb" }),
    )
    .await;
    std::fs::write(directory.path().join("geo/.import-builtin-geosite"), b"").unwrap();

    super::geo::seed_builtin_geosite(&state).await.unwrap();

    let manifest = state.geo_data.current().await.unwrap();
    assert_eq!(
        state.config.desired().await.unwrap().content["settings"],
        serde_json::json!({
            "geoip_db_path": "/srv/geo/my.mmdb",
            "geosite_data_paths": [manifest.geosite[0].path],
        })
    );
}

/// 配置已经不用面板下载的 Geo 文件：到点不再白白下载，自动更新照实说用不上，配置不动
/// The config no longer uses the Geo files the panel downloads: when due nothing is downloaded for nothing, the schedule
/// says it is of no use, and the config is left alone
#[tokio::test]
async fn a_scheduled_geo_update_says_when_the_config_uses_none_of_its_files() {
    let directory = tempdir().unwrap();
    let d = downloads(&directory);
    let own = serde_json::json!({ "geoip_db_path": "/srv/geo/my.mmdb" });
    write_settings(&directory, &own);
    let state = test_state(&directory).await;
    state
        .database
        .set_setting(
            "geo_data_manifest",
            serde_json::to_string(&geo_manifest(Some(d.old_mmdb), None, &[d.old_site_a])).unwrap(),
            1,
        )
        .await
        .unwrap();
    state
        .geo_data
        .schedule()
        .set_interval(Some(24), 900)
        .await
        .unwrap();
    // 上次试过是第 1 000 秒，一天以后的这一轮正好到点 / Last tried at second 1 000: the round a day later is due
    state.geo_data.schedule().mark_attempt(1_000).await.unwrap();

    assert!(
        super::geo::run_due_geo_schedule(&state, 87_400)
            .await
            .is_err()
    );

    let schedule = state.geo_data.schedule().get(87_400).await.unwrap();
    assert_eq!(
        schedule.last_error.as_deref(),
        Some("配置里没有用这些链接下载的文件，自动更新用不上")
    );
    assert_eq!(
        state.config.desired().await.unwrap().content["settings"],
        own
    );
}

/// 一轮同时到点的 Geo 数据和拦截列表：两样都按这一轮读到的时间判断、记下试过的时间。回归：刚打开、还没试过的自动更新
/// 在读设置那一刻现算「下次」，比这一轮读的钟晚一秒就整轮跳过；拦截列表还在 Geo 更新跑完以后自己再读一次钟，记下的
/// 时间比这一轮晚了 Geo 下载花的工夫，第二天同一轮就差这几十秒不到点，又晚 15 分钟
/// Geo data and blocklists both due in one round: both are checked against the round's reading and record it as their
/// attempt. Regression: a schedule just turned on and never tried worked its next run out at the moment the setting was
/// read, so a second past the round's reading skipped the whole round; and the blocklists read the clock again after the
/// Geo update finished, recording a time later than the round by however long the Geo download took, so the same round
/// the next day fell those seconds short and the update came 15 minutes late
#[tokio::test]
async fn one_round_checks_and_records_both_schedules_by_its_own_reading() {
    use crate::blocklist_data::{BuildRequest, Subscription};

    let directory = tempdir().unwrap();
    let d = downloads(&directory);
    write_settings(&directory, &serde_json::json!({}));
    let state = test_state(&directory).await;
    // 指向本机的链接下载前就被拒，正好当作下载失败 / A link to this machine is refused before downloading, which stands
    // in for a failed download
    let url = "https://127.0.0.1/a.txt";
    state
        .blocklists
        .hold_for_tests(url, "||ads.example^\n")
        .await;
    let built = state
        .blocklists
        .build(BuildRequest {
            subscriptions: vec![Subscription {
                url: url.to_owned(),
                enabled: true,
                allow: false,
                group: String::new(),
            }],
            refresh: Vec::new(),
        })
        .await
        .unwrap()
        .path
        .unwrap();
    // 配置用着拦截列表；Geo 用的是自己的文件，更新到点就说用不上，不联网
    // The config uses the blocklists; Geo uses a file of its own, so a due update says it is of no use, offline
    write_settings(
        &directory,
        &serde_json::json!({ "geoip_db_path": "/srv/geo/my.mmdb", "geosite_data_paths": [built] }),
    );
    state
        .database
        .set_setting(
            "geo_data_manifest",
            serde_json::to_string(&geo_manifest(Some(d.old_mmdb), None, &[])).unwrap(),
            1,
        )
        .await
        .unwrap();
    state
        .geo_data
        .schedule()
        .set_interval(Some(24), 1_000)
        .await
        .unwrap();
    state
        .blocklists
        .schedule()
        .set_interval(Some(24), 1_000)
        .await
        .unwrap();

    super::run_due_schedules(&state, 1_000).await;

    let geo = state.geo_data.schedule().get(1_000).await.unwrap();
    assert_eq!(geo.last_attempt_at, Some(1_000), "Geo 这一轮应当跑了");
    let blocklists = state.blocklists.schedule().get(1_000).await.unwrap();
    assert_eq!(
        blocklists.last_attempt_at,
        Some(1_000),
        "拦截列表这一轮应当跑了，记下的是这一轮读到的时间"
    );
    // 第二天同一轮两样都到点 / The same round the next day finds both due
    assert!(geo.is_due(87_400) && blocklists.is_due(87_400));
}

/// 存一份用户在等的版本（给了原因就再记成没有生效），返回它的编号 / Stores a version the user is waiting on (recorded as
/// refused when a reason is given) and returns its id
async fn wait_on(
    state: &super::AppState,
    content: Value,
    message: &str,
    refused: Option<&str>,
) -> i64 {
    let desired = state.config.desired().await.unwrap();
    let id = state
        .config
        .save_pending(
            content,
            &desired.sha256,
            message.to_owned(),
            "admin".to_owned(),
        )
        .await
        .unwrap()
        .version_id;
    if let Some(reason) = refused {
        state.config.mark_pending_failed(id, reason).await.unwrap();
    }
    id
}

async fn geo_schedule_audit(state: &super::AppState) -> Vec<String> {
    state
        .database
        .list_audit_events(10, None, Some("config.geo_data.schedule.apply".to_owned()))
        .await
        .unwrap()
        .events
        .into_iter()
        .map(|event| event.detail)
        .collect()
}

/// `KixDNS` 在运行，编辑器里是一份没被接受的草稿：定时更新照常生效；草稿还在，还是没被接受，原因、备注和是谁存的照旧，
/// 里面的文件也换成了新的；操作记录说它另存成了哪一版
/// `KixDNS` running, with a refused draft in the editor: the scheduled update takes effect as usual; the draft is still
/// there, still refused, with its reason, note and author, and its files are the new ones too; the audit names the
/// version it was stored as
#[tokio::test]
async fn a_scheduled_update_keeps_a_refused_draft_waiting() {
    let directory = tempdir().unwrap();
    let d = downloads(&directory);
    write_settings(
        &directory,
        &serde_json::json!({ "geoip_db_path": d.old_mmdb }),
    );
    let state = test_state(&directory).await;
    let draft = serde_json::json!({
        "pipelines": [{ "id": "draft", "rules": [] }],
        "settings": { "geoip_db_path": d.old_mmdb },
    });
    wait_on(&state, draft, "草稿", Some(REFUSED)).await;
    let _kixdns = start_fake_kixdns(directory.path(), true);

    super::geo::apply_synced_geo_data(
        &state,
        &geo_manifest(Some(d.old_mmdb), None, &[]),
        &geo_manifest(Some(d.new_mmdb), None, &[]),
    )
    .await
    .unwrap();

    let formal = state.config.current().await.unwrap();
    assert_eq!(formal.content["settings"]["geoip_db_path"], d.new_mmdb);
    let waiting = state
        .config
        .pending()
        .await
        .unwrap()
        .expect("the draft still waits");
    assert_eq!(
        (
            waiting.apply_state.as_str(),
            waiting.message.as_str(),
            waiting.actor.as_str(),
            waiting.apply_error.as_deref()
        ),
        ("failed", "草稿", "admin", Some(REFUSED))
    );
    let content = state.config.desired().await.unwrap().content;
    assert_eq!(content["pipelines"][0]["id"], "draft");
    assert_eq!(content["settings"]["geoip_db_path"], d.new_mmdb);
    assert_eq!(
        geo_schedule_audit(&state).await,
        [format!(
            "生成配置版本 #{}，没有生效的修改另存为版本 #{}",
            formal.version_id.unwrap(),
            waiting.id
        )]
    );
}

/// `KixDNS` 连不上时用户存下的待应用版本：定时更新改在它里面另存一版，备注和是谁存的照旧，不变成系统存的版本；
/// 配置文件不动
/// A pending version the user saved while `KixDNS` was unreachable: the scheduled update is made in it and stored as a
/// new one, keeping its note and author rather than becoming the system's; the config file stays as it was
#[tokio::test]
async fn a_scheduled_update_while_kixdns_is_down_keeps_the_users_pending_version() {
    let directory = tempdir().unwrap();
    let d = downloads(&directory);
    write_settings(
        &directory,
        &serde_json::json!({ "geoip_db_path": d.old_mmdb }),
    );
    let state = test_state(&directory).await;
    let draft = serde_json::json!({
        "pipelines": [{ "id": "cdn", "rules": [] }],
        "settings": { "geoip_db_path": d.old_mmdb },
    });
    wait_on(&state, draft, "把视频域名交给 CDN 组", None).await;

    super::geo::apply_synced_geo_data(
        &state,
        &geo_manifest(Some(d.old_mmdb), None, &[]),
        &geo_manifest(Some(d.new_mmdb), None, &[]),
    )
    .await
    .unwrap();

    let waiting = state.config.pending().await.unwrap().unwrap();
    assert_eq!(
        (
            waiting.apply_state.as_str(),
            waiting.message.as_str(),
            waiting.actor.as_str()
        ),
        ("pending", "把视频域名交给 CDN 组", "admin")
    );
    let content = state.config.desired().await.unwrap().content;
    assert_eq!(content["pipelines"][0]["id"], "cdn");
    assert_eq!(content["settings"]["geoip_db_path"], d.new_mmdb);
    assert_eq!(
        state.config.current().await.unwrap().content["settings"]["geoip_db_path"],
        d.old_mmdb
    );
    assert_eq!(
        geo_schedule_audit(&state).await,
        [format!("待应用的修改另存为版本 #{}", waiting.id)]
    );
}

/// `KixDNS` 停着、编辑器里是一份没被接受的草稿：定时更新不把它变成要应用的版本，它还是没被接受，原因照旧
/// `KixDNS` stopped, with a refused draft in the editor: the scheduled update does not turn it into a version to apply;
/// it stays refused, with its reason
#[tokio::test]
async fn a_scheduled_update_while_kixdns_is_down_does_not_queue_a_refused_draft() {
    let directory = tempdir().unwrap();
    let d = downloads(&directory);
    write_settings(
        &directory,
        &serde_json::json!({ "geoip_db_path": d.old_mmdb }),
    );
    let state = test_state(&directory).await;
    let draft = serde_json::json!({
        "pipelines": [{ "id": "draft", "rules": [] }],
        "settings": { "geoip_db_path": d.old_mmdb },
    });
    wait_on(&state, draft, "草稿", Some(REFUSED)).await;

    super::geo::apply_synced_geo_data(
        &state,
        &geo_manifest(Some(d.old_mmdb), None, &[]),
        &geo_manifest(Some(d.new_mmdb), None, &[]),
    )
    .await
    .unwrap();

    let waiting = state.config.pending().await.unwrap().unwrap();
    assert_eq!(
        (
            waiting.apply_state.as_str(),
            waiting.message.as_str(),
            waiting.apply_error.as_deref()
        ),
        ("failed", "草稿", Some(REFUSED))
    );
    assert_eq!(
        state.config.desired().await.unwrap().content["settings"]["geoip_db_path"],
        d.new_mmdb
    );
}

/// 系统的修改 `KixDNS` 没接受、退回了上一版：在等的版本原样还在，编号也没变
/// The system's change refused by `KixDNS` and put back: the version waiting is still there as it was, under the same
/// number
#[tokio::test]
async fn a_refused_system_change_leaves_the_waiting_version_as_it_was() {
    let directory = tempdir().unwrap();
    let d = downloads(&directory);
    write_settings(
        &directory,
        &serde_json::json!({ "geoip_db_path": d.old_mmdb }),
    );
    let state = test_state(&directory).await;
    let draft = serde_json::json!({
        "pipelines": [{ "id": "cdn", "rules": [] }],
        "settings": { "geoip_db_path": d.old_mmdb },
    });
    let id = wait_on(&state, draft.clone(), "把视频域名交给 CDN 组", None).await;
    let _kixdns = start_fake_kixdns_refusing(directory.path(), d.refused_mmdb, None);

    let error = super::geo::apply_synced_geo_data(
        &state,
        &geo_manifest(Some(d.old_mmdb), None, &[]),
        &geo_manifest(Some(d.refused_mmdb), None, &[]),
    )
    .await
    .unwrap_err();

    assert!(
        error
            .to_string()
            .starts_with("KixDNS 没有接受新的 Geo 数据，仍在用之前的配置"),
        "{error:#}"
    );
    let waiting = state.config.pending().await.unwrap().expect("still waits");
    assert_eq!((waiting.id, waiting.apply_state.as_str()), (id, "pending"));
    assert_eq!(state.config.desired().await.unwrap().content, draft);
}

/// 假的 `KixDNS` 不接受 UDP 监听地址时带着代号说的那一条，原话是 `text` / What a fake `KixDNS` refusing the UDP listen
/// address says with its code, the words being `text`
fn refused_bind(text: &str) -> Value {
    serde_json::json!({
        "place": "settings.bind_udp", "code": "listen_address_invalid",
        "args": { "value": "0.0.0.0:53", "error": "address in use" }, "text": text,
    })
}

/// 假的 `KixDNS`：像真的一样盯着配置文件，文件换了（新的 inode）就重载一次；内容里有 `marker` 的不接受（原因也逐条写在
/// `last_reload.problems` 里，带着代号的写在 `last_reload.coded_problems` 里），接着用原来那份。`running` 是它开始时在用的那份的
/// 散列，不给就是磁盘上那份
/// A fake `KixDNS` that, like the real one, watches the config file and reloads once whenever the file is replaced (a
/// new inode); content holding `marker` is refused (the reason listed in `last_reload.problems` as well, and coded in
/// `last_reload.coded_problems`) and it goes on with what it had. `running` is the hash of the config it starts with, the
/// one on disk when not given
fn start_fake_kixdns_refusing(
    directory: &std::path::Path,
    marker: &'static str,
    running: Option<String>,
) -> tokio::task::JoinHandle<()> {
    use axum::routing::{get, post};
    use std::os::unix::fs::MetadataExt;
    let socket = directory.join("admin.sock");
    let config = directory.join("pipeline.json");
    let listener = tokio::net::UnixListener::bind(&socket).unwrap();
    let inode = |path: &std::path::Path| std::fs::metadata(path).unwrap().ino();
    // inode、重载次数、在用的散列、上次重载的错误 / The inode, the reload count, the hash in use and the last reload's error
    let watched = std::sync::Arc::new(std::sync::Mutex::new((
        inode(&config),
        0_u64,
        running.unwrap_or_else(|| crate::digest::sha256_hex(&std::fs::read(&config).unwrap())),
        None::<String>,
    )));
    let active = move || {
        let mut watched = watched.lock().unwrap();
        let now = inode(&config);
        if now != watched.0 {
            let bytes = std::fs::read(&config).unwrap();
            watched.0 = now;
            watched.1 += 1;
            if String::from_utf8_lossy(&bytes).contains(marker) {
                watched.3 = Some("监听地址被占用".to_owned());
            } else {
                watched.2 = crate::digest::sha256_hex(&bytes);
                watched.3 = None;
            }
        }
        serde_json::json!({
            "protocol_version": 1, "generation": watched.1, "sha256": watched.2, "loaded_at_unix": 0,
            "reload_sequence": watched.1,
            "last_reload": {
                "success": watched.3.is_none(), "error": watched.3, "problems": watched.3.iter().collect::<Vec<_>>(),
                "coded_problems": watched.3.iter().map(|text| refused_bind(text)).collect::<Vec<_>>(),
            },
        })
    };
    let router = Router::new()
        .route(
            "/v1/health",
            get(|| async {
                axum::Json(serde_json::json!({
                    "protocol_version": 1, "status": "ok", "pid": 1, "version": "test", "upstream_commit": "test",
                    "patchset": "p0", "started_at_unix": 0, "uptime_seconds": 1, "config_generation": 1, "capabilities": [],
                }))
            }),
        )
        .route(
            "/v1/config/active",
            get(move || {
                let active = active.clone();
                async move { axum::Json(active()) }
            }),
        )
        .route(
            "/v1/config/validate",
            post(|| async {
                axum::Json(serde_json::json!({ "protocol_version": 1, "valid": true, "pipeline_count": 1, "rule_count": 0 }))
            }),
        );
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() })
}

/// `KixDNS` 不接受这次重载：配置文件换回它正在用的那份，一个字节都不差（不是面板排的版也照旧），还认得出是哪个版本
/// `KixDNS` refuses the reload: the config file goes back to the one it runs, byte for byte (also when the panel did not
/// lay it out), still recognised as a version
#[tokio::test]
async fn a_refused_reload_puts_back_the_exact_bytes_kixdns_runs() {
    let directory = tempdir().unwrap();
    let original = r#"{"pipelines":[]}"#;
    std::fs::write(directory.path().join("pipeline.json"), original).unwrap();
    let state = test_state(&directory).await;
    let _kixdns = start_fake_kixdns_refusing(directory.path(), "refused-by-kixdns", None);
    wait_on(
        &state,
        serde_json::json!({ "pipelines": [{ "id": "refused-by-kixdns", "rules": [] }] }),
        "会被拒",
        None,
    )
    .await;

    super::reconcile_pending(&state).await.unwrap();

    assert_eq!(
        std::fs::read_to_string(directory.path().join("pipeline.json")).unwrap(),
        original
    );
    assert!(state.config.current().await.unwrap().version_id.is_some());
    assert_eq!(
        state.config.pending().await.unwrap().unwrap().apply_state,
        "failed"
    );
}

/// 面板运行时有人直接改了配置文件、`KixDNS` 也重载了它，历史里还没有这一版：没被接受时换回的就是文件里原来那几个字节
/// The config file was edited by hand while the panel ran and `KixDNS` reloaded it, so history has no such version yet:
/// a refusal puts back exactly the bytes the file held
#[tokio::test]
async fn a_refused_reload_puts_back_a_config_edited_by_hand_as_it_was() {
    let directory = tempdir().unwrap();
    std::fs::write(
        directory.path().join("pipeline.json"),
        r#"{"pipelines":[]}"#,
    )
    .unwrap();
    let state = test_state(&directory).await;
    let by_hand = "{ \"pipelines\": [ { \"id\": \"by-hand\", \"rules\": [] } ] }\n";
    std::fs::write(directory.path().join("pipeline.json"), by_hand).unwrap();
    assert!(state.config.current().await.unwrap().version_id.is_none());
    let _kixdns = start_fake_kixdns_refusing(directory.path(), "refused-by-kixdns", None);
    wait_on(
        &state,
        serde_json::json!({ "pipelines": [{ "id": "refused-by-kixdns", "rules": [] }] }),
        "会被拒",
        None,
    )
    .await;

    super::reconcile_pending(&state).await.unwrap();

    assert_eq!(
        std::fs::read_to_string(directory.path().join("pipeline.json")).unwrap(),
        by_hand
    );
}

/// 面板在把新配置写进文件以后、换回以前停了：下一次照样换回 `KixDNS` 正在用的那份，不把没被接受的那份留在文件里，
/// 免得 `KixDNS` 下次启动时读到它
/// The panel stopped after writing the new config into the file and before putting it back: the next pass still puts
/// back the one `KixDNS` runs instead of leaving the refused one in the file for `KixDNS` to read at its next start
#[tokio::test]
async fn a_reload_cut_short_still_puts_back_what_kixdns_runs() {
    let directory = tempdir().unwrap();
    let original = r#"{"pipelines":[]}"#;
    std::fs::write(directory.path().join("pipeline.json"), original).unwrap();
    let state = test_state(&directory).await;
    let id = wait_on(
        &state,
        serde_json::json!({ "pipelines": [{ "id": "refused-by-kixdns", "rules": [] }] }),
        "会被拒",
        None,
    )
    .await;
    // 上一次写进了文件，还没等到 KixDNS 的回音就停了 / The last pass wrote the file and stopped before KixDNS answered
    state.config.write_pending(id).await.unwrap();
    let _kixdns = start_fake_kixdns_refusing(
        directory.path(),
        "refused-by-kixdns",
        Some(crate::digest::sha256_hex(original.as_bytes())),
    );

    super::reconcile_pending(&state).await.unwrap();

    assert_eq!(
        std::fs::read_to_string(directory.path().join("pipeline.json")).unwrap(),
        original
    );
    assert_eq!(
        state.config.pending().await.unwrap().unwrap().apply_state,
        "failed"
    );
}

/// 本机的内核库存读不出来（这里内核的路径是个目录）：面板照样启动，不在启动时退出、被 systemd 一遍遍重启
/// The local kernel inventory cannot be read (here the kernel's path is a directory): the panel still starts rather than
/// exiting at start-up and being restarted by systemd over and over
#[tokio::test]
async fn the_panel_starts_when_the_kernel_inventory_cannot_be_read() {
    let directory = tempdir().unwrap();
    let settings = app_settings(&directory);
    std::fs::create_dir(&settings.kixdns_binary).unwrap();

    let _app = build_app(settings).await.unwrap();
}

/// 写到一半断掉（断电、进程被杀）留下的临时文件：启动时在面板写文件的每个目录里删掉；名字只是像的不碰
/// Temporary files left by writes cut short (a power loss, a killed process): removed at start-up from every directory
/// the panel writes to, while names that only look alike stay
#[tokio::test]
async fn start_up_removes_what_interrupted_writes_left_behind() {
    let directory = tempdir().unwrap();
    let root = directory.path();
    let mut settings = app_settings(&directory);
    // 各在各的目录里，一处的清理碰巧清了另一处也看得出 / Each in a directory of its own, so a sweep clearing another's
    // files by accident shows
    for name in ["etc", "bin", "state", "geo", "versions/fork-77-0123"] {
        std::fs::create_dir_all(root.join(name)).unwrap();
    }
    std::fs::rename(&settings.config_path, root.join("etc/pipeline.json")).unwrap();
    settings.config_path = root.join("etc/pipeline.json");
    settings.kixdns_binary = root.join("bin/kixdns");
    settings.github_token_path = root.join("state/github-token");
    let left = [
        "etc/.kixdns-panel-a1B2c3",
        "geo/.geo-download-Zz9Yy8",
        "geo/.geo-write-000000",
        "versions/.version-Qw3Er5/kixdns",
        "versions/fork-77-0123/.manifest-AbC123",
        "bin/.kixdns-candidate-AbCdEf",
        "bin/.kixdns-rollback-123abc",
        "state/.github-token-xYz789",
    ];
    let kept = [
        "etc/.kixdns-panel-backup.json",
        "geo/.geo-write-abc",
        "geo/notes.txt",
        "versions/fork-77-0123/manifest.json",
        "bin/.kixdns-candidate-AbCdEf.old",
        "state/.github-token-xYz78!",
    ];
    for name in left.iter().chain(&kept) {
        let path = root.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, b"x").unwrap();
    }

    let _app = build_app(settings).await.unwrap();

    for name in left {
        assert!(!root.join(name).exists(), "{name} is left over");
    }
    assert!(!root.join("versions/.version-Qw3Er5").exists());
    for name in kept {
        assert!(root.join(name).exists(), "{name} is not ours");
    }
}

#[tokio::test]
async fn geo_schedule_requires_sources_before_enabling() {
    let context = authenticated_app().await;
    let current = context
        .app
        .clone()
        .oneshot(
            Request::get("/api/v1/config/geo-data/schedule")
                .header(COOKIE, context.cookies.clone())
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(current.status(), StatusCode::OK);

    let forbidden = context
        .app
        .clone()
        .oneshot(
            Request::put("/api/v1/config/geo-data/schedule")
                .header(CONTENT_TYPE, "application/json")
                .header(COOKIE, context.cookies.clone())
                .body(Body::from(r#"{"interval_hours":24}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(forbidden.status(), StatusCode::FORBIDDEN);

    let rejected = context
        .app
        .oneshot(
            Request::put("/api/v1/config/geo-data/schedule")
                .header(CONTENT_TYPE, "application/json")
                .header(COOKIE, context.cookies)
                .header("x-csrf-token", context.csrf_token)
                .body(Body::from(r#"{"interval_hours":24}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(rejected.status(), StatusCode::BAD_REQUEST);
    let payload: Value =
        serde_json::from_slice(&to_bytes(rejected.into_body(), 64 * 1024).await.unwrap()).unwrap();
    assert_eq!(payload["error"]["code"], "geo_data_schedule_empty");
}

#[tokio::test]
async fn audit_api_requires_auth_and_uses_stable_cursor_pagination() {
    let context = authenticated_app().await;
    let unauthorized = context
        .app
        .clone()
        .oneshot(Request::get("/api/v1/audit").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);

    let cleanup = context
        .app
        .clone()
        .oneshot(
            Request::post("/api/v1/config/geo-data/cleanup")
                .header(COOKIE, context.cookies.clone())
                .header("x-csrf-token", context.csrf_token.clone())
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(cleanup.status(), StatusCode::OK);

    let first = context
        .app
        .clone()
        .oneshot(
            Request::get("/api/v1/audit?limit=1")
                .header(COOKIE, context.cookies.clone())
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(first.status(), StatusCode::OK);
    let first: Value =
        serde_json::from_slice(&to_bytes(first.into_body(), 64 * 1024).await.unwrap()).unwrap();
    assert_eq!(first["events"].as_array().unwrap().len(), 1);
    assert_eq!(first["events"][0]["action"], "config.geo_data.cleanup");
    let first_id = first["events"][0]["id"].as_i64().unwrap();
    let cursor = first["next_cursor"].as_i64().unwrap();

    let second = context
        .app
        .clone()
        .oneshot(
            Request::get(format!("/api/v1/audit?limit=1&before_id={cursor}"))
                .header(COOKIE, context.cookies.clone())
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let second: Value =
        serde_json::from_slice(&to_bytes(second.into_body(), 64 * 1024).await.unwrap()).unwrap();
    assert_ne!(second["events"][0]["id"], first_id);
    assert!(second["next_cursor"].is_null());

    let filtered = context
        .app
        .clone()
        .oneshot(
            Request::get("/api/v1/audit?action_prefix=config.")
                .header(COOKIE, context.cookies.clone())
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let filtered: Value =
        serde_json::from_slice(&to_bytes(filtered.into_body(), 64 * 1024).await.unwrap()).unwrap();
    assert_eq!(filtered["events"].as_array().unwrap().len(), 1);

    let invalid = context
        .app
        .oneshot(
            Request::get("/api/v1/audit?action_prefix=%25")
                .header(COOKIE, context.cookies)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(invalid.status(), StatusCode::BAD_REQUEST);
}

// 只测被拒的一侧：合法级别会真的去跑 journalctl，测试机上未必有那个 unit。
// Only the rejected side is tested here: a valid level really runs journalctl,
// and the test host need not have the unit.
#[tokio::test]
async fn logs_api_rejects_levels_outside_the_three_buckets() {
    let context = authenticated_app().await;
    let unauthorized = context
        .app
        .clone()
        .oneshot(
            Request::get("/api/v1/logs?level=error")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);

    for level in ["debug", "warn", "ERROR", "", "4..4"] {
        let invalid = context
            .app
            .clone()
            .oneshot(
                Request::get(format!("/api/v1/logs?level={level}"))
                    .header(COOKIE, context.cookies.clone())
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(invalid.status(), StatusCode::BAD_REQUEST, "level={level:?}");
        let payload: Value =
            serde_json::from_slice(&to_bytes(invalid.into_body(), 64 * 1024).await.unwrap())
                .unwrap();
        assert_eq!(
            payload["error"]["code"], "log_level_invalid",
            "level={level:?}"
        );
    }
}

#[test]
fn rejected_validation_cannot_reach_config_write() {
    let validation = ValidationResult {
        protocol_version: 1,
        valid: false,
        pipeline_count: 0,
        rule_count: 0,
        warnings: None,
        coded_warnings: None,
    };
    assert!(ensure_validation_accepted(&validation).is_err());
}

#[tokio::test]
async fn config_version_delete_protects_current_version_and_requires_csrf() {
    let context = authenticated_app().await;

    let config_response = context
        .app
        .clone()
        .oneshot(
            Request::get("/api/v1/config")
                .header(COOKIE, context.cookies.clone())
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let config: Value = serde_json::from_slice(
        &to_bytes(config_response.into_body(), 64 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();

    let versions_response = context
        .app
        .clone()
        .oneshot(
            Request::get("/api/v1/config/versions")
                .header(COOKIE, context.cookies.clone())
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let versions: Value = serde_json::from_slice(
        &to_bytes(versions_response.into_body(), 64 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    let current_id = versions["versions"][0]["id"].as_i64().unwrap();
    let endpoint = format!("/api/v1/config/versions/{current_id}");
    let body = format!(
        r#"{{"expected_sha256":"{}"}}"#,
        config["sha256"].as_str().unwrap()
    );

    let unauthorized = context
        .app
        .clone()
        .oneshot(
            Request::delete(&endpoint)
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(body.clone()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);

    let forbidden = context
        .app
        .clone()
        .oneshot(
            Request::delete(&endpoint)
                .header(CONTENT_TYPE, "application/json")
                .header(COOKIE, context.cookies.clone())
                .body(Body::from(body.clone()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(forbidden.status(), StatusCode::FORBIDDEN);

    let protected = context
        .app
        .oneshot(
            Request::delete(endpoint)
                .header(CONTENT_TYPE, "application/json")
                .header(COOKIE, context.cookies)
                .header("x-csrf-token", context.csrf_token)
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(protected.status(), StatusCode::CONFLICT);
    let payload: Value =
        serde_json::from_slice(&to_bytes(protected.into_body(), 64 * 1024).await.unwrap()).unwrap();
    assert_eq!(payload["error"]["code"], "config_version_active");
}

#[tokio::test]
async fn config_version_bulk_delete_removes_selected_versions_atomically() {
    let context = authenticated_app().await;
    let config_response = context
        .app
        .clone()
        .oneshot(
            Request::get("/api/v1/config")
                .header(COOKIE, context.cookies.clone())
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let config: Value = serde_json::from_slice(
        &to_bytes(config_response.into_body(), 64 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    let save_body = serde_json::json!({
        "content": {
            "version": "1.0",
            "pipelines": []
        },
        "expected_sha256": config["sha256"],
        "message": "批量删除测试"
    });
    let save_response = context
        .app
        .clone()
        .oneshot(
            Request::put("/api/v1/config")
                .header(CONTENT_TYPE, "application/json")
                .header(COOKIE, context.cookies.clone())
                .header("x-csrf-token", context.csrf_token.clone())
                .body(Body::from(save_body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(save_response.status(), StatusCode::OK);
    let saved: Value = serde_json::from_slice(
        &to_bytes(save_response.into_body(), 64 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    let version_id = saved["version_id"].as_i64().unwrap();
    let delete_body = serde_json::json!({
        "ids": [version_id],
        "expected_sha256": saved["sha256"]
    });

    let deleted_response = context
        .app
        .clone()
        .oneshot(
            Request::delete("/api/v1/config/versions/bulk")
                .header(CONTENT_TYPE, "application/json")
                .header(COOKIE, context.cookies.clone())
                .header("x-csrf-token", context.csrf_token)
                .body(Body::from(delete_body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(deleted_response.status(), StatusCode::OK);
    let deleted: Value = serde_json::from_slice(
        &to_bytes(deleted_response.into_body(), 64 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(deleted["deleted_ids"], serde_json::json!([version_id]));

    let versions_response = context
        .app
        .oneshot(
            Request::get("/api/v1/config/versions")
                .header(COOKIE, context.cookies)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let versions: Value = serde_json::from_slice(
        &to_bytes(versions_response.into_body(), 64 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    assert!(
        versions["versions"]
            .as_array()
            .unwrap()
            .iter()
            .all(|version| version["id"] != version_id)
    );
}

#[tokio::test]
async fn config_document_exposes_runtime_and_version_detail() {
    let context = authenticated_app().await;
    let config_response = context
        .app
        .clone()
        .oneshot(
            Request::get("/api/v1/config")
                .header(COOKIE, context.cookies.clone())
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let config: Value = serde_json::from_slice(
        &to_bytes(config_response.into_body(), 64 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    let current_id = config["version_id"].as_i64().unwrap();
    assert_eq!(config["runtime"]["status"], "unavailable");
    assert!(config["runtime"]["active_sha256"].is_null());

    let detail_response = context
        .app
        .oneshot(
            Request::get(format!("/api/v1/config/versions/{current_id}"))
                .header(COOKIE, context.cookies)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(detail_response.status(), StatusCode::OK);
    let detail: Value = serde_json::from_slice(
        &to_bytes(detail_response.into_body(), 64 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(detail["id"], current_id);
    assert_eq!(detail["content"]["pipelines"], serde_json::json!([]));
}

#[tokio::test]
async fn config_save_while_kixdns_is_stopped_creates_pending_version() {
    let context = authenticated_app().await;
    let current = context
        .app
        .clone()
        .oneshot(
            Request::get("/api/v1/config")
                .header(COOKIE, context.cookies.clone())
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(current.status(), StatusCode::OK);
    let current: Value =
        serde_json::from_slice(&to_bytes(current.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let expected_sha256 = current["sha256"].as_str().unwrap();

    let response = context
        .app
        .clone()
        .oneshot(
            Request::put("/api/v1/config")
                .header(CONTENT_TYPE, "application/json")
                .header(COOKIE, context.cookies.clone())
                .header("x-csrf-token", context.csrf_token.clone())
                .body(Body::from(format!(
                    r#"{{"content":{{"pipelines":[{{"id":"stopped-test","rules":[]}}]}}, "expected_sha256":"{expected_sha256}", "message":"stopped runtime"}}"#
                )))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
    let payload: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(payload["apply_state"], "pending");
    assert!(payload["active_config"].is_null());
    assert!(
        !body
            .windows(b"No such file".len())
            .any(|window| window == b"No such file")
    );
    assert!(
        !body
            .windows(b"os error 2".len())
            .any(|window| window == b"os error 2")
    );
    let formal_content: Value = serde_json::from_slice(
        &std::fs::read(context.directory.path().join("pipeline.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(formal_content["pipelines"], serde_json::json!([]));

    let document = context
        .app
        .oneshot(
            Request::get("/api/v1/config")
                .header(COOKIE, context.cookies)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(document.status(), StatusCode::OK);
    let document: Value =
        serde_json::from_slice(&to_bytes(document.into_body(), 64 * 1024).await.unwrap()).unwrap();
    assert_eq!(document["runtime"]["apply_state"], "pending");
    assert_eq!(document["pending"]["message"], "stopped runtime");
    assert_eq!(document["content"]["pipelines"][0]["id"], "stopped-test");
}

#[tokio::test]
async fn kernel_switches_require_authentication_and_csrf() {
    let context = authenticated_app().await;
    for (endpoint, body) in [
        ("/api/v1/kixdns/kernel/update", r#"{"source_id":42}"#),
        ("/api/v1/kixdns/kernel/rollback", ""),
    ] {
        let unauthorized = context
            .app
            .clone()
            .oneshot(
                Request::post(endpoint)
                    .header(CONTENT_TYPE, "application/json")
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            unauthorized.status(),
            StatusCode::UNAUTHORIZED,
            "{endpoint}"
        );

        let forbidden = context
            .app
            .clone()
            .oneshot(
                Request::post(endpoint)
                    .header(COOKIE, context.cookies.clone())
                    .header(CONTENT_TYPE, "application/json")
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(forbidden.status(), StatusCode::FORBIDDEN, "{endpoint}");
    }
}

// ---------------------------------------------------------------------------
// 请求量趋势：累计计数器 → 每小时请求数
// The request trend: cumulative counters folded into per-hour request counts
// ---------------------------------------------------------------------------

/// 基准时刻取整点，让桶边界可以直接用小时算清楚。
/// A round hour as the reference point, so bucket edges are plain arithmetic.
const NOW: i64 = 1_800_000_000;

fn sample(minutes_ago: i64, started_at: i64, requests_total: i64) -> MetricSample {
    MetricSample {
        captured_at: NOW - minutes_ago * 60,
        kernel_started_at: started_at,
        requests_total,
    }
}

#[test]
fn accumulates_consecutive_deltas_without_losing_any() {
    // 连续三次采样的两段增量 100 + 150 应当一次不差地进到结果里。
    // 桶宽跟着覆盖时长走，所以这里不再断言落进几个桶——那正是写死一小时
    // 留下的毛病；要守住的是「摊派不丢数」。
    let samples = [
        sample(30, 1, 1_000),
        sample(20, 1, 1_100),
        sample(10, 1, 1_250),
    ];
    let trend = build_request_trend(&samples, NOW);

    assert_eq!(trend.total, 250, "两段增量一次不差");
    assert_eq!(
        trend.points.iter().map(|point| point.requests).sum::<u64>(),
        250,
        "各格之和等于合计",
    );
    assert!(trend.points.len() >= 2, "半小时的覆盖应当画得出曲线");
}

#[test]
fn counts_only_the_post_restart_total_when_the_kernel_restarted() {
    // 内核重启后计数器归零：8_000 → 120。
    // 单纯做减法会得到负数（饱和成 0），把重启后真实发生的 120 次请求丢掉。
    let samples = [sample(30, 1, 8_000), sample(10, 2, 120)];
    let trend = build_request_trend(&samples, NOW);

    assert_eq!(trend.total, 120, "重启后的累计值就是这一段能知道的全部");
}

#[test]
fn treats_a_restart_as_a_reset_even_when_the_counter_moved_forward() {
    // 重启后内核又跑满了，累计值比重启前还高（8_000 → 9_500）。
    // 计数器单调递增的假设在这里失效：两值相减得到 1_500，
    // 而重启后真正发生的是 9_500 次。只看数值大小的实现会安静地少算。
    let samples = [sample(30, 1, 8_000), sample(10, 2, 9_500)];
    let trend = build_request_trend(&samples, NOW);

    assert_eq!(trend.total, 9_500);
}

#[test]
fn spreads_an_interval_that_spans_several_buckets_across_all_of_them() {
    // 面板停了三小时，恢复后第一次采样带来 3_000 的增量。
    // 全算在结束的那个桶里会在图上凭空造出一根尖峰。
    let samples = [sample(200, 1, 1_000), sample(20, 1, 4_000)];
    let trend = build_request_trend(&samples, NOW);

    assert!(trend.points.len() >= 3, "这一段跨过了至少三个桶");
    let peak = trend
        .points
        .iter()
        .map(|point| point.requests)
        .max()
        .unwrap();
    assert!(
        peak < 3_000,
        "增量应当摊到各桶，而不是全部堆在一个桶里，实际最高一格 {peak}"
    );
    assert!(
        trend.total.abs_diff(3_000) <= trend.points.len() as u64,
        "摊派只允许整除带来的零头误差，实际合计 {}",
        trend.total
    );
}

#[test]
fn omits_buckets_no_sample_covers() {
    // 面板刚装上两小时，只有两个桶有数据。
    // 补齐 24 格会把「那时还没开始采」画成「那时没有请求」。
    let samples = [sample(110, 1, 100), sample(50, 1, 400), sample(5, 1, 900)];
    let trend = build_request_trend(&samples, NOW);

    assert!(
        trend.points.len() < 24,
        "没有采样覆盖的桶不出现在结果里，实际 {} 格",
        trend.points.len()
    );
    assert_eq!(trend.total, 800);
}

#[test]
fn drops_samples_that_fall_before_the_window() {
    // 窗口左边界之外的采样只用来给第一个桶提供减法基准，本身不产生数据点。
    let samples = [sample(24 * 60 + 90, 1, 500), sample(10, 1, 900)];
    let trend = build_request_trend(&samples, NOW);

    let earliest = trend.points.first().expect("窗口内应当有数据点");
    assert!(
        earliest.start_unix >= NOW - 24 * 3_600,
        "数据点不能落在 24 小时窗口之前"
    );
}

#[test]
fn ignores_samples_that_did_not_advance_in_time() {
    // 同一秒重复写入时不应当产生除零。
    let samples = [sample(10, 1, 100), sample(10, 1, 100)];
    let trend = build_request_trend(&samples, NOW);

    assert_eq!(trend.total, 0);
    assert!(trend.points.is_empty());
    // 什么也没画：也就没有「采到哪一刻」可说 / Nothing drawn, so no moment the samples run to
    assert_eq!(trend.sampled_until_unix, None);
}

#[test]
fn names_the_moment_the_samples_run_to_after_sampling_stopped() {
    // 采样 50 分钟前停了（KixDNS 停了、读不到）。桶从「现在」往回切，最后一个桶的末尾就是现在，
    // 页面拿它当「截至」会说出 50 分钟并不存在的数据；趋势要自己报出最后一次采样在哪一刻。
    // Sampling stopped 50 minutes ago (KixDNS stopped or unreadable). The buckets are cut back from now, so the last one ends now;
    // a page taking that as 截至 would claim 50 minutes of data that do not exist, so the trend reports its last sample itself
    let samples: Vec<MetricSample> = (0..=10)
        .map(|step| sample(50 + (10 - step) * 60, 1, 1_000 + step * 600))
        .collect();
    let trend = build_request_trend(&samples, NOW);
    assert_eq!(trend.sampled_until_unix, Some(NOW - 50 * 60));
    let last = trend.points.last().expect("停之前的十个小时画得出来");
    assert!(
        last.start_unix + trend.bucket_seconds > NOW - 50 * 60,
        "最后一个桶越过了最后一次采样，这正是不能拿桶的末尾当「截至」的原因"
    );

    // 三分钟以后再读（定时刷新）：桶跟着现在挪，「采到哪一刻」不动 / Read again three minutes later (the timed refresh): the buckets
    // follow now, the moment the samples run to does not move
    let later = build_request_trend(&samples, NOW + 3 * 60);
    assert_eq!(later.sampled_until_unix, Some(NOW - 50 * 60));

    // 接口里就叫这个名字，页面按它读 / The API carries it under this name, and the page reads it so
    let json = serde_json::to_value(&trend).unwrap();
    assert_eq!(json["sampled_until_unix"], NOW - 50 * 60);
}

#[test]
fn names_the_latest_sample_while_sampling_goes_on() {
    // 还在采：最后一次采样就在半分钟前 / Still sampling: the last sample was half a minute ago
    let samples = [
        sample(120, 1, 100),
        sample(61, 1, 400),
        MetricSample {
            captured_at: NOW - 30,
            kernel_started_at: 1,
            requests_total: 900,
        },
    ];
    let trend = build_request_trend(&samples, NOW);
    assert_eq!(trend.sampled_until_unix, Some(NOW - 30));

    // 系统时钟往回拨过：最后一次采样记在「现在」之后。画出来的只到现在，就说到现在 / The system clock was set back: the last sample is
    // stamped after now. What is drawn ends now, so that is the moment named
    let ahead = [
        sample(120, 1, 100),
        MetricSample {
            captured_at: NOW + 90,
            kernel_started_at: 1,
            requests_total: 900,
        },
    ];
    assert_eq!(
        build_request_trend(&ahead, NOW).sampled_until_unix,
        Some(NOW)
    );
}

#[test]
fn has_no_sample_moment_without_samples() {
    // 刚装上、一次也没采到 / Freshly installed, nothing sampled yet
    let trend = build_request_trend(&[], NOW);
    assert!(trend.points.is_empty());
    assert_eq!(trend.sampled_until_unix, None);
    let json = serde_json::to_value(&trend).unwrap();
    assert!(json["sampled_until_unix"].is_null());

    // 采样全在 24 小时窗口之前（停了一天多）：窗口里什么也没画，也就不说采到哪一刻 / Every sample predates the 24-hour window (stopped for
    // over a day): nothing is drawn in the window, so no moment is named
    let stale = [sample(30 * 60, 1, 100), sample(26 * 60, 1, 400)];
    let trend = build_request_trend(&stale, NOW);
    assert!(trend.points.is_empty());
    assert_eq!(trend.sampled_until_unix, None);
}

// ---------------------------------------------------------------------------
// 桶宽跟着已采到的时长走
// The bucket width follows the period actually collected
// ---------------------------------------------------------------------------

#[test]
fn draws_a_curve_within_the_first_half_hour() {
    // 面板刚跑 25 分钟、每分钟一次采样。桶宽写死一小时的话这 26 个样本全落进
    // 同一个桶，只剩一个点连不成线，页面于是一直说「趋势需要至少两次采样」。
    let samples: Vec<MetricSample> = (0..=25)
        .map(|minute| sample(25 - minute, 1, 1_000 + minute * 40))
        .collect();
    let trend = build_request_trend(&samples, NOW);

    assert!(
        trend.points.len() >= 2,
        "跑了 25 分钟就该画得出曲线，实际只有 {} 个点",
        trend.points.len()
    );
    assert!(trend.bucket_seconds < 3_600, "桶宽应当小于一小时");
    assert_eq!(trend.total, 1_000, "25 段每段 40 次");
}

#[test]
fn keeps_hourly_buckets_once_a_full_day_is_collected() {
    // 攒满 24 小时之后回到一小时一格，也就是设计稿里那张图。
    let samples = [sample(24 * 60, 1, 0), sample(0, 1, 240_000)];
    let trend = build_request_trend(&samples, NOW);
    assert_eq!(trend.bucket_seconds, 3_600);
}

#[test]
fn never_goes_finer_than_the_sampling_interval() {
    // 比采样间隔还细的桶里没有第二个数据点可填，只会画出锯齿。
    assert_eq!(trend_bucket_seconds(60), 60);
    assert_eq!(trend_bucket_seconds(5), 60);
    assert_eq!(trend_bucket_seconds(0), 60);
}

/// 健康检查处停住的宿主：测试据此在切换进行到一半时断开「请求」。
/// A host that halts at the health check, so the test can drop the "request"
/// while the switch is half-way through.
struct GatedHost {
    reached_health_check: tokio::sync::Notify,
    release_health_check: tokio::sync::Notify,
    calls: std::sync::Mutex<Vec<String>>,
}

impl crate::updates::ServiceHost for GatedHost {
    fn service_running(&self) -> BoxFuture<'_, Result<bool, crate::updates::UpdateError>> {
        Box::pin(async move { Ok(true) })
    }

    fn service_action(
        &self,
        action: crate::operations::ServiceAction,
    ) -> BoxFuture<'_, Result<(), crate::updates::UpdateError>> {
        Box::pin(async move {
            self.calls.lock().unwrap().push(format!("{action:?}"));
            Ok(())
        })
    }

    fn wait_until_healthy(&self) -> BoxFuture<'_, Result<(), crate::updates::UpdateError>> {
        Box::pin(async move {
            self.reached_health_check.notify_one();
            self.release_health_check.notified().await;
            Ok(())
        })
    }

    fn runtime_capabilities(
        &self,
    ) -> BoxFuture<'_, Result<Vec<String>, crate::updates::UpdateError>> {
        Box::pin(async move { Ok(Vec::new()) })
    }
}

#[tokio::test]
async fn a_dropped_request_does_not_cancel_a_version_switch() {
    use crate::updates::tests::{active_setting, switch_fixture};

    let fixture = switch_fixture().await;
    let host = std::sync::Arc::new(GatedHost {
        reached_health_check: tokio::sync::Notify::new(),
        release_health_check: tokio::sync::Notify::new(),
        calls: std::sync::Mutex::new(Vec::new()),
    });
    let manager = fixture.manager.clone();
    let worker_host = std::sync::Arc::clone(&host);
    // 外层任务扮演 hyper 为这次请求驱动的处理函数。
    // The outer task stands in for the handler hyper drives for the request.
    let request = tokio::spawn(super::updates::run_detached(async move {
        manager
            .rollback(&serde_json::json!({"pipelines": []}), &*worker_host)
            .await
            .map_err(|error| crate::error::AppError::Internal(error.into()))
    }));
    host.reached_health_check.notified().await;

    // 浏览器断开：处理函数的 future 被丢弃。
    // The browser disconnects: the handler future is dropped.
    request.abort();
    assert!(request.await.unwrap_err().is_cancelled());
    host.release_health_check.notify_one();

    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    while active_setting(&fixture.database).await != Some(fixture.target_setting()) {
        assert!(
            tokio::time::Instant::now() < deadline,
            "切换在请求断开后停在了半路：活动版本没有记录"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(std::fs::read(&fixture.binary_path).unwrap(), fixture.target);
    assert_eq!(host.calls.lock().unwrap().as_slice(), ["Restart"]);
}

#[tokio::test]
async fn a_panicking_version_switch_becomes_an_internal_error() {
    let result = super::updates::run_detached(async {
        assert!(!std::hint::black_box(true), "切换任务故意 panic");
        Ok(())
    })
    .await;

    assert!(matches!(result, Err(crate::error::AppError::Internal(_))));
}

#[test]
fn caps_the_bucket_at_an_hour_however_long_it_has_run() {
    // 跑了一周也不会变成一天一格：窗口固定看最近的一段，不是全部历史。
    assert_eq!(trend_bucket_seconds(7 * 24 * 3_600), 3_600);
}

/// 内核不在（或是 p28 之前的版本）时，指定客户端 IP、测试草稿都要明确拒绝，不能悄悄退回成普通查询。
/// Without a kernel (or with one before p28), an assigned client IP and a draft test are refused plainly, never quietly downgraded to a plain query.
#[tokio::test]
async fn dns_diagnostic_refuses_options_the_kernel_does_not_declare() {
    let context = authenticated_app().await;
    for (body, code) in [
        (
            serde_json::json!({ "domain": "example.com", "record_type": "A", "client_ip": "192.168.1.9" }),
            "diagnostic_client_unsupported",
        ),
        (
            serde_json::json!({ "domain": "example.com", "record_type": "A", "config": { "pipelines": [] } }),
            "diagnostic_candidate_unsupported",
        ),
    ] {
        let response = context
            .app
            .clone()
            .oneshot(
                Request::post("/api/v1/diagnostics/dns")
                    .header(COOKIE, context.cookies.clone())
                    .header("x-csrf-token", context.csrf_token.clone())
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let payload: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 64 * 1024).await.unwrap())
                .unwrap();
        assert_eq!(payload["error"]["code"], code, "{payload}");
    }
}

/// 一次正则检查的请求：每个正则带上它用在哪儿（`domain`、`txt`） / One regex check request: each regex with where it is used
/// (`domain`, `txt`)
fn regex_check_request(
    context: &AuthenticatedApp,
    items: &[(&str, &str)],
    csrf: bool,
    cookies: bool,
) -> Request<Body> {
    let patterns: Vec<Value> = items
        .iter()
        .map(|(kind, pattern)| serde_json::json!({ "kind": kind, "pattern": pattern }))
        .collect();
    regex_check_body(
        context,
        serde_json::json!({ "patterns": patterns }).to_string(),
        csrf,
        cookies,
    )
}

fn regex_check_body(
    context: &AuthenticatedApp,
    body: String,
    csrf: bool,
    cookies: bool,
) -> Request<Body> {
    let mut request =
        Request::post("/api/v1/config/regex-check").header(CONTENT_TYPE, "application/json");
    if cookies {
        request = request.header(COOKIE, context.cookies.clone());
    }
    if csrf {
        request = request.header("x-csrf-token", context.csrf_token.clone());
    }
    request.body(Body::from(body)).unwrap()
}

/// 正则检查照内核编译域名和 TXT 正则的办法回答：`testdata/kernel-regex.json` 里每一条都是拿内核的 `config::validate` 跑出来的，
/// 这里的回答（内核收、不收和不收的原话）一条不差，TXT 的照 TXT 的上限。要登录、要 CSRF，和别的检查一样；一次太多的整个不收
/// The regex check answers as the kernel compiles name and TXT regexes: each entry of `testdata/kernel-regex.json` came from the
/// kernel's `config::validate`, and the answers here (taken or refused, and the kernel's words for a refusal) match every one, a TXT
/// regex by the TXT limits. It takes a session and CSRF as the other checks do; too many at once is refused whole
#[tokio::test]
async fn regex_check_answers_as_the_kernel_compiles() {
    #[derive(serde::Deserialize)]
    struct Case {
        kind: String,
        pattern: String,
        error: Option<String>,
    }
    #[derive(serde::Deserialize)]
    struct Table {
        patterns: Vec<Case>,
    }
    let table: Table =
        serde_json::from_str(include_str!("../../../../testdata/kernel-regex.json")).unwrap();
    let context = authenticated_app().await;
    let one = [("domain", "a")];
    let (status, _) = send_json(&context, regex_check_request(&context, &one, true, false)).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = send_json(&context, regex_check_request(&context, &one, false, true)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let mut answered = Vec::new();
    for batch in table.patterns.chunks(200) {
        let items: Vec<(&str, &str)> = batch
            .iter()
            .map(|c| (c.kind.as_str(), c.pattern.as_str()))
            .collect();
        let (status, body) =
            send_json(&context, regex_check_request(&context, &items, true, true)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        answered.extend(body["answers"].as_array().unwrap().iter().cloned());
    }
    let expected: Vec<Value> = table
        .patterns
        .iter()
        .map(|c| match &c.error {
            None => serde_json::json!({ "verdict": "compiles" }),
            Some(error) => {
                let cause = if error.starts_with("regex pattern too long") {
                    "too-long"
                } else if error.contains("exceeds size limit") {
                    "too-big"
                } else {
                    "syntax"
                };
                serde_json::json!({ "verdict": "refused", "cause": cause, "error": error })
            }
        })
        .collect();
    let differ: Vec<(&str, &str, &Value, &Value)> = table
        .patterns
        .iter()
        .zip(answered.iter().zip(&expected))
        .filter(|(_, (got, want))| got != want)
        .map(|(case, (got, want))| (case.kind.as_str(), case.pattern.as_str(), got, want))
        .collect();
    assert!(differ.is_empty(), "{differ:#?}");
    assert_eq!(answered.len(), table.patterns.len());
    let many = vec![("domain", "a"); 201];
    let (status, body) =
        send_json(&context, regex_check_request(&context, &many, true, true)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"]["code"], "regex_check_invalid");
}

/// 一次检查花多少有上限：regex-syntax 先把整个正则展开成语法树、编译时才看大小上限，一个 `\pL` 就是几 KB。内核在解析之前看长度：
/// 域名的正则超过 16384 字节、TXT 的超过 1000 字节都不收，这里一样只看长度、不编译，再长也照样回答；请求体照 200 个 16 KiB 算，
/// 再大的整个不收。正好到上限的用 `\pL` 连写（照旧是 Unicode 字母类，编出来太大）：`\w` 在域名的正则里按 ASCII 理解（kixdns #232），
/// 连写到上限也编得出
/// What one check costs is bounded: regex-syntax spells the whole regex out as a syntax tree and the size limits only apply when it
/// compiles, a single `\pL` being several KB. The kernel looks at the length before parsing: a name regex over 16384 bytes or a TXT
/// one over 1000 is refused, and here too only the length is looked at, nothing compiled, so any length is answered; the body is
/// sized for 200 of 16 KiB, and a larger one is refused whole. The one right at the limit is `\pL` written out (still the Unicode
/// letter class, too big once compiled): `\w` reads as ASCII in a name regex (kixdns #232), and written out to the limit it compiles
#[tokio::test]
async fn regex_check_bounds_what_one_request_costs() {
    let context = authenticated_app().await;
    let cap = crate::regex_check::MAX_REGEX_BYTES;
    let at_cap = format!("{}a", r"\pL".repeat(cap / 3));
    assert_eq!(at_cap.len(), cap);
    let over = format!("{at_cap}a");
    let txt = r"\pL".repeat(cap);
    let items = [
        ("domain", at_cap.as_str()),
        ("domain", over.as_str()),
        ("txt", txt.as_str()),
    ];
    let (status, body) =
        send_json(&context, regex_check_request(&context, &items, true, true)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["answers"][0]["verdict"], "refused");
    assert_eq!(body["answers"][0]["cause"], "too-big");
    assert_eq!(
        body["answers"][1],
        serde_json::json!({
            "verdict": "refused",
            "cause": "too-long",
            "error": format!("regex pattern too long: {} bytes (max 16384)", over.len()),
        })
    );
    assert_eq!(
        body["answers"][2],
        serde_json::json!({
            "verdict": "refused",
            "cause": "too-long",
            "error": format!("regex pattern too long: {} bytes (max 1000)", txt.len()),
        })
    );
    // 200 个上限长度的正则装得下，再大一个字节就是 413 / 200 regexes at the cap fit; a byte more is a 413
    let full: Vec<(&str, String)> = (0..200).map(|_| ("domain", "a".repeat(cap))).collect();
    let full: Vec<(&str, &str)> = full.iter().map(|(k, p)| (*k, p.as_str())).collect();
    let (status, _) = send_json(&context, regex_check_request(&context, &full, true, true)).await;
    assert_eq!(status, StatusCode::OK);
    let limit = super::REGEX_CHECK_BODY_BYTES;
    let padding = limit - r#"{"patterns":[]}"#.len();
    let body = format!(r#"{{"patterns":[]{}}}"#, " ".repeat(padding));
    assert_eq!(body.len(), limit);
    let (status, _) = send_json(&context, regex_check_body(&context, body, true, true)).await;
    assert_eq!(status, StatusCode::OK);
    let body = format!(r#"{{"patterns":[]{}}}"#, " ".repeat(padding + 1));
    let (status, _) = send_json(&context, regex_check_body(&context, body, true, true)).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
}

/// 编译正则的同时最多 `REGEX_CHECK_SLOTS` 个请求：位子都占着时，再来的一直等（时钟停着，等多久都一样），有位子了才编译
/// At most `REGEX_CHECK_SLOTS` requests compile regexes at once: with every slot taken a new one waits (the clock is paused,
/// however long it waits), and compiles once a slot is free
#[tokio::test(start_paused = true)]
async fn regex_checks_take_turns_for_a_few_slots() {
    use crate::regex_check::{Answer, Kind};
    let slots = std::sync::Arc::new(tokio::sync::Semaphore::new(super::REGEX_CHECK_SLOTS));
    let held = std::sync::Arc::clone(&slots)
        .try_acquire_many_owned(u32::try_from(super::REGEX_CHECK_SLOTS).unwrap())
        .unwrap();
    let mut waiting = tokio::spawn({
        let slots = std::sync::Arc::clone(&slots);
        async move { super::check_patterns(&slots, vec![(Kind::Domain, "^a$".to_owned())]).await }
    });
    // 编译放在阻塞线程上，停着的时钟在它跑完前不往前走：真去编译了，下面就等得到回答
    // Compiling runs on a blocking thread, and the paused clock does not move on before it ends: had it compiled, the answer
    // would arrive below
    assert!(
        tokio::time::timeout(std::time::Duration::from_hours(1), &mut waiting)
            .await
            .is_err()
    );
    drop(held);
    assert_eq!(waiting.await.unwrap().unwrap(), [Answer::Compiles]);
}

#[test]
fn reload_failures_read_as_one_plain_phrase() {
    use crate::control::{ControlError, Refusal};
    assert_eq!(
        super::reload_failure(&ControlError::Rejected(Refusal {
            message: "没有给出原因".to_owned(),
            ..Refusal::default()
        })),
        "KixDNS 没有接受这份配置：没有给出原因"
    );
    assert_eq!(
        super::reload_failure(&ControlError::Unavailable(
            "No such file or directory (os error 2)".to_owned()
        )),
        "KixDNS 已停止"
    );
    assert_eq!(
        super::reload_failure(&ControlError::Unavailable(
            "KixDNS 没有及时确认新配置".to_owned()
        )),
        "KixDNS 没有及时确认新配置"
    );
    assert_eq!(
        super::reload_failure(&ControlError::Unavailable("connection refused".to_owned())),
        "连不上 KixDNS：connection refused"
    );
    // 错误号以 2 开头的别的错误（打开的文件太多、设备上没空间）不是 KixDNS 停了 / Other errors whose number starts with 2 (too many
    // open files, no space left) do not mean KixDNS stopped
    assert_eq!(
        super::reload_failure(&ControlError::Unavailable(
            "Too many open files (os error 24)".to_owned()
        )),
        "连不上 KixDNS：Too many open files (os error 24)"
    );
    // 没等到重载、内核说监视不了配置文件：原因照说，里面的错误号不会被读成 KixDNS 停了 / No reload and the kernel cannot watch the
    // file: the reason is said as it is, and the error number inside is never read as KixDNS having stopped
    let unwatched =
        "KixDNS 没有重载新配置：它监视不了配置文件（No space left on device (os error 28)）";
    assert_eq!(
        super::reload_failure(&ControlError::NotReloaded(unwatched.to_owned())),
        unwatched
    );
}

/// 假的 `KixDNS`：校验时回 422，`error` 照给出的写（内核 `config_invalid` 的样子）
/// A fake `KixDNS` answering a validation with a 422 whose `error` is as given (the shape of the kernel's
/// `config_invalid`)
fn start_fake_kixdns_refusing_validation(
    directory: &std::path::Path,
    error: Value,
) -> tokio::task::JoinHandle<()> {
    use axum::routing::{get, post};
    let listener = tokio::net::UnixListener::bind(directory.join("admin.sock")).unwrap();
    let router = Router::new()
        .route(
            "/v1/health",
            get(|| async {
                axum::Json(serde_json::json!({
                    "protocol_version": 1, "status": "ok", "pid": 1, "version": "test", "upstream_commit": "test",
                    "patchset": "p0", "started_at_unix": 0, "uptime_seconds": 1, "config_generation": 1, "capabilities": [],
                }))
            }),
        )
        .route(
            "/v1/config/validate",
            post(move || {
                let body = serde_json::json!({ "protocol_version": 1, "error": error });
                async move { (StatusCode::UNPROCESSABLE_ENTITY, axum::Json(body)) }
            }),
        );
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() })
}

/// 内核不接受一份配置：页面拿到它的原话，还有逐条列出的原因（内核 2026.11.24.17 起有）和带着代号的同样几条（声明
/// `message_codes_v1` 的内核起有），好一条条按代号说成中文列出来；更早的内核只给原话和逐条的原因，再早的只给原话，也就没有细节
/// The kernel refuses a configuration: the page gets its words, the reasons listed one by one (kernels from 2026.11.24.17
/// give them) and the same ones coded (from kernels declaring `message_codes_v1`), to list them item by item in Chinese by
/// their codes; an earlier kernel gives its words and the reasons alone, and one earlier still only its words, and so no
/// details
#[tokio::test]
async fn a_refused_validation_reaches_the_page_reason_by_reason() {
    let problems = [
        "pipelines[0].rules[1].matchers[0]: domain_suffix \".\" matches every name",
        "panel: the kernel does not read this key, so what it says has no effect; check its spelling and where it is written",
    ];
    let coded = serde_json::json!([
        {
            "place": "pipelines[0].rules[1].matchers[0]", "code": "matches_every_name",
            "args": { "matcher": "domain_suffix", "value": "." }, "text": problems[0],
        },
        { "place": "panel", "code": "key_not_read", "args": {}, "text": problems[1] },
    ]);
    for (kernel, details, coded_details) in [
        (
            serde_json::json!({
                "code": "config_invalid", "message": problems.join("; "), "problems": problems,
                "coded_problems": coded,
            }),
            serde_json::json!(problems),
            coded.clone(),
        ),
        (
            serde_json::json!({ "code": "config_invalid", "message": problems.join("; "), "problems": problems }),
            serde_json::json!(problems),
            Value::Null,
        ),
        (
            serde_json::json!({ "code": "config_invalid", "message": problems.join("; ") }),
            Value::Null,
            Value::Null,
        ),
    ] {
        let context = authenticated_app().await;
        let _kixdns = start_fake_kixdns_refusing_validation(context.directory.path(), kernel);

        let (status, payload) = post_json(
            &context,
            "/api/v1/config/validate",
            &serde_json::json!({ "pipelines": [] }),
        )
        .await;

        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{payload}");
        assert_eq!(payload["error"]["code"], "kixdns_rejected");
        assert_eq!(payload["error"]["message"], problems.join("; "));
        assert_eq!(payload["error"]["details"], details, "{payload}");
        assert_eq!(
            payload["error"]["coded_details"], coded_details,
            "{payload}"
        );
    }
}

/// 写进文件以后重载被拒：页面拿到的原因也逐条列着（`last_reload.problems`）
/// A reload refused after the write: the page gets the reasons one by one as well (`last_reload.problems`)
#[tokio::test]
async fn a_refused_reload_reaches_the_page_reason_by_reason() {
    let context = authenticated_app().await;
    let _kixdns = start_fake_kixdns_refusing(context.directory.path(), "refused-by-kixdns", None);
    let expected = get_json(&context, "/api/v1/config").await["sha256"]
        .as_str()
        .unwrap()
        .to_owned();
    let request = Request::put("/api/v1/config")
        .header(CONTENT_TYPE, "application/json")
        .header(COOKIE, context.cookies.clone())
        .header("x-csrf-token", context.csrf_token.clone())
        .body(Body::from(
            serde_json::json!({
                "content": { "pipelines": [{ "id": "refused-by-kixdns", "rules": [] }] },
                "expected_sha256": expected,
                "message": "会被拒",
            })
            .to_string(),
        ))
        .unwrap();

    let (status, payload) = send_json(&context, request).await;

    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{payload}");
    assert_eq!(payload["error"]["code"], "reload_failed");
    assert_eq!(
        payload["error"]["message"],
        "KixDNS 没有接受这份配置：监听地址被占用，仍在用之前的配置"
    );
    assert_eq!(
        payload["error"]["details"],
        serde_json::json!(["监听地址被占用"])
    );
    assert_eq!(
        payload["error"]["coded_details"],
        serde_json::json!([refused_bind("监听地址被占用")])
    );
}

// 原因单独读不出是哪件事（「校验值格式无效」）：页面拿到的要带「更新包没通过校验：」的开头，内核和面板更新都适用
// The reason alone does not say what failed (校验值格式无效): the page gets the 更新包没通过校验 opening, which fits kernel and panel updates alike
#[test]
fn an_update_verification_error_reaches_the_page_with_its_opening() {
    let error = super::map_update_error(crate::updates::UpdateError::Verification(
        "校验值格式无效".to_owned(),
    ));
    assert!(matches!(
        error,
        crate::error::AppError::Unprocessable("update_verification_failed", _)
    ));
    assert_eq!(error.to_string(), "更新包没通过校验：校验值格式无效");
}

// ---------------------------------------------------------------------------
// 待应用的版本原地生效 / Putting the pending version into effect in place
// ---------------------------------------------------------------------------

/// 假的 `KixDNS` 控制接口：报告它在用的就是磁盘上那份配置，文件一变就算重载了一次（真的 `KixDNS` 自己盯着这个文件）。
/// A fake `KixDNS` control socket: it reports the config file on disk as the one in use, and a changed file counts
/// as one reload (the real `KixDNS` watches that file itself).
/// `valid` 是校验的结论 / `valid` is what validation answers
fn start_fake_kixdns(directory: &std::path::Path, valid: bool) -> tokio::task::JoinHandle<()> {
    use axum::routing::{get, post};
    let socket = directory.join("admin.sock");
    let config = directory.join("pipeline.json");
    let listener = tokio::net::UnixListener::bind(&socket).unwrap();
    let seen = std::sync::Arc::new(std::sync::Mutex::new((String::new(), 0_u64)));
    let active = move || {
        let sha256 = crate::digest::sha256_hex(&std::fs::read(&config).unwrap());
        let mut seen = seen.lock().unwrap();
        if seen.0 != sha256 {
            seen.0.clone_from(&sha256);
            seen.1 += 1;
        }
        serde_json::json!({
            "protocol_version": 1, "generation": seen.1, "sha256": sha256, "loaded_at_unix": 0,
            "reload_sequence": seen.1, "last_reload": { "success": true, "error": null },
        })
    };
    let router = Router::new()
        .route(
            "/v1/health",
            get(|| async {
                axum::Json(serde_json::json!({
                    "protocol_version": 1, "status": "ok", "pid": 1, "version": "test", "upstream_commit": "test",
                    "patchset": "p0", "started_at_unix": 0, "uptime_seconds": 1, "config_generation": 1, "capabilities": [],
                }))
            }),
        )
        .route(
            "/v1/config/active",
            get(move || {
                let active = active.clone();
                async move { axum::Json(active()) }
            }),
        )
        .route(
            "/v1/config/validate",
            post(move || async move {
                axum::Json(serde_json::json!({ "protocol_version": 1, "valid": valid, "pipeline_count": 1, "rule_count": 0 }))
            }),
        );
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() })
}

/// 假的 `KixDNS`：报告磁盘上那份配置在用，`restart_pending` 照给出的写（None 时像旧内核一样不写）
/// A fake `KixDNS` reporting the config on disk as in use, with `restart_pending` as given (left out, as an
/// older kernel does, when None)
fn start_fake_kixdns_reporting_restart(
    directory: &std::path::Path,
    restart_pending: Option<Value>,
) -> tokio::task::JoinHandle<()> {
    use axum::routing::get;
    let socket = directory.join("admin.sock");
    let config = directory.join("pipeline.json");
    let health_dir = directory.to_path_buf();
    let listener = tokio::net::UnixListener::bind(&socket).unwrap();
    let router = Router::new()
        .route(
            "/v1/health",
            get(move || {
                // 进程号和已运行时长照目录里的文件回答，测试用它们演一个新进程、一段时间过去
                // The process id and uptime come from files in the directory, so a test can play a new process and time
                // passing
                let read = |name: &str, default: u64| {
                    std::fs::read_to_string(health_dir.join(name)).ok().and_then(|text| text.trim().parse().ok()).unwrap_or(default)
                };
                let pid = read("kernel-pid", 1);
                let body = serde_json::json!({
                    "protocol_version": 1, "status": "ok", "pid": pid, "version": "test", "upstream_commit": "test",
                    "patchset": "p0", "started_at_unix": pid * 100, "uptime_seconds": read("kernel-uptime", 60),
                    "config_generation": 1, "capabilities": [],
                });
                async move { axum::Json(body) }
            }),
        )
        .route(
            "/v1/config/active",
            get(move || {
                let mut active = serde_json::json!({
                    "protocol_version": 1, "generation": 1,
                    "sha256": crate::digest::sha256_hex(&std::fs::read(&config).unwrap()), "loaded_at_unix": 0,
                    "reload_sequence": 1, "last_reload": { "success": true, "error": null },
                });
                if let Some(pending) = &restart_pending {
                    active["restart_pending"] = pending.clone();
                }
                async move { axum::Json(active) }
            }),
        );
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() })
}

/// 内核报来的「改过、要重启才生效的设置」原样交给配置页；没有、或者旧内核不报时不写这一项
/// The settings the kernel reports as changed and waiting for a restart reach the config page as they are; with
/// none, or from an older kernel that does not report them, the field is left out
#[tokio::test]
async fn config_runtime_carries_the_settings_waiting_for_a_restart() {
    let context = authenticated_app().await;
    let kixdns = start_fake_kixdns_reporting_restart(
        context.directory.path(),
        Some(serde_json::json!(["bind_udp", "cache_capacity"])),
    );
    let document = get_json(&context, "/api/v1/config").await;
    assert_eq!(document["runtime"]["status"], "active");
    assert_eq!(
        document["runtime"]["restart_pending"],
        serde_json::json!(["bind_udp", "cache_capacity"])
    );
    kixdns.abort();
    let _ = kixdns.await;

    for reported in [Some(serde_json::json!([])), None] {
        let _ = std::fs::remove_file(context.directory.path().join("admin.sock"));
        let kixdns = start_fake_kixdns_reporting_restart(context.directory.path(), reported);
        let document = get_json(&context, "/api/v1/config").await;
        assert_eq!(document["runtime"]["status"], "active");
        assert!(document["runtime"].get("restart_pending").is_none());
        kixdns.abort();
        let _ = kixdns.await;
    }
}

async fn send_json(context: &AuthenticatedApp, request: Request<Body>) -> (StatusCode, Value) {
    let response = context.app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let body = to_bytes(response.into_body(), 256 * 1024).await.unwrap();
    (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
}

async fn get_json(context: &AuthenticatedApp, path: &str) -> Value {
    let request = Request::get(path)
        .header(COOKIE, context.cookies.clone())
        .body(Body::empty())
        .unwrap();
    let (status, body) = send_json(context, request).await;
    assert_eq!(status, StatusCode::OK, "{path}");
    body
}

async fn apply_version(context: &AuthenticatedApp, id: i64) -> (StatusCode, Value) {
    let request = Request::post(format!("/api/v1/config/versions/{id}/apply"))
        .header(COOKIE, context.cookies.clone())
        .header("x-csrf-token", context.csrf_token.clone())
        .body(Body::empty())
        .unwrap();
    send_json(context, request).await
}

/// `KixDNS` 停着时存一份，存成待应用版本，返回它的编号 / Save while `KixDNS` is down, so it is stored as a pending version; returns its id
async fn save_pending(context: &AuthenticatedApp, pipeline: &str, message: &str) -> i64 {
    let expected = get_json(context, "/api/v1/config").await["sha256"]
        .as_str()
        .unwrap()
        .to_owned();
    let body = serde_json::json!({
        "content": { "pipelines": [{ "id": pipeline, "rules": [] }] },
        "expected_sha256": expected,
        "message": message,
    });
    let request = Request::put("/api/v1/config")
        .header(CONTENT_TYPE, "application/json")
        .header(COOKIE, context.cookies.clone())
        .header("x-csrf-token", context.csrf_token.clone())
        .body(Body::from(body.to_string()))
        .unwrap();
    let (status, payload) = send_json(context, request).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(payload["apply_state"], "pending");
    payload["version_id"].as_i64().unwrap()
}

// 「现在应用」让待应用的那个版本原地生效：不新建版本，编号和备注都不变；再按一次只回「已生效」，不再多出版本
// 现在应用 puts the pending version itself into effect: no new version, its number and note stay; pressing again only
// answers 已生效 and adds no version
#[tokio::test]
async fn applying_the_pending_version_keeps_its_number_and_note() {
    let context = authenticated_app().await;
    let pending = save_pending(&context, "in-place", "把视频域名交给 CDN 组").await;
    let count = get_json(&context, "/api/v1/config/versions").await["versions"]
        .as_array()
        .unwrap()
        .len();
    let _kixdns = start_fake_kixdns(context.directory.path(), true);

    for _ in 0..2 {
        let (status, payload) = apply_version(&context, pending).await;
        assert_eq!(status, StatusCode::OK, "{payload}");
        assert_eq!(payload["version_id"], pending);
        assert_eq!(payload["apply_state"], "applied");
        assert!(payload["active_config"].is_object());
    }

    let versions = get_json(&context, "/api/v1/config/versions").await["versions"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(versions.len(), count, "no new version");
    let applied = versions.iter().find(|v| v["id"] == pending).unwrap();
    assert_eq!(applied["apply_state"], "applied");
    assert_eq!(applied["message"], "把视频域名交给 CDN 组");
    let document = get_json(&context, "/api/v1/config").await;
    assert!(document["pending"].is_null());
    assert_eq!(document["version_id"], pending);
    let formal: Value = serde_json::from_slice(
        &std::fs::read(context.directory.path().join("pipeline.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(formal["pipelines"][0]["id"], "in-place");
}

// 按下时待应用的已经不是这一版（别处又存了一版）：回冲突，什么都不动
// The pending version is no longer the one pressed (another was saved meanwhile): a conflict, and nothing changes
#[tokio::test]
async fn applying_a_version_that_is_no_longer_pending_is_a_conflict() {
    let context = authenticated_app().await;
    let first = save_pending(&context, "first", "第一版").await;
    let second = save_pending(&context, "second", "第二版").await;
    let (status, payload) = apply_version(&context, first).await;
    assert_eq!(status, StatusCode::CONFLICT, "{payload}");
    assert_eq!(payload["error"]["code"], "config_conflict");
    let document = get_json(&context, "/api/v1/config").await;
    assert_eq!(document["pending"]["version_id"], second);
}

async fn apply_audits(context: &AuthenticatedApp) -> usize {
    get_json(context, "/api/v1/audit?action_prefix=config.apply").await["events"]
        .as_array()
        .unwrap()
        .len()
}

// KixDNS 连不上时按「现在应用」：版本还是待应用，审计里不记一条什么都没做的「应用」
// 现在应用 while KixDNS is unreachable: the version stays pending, and no 「应用」 that did nothing is audited
#[tokio::test]
async fn applying_while_kixdns_is_unreachable_stays_pending_unaudited() {
    let context = authenticated_app().await;
    let pending = save_pending(&context, "deferred", "先存着").await;
    let (status, payload) = apply_version(&context, pending).await;
    assert_eq!(status, StatusCode::OK, "{payload}");
    assert_eq!(payload["apply_state"], "pending");
    assert_eq!(payload["version_id"], pending);
    assert_eq!(apply_audits(&context).await, 0);
    let document = get_json(&context, "/api/v1/config").await;
    assert_eq!(document["pending"]["version_id"], pending);
}

// 后台（或者上一次按）刚让这一版试过、没有生效：再按回的是它没生效的原因，不是「别处改过了」
// The background (or an earlier press) just tried this version and it did not take: pressing again answers with why, not
// 别处改过了
#[tokio::test]
async fn applying_a_version_that_failed_answers_with_its_reason() {
    let context = authenticated_app().await;
    let pending = save_pending(&context, "refused", "会被拒").await;
    let _kixdns = start_fake_kixdns(context.directory.path(), false);
    let (status, _) = apply_version(&context, pending).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let (status, payload) = apply_version(&context, pending).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{payload}");
    assert_eq!(payload["error"]["code"], "reload_failed");
    assert!(
        payload["error"]["message"]
            .as_str()
            .unwrap()
            .contains("KixDNS 没有接受这份配置"),
        "{payload}"
    );
    assert_eq!(apply_audits(&context).await, 0);
}

// 已经生效了的版本再按一次，KixDNS 这会儿停了也照实回「已生效」（只是给不出它在用的配置）
// Pressing again on a version already in effect answers 已生效 even with KixDNS stopped right now (only the active config is unknown)
#[tokio::test]
async fn an_applied_version_answers_applied_even_with_kixdns_down() {
    let context = authenticated_app().await;
    let pending = save_pending(&context, "then-down", "生效后停了").await;
    let kixdns = start_fake_kixdns(context.directory.path(), true);
    let (status, _) = apply_version(&context, pending).await;
    assert_eq!(status, StatusCode::OK);
    kixdns.abort();
    let _ = kixdns.await;
    let (status, payload) = apply_version(&context, pending).await;
    assert_eq!(status, StatusCode::OK, "{payload}");
    assert_eq!(payload["apply_state"], "applied");
    assert!(payload["active_config"].is_null());
}

// 另一个页面还停在待应用的 #N：那一版删掉、别处又存了一版以后，按「现在应用」回冲突，不会把新存的那份当成 #N 应用
// Another page still shows pending #N: once that version is deleted and another is saved elsewhere, pressing 现在应用 is a
// conflict and never applies the newly saved content as #N
#[tokio::test]
async fn a_page_on_a_deleted_pending_version_cannot_apply_the_next_one() {
    let context = authenticated_app().await;
    let shown = save_pending(&context, "shown", "页面上的那一版").await;
    let document = get_json(&context, "/api/v1/config").await;
    let request = Request::delete(format!("/api/v1/config/versions/{shown}"))
        .header(CONTENT_TYPE, "application/json")
        .header(COOKIE, context.cookies.clone())
        .header("x-csrf-token", context.csrf_token.clone())
        .body(Body::from(
            serde_json::json!({ "expected_sha256": document["sha256"] }).to_string(),
        ))
        .unwrap();
    let (status, deleted) = send_json(&context, request).await;
    assert_eq!(status, StatusCode::OK, "{deleted}");
    let next = save_pending(&context, "saved-elsewhere", "别处新存的").await;
    let _kixdns = start_fake_kixdns(context.directory.path(), true);

    // 后台每 5 秒那一遍先让新存的生效也一样：正在用的不是 #N，还是冲突 / The same if the 5-second background pass applied the
    // new save first: what is in use is not #N, still a conflict
    let (status, payload) = apply_version(&context, shown).await;
    assert_eq!(status, StatusCode::CONFLICT, "{payload}");
    assert_eq!(apply_audits(&context).await, 0);
    assert_ne!(next, shown);
    let request = Request::get(format!("/api/v1/config/versions/{shown}"))
        .header(COOKIE, context.cookies.clone())
        .body(Body::empty())
        .unwrap();
    assert_eq!(send_json(&context, request).await.0, StatusCode::NOT_FOUND);
}

// 清空查询排行和清空缓存一样记一条操作记录；KixDNS 没清成时不记
// Clearing the query ranking is audited as flushing the cache is; nothing is recorded when KixDNS did not clear it
#[tokio::test]
async fn clearing_the_query_ranking_is_audited() {
    use axum::routing::post;
    let context = authenticated_app().await;
    let stats_audits = || async {
        get_json(&context, "/api/v1/audit?action_prefix=stats.").await["events"]
            .as_array()
            .unwrap()
            .clone()
    };
    let (status, _) = post_empty(&context, "/api/v1/stats/clear").await;
    assert_ne!(status, StatusCode::OK);
    let audits = stats_audits().await;
    assert!(audits.is_empty(), "{audits:?}");

    let listener =
        tokio::net::UnixListener::bind(context.directory.path().join("admin.sock")).unwrap();
    let router = Router::new().route(
        "/v1/stats/clear",
        post(|| async {
            axum::Json(serde_json::json!({ "protocol_version": 1, "cleared": true }))
        }),
    );
    let kixdns = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let (status, payload) = post_empty(&context, "/api/v1/stats/clear").await;
    assert_eq!(status, StatusCode::OK, "{payload}");
    let events = stats_audits().await;
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0]["action"], "stats.clear");
    assert_eq!(events[0]["actor"], "admin");
    kixdns.abort();
    let _ = kixdns.await;
}

/// 配置页挑 `GeoSite` 分类：读配置里的文件，同一个文件只读一次；相对路径、读不到的文件给出原因；不登录不给。
/// Picking `GeoSite` categories on the config page: the config's files are read, each once; a relative or
/// unreadable path comes back with the reason; nothing without signing in.
#[tokio::test]
async fn geosite_categories_come_from_the_files_the_config_names() {
    use crate::geosite_catalog::test_data::{domain, site};

    let context = authenticated_app().await;
    let mut data = site(
        "GOOGLE",
        &[domain("google.com", &[]), domain("google.cn", &["cn"])],
    );
    data.extend(site("cn", &[domain("baidu.com", &[])]));
    let local = context.directory.path().join("local.dat");
    std::fs::write(&local, &data).unwrap();
    let missing = context.directory.path().join("missing.dat");
    // 拦截列表合并的文件不当 GeoSite 分类列出来 / The blocklists' merged file is not listed for its categories
    let blocklist = context
        .directory
        .path()
        .join("geo")
        .join(format!("blocklist-{}.json", "e".repeat(64)));
    std::fs::write(
        context.directory.path().join("pipeline.json"),
        serde_json::json!({
            "pipelines": [],
            "settings": { "geosite_data_paths": [local, "relative.dat", missing, local, blocklist] },
        })
        .to_string(),
    )
    .unwrap();

    let unauthorized = context
        .app
        .clone()
        .oneshot(
            Request::get("/api/v1/config/geo-data/geosite-categories")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);

    let response = context
        .app
        .clone()
        .oneshot(
            Request::get("/api/v1/config/geo-data/geosite-categories")
                .header(COOKIE, context.cookies.clone())
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let sha256 = crate::digest::sha256_hex(&data);
    assert_eq!(
        body["files"],
        serde_json::json!([
            { "path": local, "sha256": sha256, "error": null },
            { "path": "relative.dat", "sha256": null, "error": "写的是相对路径，面板不知道 KixDNS 从哪个目录找它" },
            { "path": missing, "sha256": null, "error": "文件不存在" },
        ]),
        "each path once, in config order"
    );
    assert_eq!(body["builtin"], Value::Null);
    assert_eq!(
        body["catalogs"],
        serde_json::json!({
            sha256: [
                { "name": "cn", "domains": 1, "attributes": [] },
                { "name": "google", "domains": 2, "attributes": [{ "key": "cn", "domains": 1 }] },
            ],
        })
    );
}

/// 查询详情和诊断给地址标地区：按正在用的配置里的 `GeoIP` 数据现查，相对路径不读；地址写错、太多、没写都是 400；
/// 不登录不给。
/// Regions for the addresses of a query detail or a diagnosis: looked up in the live config's `GeoIP` data, with a
/// relative path left unread; a malformed, overlong or empty address list is a 400; nothing without signing in.
#[tokio::test]
async fn ip_regions_come_from_the_live_configs_geoip_data() {
    use crate::protobuf::test_data::{bytes_field, varint};

    let context = authenticated_app().await;
    let mut network = bytes_field(1, &[1, 2, 3, 0]);
    network.extend(varint(2 << 3));
    network.extend(varint(24));
    let mut entry = bytes_field(1, b"cn");
    entry.extend(bytes_field(2, &network));
    let dat = context.directory.path().join("geoip.dat");
    std::fs::write(&dat, bytes_field(1, &entry)).unwrap();
    let configure = |path: Value| {
        std::fs::write(
            context.directory.path().join("pipeline.json"),
            serde_json::json!({ "pipelines": [], "settings": { "geoip_dat_path": path } })
                .to_string(),
        )
        .unwrap();
    };
    configure(serde_json::json!(dat));
    let path = "/api/v1/geoip/regions?ips=1.2.3.4,10.0.0.1,%20203.0.113.9";

    let unauthorized = context
        .app
        .clone()
        .oneshot(Request::get(path).body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);

    assert_eq!(
        get_json(&context, path).await,
        serde_json::json!({ "regions": [{ "codes": ["CN"] }, { "local": true }, null] })
    );
    configure(serde_json::json!("geoip.dat"));
    assert_eq!(
        get_json(&context, path).await,
        serde_json::json!({ "regions": [null, { "local": true }, null] }),
        "a relative path is not read"
    );

    let many = vec!["1.1.1.1"; 33].join(",");
    for query in ["ips=", "ips=1.2.3.4,example.com", &format!("ips={many}")] {
        let request = Request::get(format!("/api/v1/geoip/regions?{query}"))
            .header(COOKIE, context.cookies.clone())
            .body(Body::empty())
            .unwrap();
        let (status, body) = send_json(&context, request).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{query}");
        assert_eq!(body["error"]["code"], "ip_regions_invalid", "{query}");
    }
}

/// 内置那份和导入后的副本内容一样：分类只放一份，两边都指向它。
/// The built-in file and its imported copy hold the same bytes: the categories appear once and both point at them.
#[test]
fn the_builtin_geosite_and_its_imported_copy_share_one_catalog() {
    use crate::geosite_catalog::test_data::{domain, site};

    let directory = tempdir().unwrap();
    let data = site("cn", &[domain("baidu.com", &["cn"])]);
    let builtin = directory.path().join("builtin.dat");
    let copy = directory.path().join("geosite-copy.dat");
    std::fs::write(&builtin, &data).unwrap();
    std::fs::write(&copy, &data).unwrap();
    let cache = crate::geosite_catalog::CatalogCache::default();
    let result = super::geo::read_geosite_files(
        &cache,
        &[copy.to_string_lossy().into_owned()],
        Some(builtin),
    );
    let value = serde_json::to_value(&result).unwrap();
    let sha256 = crate::digest::sha256_hex(&data);
    assert_eq!(value["files"][0]["sha256"], sha256);
    assert_eq!(value["builtin"]["sha256"], sha256);
    assert_eq!(value["catalogs"].as_object().unwrap().len(), 1);
}

// ---------------------------------------------------------------------------
// 查询日志 / The query log
// ---------------------------------------------------------------------------

/// 假内核的查询日志交接区：`ring` 里是还留着的那些，`newest` 是编到第几条了
/// The fake kernel's query-log ring: `ring` holds what is still there, `newest` the last number given out
struct FakeQueryLog {
    instance: u64,
    ring: Vec<Value>,
    newest: u64,
    untracked: u64,
    capabilities: Vec<&'static str>,
    /// 每次来取时要的条数 / How many records each take asked for
    limits: Vec<usize>,
    /// 每次来取时的游标、游标所属的进程、让内核等多久（毫秒）/ Each take's cursor, the process the cursor belongs to,
    /// and how long it let the kernel wait (ms)
    takes: Vec<FakeTake>,
    /// 一次要得比这多，应答就超过 8 MiB / Asking for more than this makes the reply exceed 8 MiB
    oversize_above: Option<usize>,
    /// 带着这一条时应答就超过 8 MiB / A reply carrying this record exceeds 8 MiB
    oversize_seq: Option<u64>,
    /// 拼得慢的那几页 / The pages slow to build
    slow_takes: Vec<SlowTake>,
    /// 说认 `until` 却不照着办，交得比要的多 / Claims `until` but ignores it, handing over more than asked
    ignores_until: bool,
    /// 从头来要编好的记录时交的一页（内核生成的样本）/ The page handed over when encoded records are asked for from the
    /// start (a sample the kernel generated)
    records_sample: Option<Vec<u8>>,
    /// 给了就照要的范围交编好的记录，每条都是这一条 / When given, encoded records are handed over for the range asked,
    /// each being this one
    repeated_record: Option<Vec<u8>>,
    /// 来要编好的记录的次数 / How many takes asked for encoded records
    records_takes: usize,
}

/// 每次来取时的游标、只要到哪一条、游标所属的进程、说存好到哪一条、让内核等多久（毫秒）/ Each take's cursor, the
/// last number it asked for, the process the cursor belongs to, how far it says is stored, and how long it let the
/// kernel wait (ms)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FakeTake {
    after: u64,
    until: Option<u64>,
    instance: Option<u64>,
    stored: Option<u64>,
    wait_ms: Option<u64>,
}

/// 内核拼这一页拼得慢：从这个游标来取时先等这么多毫秒，这期间换成了这个进程、交接区里只剩这些（换了进程，或者前面
/// 被挤掉了一截），没记下的累计到了这么多。别的页照常马上回
/// The kernel is slow to build this page: a take from this cursor waits this many milliseconds first, and meanwhile
/// the process becomes this one with only these records left in the ring (a restart, or a stretch at the front pushed
/// out) and the unrecorded count reaches this. Other pages are answered at once as usual
struct SlowTake {
    after: u64,
    delay_ms: u64,
    instance: u64,
    ring: Vec<Value>,
    untracked: u64,
}

type SharedQueryLog = std::sync::Arc<std::sync::Mutex<FakeQueryLog>>;

fn fake_query_log(ring: Vec<Value>) -> SharedQueryLog {
    let newest = ring
        .last()
        .map_or(0, |entry| entry["seq"].as_u64().unwrap());
    std::sync::Arc::new(std::sync::Mutex::new(FakeQueryLog {
        instance: 100,
        ring,
        newest,
        untracked: 0,
        capabilities: vec!["querylog_v1"],
        limits: Vec::new(),
        takes: Vec::new(),
        oversize_above: None,
        oversize_seq: None,
        slow_takes: Vec::new(),
        ignores_until: false,
        records_sample: None,
        repeated_record: None,
        records_takes: 0,
    }))
}

/// 编好的记录那种写法的一页：给了重复的那条就照 `page` 的范围交，否则从头来要时是样本，别的时候一条也没有
/// A page in the encoded-records way: with the repeated record given, the range `page` holds; otherwise the
/// sample when asked from the start, and no records at any other time
fn fake_records_page(log: &FakeQueryLog, after: u64, page: &Value) -> Vec<u8> {
    fn number(page: &mut Vec<u8>, mut value: u64) {
        while value >= 0x80 {
            page.push(value.to_le_bytes()[0] | 0x80);
            value >>= 7;
        }
        page.push(value.to_le_bytes()[0]);
    }
    if after == 0
        && let Some(sample) = &log.records_sample
    {
        return sample.clone();
    }
    if let Some(record) = &log.repeated_record {
        let entries = page["entries"].as_array().unwrap();
        let mut written = crate::querylog_records::MAGIC.to_vec();
        let missed = page["missed"].as_u64().unwrap();
        for value in [1, log.instance, 16_384, log.newest, missed, log.untracked] {
            number(&mut written, value);
        }
        written.push(u8::from(page["more"].as_bool().unwrap()));
        let first = entries
            .first()
            .map_or(after + 1, |entry| entry["seq"].as_u64().unwrap());
        number(&mut written, first);
        number(&mut written, entries.len() as u64);
        for _ in entries {
            number(&mut written, record.len() as u64);
            written.extend_from_slice(record);
        }
        return written;
    }
    let mut page = crate::querylog_records::MAGIC.to_vec();
    for value in [1, log.instance, 16_384, log.newest, 0, log.untracked] {
        number(&mut page, value);
    }
    page.push(0);
    number(&mut page, after + 1);
    number(&mut page, 0);
    page
}

/// 按内核的规矩交出一页 / Hands out a page by the kernel's rules
fn fake_querylog_page(
    log: &mut FakeQueryLog,
    query: &std::collections::HashMap<String, u64>,
) -> Value {
    let after = query["after"];
    let limit = usize::try_from(query["limit"]).unwrap();
    log.limits.push(limit);
    let asked = query.get("until").copied();
    log.takes.push(FakeTake {
        after,
        until: asked,
        instance: query.get("instance").copied(),
        stored: query.get("stored").copied(),
        wait_ms: query.get("wait_ms").copied(),
    });
    let until = asked.filter(|_| !log.ignores_until);
    let seq = |entry: &Value| entry["seq"].as_u64().unwrap();
    let first_kept = log.ring.first().map_or(log.newest + 1, seq);
    let entries: Vec<Value> = log
        .ring
        .iter()
        .filter(|entry| seq(entry) > after && until.is_none_or(|until| seq(entry) <= until))
        .take(limit)
        .cloned()
        .collect();
    let missed = first_kept
        .saturating_sub(after + 1)
        .min(until.map_or(u64::MAX, |until| until.saturating_sub(after)));
    let more = after + missed + (entries.len() as u64) < log.newest;
    let mut page = serde_json::json!({
        "protocol_version": 1, "instance": log.instance, "capacity": 4096, "newest_seq": log.newest,
        "missed": missed, "untracked": log.untracked, "more": more, "entries": entries,
    });
    let carries_huge = log
        .oversize_seq
        .is_some_and(|huge| entries.iter().any(|entry| seq(entry) == huge));
    if carries_huge || log.oversize_above.is_some_and(|most| limit > most) {
        page["padding"] = Value::String("x".repeat(9 * 1024 * 1024));
    }
    page
}

/// 假的内核：报告磁盘上那份配置在用，按内核的规矩交出查询日志（`missed` 和 `more` 的算法一样）
/// A fake kernel: it reports the config on disk as in use and hands out its query log by the kernel's rules (`missed`
/// and `more` computed the same way)
fn start_fake_querylog_kernel(
    directory: &std::path::Path,
    log: SharedQueryLog,
) -> tokio::task::JoinHandle<()> {
    use axum::extract::Query;
    use axum::response::IntoResponse;
    use axum::routing::get;
    let socket = directory.join("admin.sock");
    let config = directory.join("pipeline.json");
    let listener = tokio::net::UnixListener::bind(&socket).unwrap();
    let health_log = log.clone();
    let router = Router::new()
        .route(
            "/v1/health",
            get(move || {
                let capabilities = health_log.lock().unwrap().capabilities.clone();
                async move {
                    axum::Json(serde_json::json!({
                        "protocol_version": 1, "status": "ok", "pid": 1, "version": "test", "upstream_commit": "test",
                        "patchset": "p0", "started_at_unix": 0, "uptime_seconds": 1, "config_generation": 1,
                        "capabilities": capabilities,
                    }))
                }
            }),
        )
        .route(
            "/v1/config/active",
            get(move || {
                let sha256 = crate::digest::sha256_hex(&std::fs::read(&config).unwrap());
                async move {
                    axum::Json(serde_json::json!({
                        "protocol_version": 1, "generation": 1, "sha256": sha256, "loaded_at_unix": 0,
                        "reload_sequence": 1, "last_reload": { "success": true, "error": null },
                    }))
                }
            }),
        )
        .route(
            "/v1/querylog",
            get(move |Query(query): Query<std::collections::HashMap<String, String>>| {
                let log = log.clone();
                async move {
                    let records = query.contains_key("format");
                    let query: std::collections::HashMap<String, u64> = query
                        .into_iter()
                        .filter(|(key, _)| key != "format")
                        .map(|(key, value)| (key, value.parse().unwrap()))
                        .collect();
                    let slow = {
                        let mut log = log.lock().unwrap();
                        let at = log
                            .slow_takes
                            .iter()
                            .position(|slow| slow.after == query["after"]);
                        at.map(|at| log.slow_takes.remove(at))
                    };
                    if let Some(SlowTake {
                        delay_ms,
                        instance,
                        ring,
                        untracked,
                        ..
                    }) = slow
                    {
                        tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
                        let mut log = log.lock().unwrap();
                        log.instance = instance;
                        log.untracked = untracked;
                        log.newest = ring.last().map_or(0, |entry| entry["seq"].as_u64().unwrap());
                        log.ring = ring;
                    }
                    let mut log = log.lock().unwrap();
                    // 和真内核一样：不认得的参数回 400 / As a real kernel does: a parameter it does not know gets 400
                    if records && !log.capabilities.contains(&"querylog_records_v1") {
                        return StatusCode::BAD_REQUEST.into_response();
                    }
                    let page = fake_querylog_page(&mut log, &query);
                    if records {
                        log.records_takes += 1;
                        return fake_records_page(&log, query["after"], &page).into_response();
                    }
                    axum::Json(page).into_response()
                }
            }),
        );
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() })
}

/// 采集一轮就会在后台收拾一次，不让采集停下来等它：上个小时还开着的那段被关上，最后一帧收尾
/// One round of collecting sets off a tidying in the background, without collecting waiting for it:
/// a segment still open from an hour gone by is closed, its last frame finished
#[tokio::test]
async fn collecting_sets_off_a_tidying() {
    let directory = tempdir().unwrap();
    std::fs::write(directory.path().join("pipeline.json"), "{}").unwrap();
    let state = test_state(&directory).await;
    let earlier = kernel_entry(1, "a.example", "A");
    state
        .querylog
        .store
        .as_ref()
        .unwrap()
        .append(
            &[crate::querylog::Record::Entry {
                instance: 100,
                entry: crate::querylog::KernelEntry::from_map(earlier.as_object().unwrap().clone()),
                static_kind: None,
            }],
            &crate::querylog::QueryLogSettings::default(),
            earlier["time_unix_ms"].as_u64().unwrap(),
        )
        .unwrap();
    let _kernel = start_fake_querylog_kernel(directory.path(), fake_query_log(Vec::new()));
    super::querylog::Collector::default()
        .tick(&state)
        .await
        .unwrap();
    // 关上了：最后一帧收了尾，整个文件解得完 / Closed: its last frame is finished and the whole file decodes
    let closed = || {
        std::fs::read_dir(directory.path().join("querylog"))
            .unwrap()
            .map(|file| file.unwrap().path())
            .filter(|path| path.to_string_lossy().ends_with(".jsonl.zst"))
            .any(|path| zstd::stream::decode_all(&std::fs::read(path).unwrap()[..]).is_ok())
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !closed() {
        assert!(
            std::time::Instant::now() < deadline,
            "the segment from the hour gone by was never closed"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}

/// 记录接连到来时下一轮来得早，按速率让内核攒不了多少；没有新记录时回到一秒一次
/// While records keep coming the next round comes early, by the rate, before the kernel piles up many;
/// with nothing new it is back to once a second
#[tokio::test]
async fn the_collector_comes_back_sooner_while_records_keep_coming() {
    let directory = tempdir().unwrap();
    std::fs::write(directory.path().join("pipeline.json"), "{}").unwrap();
    let state = test_state(&directory).await;
    let log = fake_query_log(
        (1..=4_000)
            .map(|seq| kernel_entry(seq, "a.example", "A"))
            .collect(),
    );
    let _kernel = start_fake_querylog_kernel(directory.path(), log.clone());
    let mut collector = super::querylog::Collector::default();
    assert_eq!(
        collector.tick(&state).await.unwrap(),
        std::time::Duration::from_secs(1)
    );
    {
        let mut log = log.lock().unwrap();
        log.ring
            .extend((4_001..=8_000).map(|seq| kernel_entry(seq, "a.example", "A")));
        log.newest = 8_000;
    }
    let pause = collector.tick(&state).await.unwrap();
    assert!(pause < std::time::Duration::from_secs(1), "{pause:?}");
    assert!(
        log.lock()
            .unwrap()
            .takes
            .iter()
            .all(|take| take.instance.is_none() && take.stored.is_none() && take.wait_ms.is_none()),
        "a kernel that cannot wait is never asked to"
    );
    assert_eq!(
        collector.tick(&state).await.unwrap(),
        std::time::Duration::from_secs(1)
    );
}

/// 内核会等着交时：一页要 500 条，带上游标所属的内核进程，让内核最多等一秒；取到了就马上接着取，空手而回时隔满
/// 一秒。内核换了进程，从头取时带的是新进程
/// With a kernel that can make the panel wait, a page asks for 500, names the kernel process the cursor
/// belongs to and lets the kernel wait a second at most; having taken records the panel takes again at once, and coming
/// back empty it lets the second pass. Once the kernel has restarted, taking from the start names the new process
#[tokio::test]
async fn a_kernel_that_can_wait_is_asked_to() {
    let directory = tempdir().unwrap();
    std::fs::write(directory.path().join("pipeline.json"), "{}").unwrap();
    let state = test_state(&directory).await;
    let log = fake_query_log(
        (1..=3)
            .map(|seq| kernel_entry(seq, "a.example", "A"))
            .collect(),
    );
    log.lock().unwrap().capabilities = vec!["querylog_v1", "querylog_wait_v1"];
    let _kernel = start_fake_querylog_kernel(directory.path(), log.clone());
    let mut collector = super::querylog::Collector::default();
    assert_eq!(
        collector.tick(&state).await.unwrap(),
        std::time::Duration::ZERO
    );
    let pause = collector.tick(&state).await.unwrap();
    assert!(pause > std::time::Duration::from_millis(500), "{pause:?}");
    {
        let mut log = log.lock().unwrap();
        log.instance = 200;
        log.ring = vec![kernel_entry(1, "after-restart.example", "A")];
        log.newest = 1;
    }
    collector.tick(&state).await.unwrap();
    // 内核不分存好的和取走的：一页页取，不说存好到哪 / A kernel that does not tell stored from taken: page by page,
    // without saying how far is stored
    let take = |after, instance| FakeTake {
        after,
        until: None,
        instance,
        stored: None,
        wait_ms: Some(1_000),
    };
    let log = log.lock().unwrap();
    assert_eq!(
        log.takes,
        [
            take(0, None),
            take(3, Some(100)),
            take(3, Some(100)),
            take(0, Some(200))
        ]
    );
    assert_eq!(log.limits, [500; 4]);
    assert_eq!(querylog_items(&state).len(), 4);
}

/// 会等着交的内核也一样：一条也放不下时先探是哪个进程，这一问不带游标所属的进程，也不让内核等——带了的话，内核会把
/// 探的那个大序号之前的全当存好了删掉。分得清存好的和取走的内核，几页同时取时碰上这一页，余下的也照一页页的办法
/// With a kernel that can wait as well, a record that cannot fit even alone first has the panel probe which process this
/// is, and the probe names no process and lets the kernel wait for nothing; were it to name one, the kernel would take
/// everything before the probe's huge number as stored and delete it. With a kernel that tells stored from taken, the
/// several pages taken at once meet this one and the rest goes the page-by-page way too. A kernel that tells stored
/// from taken but cannot stop at a given number is taken page by page
#[tokio::test]
async fn a_waiting_kernel_is_probed_without_a_cursor() {
    for capabilities in [
        vec!["querylog_v1", "querylog_wait_v1"],
        vec!["querylog_v1", "querylog_wait_v1", "querylog_stored_v1"],
        RANGES.to_vec(),
    ] {
        let stores = capabilities == RANGES;
        let directory = tempdir().unwrap();
        let state = test_state(&directory).await;
        let log = fake_query_log(vec![kernel_entry(1, "a.example", "A")]);
        log.lock().unwrap().capabilities = capabilities;
        let _kernel = start_fake_querylog_kernel(directory.path(), log.clone());
        let mut collector = super::querylog::Collector::default();
        collector.tick(&state).await.unwrap();
        {
            let mut log = log.lock().unwrap();
            log.ring = vec![
                kernel_entry(2, "huge.example", "A"),
                kernel_entry(3, "b.example", "A"),
            ];
            log.newest = 3;
            log.oversize_seq = Some(2);
            log.takes.clear();
        }
        collector.tick(&state).await.unwrap();
        let probe = FakeTake {
            after: u64::MAX / 2,
            until: None,
            instance: None,
            stored: None,
            wait_ms: None,
        };
        let takes = log.lock().unwrap().takes.clone();
        assert_eq!(takes.iter().filter(|take| **take == probe).count(), 1);
        assert!(
            takes
                .iter()
                .filter(|take| **take != probe)
                .all(|take| take.instance == Some(100) && take.wait_ms == Some(1_000)),
            "{takes:?}"
        );
        assert_eq!(
            takes.iter().any(|take| take.stored == Some(1)),
            stores,
            "{takes:?}"
        );
        let items = querylog_items(&state);
        assert_eq!(items[0]["qname"], "b.example");
        assert_eq!(items[1]["gap"], 1);
    }
}

/// 能同时交相邻几段的内核声明的 / What a kernel that can hand over neighbouring ranges at once declares
const RANGES: [&str; 4] = [
    "querylog_v1",
    "querylog_wait_v1",
    "querylog_stored_v1",
    "querylog_until_v1",
];

/// 能同时交相邻几段的内核，查询日志里已经有一条、游标在 1 / A kernel that can hand over neighbouring ranges at once,
/// with one record already in the query log and the cursor at 1
async fn stored_kernel_after_one(
    directory: &tempfile::TempDir,
) -> (
    super::AppState,
    SharedQueryLog,
    super::querylog::Collector,
    tokio::task::JoinHandle<()>,
) {
    std::fs::write(directory.path().join("pipeline.json"), "{}").unwrap();
    let state = test_state(directory).await;
    let log = fake_query_log(vec![kernel_entry(1, "a.example", "A")]);
    log.lock().unwrap().capabilities = RANGES.to_vec();
    let kernel = start_fake_querylog_kernel(directory.path(), log.clone());
    let mut collector = super::querylog::Collector::default();
    collector.tick(&state).await.unwrap();
    (state, log, collector, kernel)
}

/// 查询日志里的全部，从旧到新：每条是域名和编号，漏记是条数 / Everything in the query log, oldest first: a record as its
/// domain and number, a gap as its count
fn querylog_trail(state: &super::AppState) -> Vec<String> {
    let store = state.querylog.store.as_ref().unwrap();
    let mut items = Vec::new();
    let mut before = None;
    loop {
        let page = store.read_page(&crate::querylog::PageQuery {
            filter: crate::querylog::Filter::default(),
            before,
            after: None,
            limit: 500,
            cutoff_ms: 0,
        });
        items.extend(page.items);
        match page.next_before {
            Some(next) => before = Some(next),
            None => break,
        }
    }
    items
        .iter()
        .rev()
        .map(|item| match item.get("gap") {
            Some(gap) => format!("gap {gap}"),
            None => format!("{} {}", item["qname"].as_str().unwrap(), item["seq"]),
        })
        .collect()
}

fn trail(qname: &str, seqs: std::ops::RangeInclusive<u64>) -> impl Iterator<Item = String> {
    seqs.map(move |seq| format!("{qname} {seq}"))
}

/// 积压时几页同时取：已知攒满了的先要着，只要到这一页的末尾，不让内核等；只有不知道有没有的那页让内核等。每次都说
/// 存好到哪一条——先要着的那几页说的是已经写好的那一条，落在它们自己的起点后面。写还是按编号，一条不重、一条不少
/// A backlog is taken several pages at once: pages known to be full are asked for ahead, only up to their own end and
/// without letting the kernel wait, and only the page not known to exist lets it wait. Every take says how far is
/// stored, and the pages asked for ahead name the last one written, behind their own starts. Writing still goes in
/// order, nothing twice and nothing missing
#[tokio::test]
async fn a_backlog_is_taken_several_pages_at_once() {
    let directory = tempdir().unwrap();
    let (state, log, mut collector, _kernel) = stored_kernel_after_one(&directory).await;
    {
        let mut log = log.lock().unwrap();
        log.ring
            .extend((2..=5_001).map(|seq| kernel_entry(seq, "a.example", "A")));
        log.newest = 5_001;
        log.takes.clear();
    }
    assert_eq!(
        collector.tick(&state).await.unwrap(),
        std::time::Duration::ZERO
    );
    let mut takes = log.lock().unwrap().takes.clone();
    takes.sort_by_key(|take| take.after);
    let ahead = |after, stored| FakeTake {
        after,
        until: Some(after + 500),
        instance: Some(100),
        stored: Some(stored),
        wait_ms: Some(0),
    };
    let waiting = |after, stored| FakeTake {
        until: None,
        wait_ms: Some(1_000),
        ..ahead(after, stored)
    };
    assert_eq!(
        takes,
        [
            waiting(1, 1),
            ahead(501, 501),
            ahead(1_001, 501),
            ahead(1_501, 501),
            ahead(2_001, 501),
            ahead(2_501, 1_001),
            ahead(3_001, 1_501),
            ahead(3_501, 2_001),
            ahead(4_001, 2_501),
            ahead(4_501, 3_001),
            waiting(5_001, 3_501),
        ]
    );
    assert_eq!(
        querylog_trail(&state),
        trail("a.example", 1..=5_001).collect::<Vec<_>>()
    );
}

/// 内核能交编好的记录时，积压按一千条一页取，每页只到它自己的末尾，一条不重不漏
/// With a kernel handing over encoded records a backlog is taken a thousand to a page, each only to its
/// own end, with nothing twice and nothing missed
#[tokio::test]
async fn a_backlog_of_encoded_records_is_taken_a_thousand_to_a_page() {
    const RECORDS: &[u8] = include_bytes!("../../tests/fixtures/querylog-records1.bin");
    let directory = tempdir().unwrap();
    std::fs::write(directory.path().join("pipeline.json"), "{}").unwrap();
    let state = test_state(&directory).await;
    let log = fake_query_log(vec![kernel_entry(1, "a.example", "A")]);
    {
        let mut log = log.lock().unwrap();
        log.capabilities = RANGES
            .iter()
            .copied()
            .chain(["querylog_records_v1"])
            .collect();
        let sample = crate::querylog_records::RecordsPage::read(RECORDS).unwrap();
        log.repeated_record = Some(RECORDS[sample.records[0].clone()].to_vec());
    }
    let _kernel = start_fake_querylog_kernel(directory.path(), log.clone());
    let mut collector = super::querylog::Collector::default();
    collector.tick(&state).await.unwrap();
    {
        let mut log = log.lock().unwrap();
        log.ring
            .extend((2..=6_001).map(|seq| kernel_entry(seq, "a.example", "A")));
        log.newest = 6_001;
        log.takes.clear();
    }
    assert_eq!(
        collector.tick(&state).await.unwrap(),
        std::time::Duration::ZERO
    );
    let mut takes = log.lock().unwrap().takes.clone();
    takes.sort_by_key(|take| take.after);
    let ahead = |after, stored| FakeTake {
        after,
        until: Some(after + 1_000),
        instance: Some(100),
        stored: Some(stored),
        wait_ms: Some(0),
    };
    let waiting = |after, stored| FakeTake {
        until: None,
        wait_ms: Some(1_000),
        ..ahead(after, stored)
    };
    assert_eq!(
        takes,
        [
            waiting(1, 1),
            ahead(1_001, 1_001),
            ahead(2_001, 1_001),
            ahead(3_001, 1_001),
            ahead(4_001, 1_001),
            ahead(5_001, 2_001),
            waiting(6_001, 3_001),
        ]
    );
    let stored = querylog_trail(&state);
    let qname = stored[0].split(' ').next().unwrap();
    assert_eq!(stored, trail(qname, 1..=6_001).collect::<Vec<_>>());
}

/// 先要着的几页里，最前面那页拼得慢，这期间交接区前面被挤掉了一大截：它那一段整段不在了，记成一行漏记；后面那几页
/// 早就拼好了，各管各的一段，照常写下。下一轮接着往后，整段整段不在了的并成一行漏记，和后面的记录一起写。一条不重
/// Among the pages asked for ahead, the one in front is slow to build, and meanwhile a long stretch at the front of
/// the ring is pushed out: its range is gone whole and becomes one gap row, while the pages behind it, built long
/// before, each keep to their own range and are written as usual. The next round goes on, and the ranges gone whole
/// fold into one gap row written with the records after them. Nothing comes twice
#[tokio::test]
async fn a_range_pushed_out_is_a_gap_and_the_ranges_after_it_are_kept() {
    let directory = tempdir().unwrap();
    let (state, log, mut collector, _kernel) = stored_kernel_after_one(&directory).await;
    {
        let mut log = log.lock().unwrap();
        log.ring
            .extend((2..=2_001).map(|seq| kernel_entry(seq, "a.example", "A")));
        log.newest = 2_001;
        log.slow_takes = vec![SlowTake {
            after: 501,
            delay_ms: 200,
            instance: 100,
            ring: (5_001..=7_000)
                .map(|seq| kernel_entry(seq, "a.example", "A"))
                .collect(),
            untracked: 0,
        }];
    }
    collector.tick(&state).await.unwrap();
    collector.tick(&state).await.unwrap();
    let expected: Vec<String> = trail("a.example", 1..=501)
        .chain(["gap 500".to_owned()])
        .chain(trail("a.example", 1_002..=2_001))
        .chain(["gap 2999".to_owned()])
        .chain(trail("a.example", 5_001..=7_000))
        .collect();
    assert_eq!(querylog_trail(&state), expected);
}

/// 内核说认 `until` 却交得比要的多：最前面那页拼得慢，这期间前面被挤掉了一大截，它越界交了后面几页的记录。后面那几页
/// 早就拼好了，起点和游标对不上，不要了——那时的最新编号比现在的游标还小，也不当成内核换了进程——从游标重新要。一条不重
/// A kernel that claims `until` but hands over more than asked: the page in front is slow to build, a long stretch at
/// the front is pushed out meanwhile, and it hands over the records of the pages after it. Those pages, built long
/// before, do not start at the cursor and are dropped (their newest number, below today's cursor, is not taken for a
/// restart), and asking starts again at the cursor. Nothing comes twice
#[tokio::test]
async fn pages_that_do_not_start_at_the_cursor_are_dropped() {
    let directory = tempdir().unwrap();
    let (state, log, mut collector, _kernel) = stored_kernel_after_one(&directory).await;
    {
        let mut log = log.lock().unwrap();
        log.ignores_until = true;
        log.ring
            .extend((2..=2_001).map(|seq| kernel_entry(seq, "a.example", "A")));
        log.newest = 2_001;
        log.slow_takes = vec![SlowTake {
            after: 501,
            delay_ms: 200,
            instance: 100,
            ring: (5_001..=7_000)
                .map(|seq| kernel_entry(seq, "a.example", "A"))
                .collect(),
            untracked: 0,
        }];
    }
    collector.tick(&state).await.unwrap();
    let expected: Vec<String> = trail("a.example", 1..=501)
        .chain(["gap 4499".to_owned()])
        .chain(trail("a.example", 5_001..=7_000))
        .collect();
    assert_eq!(querylog_trail(&state), expected);
}

/// 几页同时取时内核换了进程：最前面那页拼得慢，回来时已是新进程。后面要着的旧进程的几页都不要了，从新进程的第一条
/// 重新取，告诉它的是新进程和还没存下它的任何一条
/// The kernel restarts while several pages are taken at once: the page in front is slow to build and comes back from
/// the new process. The old process's pages asked for behind it are dropped, and taking starts again from the new
/// process's first record, telling it the new process and that none of its records is stored yet
#[tokio::test]
async fn a_restart_among_pages_asked_for_ahead_starts_over() {
    let directory = tempdir().unwrap();
    let (state, log, mut collector, _kernel) = stored_kernel_after_one(&directory).await;
    {
        let mut log = log.lock().unwrap();
        log.ring
            .extend((2..=2_001).map(|seq| kernel_entry(seq, "a.example", "A")));
        log.newest = 2_001;
        log.slow_takes = vec![SlowTake {
            after: 501,
            delay_ms: 200,
            instance: 200,
            ring: (1..=800)
                .map(|seq| kernel_entry(seq, "after-restart.example", "A"))
                .collect(),
            untracked: 0,
        }];
    }
    collector.tick(&state).await.unwrap();
    let expected: Vec<String> = trail("a.example", 1..=501)
        .chain(trail("after-restart.example", 1..=800))
        .collect();
    assert_eq!(querylog_trail(&state), expected);
    let mut restarted: Vec<FakeTake> = log
        .lock()
        .unwrap()
        .takes
        .iter()
        .filter(|take| take.instance == Some(200))
        .copied()
        .collect();
    restarted.sort_by_key(|take| take.after);
    let take = |after, until, wait_ms| FakeTake {
        after,
        until,
        instance: Some(200),
        stored: Some(0),
        wait_ms: Some(wait_ms),
    };
    assert_eq!(restarted, [take(0, Some(500), 0), take(500, None, 1_000)]);
}

/// 先要着的几页里，最前面那页拼得慢，这期间有 7 个请求没记下：后面那几页拼得早，累计数还是 0。没记下的只记一行，
/// 下一轮累计数没变时也不再记
/// Among the pages asked for ahead, the one in front is slow to build, and meanwhile 7 requests go unrecorded: the
/// pages behind it were built earlier, with the count still at 0. The unrecorded ones make a single row, and the next
/// round, with the count unchanged, adds none
#[tokio::test]
async fn pages_built_earlier_do_not_count_the_unrecorded_twice() {
    let directory = tempdir().unwrap();
    let (state, log, mut collector, _kernel) = stored_kernel_after_one(&directory).await;
    let ring = |last| {
        (1..=last)
            .map(|seq| kernel_entry(seq, "a.example", "A"))
            .collect::<Vec<_>>()
    };
    {
        let mut log = log.lock().unwrap();
        log.ring = ring(2_001);
        log.newest = 2_001;
        log.slow_takes = vec![SlowTake {
            after: 501,
            delay_ms: 200,
            instance: 100,
            ring: ring(2_001),
            untracked: 7,
        }];
    }
    collector.tick(&state).await.unwrap();
    {
        let mut log = log.lock().unwrap();
        log.ring = ring(2_100);
        log.newest = 2_100;
    }
    collector.tick(&state).await.unwrap();
    let expected: Vec<String> = trail("a.example", 1..=501)
        .chain(["gap 7".to_owned()])
        .chain(trail("a.example", 502..=2_100))
        .collect();
    assert_eq!(querylog_trail(&state), expected);
}

/// 面板不在时内核清空了交接区：取回来一条也没有，只知道漏了多少，这一轮结束时照样记成一行漏记。游标挪了就马上接着取
/// The kernel emptied its ring while the panel was away: nothing comes back but how many are gone, and that still
/// becomes a gap row when the round ends. With the cursor moved, the next round comes at once
#[tokio::test]
async fn a_ring_emptied_meanwhile_is_one_gap_row() {
    let directory = tempdir().unwrap();
    let (state, log, mut collector, _kernel) = stored_kernel_after_one(&directory).await;
    {
        let mut log = log.lock().unwrap();
        log.ring.clear();
        log.newest = 3_000;
    }
    assert_eq!(
        collector.tick(&state).await.unwrap(),
        std::time::Duration::ZERO
    );
    collector.tick(&state).await.unwrap();
    assert_eq!(querylog_trail(&state), ["a.example 1", "gap 2999"]);
}

/// 整段被挤掉、漏记还没写下时内核换了进程：旧进程漏掉的不算到新进程头上
/// The kernel restarts while a range pushed out whole is not yet written: the old process's gap is not put on the new
/// one
#[tokio::test]
async fn a_restart_drops_the_gap_not_yet_written() {
    let directory = tempdir().unwrap();
    let (state, log, mut collector, _kernel) = stored_kernel_after_one(&directory).await;
    {
        let mut log = log.lock().unwrap();
        log.ring
            .extend((2..=2_001).map(|seq| kernel_entry(seq, "a.example", "A")));
        log.newest = 2_001;
        log.slow_takes = vec![
            SlowTake {
                after: 501,
                delay_ms: 200,
                instance: 100,
                ring: (5_001..=7_000)
                    .map(|seq| kernel_entry(seq, "a.example", "A"))
                    .collect(),
                untracked: 0,
            },
            SlowTake {
                after: 1_001,
                delay_ms: 400,
                instance: 200,
                ring: (1..=300)
                    .map(|seq| kernel_entry(seq, "after-restart.example", "A"))
                    .collect(),
                untracked: 0,
            },
        ];
    }
    collector.tick(&state).await.unwrap();
    let expected: Vec<String> = trail("a.example", 1..=501)
        .chain(trail("after-restart.example", 1..=300))
        .collect();
    assert_eq!(querylog_trail(&state), expected);
}

/// 内核交来编好的记录时，面板带着 `format=records1` 去取，存下的就是内核写的 JSON（内核生成的样本逐条对照），只是多了
/// 面板自己的编号、结果换成面板的叫法。下一轮接着取时也带着它
/// With a kernel handing over encoded records the panel asks with `format=records1`, and what it stores is the JSON
/// the kernel writes (compared record by record with a sample the kernel generated), plus the panel's own id and the
/// outcome in the panel's words. The next round asks the same way
#[tokio::test]
async fn encoded_records_are_stored_as_the_kernel_writes_them() {
    const RECORDS: &[u8] = include_bytes!("../../tests/fixtures/querylog-records1.bin");
    const TEXT: &str = include_str!("../../tests/fixtures/querylog-records1.json");
    let directory = tempdir().unwrap();
    std::fs::write(directory.path().join("pipeline.json"), "{}").unwrap();
    let state = test_state(&directory).await;
    let log = fake_query_log(Vec::new());
    {
        let mut log = log.lock().unwrap();
        log.capabilities = RANGES
            .iter()
            .copied()
            .chain(["querylog_records_v1"])
            .collect();
        log.instance = 1_792_065_000_000;
        log.newest = 150;
        log.records_sample = Some(RECORDS.to_vec());
    }
    let _kernel = start_fake_querylog_kernel(directory.path(), log.clone());
    let mut collector = super::querylog::Collector::default();
    collector.tick(&state).await.unwrap();
    collector.tick(&state).await.unwrap();
    let expected: Value = serde_json::from_str(TEXT).unwrap();
    let expected = expected["entries"].as_array().unwrap();
    let mut items = querylog_items(&state);
    items.reverse();
    assert_eq!(items.len(), expected.len());
    let without_panel_words = |item: &Value| {
        let mut item = item.as_object().unwrap().clone();
        item.remove("id");
        item.remove("outcome");
        item
    };
    for (item, expected) in items.iter().zip(expected) {
        assert_eq!(without_panel_words(item), without_panel_words(expected));
    }
    {
        let mut log = log.lock().unwrap();
        assert_eq!(
            log.takes.iter().map(|take| take.after).collect::<Vec<_>>(),
            [0, 150]
        );
        assert_eq!(log.records_takes, 2, "every take asks for encoded records");
        log.newest = 2_000;
    }
    // 积压时照样几页同时取 / A backlog is still taken several pages at once
    collector.tick(&state).await.unwrap();
    collector.tick(&state).await.unwrap();
    let log = log.lock().unwrap();
    // 编好的记录一页取一千条：150 到 1150 是整页；1150 到 2000 不满一页，内核等着，不给 `until`
    // Encoded records come a thousand to a page: 150 to 1150 is whole; 1150 to 2000 is short of a page, so
    // the kernel waits and no `until` is given
    let ahead: Vec<u64> = log.takes.iter().filter_map(|take| take.until).collect();
    assert_eq!(ahead, [1_150], "{:?}", log.takes);
    assert_eq!(log.records_takes, log.takes.len());
}

/// 编好的记录里规则直接给的回答，按配置里那条规则认出是拦截，和走 JSON 时一样
/// A rule's own answer among encoded records is told a block by that rule in the config, as with JSON
#[tokio::test]
async fn a_block_among_encoded_records_is_told_by_its_rule() {
    const RECORDS: &[u8] = include_bytes!("../../tests/fixtures/querylog-records1.bin");
    const TEXT: &str = include_str!("../../tests/fixtures/querylog-records1.json");
    let text: Value = serde_json::from_str(TEXT).unwrap();
    let (at, decided) = text["entries"]
        .as_array()
        .unwrap()
        .iter()
        .enumerate()
        .filter(|(_, entry)| entry["outcome"] == "static")
        .find_map(|(at, entry)| {
            let steps = entry["steps"].as_array()?;
            let decided = steps
                .iter()
                .rev()
                .find(|step| step["decision"] == "static")?;
            decided.get("rule").map(|_| (at, decided.clone()))
        })
        .expect("the sample has a rule's own answer");
    let directory = tempdir().unwrap();
    let deny = serde_json::json!([{"type": "deny"}]);
    std::fs::write(
        directory.path().join("pipeline.json"),
        serde_json::json!({
            "pipelines": [{"id": decided["pipeline"], "rules": [{
                "name": decided["rule"], "matchers": [{"type": "any"}], "actions": deny,
                "response_actions_on_match": deny, "response_actions_on_miss": deny,
            }]}],
        })
        .to_string(),
    )
    .unwrap();
    let state = test_state(&directory).await;
    let log = fake_query_log(vec![kernel_entry(1, "a.example", "A")]);
    {
        let mut log = log.lock().unwrap();
        log.capabilities = RANGES
            .iter()
            .copied()
            .chain(["querylog_records_v1"])
            .collect();
        let sample = crate::querylog_records::RecordsPage::read(RECORDS).unwrap();
        log.repeated_record = Some(RECORDS[sample.records[at].clone()].to_vec());
    }
    let _kernel = start_fake_querylog_kernel(directory.path(), log.clone());
    let mut collector = super::querylog::Collector::default();
    collector.tick(&state).await.unwrap();
    let items = querylog_items(&state);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["outcome"], "blocked", "{:?}", items[0]);
    // 有游标以后走几页同时取的那条路，一样认得出 / With a cursor the way of taking several pages at once tells the same
    {
        let mut log = log.lock().unwrap();
        log.ring.push(kernel_entry(2, "a.example", "A"));
        log.newest = 2;
    }
    collector.tick(&state).await.unwrap();
    let items = querylog_items(&state);
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["outcome"], "blocked", "{:?}", items[0]);
}

/// 内核的一条查询记录 / One kernel query record
fn kernel_entry(seq: u64, qname: &str, qtype: &str) -> Value {
    serde_json::json!({
        "seq": seq, "time_unix_ms": 1_792_065_600_000_u64 + seq, "client": "192.168.1.9", "transport": "udp",
        "qname": qname, "qtype": qtype, "latency_us": 900, "status": "completed", "outcome": "forwarded",
        "rcode": "NOERROR", "answers": ["93.184.215.14"], "pipeline": "main", "upstream": "1.1.1.1:53",
        "steps": [{"at_us": 1, "kind": "upstream", "upstream": "1.1.1.1:53", "transport": "udp", "via": "udp",
                   "result": "success", "latency_us": 800, "rcode": "NOERROR"}],
    })
}

/// 「空地址」拦截回一个 HTTPS 查询：NOERROR、没有记录 / A 空地址 block answering an HTTPS query: NOERROR, no records
fn blocked_https_entry(seq: u64) -> Value {
    serde_json::json!({
        "seq": seq, "time_unix_ms": 1_792_065_600_000_u64 + seq, "client": "192.168.1.9", "transport": "udp",
        "qname": "ads.example", "qtype": "HTTPS", "latency_us": 40, "status": "completed", "outcome": "static",
        "rcode": "NOERROR", "answers": [], "pipeline": "main", "rule": "block-ads",
        "steps": [
            {"at_us": 1, "kind": "pipeline", "pipeline": "main"},
            {"at_us": 2, "kind": "rule", "pipeline": "main", "rule": "block-ads", "phase": "request", "decision": "static"},
        ],
    })
}

fn querylog_items(state: &super::AppState) -> Vec<Value> {
    state
        .querylog
        .store
        .as_ref()
        .unwrap()
        .read_page(&crate::querylog::PageQuery {
            filter: crate::querylog::Filter::default(),
            before: None,
            after: None,
            limit: 500,
            cutoff_ms: 0,
        })
        .items
}

/// 「拦截 · SERVFAIL」：内核把 SERVFAIL 排在固定回答前面，记成失败 / 「Block · SERVFAIL」: the kernel ranks SERVFAIL above a
/// fixed answer and records a failure
fn servfail_block_entry(seq: u64) -> Value {
    serde_json::json!({
        "seq": seq, "time_unix_ms": 1_792_065_600_000_u64 + seq, "client": "192.168.1.9", "transport": "udp",
        "qname": "tracker.example", "qtype": "A", "latency_us": 40, "status": "completed", "outcome": "failed",
        "rcode": "SERVFAIL", "answers": [], "pipeline": "main", "rule": "block-trackers",
        "steps": [
            {"at_us": 1, "kind": "pipeline", "pipeline": "main"},
            {"at_us": 2, "kind": "rule", "pipeline": "main", "rule": "block-trackers", "phase": "request", "decision": "static"},
        ],
    })
}

fn querylog_ids(state: &super::AppState) -> Vec<u64> {
    querylog_items(state)
        .iter()
        .map(|item| item["id"].as_u64().unwrap())
        .collect()
}

/// 采集：普通条目原样记、按内核在用的配置分出拦截（「空地址」和「SERVFAIL」都是）、忽略的域名不记；交接区挤掉的
/// 和没记下的合成一行漏记；内核换了进程就从头取，进程时刻碰巧一样也认得出来
/// Collecting: ordinary entries are kept as they are, blocks are told apart by the config the kernel uses (空地址 and
/// SERVFAIL alike), ignored domains are not recorded; what the ring dropped and what went unrecorded make one gap row;
/// a restarted kernel is read from the start, even when its process time happens to match
#[tokio::test]
async fn the_collector_records_queries_gaps_and_follows_a_kernel_restart() {
    let directory = tempdir().unwrap();
    std::fs::write(
        directory.path().join("pipeline.json"),
        serde_json::json!({
            "pipelines": [{"id": "main", "rules": [
                {"name": "block-ads", "matchers": [{"type": "domain_suffix", "value": "ads.example"}],
                 "actions": [{"type": "static_ip_response", "ip": "0.0.0.0,::"}]},
                {"name": "block-trackers", "matchers": [{"type": "domain_suffix", "value": "tracker.example"}],
                 "actions": [{"type": "static_response", "rcode": "SERVFAIL"}]},
            ]}],
        })
        .to_string(),
    )
    .unwrap();
    let state = test_state(&directory).await;
    state
        .querylog
        .set_settings(crate::querylog::QueryLogSettings {
            ignored_domains: vec!["ignored.test".to_owned()],
            ..crate::querylog::QueryLogSettings::default()
        });
    let log = fake_query_log(vec![
        kernel_entry(2, "a.example", "A"),
        blocked_https_entry(3),
        servfail_block_entry(4),
        kernel_entry(5, "pixel.ignored.test", "A"),
    ]);
    log.lock().unwrap().untracked = 5;
    let _kernel = start_fake_querylog_kernel(directory.path(), log.clone());
    let mut collector = super::querylog::Collector::default();

    // 交接区开头的 1 在面板来之前就挤掉了，那时面板还没开始记，不算漏记
    // Record 1 left the ring before the panel came, when the panel was not recording yet: no gap
    collector.tick(&state).await.unwrap();
    let items = querylog_items(&state);
    assert_eq!(
        items.len(),
        3,
        "no gap, and the ignored domain is not recorded: {items:?}"
    );
    assert_eq!(items[0]["qname"], "tracker.example");
    assert_eq!(
        items[0]["outcome"], "blocked",
        "a SERVFAIL block is a block"
    );
    assert_eq!(items[1]["qname"], "ads.example");
    assert_eq!(
        items[1]["outcome"], "blocked",
        "told apart by the rule, not the empty answer"
    );
    assert_eq!(items[2]["outcome"], "forwarded");

    // 交接区溢出：6、7 被挤掉，又有 2 个没记下 / The ring overflowed: 6 and 7 were pushed out, and 2 more went unrecorded
    {
        let mut log = log.lock().unwrap();
        log.ring = vec![kernel_entry(8, "b.example", "AAAA")];
        log.newest = 8;
        log.untracked = 7;
    }
    collector.tick(&state).await.unwrap();
    let items = querylog_items(&state);
    assert_eq!(items[0]["qname"], "b.example");
    assert_eq!(items[1]["gap"], 4);

    // 内核重启：编号从 1 重新数 / The kernel restarted: numbering starts again at 1
    {
        let mut log = log.lock().unwrap();
        log.instance = 200;
        log.ring = vec![
            kernel_entry(1, "after-restart.example", "A"),
            kernel_entry(2, "c.example", "A"),
            kernel_entry(3, "d.example", "A"),
        ];
        log.newest = 3;
        log.untracked = 0;
    }
    collector.tick(&state).await.unwrap();
    assert_eq!(querylog_items(&state)[0]["qname"], "d.example");
    assert_eq!(querylog_ids(&state), [8, 7, 6, 5, 4, 3, 2, 1]);

    // 又重启了，进程时刻碰巧一样：编号比游标还小，照样从头取
    // Restarted again with the same process time: numbers below the cursor still give it away
    {
        let mut log = log.lock().unwrap();
        log.ring = vec![kernel_entry(1, "same-instance.example", "A")];
        log.newest = 1;
    }
    collector.tick(&state).await.unwrap();
    assert_eq!(querylog_items(&state)[0]["qname"], "same-instance.example");
    assert_eq!(
        state.querylog.store.as_ref().unwrap().cursor(),
        Some(crate::querylog::Cursor {
            instance: 200,
            seq: 1
        })
    );

    // 没有新的就什么也不写 / Nothing new writes nothing
    collector.tick(&state).await.unwrap();
    assert_eq!(querylog_items(&state).len(), 9);
}

/// 一页超过 8 MiB 的应答上限时减半再取，不在同一个游标上卡住
/// A page over the 8 MiB reply cap is taken again at half the size instead of sticking at the same cursor
#[tokio::test]
async fn the_collector_takes_smaller_pages_when_one_is_too_large() {
    let directory = tempdir().unwrap();
    let state = test_state(&directory).await;
    let log = fake_query_log(vec![kernel_entry(1, "a.example", "A")]);
    log.lock().unwrap().oversize_above = Some(100);
    let _kernel = start_fake_querylog_kernel(directory.path(), log.clone());

    super::querylog::Collector::default()
        .tick(&state)
        .await
        .unwrap();
    assert_eq!(log.lock().unwrap().limits, [250, 125, 62]);
    assert_eq!(querylog_ids(&state), [1]);
}

/// 一条也放不下时往前跳过它，不在同一个游标上卡住：有游标时算一行漏记；还没有游标时不算，那时分不清是太大的
/// 还是面板开始记之前就挤掉的
/// A record that cannot fit even alone is skipped instead of sticking at the same cursor: with a cursor it counts as a
/// gap row; without one it does not, since it cannot then be told from records pushed out before recording began
#[tokio::test]
async fn the_collector_skips_a_record_too_large_to_take() {
    let directory = tempdir().unwrap();
    let state = test_state(&directory).await;
    let log = fake_query_log(vec![
        kernel_entry(1, "huge.example", "A"),
        kernel_entry(2, "a.example", "A"),
    ]);
    log.lock().unwrap().oversize_seq = Some(1);
    let _kernel = start_fake_querylog_kernel(directory.path(), log.clone());
    let mut collector = super::querylog::Collector::default();

    collector.tick(&state).await.unwrap();
    assert_eq!(
        log.lock().unwrap().limits,
        [250, 125, 62, 31, 15, 7, 3, 1, 1, 1],
        "halved down to one, one probe for the process, then one at a time"
    );
    let items = querylog_items(&state);
    assert_eq!(items.len(), 1, "no gap row on the first take: {items:?}");
    assert_eq!(items[0]["qname"], "a.example");

    {
        let mut log = log.lock().unwrap();
        log.ring = vec![
            kernel_entry(3, "huge.example", "A"),
            kernel_entry(4, "b.example", "A"),
        ];
        log.newest = 4;
        log.oversize_seq = Some(3);
        log.limits.clear();
    }
    collector.tick(&state).await.unwrap();
    assert_eq!(
        log.lock().unwrap().limits,
        [250, 125, 62, 31, 15, 7, 3, 1, 1, 1]
    );
    let items = querylog_items(&state);
    assert_eq!(items[0]["qname"], "b.example");
    assert_eq!(
        items[1]["gap"], 1,
        "with a cursor the skipped record is a gap"
    );
    assert_eq!(
        state.querylog.store.as_ref().unwrap().cursor(),
        Some(crate::querylog::Cursor {
            instance: 100,
            seq: 4
        })
    );
}

/// 查询日志的目录打不开时面板照常启动，只是不记，接口说清楚 / With the query-log directory unusable the panel still starts,
/// records nothing, and the endpoints say so
#[tokio::test]
async fn an_unusable_querylog_directory_does_not_stop_the_panel() {
    let directory = tempdir().unwrap();
    std::fs::write(directory.path().join("querylog"), b"not a directory").unwrap();
    let state = test_state(&directory).await;
    assert!(state.querylog.store.is_none());
    let log = fake_query_log(vec![kernel_entry(1, "a.example", "A")]);
    let _kernel = start_fake_querylog_kernel(directory.path(), log.clone());
    super::querylog::Collector::default()
        .tick(&state)
        .await
        .unwrap();
    assert!(
        log.lock().unwrap().limits.is_empty(),
        "nothing to write to, so nothing is taken"
    );
}

/// 内核不支持查询日志时不去取，页面也照实说不支持 / A kernel without the query log is not asked, and the page says so
#[tokio::test]
async fn the_collector_leaves_a_kernel_without_the_query_log_alone() {
    let directory = tempdir().unwrap();
    let state = test_state(&directory).await;
    let log = fake_query_log(vec![kernel_entry(1, "a.example", "A")]);
    log.lock().unwrap().capabilities = Vec::new();
    let _kernel = start_fake_querylog_kernel(directory.path(), log.clone());
    assert!(state.querylog.supported(), "unknown counts as supported");

    super::querylog::Collector::default()
        .tick(&state)
        .await
        .unwrap();
    let limits = log.lock().unwrap().limits.clone();
    assert!(limits.is_empty(), "{limits:?}");
    assert!(!state.querylog.supported());
    let logged = querylog_items(&state);
    assert!(logged.is_empty(), "{logged:?}");
}

async fn wait_for_querylog(context: &AuthenticatedApp, count: usize) -> Value {
    for _ in 0..50 {
        let page = get_json(context, "/api/v1/querylog").await;
        if page["items"].as_array().unwrap().len() >= count {
            return page;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    panic!("the collector never delivered {count} records");
}

async fn put_querylog_settings(context: &AuthenticatedApp, body: Value) -> (StatusCode, Value) {
    let request = Request::put("/api/v1/querylog/settings")
        .header(COOKIE, context.cookies.clone())
        .header("x-csrf-token", context.csrf_token.clone())
        .header(CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    send_json(context, request).await
}

/// 设置里说得出存在哪、在不在内存里、这台设备最多能设多大；没给目录时在数据库旁边
/// The settings say where the log is kept, whether in memory, and the largest cap this device allows; without a
/// directory it sits next to the database
#[tokio::test]
async fn the_querylog_settings_say_where_they_are_kept() {
    let context = authenticated_app().await;
    let settings = get_json(&context, "/api/v1/querylog/settings").await;
    let storage = &settings["storage"];
    assert_eq!(
        storage["path"].as_str().unwrap(),
        context
            .directory
            .path()
            .join("querylog")
            .display()
            .to_string()
    );
    assert!(storage["memory"].is_boolean());
    assert!(storage["limit_bytes"].as_u64().unwrap() > 0);
}

/// 页面用的接口：后台任务每秒取一次，按条件筛，设置检查后存下并记审计，清空以后什么也不剩
/// The page's endpoints: the background task takes once a second, reads filter, settings are checked, saved and
/// audited, and nothing is left after clearing
#[tokio::test]
async fn the_querylog_endpoints_filter_save_settings_and_clear() {
    let context = authenticated_app().await;
    let log = fake_query_log(vec![
        kernel_entry(1, "a.example", "A"),
        blocked_https_entry(2),
    ]);
    let _kernel = start_fake_querylog_kernel(context.directory.path(), log);

    let page = wait_for_querylog(&context, 2).await;
    let anonymous = Request::get("/api/v1/querylog")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        send_json(&context, anonymous).await.0,
        StatusCode::UNAUTHORIZED
    );
    let without_csrf = Request::post("/api/v1/querylog/clear")
        .header(COOKIE, context.cookies.clone())
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        send_json(&context, without_csrf).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(page["supported"], true);
    assert_eq!(page["newest_id"], 2);
    assert_eq!(page["next_before"], Value::Null);
    let blocked = get_json(&context, "/api/v1/querylog?outcomes=blocked,answered").await;
    // 这份配置里没有这条规则：只看回答，NOERROR 又没有记录，算自定义回答
    // The config has no such rule: by the answer alone, NOERROR with no records is a custom answer
    assert_eq!(blocked["items"][0]["outcome"], "answered");
    let by_domain = get_json(&context, "/api/v1/querylog?q=A.EXAMPLE&limit=1").await;
    assert_eq!(by_domain["items"].as_array().unwrap().len(), 1);
    assert_eq!(by_domain["items"][0]["qname"], "a.example");

    for (path, code) in [
        ("/api/v1/querylog?outcomes=lost", "querylog_filter_invalid"),
        (
            "/api/v1/querylog?rule=x&rule_phase=later",
            "querylog_filter_invalid",
        ),
        ("/api/v1/querylog?limit=501", "querylog_limit_invalid"),
    ] {
        let request = Request::get(path)
            .header(COOKIE, context.cookies.clone())
            .body(Body::empty())
            .unwrap();
        let (status, body) = send_json(&context, request).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{path}");
        assert_eq!(body["error"]["code"], code, "{path}");
    }

    let defaults = get_json(&context, "/api/v1/querylog/settings").await;
    assert_eq!(defaults["retention_hours"], 2_160);
    assert_eq!(defaults["max_bytes"], 500 * 1024 * 1024);
    assert!(defaults["used_bytes"].as_u64().unwrap() > 0);
    let (status, saved) = put_querylog_settings(
        &context,
        serde_json::json!({"retention_hours": 168, "ignored_domains": ["Tracker.Test."]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(saved["retention_hours"], 168);
    assert_eq!(
        saved["max_bytes"],
        500 * 1024 * 1024,
        "a partial save keeps the rest"
    );
    assert_eq!(
        saved["ignored_domains"],
        serde_json::json!(["tracker.test"])
    );
    // 只改一项，其余照旧 / Changing one setting keeps the others
    let (status, again) =
        put_querylog_settings(&context, serde_json::json!({"ignored_domains": []})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(again["retention_hours"], 168);
    assert_eq!(again["ignored_domains"], serde_json::json!([]));
    let (status, refused) =
        put_querylog_settings(&context, serde_json::json!({"max_bytes": 1024})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(refused["error"]["code"], "querylog_settings_invalid");
    let audit = get_json(&context, "/api/v1/audit?action_prefix=querylog").await;
    assert_eq!(
        audit["events"][1]["detail"],
        "保存 7 天，最多 500 MB，不记录 1 个域名"
    );
    assert_eq!(
        audit["events"][0]["detail"],
        "保存 7 天，最多 500 MB，每个域名都记"
    );

    let request = Request::post("/api/v1/querylog/clear")
        .header(COOKIE, context.cookies.clone())
        .header("x-csrf-token", context.csrf_token.clone())
        .body(Body::empty())
        .unwrap();
    let (status, cleared) = send_json(&context, request).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(cleared["used_bytes"], 0);
    assert_eq!(cleared["oldest_unix_ms"], Value::Null);
    let page = get_json(&context, "/api/v1/querylog").await;
    let items = page["items"].as_array().unwrap();
    assert!(items.is_empty(), "{items:?}");
}

/// 列表参数按项数限，不按整串多长：几十个上游组的 Pipeline 照样能筛；去掉某几个列表的、就是这个域名的也能筛，搜索照旧是包含
/// List parameters are capped by item count, not by length: the pipelines of dozens of upstream groups still filter; leaving lists out
/// and an exact domain filter too, while the search still matches inside names
#[tokio::test]
async fn querylog_lists_are_capped_by_count_lists_can_be_left_out_and_a_name_matched_exactly() {
    let context = authenticated_app().await;
    let mut mapped = kernel_entry(3, "t.co", "A");
    mapped["pipeline"] = "domain_mapping".into();
    let log = fake_query_log(vec![
        kernel_entry(1, "a.example", "A"),
        kernel_entry(2, "www.microsoft.com", "A"),
        mapped,
    ]);
    let _kernel = start_fake_querylog_kernel(context.directory.path(), log);
    wait_for_querylog(&context, 3).await;
    let ids = |page: &Value| {
        page["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["id"].as_u64().unwrap())
            .collect::<Vec<_>>()
    };

    // 五十个上游组加主列表：整串过了 512 字节 / Fifty upstream groups and the main list: the string passes 512 bytes
    let many = (0..50_u64)
        .map(|i| format!("u{:x}", 1_763_400_000_000 + i * 7_919))
        .chain(["main".to_owned()])
        .collect::<Vec<_>>()
        .join(",");
    assert!(many.len() > 512);
    let page = get_json(&context, &format!("/api/v1/querylog?pipelines={many}")).await;
    assert_eq!(ids(&page), [2, 1]);
    // 项数过了上限才拒绝 / Refused only past the item cap
    let too_many = (0..=1_024)
        .map(|i| format!("p{i}"))
        .collect::<Vec<_>>()
        .join(",");
    let request = Request::get(format!("/api/v1/querylog?pipelines={too_many}"))
        .header(COOKIE, context.cookies.clone())
        .body(Body::empty())
        .unwrap();
    let (status, body) = send_json(&context, request).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"]["code"], "querylog_filter_invalid");

    // 自定义回答：去掉域名映射那个列表 / Custom answers: the domain mapping list left out
    let page = get_json(
        &context,
        "/api/v1/querylog?exclude_pipelines=domain_mapping",
    )
    .await;
    assert_eq!(ids(&page), [2, 1]);
    let page = get_json(
        &context,
        "/api/v1/querylog?exclude_pipelines=main,domain_mapping",
    )
    .await;
    let found = ids(&page);
    assert!(found.is_empty(), "{found:?}");
    // 就是这个域名，不分大小写：t.co 不带出 microsoft.com；搜索照旧是包含 / Exactly this name, regardless of case: t.co does not
    // bring microsoft.com along; the search still matches inside names
    let page = get_json(&context, "/api/v1/querylog?qname=T.CO").await;
    assert_eq!(ids(&page), [3]);
    let page = get_json(&context, "/api/v1/querylog?q=t.co").await;
    assert_eq!(ids(&page), [3, 2]);
}

/// 假的服务助手：每个请求回「OK」，收到的动作依次记下 / A fake service helper: answers OK to every request and
/// keeps the actions it received in order
fn start_fake_helper(
    directory: &std::path::Path,
) -> (
    tokio::task::JoinHandle<()>,
    std::sync::Arc<std::sync::Mutex<Vec<String>>>,
) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::UnixListener::bind(directory.join("helper.sock")).unwrap();
    let actions = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = std::sync::Arc::clone(&actions);
    let task = tokio::spawn(async move {
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut action = String::new();
            stream.read_to_string(&mut action).await.unwrap();
            seen.lock().unwrap().push(action);
            stream.write_all(b"OK\n").await.unwrap();
        }
    });
    (task, actions)
}

async fn stop_fake_kixdns(directory: &std::path::Path, kixdns: tokio::task::JoinHandle<()>) {
    kixdns.abort();
    let _ = kixdns.await;
    let _ = std::fs::remove_file(directory.join("admin.sock"));
}

async fn post_empty(context: &AuthenticatedApp, path: &str) -> (StatusCode, Value) {
    let request = Request::post(path)
        .header(COOKIE, context.cookies.clone())
        .header("x-csrf-token", context.csrf_token.clone())
        .body(Body::empty())
        .unwrap();
    send_json(context, request).await
}

async fn post_json(context: &AuthenticatedApp, path: &str, body: &Value) -> (StatusCode, Value) {
    let request = Request::post(path)
        .header(CONTENT_TYPE, "application/json")
        .header(COOKIE, context.cookies.clone())
        .header("x-csrf-token", context.csrf_token.clone())
        .body(Body::from(body.to_string()))
        .unwrap();
    send_json(context, request).await
}

fn write_pipeline(directory: &std::path::Path, content: &Value) {
    std::fs::write(
        directory.join("pipeline.json"),
        serde_json::to_vec_pretty(content).unwrap(),
    )
    .unwrap();
}

fn set_unit(directory: &std::path::Path, active: &str, sub: &str) {
    std::fs::write(
        directory.join("unit-state"),
        format!("ActiveState={active}\nSubState={sub}\nMainPID=0\n"),
    )
    .unwrap();
}

/// 让假 `KixDNS` 当一个稳稳跑着的进程被看见两次（隔 4 秒） / Have the fake `KixDNS` seen twice as one steadily running process
/// (4 seconds apart)
async fn seen_steady(context: &AuthenticatedApp, directory: &std::path::Path) {
    std::fs::write(directory.join("kernel-uptime"), "60").unwrap();
    get_json(context, "/api/v1/config").await;
    std::fs::write(directory.join("kernel-uptime"), "64").unwrap();
    get_json(context, "/api/v1/config").await;
}

/// 改了监听地址、重启后起不来：退回只改正式文件里那一项、别的修改留着，写进文件再重启；再按一次就没有可退的了
/// A listen address changed and the restart does not come up: the rollback changes only that setting in the formal
/// file, keeps every other edit, writes the file and restarts; pressed again there is nothing left to put back
#[tokio::test]
async fn a_restart_that_does_not_come_back_can_put_the_changed_settings_back() {
    let context = authenticated_app().await;
    let directory = context.directory.path();
    let (_helper, actions) = start_fake_helper(directory);
    set_unit(directory, "active", "running");
    write_pipeline(
        directory,
        &serde_json::json!({ "settings": { "bind_udp": "0.0.0.0:53" }, "pipelines": [] }),
    );
    let kixdns = start_fake_kixdns_reporting_restart(directory, Some(serde_json::json!([])));
    seen_steady(&context, directory).await;
    stop_fake_kixdns(directory, kixdns).await;
    write_pipeline(
        directory,
        &serde_json::json!({ "settings": { "bind_udp": "0.0.0.0:5300", "min_ttl": 30 }, "pipelines": [] }),
    );
    let kixdns =
        start_fake_kixdns_reporting_restart(directory, Some(serde_json::json!(["bind_udp"])));
    get_json(&context, "/api/v1/config").await;
    // KixDNS 在跑时没有可退的 / Nothing to put back while KixDNS runs
    let (status, _) = post_empty(&context, "/api/v1/config/restart-rollback").await;
    assert_eq!(status, StatusCode::CONFLICT);
    // 新进程绑不上新地址，systemd 在重试 / The new process cannot bind the new address and systemd retries
    stop_fake_kixdns(directory, kixdns).await;
    set_unit(directory, "activating", "auto-restart");
    let document = get_json(&context, "/api/v1/config").await;
    assert_eq!(
        document["runtime"]["restart_rollback"],
        serde_json::json!({ "bind_udp": "0.0.0.0:53" })
    );
    let service = get_json(&context, "/api/v1/service").await;
    assert_eq!(service["did_not_come_up"], true);
    // 服务状态带着同一份出路，各页不用读概览也知道 / The service state carries the same way out, so pages know it without
    // the overview
    assert_eq!(
        service["restart_rollback"],
        serde_json::json!({ "bind_udp": "0.0.0.0:53" })
    );
    assert!(service.get("pending_writable").is_none());
    // 能退回时不写进配置文件：页面这时不给那个按钮 / No write into the file while a rollback is on offer: the page does not
    // offer that button then
    let (status, refused) = post_json(
        &context,
        "/api/v1/config/restart-with-pending",
        &serde_json::json!({ "version_id": 1 }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(
        refused["error"]["message"],
        "没有写进配置文件：现在可以退回原来的设置"
    );

    let (status, payload) = post_empty(&context, "/api/v1/config/restart-rollback").await;
    assert_eq!(status, StatusCode::OK, "{payload}");
    assert_eq!(actions.lock().unwrap().as_slice(), ["restart"]);
    let written: Value =
        serde_json::from_slice(&std::fs::read(directory.join("pipeline.json")).unwrap()).unwrap();
    assert_eq!(
        written["settings"],
        serde_json::json!({ "bind_udp": "0.0.0.0:53", "min_ttl": 30 })
    );
    let document = get_json(&context, "/api/v1/config").await;
    assert_eq!(document["pending"]["version_id"], payload["version_id"]);
    // 退回写下的那一版：页面据此不报编号 / The version the rollback wrote: pages give no number for it by this
    assert_eq!(document["pending"]["from_rollback"], "settings");
    let (status, _) = post_empty(&context, "/api/v1/config/restart-rollback").await;
    assert_eq!(status, StatusCode::CONFLICT);
    // 退回以后还是起不来：退回存的那一版已经在配置文件里，不用再写 / Still down after the rollback: the version it stored is
    // in the config file already, with nothing more to write
    assert_eq!(document["runtime"]["did_not_come_up"], true);
    assert!(document["runtime"].get("pending_writable").is_none());
    let (status, refused) = post_json(
        &context,
        "/api/v1/config/restart-with-pending",
        &serde_json::json!({ "version_id": payload["version_id"] }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(
        refused["error"]["message"],
        format!("版本 #{} 已经在配置文件里了", payload["version_id"])
    );
}

/// 一次新的启动、重启是新的尝试：它还在加载（服务 active、连不上）时不提上一次的起不来，退回也不接受；
/// 下一次 systemd 重试被看见时才又给出
/// A new start or restart is a new attempt: while it loads (service active, unreachable) the last failure is not
/// raised and a rollback is refused; it is offered again only once the next systemd retry is seen
#[tokio::test]
async fn a_new_attempt_does_not_inherit_the_last_failure() {
    let context = authenticated_app().await;
    let directory = context.directory.path();
    let (_helper, _actions) = start_fake_helper(directory);
    set_unit(directory, "active", "running");
    write_pipeline(
        directory,
        &serde_json::json!({ "settings": {}, "pipelines": [] }),
    );
    let kixdns = start_fake_kixdns_reporting_restart(directory, Some(serde_json::json!([])));
    seen_steady(&context, directory).await;
    stop_fake_kixdns(directory, kixdns).await;
    write_pipeline(
        directory,
        &serde_json::json!({ "settings": { "cache_capacity": 30000 }, "pipelines": [] }),
    );
    let kixdns =
        start_fake_kixdns_reporting_restart(directory, Some(serde_json::json!(["cache_capacity"])));
    get_json(&context, "/api/v1/config").await;
    stop_fake_kixdns(directory, kixdns).await;
    set_unit(directory, "activating", "auto-restart");
    let document = get_json(&context, "/api/v1/config").await;
    assert_eq!(
        document["runtime"]["restart_rollback"],
        serde_json::json!({ "cache_capacity": null })
    );

    // 占端口的程序停了，再重启一次：新进程还在加载 / The program holding the port stopped and it is restarted once more:
    // the new process is still loading
    set_unit(directory, "active", "running");
    post_empty(&context, "/api/v1/service/restart").await;
    let document = get_json(&context, "/api/v1/config").await;
    assert!(document["runtime"].get("restart_rollback").is_none());
    assert!(
        get_json(&context, "/api/v1/service")
            .await
            .get("did_not_come_up")
            .is_none()
    );
    let (status, _) = post_empty(&context, "/api/v1/config/restart-rollback").await;
    assert_eq!(status, StatusCode::CONFLICT);
    // 下一次重试被看见：又起不来了 / The next retry is seen: it failed again
    set_unit(directory, "activating", "auto-restart");
    let document = get_json(&context, "/api/v1/config").await;
    assert_eq!(
        document["runtime"]["restart_rollback"],
        serde_json::json!({ "cache_capacity": null })
    );
}

/// 起不来时存下的待应用版本没校验过：不写进正式文件，改好同样几项另存成新的待应用版本，等 `KixDNS` 回来再校验
/// A pending version saved while it is down was never checked: it is not written to the formal file; the same settings
/// are changed in it and it is stored as a new pending version, checked once `KixDNS` is back
#[tokio::test]
async fn the_rollback_keeps_an_unchecked_pending_version_out_of_the_formal_file() {
    let context = authenticated_app().await;
    let directory = context.directory.path();
    let (_helper, _actions) = start_fake_helper(directory);
    set_unit(directory, "active", "running");
    write_pipeline(
        directory,
        &serde_json::json!({ "settings": {}, "pipelines": [] }),
    );
    let kixdns = start_fake_kixdns_reporting_restart(directory, Some(serde_json::json!([])));
    seen_steady(&context, directory).await;
    stop_fake_kixdns(directory, kixdns).await;
    write_pipeline(
        directory,
        &serde_json::json!({ "settings": { "cache_capacity": 30000 }, "pipelines": [] }),
    );
    let kixdns =
        start_fake_kixdns_reporting_restart(directory, Some(serde_json::json!(["cache_capacity"])));
    get_json(&context, "/api/v1/config").await;
    stop_fake_kixdns(directory, kixdns).await;
    set_unit(directory, "activating", "auto-restart");
    let waiting = save_pending(&context, "edited-while-down", "起不来时改的").await;

    let (status, payload) = post_empty(&context, "/api/v1/config/restart-rollback").await;
    assert_eq!(status, StatusCode::OK, "{payload}");
    // 正式文件是原来那份退回这一项，没有待应用版本里的修改 / The formal file is the previous one with this setting put
    // back, without the pending version's edits
    let written: Value =
        serde_json::from_slice(&std::fs::read(directory.join("pipeline.json")).unwrap()).unwrap();
    assert_eq!(
        written,
        serde_json::json!({ "settings": {}, "pipelines": [] })
    );
    let id = payload["version_id"].as_i64().unwrap();
    assert!(id > waiting);
    let version = get_json(&context, &format!("/api/v1/config/versions/{id}")).await;
    assert_eq!(version["apply_state"], "pending");
    assert_eq!(
        version["content"]["pipelines"][0]["id"],
        "edited-while-down"
    );
    assert!(
        version["content"]["settings"]
            .get("cache_capacity")
            .is_none()
    );
    // 退回以后还是起不来：带上的修改不给写进配置文件，等 KixDNS 起来再应用 / Still down after the rollback: the carried
    // edits are not offered for writing into the file, and apply once KixDNS is up
    let document = get_json(&context, "/api/v1/config").await;
    assert_eq!(document["runtime"]["did_not_come_up"], true);
    assert_eq!(document["pending"]["version_id"], id);
    assert!(document["runtime"].get("pending_writable").is_none());
    let (status, refused) = post_json(
        &context,
        "/api/v1/config/restart-with-pending",
        &serde_json::json!({ "version_id": id }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(
        refused["error"]["message"],
        "没有写进配置文件：退回时带上的修改等 KixDNS 起来再应用"
    );
    assert_eq!(document["pending"]["from_rollback"], "settings_and_pending");
    // 删掉带上的那一版，再存一版：编号不再复用，新的一版照常可以写进去，也不算退回写下的 / Delete the carried version and save
    // another: its id is not given again, and the new version can be written in as usual and is not taken for the rollback's
    let request = Request::delete(format!("/api/v1/config/versions/{id}"))
        .header(CONTENT_TYPE, "application/json")
        .header(COOKIE, context.cookies.clone())
        .header("x-csrf-token", context.csrf_token.clone())
        .body(Body::from(
            serde_json::json!({ "expected_sha256": document["sha256"] }).to_string(),
        ))
        .unwrap();
    let (status, deleted) = send_json(&context, request).await;
    assert_eq!(status, StatusCode::OK, "{deleted}");
    let later = save_pending(&context, "edited-after-rollback", "退回以后改的").await;
    assert!(later > id, "{later} after {id}");
    let document = get_json(&context, "/api/v1/config").await;
    assert_eq!(document["runtime"]["pending_writable"], later);
    assert!(document["pending"].get("from_rollback").is_none());
    // 第 6 版数据库结构以前编号会复用：那时记下的退回记录可能指着同一个编号、另一份内容。编号和散列一起比，照样不算
    // 退回写下的 / Before database schema 6 ids were reused, so a rollback record from then may name the same id with other
    // content. Compared on the id and the hash together, it is still not taken for the rollback's
    let database = crate::db::Database::open(context.directory.path().join("panel.db"))
        .await
        .unwrap();
    let record = serde_json::json!({
        "written": null,
        "carried": { "id": later, "sha256": version["sha256"] },
    });
    database
        .set_setting("kixdns_rollback_versions_v1", record.to_string(), 0)
        .await
        .unwrap();
    let document = get_json(&context, "/api/v1/config").await;
    assert_eq!(document["runtime"]["pending_writable"], later);
    assert!(document["pending"].get("from_rollback").is_none());
}

/// 起不来、又没有可退回的设置：配置读到 `did_not_come_up`；把待应用版本写进正式文件再重启，文件就是那一版
/// Not coming up with nothing to put back: the config read carries `did_not_come_up`; writing the pending version into
/// the formal file and restarting leaves the file as that version
#[tokio::test]
async fn a_pending_version_can_be_written_into_the_file_when_kixdns_does_not_come_up() {
    let context = authenticated_app().await;
    let directory = context.directory.path();
    let (_helper, actions) = start_fake_helper(directory);
    write_pipeline(
        directory,
        &serde_json::json!({ "settings": { "bind_udp": "192.0.2.7:53" }, "pipelines": [] }),
    );
    set_unit(directory, "activating", "auto-restart");
    let document = get_json(&context, "/api/v1/config").await;
    assert_eq!(document["runtime"]["did_not_come_up"], true);
    assert!(document["runtime"].get("restart_rollback").is_none());
    assert!(document["runtime"].get("pending_writable").is_none());
    let write = |version_id: i64| {
        let context = &context;
        async move {
            post_json(
                context,
                "/api/v1/config/restart-with-pending",
                &serde_json::json!({ "version_id": version_id }),
            )
            .await
        }
    };
    // 没有待应用版本时不用这样做 / Needless without a pending version
    let (status, _) = write(1).await;
    assert_eq!(status, StatusCode::CONFLICT);

    // 写的是页面确认过的那一版：确认以后又存了一版，就不写 / The version the page confirmed is the one written: another
    // version saved after the confirm stops it
    let confirmed = save_pending(&context, "first-fix", "起不来时改的").await;
    let waiting = save_pending(&context, "fixed-while-down", "起不来时改好的").await;
    let document = get_json(&context, "/api/v1/config").await;
    assert_eq!(document["runtime"]["pending_writable"], waiting);
    assert!(document["pending"].get("from_rollback").is_none());
    let service = get_json(&context, "/api/v1/service").await;
    assert_eq!(service["pending_writable"], waiting);
    let (status, refused) = write(confirmed).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(
        refused["error"]["message"],
        "没有写进配置文件：待应用的版本已经变了"
    );
    let (status, payload) = write(waiting).await;
    assert_eq!(status, StatusCode::OK, "{payload}");
    assert_eq!(payload["version_id"], waiting);
    assert_eq!(actions.lock().unwrap().as_slice(), ["restart"]);
    let written: Value =
        serde_json::from_slice(&std::fs::read(directory.join("pipeline.json")).unwrap()).unwrap();
    assert_eq!(written["pipelines"][0]["id"], "fixed-while-down");
    // 写进去还是起不来：那一版留在待应用，页面不再给写进去的出路，服务端也不再写一次 / Still down after the write: the
    // version stays pending, the page no longer offers the write, and the server does not write again
    let document = get_json(&context, "/api/v1/config").await;
    assert_eq!(document["pending"]["version_id"], waiting);
    assert!(document["runtime"].get("pending_writable").is_none());
    let (status, refused) = write(waiting).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(
        refused["error"]["message"],
        format!("版本 #{waiting} 已经在配置文件里了")
    );
    assert_eq!(actions.lock().unwrap().as_slice(), ["restart"]);
    // 停着的服务不算起不来 / A stopped service does not count as not coming up
    set_unit(directory, "inactive", "dead");
    let document = get_json(&context, "/api/v1/config").await;
    assert!(document["runtime"].get("did_not_come_up").is_none());
}

/// `KixDNS` 还在时重启：先应用还在等的待应用版本，回应里说它生效了没有；没有在等的版本时不带这一项
/// A restart with `KixDNS` still there applies the version still pending first, and the answer says how it went; with
/// no version waiting the field is left out
#[tokio::test]
async fn a_restart_applies_the_waiting_version_first_and_says_how_it_went() {
    let context = authenticated_app().await;
    let directory = context.directory.path();
    let (_helper, actions) = start_fake_helper(directory);
    set_unit(directory, "active", "running");
    let pending = save_pending(&context, "before-restart", "重启前应用").await;
    let kixdns = start_fake_kixdns(directory, true);
    let (status, payload) = post_empty(&context, "/api/v1/service/restart").await;
    assert_eq!(status, StatusCode::OK, "{payload}");
    assert_eq!(
        payload["applied_before"],
        serde_json::json!({ "version_id": pending, "apply_state": "applied" })
    );
    assert_eq!(payload["active_state"], "active");
    let written: Value =
        serde_json::from_slice(&std::fs::read(directory.join("pipeline.json")).unwrap()).unwrap();
    assert_eq!(written["pipelines"][0]["id"], "before-restart");
    let (_, payload) = post_empty(&context, "/api/v1/service/restart").await;
    assert!(payload.get("applied_before").is_none(), "{payload}");
    assert_eq!(actions.lock().unwrap().as_slice(), ["restart", "restart"]);

    // 内核不接受那一版：说没有生效 / The kernel refuses that version: it is said not to have taken
    stop_fake_kixdns(directory, kixdns).await;
    let refused = save_pending(&context, "refused", "内核不接受").await;
    let _kixdns = start_fake_kixdns(directory, false);
    let (_, payload) = post_empty(&context, "/api/v1/service/restart").await;
    assert_eq!(
        payload["applied_before"],
        serde_json::json!({ "version_id": refused, "apply_state": "failed" })
    );
}
