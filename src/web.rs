use std::collections::HashMap;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;

use axum::{
    Form, Json, Router,
    extract::{DefaultBodyLimit, FromRequestParts, Multipart, Path, Query, State},
    http::{HeaderMap, StatusCode, header},
    middleware::{self, Next},
    response::{
        Html, IntoResponse, Redirect, Response,
        sse::{Event, KeepAlive, Sse},
    },
    routing::{get, post},
};
use chrono::NaiveDate;
use futures_util::StreamExt;
use serde::Deserialize;
use tokio_stream::wrappers::BroadcastStream;
use tower_http::compression::CompressionLayer;

use crate::auth::{
    AuthPrincipal, AuthRole, PLEX_COOKIE_NAME, SESSION_COOKIE_NAME, auth_gate_middleware,
    build_session_cookie, extract_cookie, generate_random_token,
};
use crate::db::queries::HistoryFilter;
use crate::db::{Database, parse_time_zone};
use crate::demo::seed_demo_data;
use crate::importer::{ImportOptions, MAX_IMPORT_BYTES, import_bytes};
use crate::models::{
    BatchIdentityChanges, MediaServer, MediaType, ServerKind, TimeRange, UserPageLayout,
    WebhookConfig,
};
use crate::security::{
    CookieSecureMode, LoginGuard, PLEX_VISIT_LIFETIME, PlexVisits, apply_security_headers,
    client_key, connect_addr, cookie_should_be_secure, loopback_hint, public_origin,
    request_is_https, setup_token_matches, validate_outbound_http_url,
};
use crate::sync::{MessageDelivery, SignInError, TelemetryEngine};
use crate::ui::{
    auth_pages::{render_login_page, render_setup_page},
    history::render_history_page,
    import_page::render_import_and_settings_page,
    layout::{NavTab, PageShell, render_shell, zone_label},
    libraries::render_libraries_page,
    media::render_media_dossier_page,
    overview::{render_genres_page, render_overview, url_enc},
    telemetry::render_telemetry_observatory,
    users::{render_user_detail, render_users_directory},
};

#[derive(Clone)]
pub struct AppState {
    pub db: Database,
    pub engine: TelemetryEngine,
    pub require_auth: bool,
    pub setup_token: Option<Arc<str>>,
    setup_token_logged: Arc<std::sync::Once>,
    pub login_guard: Arc<LoginGuard>,
    pub plex_visits: PlexVisits,
    pub trust_proxy: bool,
    pub cookie_secure: CookieSecureMode,
}

impl AppState {
    pub fn new(db: Database, engine: TelemetryEngine, require_auth: bool) -> Self {
        Self {
            db,
            engine,
            require_auth,
            setup_token: None,
            setup_token_logged: Arc::new(std::sync::Once::new()),
            login_guard: Arc::new(LoginGuard::new()),
            plex_visits: PlexVisits::default(),
            trust_proxy: false,
            cookie_secure: CookieSecureMode::Auto,
        }
    }

    /// Prints the setup token to the server logs, once per process.
    pub fn announce_setup_token(&self) {
        if let Some(token) = self.setup_token.as_deref() {
            self.setup_token_logged.call_once(|| {
                tracing::info!("Administrator setup awaits at /setup");
                tracing::info!("One-time setup token: {token}");
                tracing::info!(
                    "Open /setup and enter this token. It is required until setup completes."
                );
            });
        }
    }
}

pub fn build_router(state: AppState) -> Router {
    Router::new()
        // First-Run Setup & Authentication Routes
        .route("/setup", get(page_setup).post(action_setup))
        .route("/setup/media-server", post(action_setup_media_server))
        .route("/login", get(page_login).post(action_login))
        .route("/login/plex", get(action_plex_login))
        .route("/login/plex/return", get(action_plex_return))
        .route("/logout", post(action_logout))
        .route(
            "/api/v1/auth/toggle-viewer-login",
            post(action_toggle_viewer_login),
        )
        // HTML Admin Dashboard Views
        .route("/", get(page_overview))
        .route("/users", get(page_users))
        .route("/users/{id}", get(page_user_detail))
        .route("/genres", get(page_genres))
        .route("/libraries", get(page_libraries))
        .route("/media", get(page_media_dossier))
        .route("/telemetry", get(page_telemetry))
        .route("/history", get(page_history))
        .route("/import", get(page_import))
        .route("/settings", get(page_import))
        // JSON REST API & Form Action Endpoints
        .route("/api/v1/health", get(api_health))
        .route("/api/v1/stats", get(api_overview_stats))
        .route("/api/v1/telemetry", get(api_telemetry_stats))
        .route("/api/v1/media", get(api_media_dossier))
        .route("/api/v1/poster", get(api_poster))
        .route("/api/v1/active", get(api_active_streams))
        .route("/api/v1/users", get(api_users_list))
        .route("/api/v1/users/patchbay", get(api_users_patchbay))
        .route("/api/v1/users/{id}", get(api_user_detail))
        .route("/api/v1/users/link", post(action_link_user))
        .route("/api/v1/users/sign-in", post(action_set_sign_in))
        .route("/api/v1/users/add-account", post(action_add_account))
        .route("/api/v1/users/layout", post(action_save_user_layout))
        .route("/api/v1/users/unlink", post(action_unlink_user))
        .route("/api/v1/users/batch-links", post(action_batch_links))
        .route("/api/v1/users/promote", post(action_promote_user))
        .route("/api/v1/users/auto-match", post(action_auto_match_users))
        .route("/api/v1/users/create", post(action_create_user))
        .route("/api/v1/import/upload", post(action_import_upload))
        .route("/api/v1/import/jellystat", post(api_import_json_raw))
        .route("/api/v1/export/history.csv", get(export_history_csv))
        .route("/api/v1/export/history.json", get(export_history_json))
        .route("/api/v1/export/octistat.db", get(export_sqlite_snapshot))
        .route("/api/v1/export/statfin.db", get(export_sqlite_snapshot))
        .route("/api/v1/servers/upsert", post(action_upsert_server))
        .route("/api/v1/servers/sync", post(action_sync_server))
        .route(
            "/api/v1/servers/pull-playback-reporting",
            post(action_pull_playback_reporting),
        )
        .route("/api/v1/servers/toggle", post(action_toggle_server))
        .route("/api/v1/servers/delete", post(action_delete_server))
        .route("/api/v1/streams/stop", post(action_stop_stream))
        .route("/api/v1/streams/message", post(action_message_stream))
        .route("/api/v1/webhooks/add", post(action_add_webhook))
        .route("/api/v1/webhooks/test", post(action_test_webhook))
        .route("/api/v1/webhooks/delete", post(action_delete_webhook))
        .route("/api/v1/tokens/create", post(action_create_token))
        .route("/api/v1/tokens/delete", post(action_delete_token))
        .route("/api/v1/time-zone", post(action_set_time_zone))
        .route("/api/v1/db/optimize", post(action_optimize_db))
        .route("/api/v1/db/repair-sessions", post(action_repair_sessions))
        .route("/api/v1/demo/seed", post(action_seed_demo))
        .route("/api/v1/demo/purge", post(action_purge_demo))
        .route("/api/v1/events", get(api_sse_events))
        .route("/partials/live", get(partial_live))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            auth_gate_middleware,
        ))
        // Support large Jellystat, Tautulli and Plex library database uploads
        .layer(DefaultBodyLimit::max(MAX_IMPORT_BYTES))
        .layer(CompressionLayer::new())
        .layer(middleware::from_fn_with_state(
            state.clone(),
            security_headers_middleware,
        ))
        .with_state(state)
}

async fn security_headers_middleware(
    State(state): State<AppState>,
    req: axum::extract::Request,
    next: Next,
) -> Response {
    let https = request_is_https(req.headers(), state.trust_proxy)
        || matches!(state.cookie_secure, CookieSecureMode::Always);
    let mut response = next.run(req).await;
    apply_security_headers(response.headers_mut(), https);
    response
}

struct ClientAddr(Option<SocketAddr>);

impl<S> FromRequestParts<S> for ClientAddr
where
    S: Send + Sync,
{
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        _state: &S,
    ) -> Result<Self, Self::Rejection> {
        Ok(Self(connect_addr(&parts.extensions)))
    }
}

fn session_cookie(state: &AppState, headers: &HeaderMap, token: &str, max_age_secs: i64) -> String {
    build_session_cookie(
        token,
        max_age_secs,
        cookie_should_be_secure(state.cookie_secure, headers, state.trust_proxy),
    )
}

fn setup_redirect(path: &str, token: Option<&str>) -> Redirect {
    if let Some(token) = token.filter(|t| !t.is_empty()) {
        Redirect::to(&format!("{path}&token={}", url_enc(token)))
    } else {
        Redirect::to(path)
    }
}

fn require_setup_token(state: &AppState, provided: Option<&str>) -> Result<(), Response> {
    if let Some(expected) = state.setup_token.as_deref()
        && !setup_token_matches(expected, provided)
    {
        return Err(
            setup_redirect("/setup?error=Setup%20token%20required", provided).into_response(),
        );
    }
    Ok(())
}

fn login_locked_response(retry_after: u64) -> Response {
    (
        StatusCode::TOO_MANY_REQUESTS,
        [(header::RETRY_AFTER, retry_after.to_string())],
        Html(
            "<h2>Too many sign-in attempts</h2><p>Wait a few minutes and try again.</p>"
                .to_string(),
        ),
    )
        .into_response()
}

/// The user a request is restricted to, or `None` for administrators, API keys and no-auth mode.
fn viewer_scope(ext: &axum::http::Extensions) -> Option<String> {
    ext.get::<AuthPrincipal>()
        .filter(|p| p.role != AuthRole::Admin)
        .map(|p| p.scoped_user_id.clone().unwrap_or_default())
}

fn request_is_admin(state: &AppState, headers: &HeaderMap) -> bool {
    if let Some(tok) = extract_cookie(headers, SESSION_COOKIE_NAME)
        && state
            .db
            .validate_session_principal(&tok)
            .ok()
            .flatten()
            .is_some_and(|p| p.role == AuthRole::Admin)
    {
        return true;
    }
    headers
        .get("x-octistat-key")
        .or_else(|| headers.get("x-statfin-key"))
        .and_then(|v| v.to_str().ok())
        .or_else(|| {
            headers
                .get(header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.strip_prefix("Bearer "))
        })
        .is_some_and(|key| state.db.validate_api_token(key).unwrap_or(false))
}

#[derive(Debug, Deserialize, Default)]
struct RangeQuery {
    range: Option<String>,
    days: Option<usize>,
    flash: Option<String>,
    error: Option<String>,
    token: Option<String>,
}

// ============================================================================
// First-Run Setup & Login Handlers
// ============================================================================

async fn page_setup(
    State(state): State<AppState>,
    Query(q): Query<RangeQuery>,
) -> Result<Response, AppError> {
    if state.db.has_admin_account()? {
        return Ok(Redirect::to("/").into_response());
    }
    state.announce_setup_token();
    let token_ok = state
        .setup_token
        .as_deref()
        .is_none_or(|expected| setup_token_matches(expected, q.token.as_deref()));
    Ok(Html(
        render_setup_page(
            q.error.as_deref(),
            state.setup_token.is_some(),
            token_ok,
            q.token.as_deref().filter(|_| token_ok),
        )
        .into_string(),
    )
    .into_response())
}

#[derive(Deserialize)]
struct SetupForm {
    username: String,
    password: String,
    confirm_password: String,
    setup_token: Option<String>,
}

async fn action_setup(
    State(state): State<AppState>,
    connect: ClientAddr,
    req_headers: HeaderMap,
    Form(form): Form<SetupForm>,
) -> Result<Response, AppError> {
    if state.db.has_admin_account()? {
        return Ok(Redirect::to("/login").into_response());
    }
    let client = client_key(connect.0, &req_headers, state.trust_proxy);
    if let Err(retry) = state.login_guard.check(&client) {
        return Ok(login_locked_response(retry));
    }
    if let Err(resp) = require_setup_token(&state, form.setup_token.as_deref()) {
        state.login_guard.record_failure(&client);
        return Ok(resp);
    }
    if form.password != form.confirm_password {
        return Ok(setup_redirect(
            "/setup?error=Passwords%20do%20not%20match",
            form.setup_token.as_deref(),
        )
        .into_response());
    }
    match state
        .db
        .create_initial_admin(&form.username, &form.password)
    {
        Ok(session_token) => {
            state.login_guard.record_success(&client);
            let cookie = session_cookie(&state, &req_headers, &session_token, 30 * 86_400);
            let mut headers = HeaderMap::new();
            headers.insert(header::SET_COOKIE, cookie.parse().unwrap());
            Ok((
                headers,
                Redirect::to("/import?flash=Admin%20account%20created.%20Connect%20a%20server%20or%20import%20Jellystat%20%2F%20Tautulli%20backups%20below."),
            )
                .into_response())
        }
        Err(e) => {
            state.login_guard.record_failure(&client);
            Ok(setup_redirect(
                &format!("/setup?error={}", url_enc(&e.to_string())),
                form.setup_token.as_deref(),
            )
            .into_response())
        }
    }
}

async fn page_login(
    State(state): State<AppState>,
    Query(q): Query<RangeQuery>,
) -> Result<Html<String>, AppError> {
    let servers = state.db.list_servers()?;
    let allow_viewers = state.db.allow_viewer_login()?;
    Ok(Html(
        render_login_page(q.error.as_deref(), &servers, allow_viewers).into_string(),
    ))
}

#[derive(Deserialize)]
struct MediaServerSetupForm {
    server_url: String,
    server_name: Option<String>,
    kind: Option<String>,
    username: String,
    password: String,
    api_key: Option<String>,
    setup_token: Option<String>,
}

async fn action_setup_media_server(
    State(state): State<AppState>,
    connect: ClientAddr,
    req_headers: HeaderMap,
    Form(form): Form<MediaServerSetupForm>,
) -> Result<Response, AppError> {
    if state.db.has_admin_account()? {
        return Ok(Redirect::to("/login").into_response());
    }
    let client = client_key(connect.0, &req_headers, state.trust_proxy);
    if let Err(retry) = state.login_guard.check(&client) {
        return Ok(login_locked_response(retry));
    }
    if let Err(resp) = require_setup_token(&state, form.setup_token.as_deref()) {
        state.login_guard.record_failure(&client);
        return Ok(resp);
    }
    if let Err(e) = validate_outbound_http_url(&form.server_url) {
        state.login_guard.record_failure(&client);
        return Ok(setup_redirect(
            &format!("/setup?error={}", url_enc(&e.to_string())),
            form.setup_token.as_deref(),
        )
        .into_response());
    }

    let server_url = MediaServer::normalized_url(&form.server_url);
    // Identify Plex first so a password is never posted to a server that cannot check it.
    if state.engine.probe_plex(&server_url).await.is_ok() {
        return Ok(setup_redirect(
            "/setup?error=Plex%20cannot%20complete%20setup.%20Set%20up%20a%20local%20administrator%20below%2C%20then%20add%20Plex%20under%20Settings.",
            form.setup_token.as_deref(),
        )
        .into_response());
    }

    let auth_res = match state
        .engine
        .authenticate_by_name(&server_url, &form.username, &form.password)
        .await
    {
        Ok(r) => r,
        Err(e) => {
            state.login_guard.record_failure(&client);
            return Ok(setup_redirect(
                &format!("/setup?error={}", url_enc(&e.to_string())),
                form.setup_token.as_deref(),
            )
            .into_response());
        }
    };

    if !auth_res.is_admin {
        state.login_guard.record_failure(&client);
        return Ok(setup_redirect(
            "/setup?error=Initial%20setup%20requires%20a%20Ferrofin%20or%20Jellyfin%20Administrator%20account",
            form.setup_token.as_deref(),
        )
        .into_response());
    }

    let effective_token = match form.api_key.as_deref().map(str::trim) {
        Some(key) if !key.is_empty() => key.to_owned(),
        _ => state
            .engine
            .try_provision_permanent_api_key(&server_url, &auth_res.access_token)
            .await
            .unwrap_or(auth_res.access_token),
    };
    let srv_name = match form.server_name.as_deref().map(str::trim) {
        Some(name) if !name.is_empty() => name.to_owned(),
        _ => state
            .engine
            .reported_server_name(&server_url)
            .await
            .unwrap_or_else(|| "Media server".to_owned()),
    };

    let mut srv = MediaServer::new(
        srv_name,
        &server_url,
        effective_token,
        ServerKind::from_db(form.kind.as_deref().unwrap_or("auto")),
    );
    if let Some(id) = auth_res.server_id {
        srv.id = id;
    }

    state.db.upsert_server(&srv)?;
    // The supervisor starts polling and syncing metadata independently of this request.
    state.engine.notify_servers_changed();

    let session_tok = state.db.create_media_sso_session(
        &auth_res.username,
        &auth_res.user_id,
        true,
        "ferrofin_jellyfin",
    )?;
    state.login_guard.record_success(&client);
    let cookie = session_cookie(&state, &req_headers, &session_tok, 30 * 86_400);
    let mut headers = HeaderMap::new();
    headers.insert(header::SET_COOKIE, cookie.parse().unwrap());
    Ok((
        headers,
        redirect_with_flash(
            "/import",
            "Server connected. Live polling and user sync will run in the background.",
        ),
    )
        .into_response())
}

#[derive(Deserialize)]
struct LoginForm {
    username: String,
    password: String,
}

const ACCOUNT_REFUSED: &str =
    "Signing in with this account is turned off. Use your other account, or ask an administrator";
const VIEWERS_REFUSED: &str = "Administrator account required (personal viewer login is disabled)";

async fn action_login(
    State(state): State<AppState>,
    connect: ClientAddr,
    req_headers: HeaderMap,
    Form(form): Form<LoginForm>,
) -> Result<Response, AppError> {
    let client = client_key(connect.0, &req_headers, state.trust_proxy);
    if let Err(retry) = state.login_guard.check(&client) {
        return Ok(login_locked_response(retry));
    }

    // 1. Try authenticating against configured Ferrofin / Jellyfin servers first! Administrator
    //    access on any server wins, so a viewer match only counts once every server was tried.
    let servers = state.db.list_servers()?;
    let mut viewer_match = None;
    let mut turned_off = false;
    let mut not_allowed = false;
    let mut unavailable = false;

    for srv in servers.iter().filter(|s| !s.is_plex()) {
        let auth_res = match state
            .engine
            .authenticate_by_name(&srv.url, &form.username, &form.password)
            .await
        {
            Ok(auth_res) => auth_res,
            Err(err) => {
                match &err {
                    SignInError::Invalid => {}
                    SignInError::NotAllowed => not_allowed = true,
                    SignInError::Unavailable(reason) => {
                        tracing::warn!("Could not check a sign-in with '{}': {reason}", srv.name);
                        unavailable = true;
                    }
                }
                continue;
            }
        };
        if !state.db.sign_in_allowed(&auth_res.user_id)? {
            turned_off = true;
            continue;
        }
        if !auth_res.is_admin {
            viewer_match.get_or_insert((srv, auth_res));
            continue;
        }

        // Signing in can revoke an earlier token issued to the same user and device, including
        // the one saved for recording, so check it even when no poll has failed yet.
        if srv.last_error.is_some() || state.engine.saved_key_rejected(srv).await {
            let key = state
                .engine
                .try_provision_permanent_api_key(&srv.url, &auth_res.access_token)
                .await
                .unwrap_or_else(|| auth_res.access_token.clone());
            state.db.refresh_server_key(srv, &key)?;
            state.engine.notify_servers_changed();
        }
        let token = start_media_session(&state, srv, &auth_res)?;
        state.login_guard.record_success(&client);
        return Ok(signed_in_response(&state, &req_headers, &token, "/"));
    }

    // 2. Fallback to local Statfin admin account (if created or if media server is offline)
    if let Some(token) = state
        .db
        .authenticate_local_admin(&form.username, &form.password)?
    {
        state.login_guard.record_success(&client);
        return Ok(signed_in_response(&state, &req_headers, &token, "/"));
    }

    // 3. Everyone else opens their own timeline
    if let Some((srv, auth_res)) = viewer_match {
        if !state.db.allow_viewer_login()? {
            state.login_guard.record_failure(&client);
            return Ok(login_error(VIEWERS_REFUSED));
        }
        let token = start_media_session(&state, srv, &auth_res)?;
        state.login_guard.record_success(&client);
        let dest = format!("/users/{}", url_enc(&auth_res.user_id));
        return Ok(signed_in_response(&state, &req_headers, &token, &dest));
    }

    // Counts even when a server was unavailable, because the local administrator was checked.
    state.login_guard.record_failure(&client);
    let message = if turned_off {
        ACCOUNT_REFUSED
    } else if not_allowed {
        "The media server does not allow this account to sign in here. It may be disabled, or limited by device, time of day, remote access or number of sessions"
    } else if unavailable {
        "Octistat could not check this sign-in with the media server. Try again later, or ask an administrator to check the connection"
    } else {
        "Invalid Ferrofin / Jellyfin or admin credentials"
    };
    Ok(login_error(message))
}

fn login_error(message: &str) -> Response {
    Redirect::to(&format!("/login?error={}", url_enc(message))).into_response()
}

fn plex_cookie(state: &AppState, headers: &HeaderMap, key: &str, max_age_secs: u64) -> String {
    let secure = cookie_should_be_secure(state.cookie_secure, headers, state.trust_proxy);
    // Lax, because the browser comes back from another site.
    format!(
        "{PLEX_COOKIE_NAME}={key}; Path=/login/plex; HttpOnly; SameSite=Lax{}; Max-Age={max_age_secs}",
        if secure { "; Secure" } else { "" }
    )
}

/// Sends the browser to plex.tv. A plain link leads here, since the content security policy stops
/// forms from ending up on another site.
async fn action_plex_login(
    State(state): State<AppState>,
    connect: ClientAddr,
    req_headers: HeaderMap,
) -> Result<Response, AppError> {
    let client = client_key(connect.0, &req_headers, state.trust_proxy);
    if let Err(retry) = state.login_guard.check(&client) {
        return Ok(login_locked_response(retry));
    }
    if !state.db.list_servers()?.iter().any(MediaServer::is_plex) {
        return Ok(login_error("No Plex server is connected"));
    }
    let https = request_is_https(&req_headers, state.trust_proxy)
        || matches!(state.cookie_secure, CookieSecureMode::Always);
    let Some(origin) = public_origin(&req_headers, https, state.trust_proxy) else {
        return Ok(login_error("Open Octistat at its usual address first"));
    };
    let (pin, url) = match state
        .engine
        .start_plex_sign_in(&format!("{origin}/login/plex/return"))
        .await
    {
        Ok(started) => started,
        Err(err) => {
            tracing::warn!("Could not start a Plex sign-in: {err:#}");
            return Ok(login_error(
                "Octistat could not reach Plex. Try again later",
            ));
        }
    };
    let key = generate_random_token("ocp");
    if !state.plex_visits.insert(&key, &client, pin) {
        return Ok(login_error("Too many pending sign-ins. Try again later"));
    }
    let cookie = plex_cookie(&state, &req_headers, &key, PLEX_VISIT_LIFETIME.as_secs());
    Ok(([(header::SET_COOKIE, cookie)], Redirect::to(&url)).into_response())
}

/// The way back from plex.tv.
async fn action_plex_return(
    State(state): State<AppState>,
    connect: ClientAddr,
    req_headers: HeaderMap,
) -> Result<Response, AppError> {
    let client = client_key(connect.0, &req_headers, state.trust_proxy);
    if let Err(retry) = state.login_guard.check(&client) {
        return Ok(login_locked_response(retry));
    }
    let mut response = finish_plex_login(&state, &client, &req_headers).await?;
    let clear = plex_cookie(&state, &req_headers, "", 0);
    response
        .headers_mut()
        .append(header::SET_COOKIE, clear.parse().unwrap());
    Ok(response)
}

async fn finish_plex_login(
    state: &AppState,
    client: &str,
    req_headers: &HeaderMap,
) -> Result<Response, AppError> {
    let Some(pin) =
        extract_cookie(req_headers, PLEX_COOKIE_NAME).and_then(|key| state.plex_visits.take(&key))
    else {
        return Ok(login_error(
            "This Plex sign-in has expired or began in another browser. Try again",
        ));
    };
    let account = match state.engine.finish_plex_sign_in(&pin).await {
        Ok(Some(account)) => account,
        Ok(None) => return Ok(login_error("Plex did not confirm this sign-in. Try again")),
        Err(err) => {
            tracing::warn!("Could not finish a Plex sign-in: {err:#}");
            return Ok(login_error(
                "Octistat could not check this sign-in with Plex. Try again later",
            ));
        }
    };

    // Ask each server who it is now, because another one may answer at a saved address. Owning
    // any of them wins, like administrators do on Jellyfin.
    let servers = state.db.list_servers()?;
    let mut viewer_match = None;
    let mut turned_off = false;
    let mut unavailable = false;
    for srv in servers.iter().filter(|s| s.is_plex()) {
        let Ok((_, _, Some(machine_id))) = state.engine.probe_plex(&srv.url).await else {
            tracing::warn!("Could not identify '{}' for a Plex sign-in", srv.name);
            unavailable = true;
            continue;
        };
        let owns = account.owns(&machine_id);
        if let Some(owned) = owns
            && !state.db.sign_in_allowed(&account.user_id(srv, owned))?
        {
            turned_off = true;
            continue;
        }
        match owns {
            Some(true) => {
                let id = account.user_id(srv, true);
                let token = start_session(state, "plex", &srv.id, &id, &account.username, true)?;
                state.login_guard.record_success(client);
                return Ok(signed_in_response(state, req_headers, &token, "/"));
            }
            Some(false) => {
                viewer_match.get_or_insert(srv);
            }
            None => {}
        }
    }
    let Some(srv) = viewer_match else {
        if turned_off {
            state.login_guard.record_failure(client);
            return Ok(login_error(ACCOUNT_REFUSED));
        }
        if unavailable {
            return Ok(login_error(
                "Octistat could not reach the Plex server to check this sign-in. Try again later",
            ));
        }
        state.login_guard.record_failure(client);
        return Ok(login_error(
            "This Plex account has no access to the connected Plex server",
        ));
    };
    if !state.db.allow_viewer_login()? {
        state.login_guard.record_failure(client);
        return Ok(login_error(VIEWERS_REFUSED));
    }
    let id = account.user_id(srv, false);
    let token = start_session(state, "plex", &srv.id, &id, &account.username, false)?;
    state.login_guard.record_success(client);
    let dest = format!("/users/{}", url_enc(&id));
    Ok(signed_in_response(state, req_headers, &token, &dest))
}

/// Records a verified Ferrofin / Jellyfin account in `users` and opens a session for it.
fn start_media_session(
    state: &AppState,
    srv: &MediaServer,
    auth_res: &crate::sync::MediaAuthResult,
) -> anyhow::Result<String> {
    let origin = if srv
        .detected_product
        .as_deref()
        .unwrap_or("")
        .to_ascii_lowercase()
        .contains("ferrofin")
        || srv.kind == ServerKind::Ferrofin
    {
        "ferrofin"
    } else {
        "jellyfin"
    };
    start_session(
        state,
        origin,
        auth_res.server_id.as_deref().unwrap_or(&srv.id),
        &auth_res.user_id,
        &auth_res.username,
        auth_res.is_admin,
    )
}

/// Records a verified account in `users` and opens a session for it.
fn start_session(
    state: &AppState,
    origin: &str,
    server_id: &str,
    user_id: &str,
    username: &str,
    is_admin: bool,
) -> anyhow::Result<String> {
    let _ = state.db.upsert_user(&crate::models::TrackedUser {
        user_id: user_id.to_owned(),
        server_id: server_id.to_owned(),
        username: username.to_owned(),
        friendly_name: None,
        email: None,
        origin: origin.to_string(),
        is_current_server_user: true,
        is_admin,
        is_active: true,
        merged_into: None,
        created_at: chrono::Utc::now(),
        last_seen_at: Some(chrono::Utc::now()),
        is_demo: false,
    });
    state
        .db
        .create_media_sso_session(username, user_id, is_admin, origin)
}

fn signed_in_response(
    state: &AppState,
    req_headers: &HeaderMap,
    token: &str,
    dest: &str,
) -> Response {
    let cookie = session_cookie(state, req_headers, token, 30 * 86_400);
    let mut headers = HeaderMap::new();
    headers.insert(header::SET_COOKIE, cookie.parse().unwrap());
    (headers, Redirect::to(dest)).into_response()
}

async fn action_toggle_viewer_login(State(state): State<AppState>) -> Result<Redirect, AppError> {
    let cur = state.db.allow_viewer_login()?;
    state.db.set_allow_viewer_login(!cur)?;
    let msg = if !cur {
        "Enabled personal timeline sign-in for non-admin media server users"
    } else {
        "Restricted sign-in to administrators only"
    };
    Ok(redirect_with_flash("/import", msg))
}

async fn action_logout(State(state): State<AppState>, req_headers: HeaderMap) -> Response {
    if let Some(tok) = extract_cookie(&req_headers, SESSION_COOKIE_NAME) {
        let _ = state.db.revoke_session_token(&tok);
    }
    let clear_cookie = session_cookie(&state, &req_headers, "", 0);
    let mut headers = HeaderMap::new();
    headers.insert(header::SET_COOKIE, clear_cookie.parse().unwrap());
    (headers, Redirect::to("/login")).into_response()
}

// ============================================================================
// Dashboard Page Handlers
// ============================================================================

async fn partial_live(State(state): State<AppState>) -> Html<String> {
    Html(
        crate::ui::overview::render_live_panel(
            &state.engine.active_streams(),
            state.db.time_zone(),
        )
        .into_string(),
    )
}

async fn page_overview(
    State(state): State<AppState>,
    Query(q): Query<RangeQuery>,
) -> Result<Html<String>, AppError> {
    let range = TimeRange::from_param(q.range.as_deref());
    let analytics = state.db.overview_analytics(range)?;
    let health = state.db.health()?;
    let servers = state.db.list_servers()?;
    let active = state.engine.active_streams();

    let body = render_overview(&analytics, &active, &health, state.db.time_zone());
    let markup = render_shell(
        &PageShell {
            title: "Overview",
            active_tab: NavTab::Overview,
            range,
            range_base_path: "/",
            show_range_picker: health.total_sessions > 0,
            health: &health,
            servers: Some(&servers),
            recorder_alive: state.engine.recorder_loop_alive(),
            flash: q.flash.as_deref(),
        },
        body,
    );
    Ok(Html(markup.into_string()))
}

async fn page_users(
    State(state): State<AppState>,
    Query(q): Query<RangeQuery>,
) -> Result<Html<String>, AppError> {
    let range = TimeRange::from_param(q.range.as_deref());
    let directory = state.db.user_directory(range)?;
    let health = state.db.health()?;
    let servers = state.db.list_servers()?;

    let body = render_users_directory(&directory, range, state.db.time_zone());
    let markup = render_shell(
        &PageShell {
            title: "Users",
            active_tab: NavTab::Users,
            range,
            range_base_path: "/users",
            show_range_picker: true,
            health: &health,
            servers: Some(&servers),
            recorder_alive: state.engine.recorder_loop_alive(),
            flash: q.flash.as_deref(),
        },
        body,
    );
    Ok(Html(markup.into_string()))
}

async fn page_genres(
    State(state): State<AppState>,
    Query(q): Query<RangeQuery>,
) -> Result<Html<String>, AppError> {
    let range = TimeRange::from_param(q.range.as_deref());
    let mixes = state.db.user_genre_mixes(range)?;
    let health = state.db.health()?;
    let servers = state.db.list_servers()?;
    let markup = render_shell(
        &PageShell {
            title: "Genre mix by viewer",
            active_tab: NavTab::Users,
            range,
            range_base_path: "/genres",
            show_range_picker: true,
            health: &health,
            servers: Some(&servers),
            recorder_alive: state.engine.recorder_loop_alive(),
            flash: q.flash.as_deref(),
        },
        render_genres_page(&mixes, range),
    );
    Ok(Html(markup.into_string()))
}

#[derive(Deserialize)]
struct UserLayoutForm {
    layout: String,
}

async fn action_save_user_layout(
    State(state): State<AppState>,
    Form(form): Form<UserLayoutForm>,
) -> Result<StatusCode, AppError> {
    let Some(layout) = serde_json::from_str::<UserPageLayout>(&form.layout)
        .ok()
        .filter(UserPageLayout::is_valid)
    else {
        return Ok(StatusCode::BAD_REQUEST);
    };
    state.db.set_user_page_layout(&layout)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn page_user_detail(
    State(state): State<AppState>,
    Path(user_id): Path<String>,
    Query(q): Query<RangeQuery>,
    req_ext: axum::http::Extensions,
) -> Result<Response, AppError> {
    let range = TimeRange::from_param(q.range.as_deref());
    let depth = q.days.unwrap_or(18).clamp(7, 90);
    let Some(detail) = state
        .db
        .user_detail_analytics_with_depth(&user_id, range, depth)?
    else {
        return Ok((
            StatusCode::NOT_FOUND,
            Html("<h1>User not found</h1>".to_string()),
        )
            .into_response());
    };
    let is_admin_view = viewer_scope(&req_ext).is_none();
    let health = state.db.health()?;
    let servers = state.db.list_servers()?;

    let page_title = format!("{}’s Data", detail.user.display_name());
    let base_path = format!("/users/{}?days={depth}", url_enc(&detail.user.user_id));
    let body = render_user_detail(
        &detail,
        is_admin_view,
        state.db.user_page_layout()?.as_ref(),
        state.db.time_zone(),
    );
    let markup = render_shell(
        &PageShell {
            title: &page_title,
            active_tab: NavTab::Users,
            range,
            range_base_path: &base_path,
            show_range_picker: true,
            health: &health,
            servers: is_admin_view.then_some(&servers),
            recorder_alive: state.engine.recorder_loop_alive(),
            flash: q.flash.as_deref(),
        },
        body,
    );
    Ok(Html(markup.into_string()).into_response())
}

async fn page_libraries(
    State(state): State<AppState>,
    Query(q): Query<RangeQuery>,
) -> Result<Html<String>, AppError> {
    let range = TimeRange::from_param(q.range.as_deref());
    let (libs, top_movies, top_series) = state.db.library_analytics(range)?;
    let health = state.db.health()?;
    let servers = state.db.list_servers()?;

    let body = render_libraries_page(&libs, &top_movies, &top_series, range);
    let markup = render_shell(
        &PageShell {
            title: "Libraries",
            active_tab: NavTab::Libraries,
            range,
            range_base_path: "/libraries",
            show_range_picker: true,
            health: &health,
            servers: Some(&servers),
            recorder_alive: state.engine.recorder_loop_alive(),
            flash: q.flash.as_deref(),
        },
        body,
    );
    Ok(Html(markup.into_string()))
}

#[derive(Debug, Deserialize, Default)]
struct MediaQuery {
    title: Option<String>,
    range: Option<String>,
    flash: Option<String>,
}

async fn page_media_dossier(
    State(state): State<AppState>,
    Query(mq): Query<MediaQuery>,
) -> Result<Response, AppError> {
    let range = TimeRange::from_param(mq.range.as_deref());
    let title = mq.title.unwrap_or_default();
    let Some(dossier) = state.db.media_title_analytics(&title, range)? else {
        return Ok(Redirect::to(
            "/libraries?flash=No%20sessions%20found%20for%20title%20in%20selected%20window",
        )
        .into_response());
    };
    let health = state.db.health()?;
    let servers = state.db.list_servers()?;

    let page_title = &dossier.title;
    let base_path = format!("/media?title={}", url_enc(&dossier.title));
    let body = render_media_dossier_page(&dossier, state.db.time_zone());
    let markup = render_shell(
        &PageShell {
            title: page_title,
            active_tab: NavTab::Libraries,
            range,
            range_base_path: &base_path,
            show_range_picker: true,
            health: &health,
            servers: Some(&servers),
            recorder_alive: state.engine.recorder_loop_alive(),
            flash: mq.flash.as_deref(),
        },
        body,
    );
    Ok(Html(markup.into_string()).into_response())
}

async fn page_telemetry(
    State(state): State<AppState>,
    Query(q): Query<RangeQuery>,
) -> Result<Html<String>, AppError> {
    let range = TimeRange::from_param(q.range.as_deref());
    let data = state.db.network_and_transcode_analytics(range)?;
    let health = state.db.health()?;
    let servers = state.db.list_servers()?;

    let body = render_telemetry_observatory(&data, state.db.time_zone());
    let markup = render_shell(
        &PageShell {
            title: "Network",
            active_tab: NavTab::Telemetry,
            range,
            range_base_path: "/telemetry",
            show_range_picker: true,
            health: &health,
            servers: Some(&servers),
            recorder_alive: state.engine.recorder_loop_alive(),
            flash: q.flash.as_deref(),
        },
        body,
    );
    Ok(Html(markup.into_string()))
}

#[derive(Debug, Deserialize, Default)]
struct HistoryQuery {
    user_id: Option<String>,
    media_type: Option<String>,
    play_method: Option<String>,
    source: Option<String>,
    q: Option<String>,
    range: Option<String>,
    date: Option<String>,
    month: Option<String>,
    limit: Option<usize>,
    offset: Option<usize>,
    flash: Option<String>,
}

fn parse_history_date(raw: Option<&str>) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(raw?.trim(), "%Y-%m-%d").ok()
}

fn parse_history_month(raw: Option<&str>) -> Option<NaiveDate> {
    let raw = raw?.trim();
    NaiveDate::parse_from_str(&format!("{raw}-01"), "%Y-%m-%d").ok()
}

async fn page_history(
    State(state): State<AppState>,
    Query(hq): Query<HistoryQuery>,
    req_ext: axum::http::Extensions,
) -> Result<Html<String>, AppError> {
    let only_user_id = viewer_scope(&req_ext);
    let is_admin_view = only_user_id.is_none();
    let filter = HistoryFilter {
        user_id: hq.user_id.filter(|_| is_admin_view),
        only_user_id,
        media_type: hq.media_type,
        play_method: hq.play_method,
        source: hq.source,
        search: hq.q,
        range: Some(
            hq.range
                .as_deref()
                .map(|r| TimeRange::from_param(Some(r)))
                .unwrap_or(TimeRange::All),
        ),
        date: parse_history_date(hq.date.as_deref()),
        month: parse_history_month(hq.month.as_deref()),
        limit: hq.limit.unwrap_or(50).clamp(10, 250),
        offset: hq.offset.unwrap_or(0),
    };
    let (sessions, total) = state.db.query_history(&filter)?;
    let users = if is_admin_view {
        state.db.list_canonical_users()?
    } else {
        Vec::new()
    };
    let health = state.db.health()?;
    let servers = state.db.list_servers()?;
    let range = filter.range.unwrap_or(TimeRange::All);

    let body = render_history_page(
        &sessions,
        total,
        &users,
        &filter,
        is_admin_view,
        state.db.time_zone(),
    );
    let markup = render_shell(
        &PageShell {
            title: "History",
            active_tab: NavTab::History,
            range,
            range_base_path: "/history",
            show_range_picker: health.total_sessions > 0,
            health: &health,
            servers: is_admin_view.then_some(&servers),
            recorder_alive: state.engine.recorder_loop_alive(),
            flash: hq.flash.as_deref(),
        },
        body,
    );
    Ok(Html(markup.into_string()))
}

async fn page_import(
    State(state): State<AppState>,
    Query(q): Query<RangeQuery>,
    req_ext: axum::http::Extensions,
) -> Result<Html<String>, AppError> {
    let health = state.db.health()?;
    // Viewers only get the settings their own browser keeps.
    if viewer_scope(&req_ext).is_some() {
        let markup = render_shell(
            &PageShell {
                title: "Settings",
                active_tab: NavTab::Import,
                range: TimeRange::Days30,
                range_base_path: "/settings",
                show_range_picker: false,
                health: &health,
                servers: None,
                recorder_alive: state.engine.recorder_loop_alive(),
                flash: None,
            },
            crate::ui::layout::render_appearance(),
        );
        return Ok(Html(markup.into_string()));
    }
    let servers = state.db.list_servers()?;
    let imports = state.db.list_import_jobs()?;
    let patchbay = state.db.identity_patchbay_data()?;
    let webhooks = state.db.list_webhooks()?;
    let api_tokens = state.db.list_api_tokens()?;
    let allow_viewers = state.db.allow_viewer_login()?;

    let body = render_import_and_settings_page(
        &health,
        &servers,
        &imports,
        &patchbay,
        &state.db.list_people()?,
        &webhooks,
        &api_tokens,
        allow_viewers,
        state.db.count_overlong_sessions()?,
        state.db.time_zone(),
    );
    let markup = render_shell(
        &PageShell {
            title: "Settings",
            active_tab: NavTab::Import,
            range: TimeRange::Days30,
            range_base_path: "/import",
            show_range_picker: false,
            health: &health,
            servers: Some(&servers),
            recorder_alive: state.engine.recorder_loop_alive(),
            flash: q.flash.as_deref(),
        },
        body,
    );
    Ok(Html(markup.into_string()))
}

// ============================================================================
// JSON API & Form Handlers
// ============================================================================

async fn api_health(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, AppError> {
    let has_admin = state.db.has_admin_account()?;
    if state.require_auth && !request_is_admin(&state, &headers) {
        return Ok(Json(serde_json::json!({
            "status": "ok",
            "setup_required": !has_admin,
        })));
    }

    let h = state.db.health()?;
    let servers = state.db.list_servers()?;
    let enabled: Vec<_> = servers.iter().filter(|s| s.enabled).collect();
    let errored = enabled.iter().filter(|s| s.last_error.is_some()).count();
    let healthy = enabled
        .iter()
        .filter(|s| s.last_error.is_none() && s.last_sync_at.is_some())
        .count();
    let age = state.engine.recorder_heartbeat_age_secs();
    let loop_alive = state.engine.recorder_loop_alive();
    let active_streams = state
        .engine
        .active_streams()
        .iter()
        .filter(|stream| enabled.iter().any(|s| s.id == stream.server_id))
        .count();
    Ok(Json(serde_json::json!({
        "status": "ok",
        "setup_required": state.require_auth && !has_admin,
        "database": h,
        "recording": {
            "active": loop_alive && healthy > 0,
            "loop_alive": loop_alive,
            "heartbeat_age_secs": age,
            "enabled_servers": enabled.len(),
            "healthy_servers": healthy,
            "errored_servers": errored,
            "active_streams": active_streams,
        },
    })))
}

async fn api_overview_stats(
    State(state): State<AppState>,
    Query(q): Query<RangeQuery>,
) -> Result<Json<serde_json::Value>, AppError> {
    let range = TimeRange::from_param(q.range.as_deref());
    let stats = state.db.overview_analytics(range)?;
    Ok(Json(serde_json::to_value(stats)?))
}

async fn api_telemetry_stats(
    State(state): State<AppState>,
    Query(q): Query<RangeQuery>,
) -> Result<Json<serde_json::Value>, AppError> {
    let range = TimeRange::from_param(q.range.as_deref());
    let stats = state.db.network_and_transcode_analytics(range)?;
    Ok(Json(serde_json::to_value(stats)?))
}

async fn api_media_dossier(
    State(state): State<AppState>,
    Query(mq): Query<MediaQuery>,
) -> Result<Response, AppError> {
    let range = TimeRange::from_param(mq.range.as_deref());
    match state
        .db
        .media_title_analytics(&mq.title.unwrap_or_default(), range)?
    {
        Some(d) => Ok(Json(d).into_response()),
        None => Ok((
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": "title not found"})),
        )
            .into_response()),
    }
}

#[derive(Debug, Deserialize)]
struct PosterQuery {
    kind: String,
    title: String,
}

async fn api_poster(
    State(state): State<AppState>,
    Query(q): Query<PosterQuery>,
    req_ext: axum::http::Extensions,
) -> Result<Response, AppError> {
    let media_type = match q.kind.as_str() {
        "movie" => MediaType::Movie,
        "series" => MediaType::Episode,
        _ => return Ok(StatusCode::BAD_REQUEST.into_response()),
    };
    // Viewers can't use posters to find out what other people watched.
    if let Some(uid) = viewer_scope(&req_ext)
        && state
            .db
            .watched_item_ids(media_type, &q.title, Some(&uid))?
            .is_none()
    {
        return Ok((StatusCode::NOT_FOUND, [(header::CACHE_CONTROL, "no-store")]).into_response());
    }
    Ok(match state.engine.poster(media_type, &q.title).await? {
        Some(poster) => (
            [
                (header::CONTENT_TYPE, poster.content_type),
                (header::CACHE_CONTROL, "private, max-age=86400"),
            ],
            poster.bytes,
        )
            .into_response(),
        None => (StatusCode::NOT_FOUND, [(header::CACHE_CONTROL, "no-store")]).into_response(),
    })
}

async fn api_active_streams(
    State(state): State<AppState>,
) -> Result<Json<serde_json::Value>, AppError> {
    Ok(Json(serde_json::to_value(state.engine.active_streams())?))
}

async fn api_users_list(
    State(state): State<AppState>,
    Query(q): Query<RangeQuery>,
) -> Result<Json<serde_json::Value>, AppError> {
    let range = TimeRange::from_param(q.range.as_deref());
    Ok(Json(serde_json::to_value(state.db.user_directory(range)?)?))
}

async fn api_users_patchbay(
    State(state): State<AppState>,
) -> Result<Json<serde_json::Value>, AppError> {
    Ok(Json(serde_json::to_value(
        state.db.identity_patchbay_data()?,
    )?))
}

async fn api_user_detail(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(q): Query<RangeQuery>,
) -> Result<Response, AppError> {
    let range = TimeRange::from_param(q.range.as_deref());
    match state.db.user_detail_analytics(&id, range)? {
        Some(d) => Ok(Json(d).into_response()),
        None => Ok((
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": "user not found"})),
        )
            .into_response()),
    }
}

#[derive(Deserialize)]
struct LinkUserForm {
    source_user_id: String,
    target_user_id: String,
    redirect_to: Option<String>,
}

async fn action_link_user(
    State(state): State<AppState>,
    Form(form): Form<LinkUserForm>,
) -> Result<Redirect, AppError> {
    let dest = sanitize_redirect(form.redirect_to.as_deref(), "/import");
    if form.source_user_id.trim().is_empty() || form.target_user_id.trim().is_empty() {
        return Ok(redirect_with_flash(
            &dest,
            "Please select both source and target user",
        ));
    }
    match state
        .db
        .link_user_identity(&form.source_user_id, &form.target_user_id, "manual")
    {
        Ok(cnt) => Ok(redirect_with_flash(
            &dest,
            &format!("Combined the accounts and moved {cnt} playback sessions"),
        )),
        Err(e) => Ok(redirect_with_flash(
            &dest,
            &format!("Could not combine the accounts: {e}"),
        )),
    }
}

#[derive(Deserialize)]
struct SignInForm {
    user_id: String,
    allowed: u8,
}

async fn action_set_sign_in(
    State(state): State<AppState>,
    req_ext: axum::http::Extensions,
    Form(form): Form<SignInForm>,
) -> Result<Redirect, AppError> {
    let allowed = form.allowed != 0;
    let result = if !allowed && is_own_account(&state, &req_ext, &form.user_id)? {
        Err(anyhow::anyhow!("You are signed in with this account"))
    } else {
        state.db.set_sign_in_allowed(&form.user_id, allowed)
    };
    Ok(redirect_with_flash(
        "/import",
        &match result {
            Ok(()) if allowed => "This account can sign in now".to_owned(),
            Ok(()) => "This account can no longer sign in. Its history is unchanged".to_owned(),
            Err(e) => format!("Could not change sign-in: {e}"),
        },
    ))
}

#[derive(Deserialize)]
struct AddAccountForm {
    person_id: String,
    #[serde(default)]
    account_id: String,
    only: Option<String>,
}

async fn action_add_account(
    State(state): State<AppState>,
    req_ext: axum::http::Extensions,
    Form(form): Form<AddAccountForm>,
) -> Result<Redirect, AppError> {
    let only = form.only.is_some();
    let mut signs_self_out = false;
    if only {
        for person in state.db.list_people()? {
            if person.user_id == form.person_id {
                for account in &person.accounts {
                    signs_self_out |= is_own_account(&state, &req_ext, &account.user_id)?;
                }
            }
        }
    }
    let result = if signs_self_out {
        Err(anyhow::anyhow!(
            "You are signed in with an account this would turn off"
        ))
    } else {
        state
            .db
            .add_account_to_person(&form.person_id, &form.account_id, only)
    };
    Ok(redirect_with_flash(
        "/import",
        &match result {
            Ok(()) if only => {
                "Linked the account. It is now the only one this person can sign in with".to_owned()
            }
            Ok(()) => "Linked the account. Both sign-ins open the same data".to_owned(),
            Err(e) => format!("Could not link the account: {e}"),
        },
    ))
}

/// Whether the administrator making this request signed in with `user_id`.
fn is_own_account(
    state: &AppState,
    ext: &axum::http::Extensions,
    user_id: &str,
) -> anyhow::Result<bool> {
    let Some(me) = ext.get::<AuthPrincipal>() else {
        return Ok(false);
    };
    if let Some(id) = &me.account_user_id {
        return Ok(id == user_id);
    }
    // Sessions from before accounts were recorded
    Ok(me.auth_provider != "local"
        && state
            .db
            .list_people()?
            .iter()
            .flat_map(|p| &p.accounts)
            .any(|a| {
                a.user_id == user_id
                    && a.username.eq_ignore_ascii_case(&me.username)
                    && a.is_plex == (me.auth_provider == "plex")
            }))
}

#[derive(Deserialize)]
struct UnlinkUserForm {
    source_user_id: String,
    redirect_to: Option<String>,
}

async fn action_unlink_user(
    State(state): State<AppState>,
    Form(form): Form<UnlinkUserForm>,
) -> Result<Redirect, AppError> {
    let dest = sanitize_redirect(form.redirect_to.as_deref(), "/import");
    let restored = state.db.unlink_user_identity(&form.source_user_id)?;
    Ok(redirect_with_flash(
        &dest,
        &format!("Separated the accounts and restored {restored} playback sessions"),
    ))
}

#[derive(Deserialize)]
struct BatchLinksForm {
    changes_json: String,
    redirect_to: Option<String>,
}

async fn action_batch_links(
    State(state): State<AppState>,
    Form(form): Form<BatchLinksForm>,
) -> Result<Redirect, AppError> {
    let dest = sanitize_redirect(form.redirect_to.as_deref(), "/import");
    let parsed: BatchIdentityChanges = serde_json::from_str(&form.changes_json)
        .map_err(|e| anyhow::anyhow!("Invalid wire changes payload: {e}"))?;
    let (linked, unlinked, sessions) = state.db.apply_batch_identity_changes(&parsed)?;
    Ok(redirect_with_flash(
        &dest,
        &format!(
            "Applied {linked} wire connections and {unlinked} disconnects ({sessions} playback sessions updated)"
        ),
    ))
}

#[derive(Deserialize)]
struct PromoteUserForm {
    user_id: String,
    redirect_to: Option<String>,
}

async fn action_promote_user(
    State(state): State<AppState>,
    Form(form): Form<PromoteUserForm>,
) -> Result<Redirect, AppError> {
    let dest = sanitize_redirect(form.redirect_to.as_deref(), "/import");
    state.db.promote_user_to_current(&form.user_id)?;
    Ok(redirect_with_flash(
        &dest,
        "Promoted account to Current Server Users column",
    ))
}

#[derive(Deserialize)]
struct RedirectOnlyForm {
    redirect_to: Option<String>,
}

async fn action_auto_match_users(
    State(state): State<AppState>,
    Form(form): Form<RedirectOnlyForm>,
) -> Result<Redirect, AppError> {
    let dest = sanitize_redirect(form.redirect_to.as_deref(), "/users");
    let (users_matched, sessions_moved) = state.db.auto_match_imported_users()?;
    Ok(redirect_with_flash(
        &dest,
        &format!(
            "Auto-matched {users_matched} imported profiles ({sessions_moved} sessions unified)"
        ),
    ))
}

#[derive(Deserialize)]
struct CreateUserForm {
    username: String,
    friendly_name: Option<String>,
    redirect_to: Option<String>,
}

async fn action_create_user(
    State(state): State<AppState>,
    Form(form): Form<CreateUserForm>,
) -> Result<Redirect, AppError> {
    let dest = sanitize_redirect(form.redirect_to.as_deref(), "/users");
    let u = state
        .db
        .create_current_user(&form.username, form.friendly_name.as_deref(), false)?;
    Ok(redirect_with_flash(
        &dest,
        &format!("Created current user profile '{}'", u.display_name()),
    ))
}

async fn action_import_upload(
    State(state): State<AppState>,
    mut multipart: Multipart,
) -> Result<Redirect, AppError> {
    let mut files: Vec<(String, Vec<u8>)> = Vec::new();
    let mut override_server_id: Option<String> = None;
    let mut auto_match_users = false;

    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| anyhow::anyhow!("Multipart error: {e}"))?
    {
        let name = field.name().unwrap_or("").to_string();
        if name == "file" {
            let fname = field
                .file_name()
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| format!("upload_{}.bin", files.len() + 1));
            let data = field
                .bytes()
                .await
                .map_err(|e| anyhow::anyhow!("Failed reading upload stream: {e}"))?;
            if !data.is_empty() {
                files.push((fname, data.into()));
            }
        } else if name == "override_server_id" {
            if let Ok(txt) = field.text().await {
                let t = txt.trim();
                if !t.is_empty() {
                    override_server_id = Some(t.to_string());
                }
            }
        } else if name == "auto_match_users"
            && let Ok(txt) = field.text().await
            && (txt == "1" || txt == "true" || txt == "on")
        {
            auto_match_users = true;
        }
    }

    if files.is_empty() {
        return Ok(redirect_with_flash(
            "/import",
            "No backup files were uploaded",
        ));
    }

    let opts = ImportOptions {
        override_server_id,
        auto_match_users,
    };

    let db_clone = state.db.clone();
    let results = tokio::task::spawn_blocking(move || {
        let mut ok_reports = Vec::new();
        let mut errors = Vec::new();
        for (fname, bytes) in files {
            match import_bytes(&db_clone, &fname, &bytes, &opts) {
                Ok(rep) => ok_reports.push(rep),
                Err(e) => errors.push(format!("{fname}: {e}")),
            }
        }
        (ok_reports, errors)
    })
    .await
    .map_err(|e| anyhow::anyhow!("Import worker panicked: {e}"))?;

    let (reports, errors) = results;
    let msg = if reports.len() == 1 && errors.is_empty() {
        let r = &reports[0];
        format!(
            "Imported {} ({}) — +{} sessions ({} duplicates skipped), {} users ({} auto-matched) in {}ms",
            r.filename,
            r.detected_format,
            r.sessions_imported,
            r.sessions_skipped_duplicate,
            r.users_imported,
            r.users_auto_matched,
            r.duration_ms
        )
    } else {
        let total_sessions: usize = reports.iter().map(|r| r.sessions_imported).sum();
        let total_dups: usize = reports.iter().map(|r| r.sessions_skipped_duplicate).sum();
        let total_users: usize = reports.iter().map(|r| r.users_imported).sum();
        let total_matched: usize = reports.iter().map(|r| r.users_auto_matched).sum();
        let total_ms: u128 = reports.iter().map(|r| r.duration_ms).sum();
        let names: Vec<&str> = reports.iter().map(|r| r.filename.as_str()).collect();
        let mut summary = format!(
            "Imported {} file(s) [{}] — +{} sessions ({} duplicates skipped), {} users ({} auto-matched) in {}ms",
            reports.len(),
            names.join(", "),
            total_sessions,
            total_dups,
            total_users,
            total_matched,
            total_ms
        );
        if !errors.is_empty() {
            summary.push_str(&format!(" | Failed: {}", errors.join("; ")));
        }
        summary
    };
    Ok(redirect_with_flash("/import", &msg))
}

async fn api_import_json_raw(
    State(state): State<AppState>,
    Query(params): Query<HashMap<String, String>>,
    body: axum::body::Bytes,
) -> Result<Json<crate::models::ImportReport>, AppError> {
    let filename = params
        .get("filename")
        .cloned()
        .unwrap_or_else(|| "api_import.json".to_string());
    let opts = ImportOptions {
        override_server_id: params.get("server_id").cloned(),
        auto_match_users: params
            .get("auto_match")
            .map(|v| v != "false" && v != "0")
            .unwrap_or(true),
    };
    let report = import_bytes(&state.db, &filename, &body, &opts)?;
    Ok(Json(report))
}

async fn export_history_csv(
    State(state): State<AppState>,
    req_ext: axum::http::Extensions,
) -> Result<Response, AppError> {
    let (sessions, _) = state.db.query_history(&HistoryFilter {
        only_user_id: viewer_scope(&req_ext),
        limit: 5000,
        ..Default::default()
    })?;

    let mut csv = String::from(
        "id,started_at,ended_at,user_id,username,raw_username,media_type,series_name,item_name,duration_secs,paused_secs,percent_complete,play_method,video_codec,resolution,client_name,device_name,ip_address,source\n",
    );
    for s in sessions {
        let esc = |v: &str| format!("\"{}\"", v.replace('"', "\"\""));
        csv.push_str(&format!(
            "{},{},{},{},{},{},{},{},{},{},{},{:.1},{},{},{},{},{},{},{}\n",
            s.id,
            s.started_at.to_rfc3339(),
            s.ended_at.to_rfc3339(),
            esc(&s.user_id),
            esc(&s.username),
            esc(&s.raw_username),
            s.media_type.as_str(),
            esc(s.series_name.as_deref().unwrap_or("")),
            esc(&s.item_name),
            s.duration_secs,
            s.paused_secs,
            s.percent_complete,
            s.play_method.as_str(),
            esc(s.video_codec.as_deref().unwrap_or("")),
            esc(s.resolution.as_deref().unwrap_or("")),
            esc(&s.client_name),
            esc(&s.device_name),
            esc(s.ip_address.as_deref().unwrap_or("")),
            esc(&s.source),
        ));
    }

    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        "text/csv; charset=utf-8".parse().unwrap(),
    );
    headers.insert(
        header::CONTENT_DISPOSITION,
        "attachment; filename=\"octistat_history.csv\""
            .parse()
            .unwrap(),
    );
    Ok((headers, csv).into_response())
}

async fn export_history_json(
    State(state): State<AppState>,
    req_ext: axum::http::Extensions,
) -> Result<Response, AppError> {
    let scope = viewer_scope(&req_ext);
    let (sessions, _) = state.db.query_history(&HistoryFilter {
        only_user_id: scope.clone(),
        limit: 5000,
        ..Default::default()
    })?;
    let mut users = state.db.list_all_users()?;
    let mut links = state.db.list_user_identity_links()?;
    if let Some(uid) = &scope {
        users.retain(|u| u.user_id == *uid || u.merged_into.as_ref() == Some(uid));
        links.retain(|l| l.target_user_id == *uid);
    }
    let payload = serde_json::to_string_pretty(&serde_json::json!({
        "exported_by": "octistat",
        "version": env!("CARGO_PKG_VERSION"),
        "users": users,
        "user_identity_links": links,
        "playback_sessions": sessions,
    }))?;

    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        "application/json; charset=utf-8".parse().unwrap(),
    );
    headers.insert(
        header::CONTENT_DISPOSITION,
        "attachment; filename=\"octistat_backup.json\""
            .parse()
            .unwrap(),
    );
    Ok((headers, payload).into_response())
}

async fn export_sqlite_snapshot(State(state): State<AppState>) -> Result<Response, AppError> {
    let db_clone = state.db.clone();
    let bytes = tokio::task::spawn_blocking(move || db_clone.create_sqlite_snapshot())
        .await
        .map_err(|e| anyhow::anyhow!("Snapshot task panicked: {e}"))??;

    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        "application/vnd.sqlite3".parse().unwrap(),
    );
    headers.insert(
        header::CONTENT_DISPOSITION,
        "attachment; filename=\"octistat_snapshot.db\""
            .parse()
            .unwrap(),
    );
    Ok((headers, bytes).into_response())
}

#[derive(Deserialize)]
struct UpsertServerForm {
    id: Option<String>,
    name: String,
    url: String,
    api_key: String,
    kind: String,
    poll_interval_secs: Option<i64>,
    enabled: Option<String>,
}

async fn action_upsert_server(
    State(state): State<AppState>,
    Form(form): Form<UpsertServerForm>,
) -> Result<Redirect, AppError> {
    if let Err(e) = validate_outbound_http_url(&form.url) {
        return Ok(redirect_with_flash(
            "/import",
            &format!("Server URL rejected: {e}"),
        ));
    }
    let mut srv = MediaServer::new(
        form.name.trim().to_owned(),
        &form.url,
        form.api_key.trim().to_owned(),
        ServerKind::from_db(&form.kind),
    );
    if let Some(id) = form.id.filter(|s| !s.trim().is_empty()) {
        srv.id = id;
    } else if let Some(existing) = state.db.server_by_url(&srv.url)? {
        srv.id = existing.id;
    }
    srv.poll_interval_secs = form
        .poll_interval_secs
        .unwrap_or(MediaServer::DEFAULT_POLL_SECS)
        .clamp(2, 120);
    srv.enabled = form
        .enabled
        .as_deref()
        .is_some_and(|v| matches!(v, "1" | "true" | "on"));
    state.db.upsert_server(&srv)?;
    if !srv.enabled {
        state.engine.finalize_server_sessions(&srv.id).await;
        state.engine.notify_servers_changed();
        return Ok(redirect_with_flash(
            "/import",
            &format!("Saved '{}'. Live polling is paused.", srv.name),
        ));
    }
    // Reload the effective key in case the update kept the previous one.
    let srv = state
        .db
        .list_servers()?
        .into_iter()
        .find(|s| s.id == srv.id)
        .ok_or_else(|| anyhow::anyhow!("Saved server no longer exists"))?;
    let probe = state.engine.probe_server(&srv).await;
    if let Ok((product, version, _)) = &probe {
        state.db.update_server_product(&srv, product, version)?;
    }
    // A server can support /Sessions even when /System/Info is unavailable.
    let poll = state.engine.poll_server_sessions(&srv).await;
    state.engine.notify_servers_changed();
    let msg = match (poll, probe) {
        (Ok(n), Ok((product, version, _))) => format!(
            "Connected to '{}' ({product} {version}). Live polling is enabled with {n} active streams.",
            srv.name
        ),
        (Ok(n), Err(err)) => format!(
            "Saved '{}'. Live polling works with {n} active streams. Server detection failed ({err}).",
            srv.name
        ),
        (Err(err), _) => format!(
            "Saved '{}'. Live polling failed ({err:#}). Check the server URL and API key. Octistat will retry automatically{}.",
            srv.name,
            loopback_hint(&srv.url)
        ),
    };
    Ok(redirect_with_flash("/import", &msg))
}

#[derive(Deserialize)]
struct ServerIdForm {
    server_id: String,
}

async fn action_sync_server(
    State(state): State<AppState>,
    Form(form): Form<ServerIdForm>,
) -> Result<Redirect, AppError> {
    let servers = state.db.list_servers()?;
    let Some(srv) = servers.into_iter().find(|s| s.id == form.server_id) else {
        return Ok(redirect_with_flash("/import", "Server not found"));
    };
    match state.engine.sync_server_metadata(&srv).await {
        Ok((u, l)) => {
            if srv.enabled {
                let _ = state.engine.poll_server_sessions(&srv).await;
            }
            Ok(redirect_with_flash(
                "/import",
                &format!("Synced '{}' — {u} users, {l} libraries", srv.name),
            ))
        }
        Err(e) => Ok(redirect_with_flash(
            "/import",
            &format!("Sync failed for '{}': {e}", srv.name),
        )),
    }
}

async fn action_pull_playback_reporting(
    State(state): State<AppState>,
    Form(form): Form<ServerIdForm>,
) -> Result<Redirect, AppError> {
    let servers = state.db.list_servers()?;
    let Some(srv) = servers.into_iter().find(|s| s.id == form.server_id) else {
        return Ok(redirect_with_flash("/import", "Server not found"));
    };
    match state.engine.pull_playback_reporting_history(&srv).await {
        Ok(cnt) => Ok(redirect_with_flash(
            "/import",
            &format!(
                "Pulled +{cnt} historical sessions from Playback Reporting plugin on '{}'",
                srv.name
            ),
        )),
        Err(e) => Ok(redirect_with_flash(
            "/import",
            &format!("Playback Reporting pull failed: {e}"),
        )),
    }
}

async fn action_toggle_server(
    State(state): State<AppState>,
    Form(form): Form<ServerIdForm>,
) -> Result<Redirect, AppError> {
    let servers = state.db.list_servers()?;
    if let Some(mut srv) = servers.into_iter().find(|s| s.id == form.server_id) {
        srv.enabled = !srv.enabled;
        state.db.upsert_server(&srv)?;
        if !srv.enabled {
            state.engine.finalize_server_sessions(&srv.id).await;
        }
        state.engine.notify_servers_changed();
        let st = if srv.enabled { "Enabled" } else { "Paused" };
        return Ok(redirect_with_flash(
            "/import",
            &format!("{st} polling for '{}'", srv.name),
        ));
    }
    Ok(redirect_with_flash("/import", "Server not found"))
}

async fn action_delete_server(
    State(state): State<AppState>,
    Form(form): Form<ServerIdForm>,
) -> Result<Redirect, AppError> {
    state.db.delete_server(&form.server_id)?;
    state.engine.finalize_server_sessions(&form.server_id).await;
    state.engine.notify_servers_changed();
    Ok(redirect_with_flash("/import", "Removed server connection"))
}

#[derive(Deserialize)]
struct StreamActionForm {
    server_id: String,
    session_id: String,
    text: Option<String>,
}

async fn action_stop_stream(
    State(state): State<AppState>,
    Form(form): Form<StreamActionForm>,
) -> Result<Redirect, AppError> {
    let servers = state.db.list_servers()?;
    if let Some(srv) = servers.into_iter().find(|s| s.id == form.server_id) {
        match state
            .engine
            .stop_active_stream(&srv, &form.session_id)
            .await
        {
            Ok(()) => {
                if srv.enabled {
                    let _ = state.engine.poll_server_sessions(&srv).await;
                }
                return Ok(redirect_with_flash("/", "Sent stream stop command"));
            }
            Err(e) => {
                // Shows what is really playing, in case the stream ended or got a new ID.
                if srv.enabled {
                    let _ = state.engine.poll_server_sessions(&srv).await;
                }
                return Ok(redirect_with_flash("/", &format!("Stop failed: {e}")));
            }
        }
    }
    Ok(redirect_with_flash("/", "Server not found"))
}

async fn action_message_stream(
    State(state): State<AppState>,
    Form(form): Form<StreamActionForm>,
) -> Result<Redirect, AppError> {
    let servers = state.db.list_servers()?;
    if let Some(srv) = servers.into_iter().find(|s| s.id == form.server_id) {
        let msg = form.text.unwrap_or_default();
        match state
            .engine
            .send_stream_message(&srv, &form.session_id, "Octistat Admin", &msg)
            .await
        {
            Ok(delivery) => {
                return Ok(redirect_with_flash(
                    "/",
                    match delivery {
                        MessageDelivery::Sent => "Message sent to player",
                        MessageDelivery::NotConnected => {
                            "Message probably not shown: the player is not connected for messages right now"
                        }
                        MessageDelivery::Unsupported => {
                            "Message probably not shown: this player app does not support on-screen messages"
                        }
                    },
                ));
            }
            Err(e) => return Ok(redirect_with_flash("/", &format!("Message failed: {e}"))),
        }
    }
    Ok(redirect_with_flash("/", "Server not found"))
}

#[derive(Deserialize)]
struct AddWebhookForm {
    name: String,
    url: String,
    kind: String,
}

async fn action_add_webhook(
    State(state): State<AppState>,
    Form(form): Form<AddWebhookForm>,
) -> Result<Redirect, AppError> {
    if let Err(e) = validate_outbound_http_url(&form.url) {
        return Ok(redirect_with_flash(
            "/import",
            &format!("Webhook URL rejected: {e}"),
        ));
    }
    state.db.add_webhook(&WebhookConfig {
        id: 0,
        name: form.name.trim().to_string(),
        url: form.url.trim().to_string(),
        kind: form.kind,
        on_play_start: true,
        on_play_stop: true,
        on_transcode: true,
        enabled: true,
    })?;
    Ok(redirect_with_flash(
        "/import",
        "Added webhook notification target",
    ))
}

#[derive(Deserialize)]
struct IdForm {
    id: i64,
}

async fn action_test_webhook(
    State(state): State<AppState>,
    Form(form): Form<IdForm>,
) -> Result<Redirect, AppError> {
    let hooks = state.db.list_webhooks()?;
    if let Some(wh) = hooks.into_iter().find(|h| h.id == form.id) {
        match state
            .engine
            .send_webhook_payload(
                &wh,
                "Octistat Test Notification",
                "Webhook connectivity verified from Octistat Rust Telemetry Engine.",
            )
            .await
        {
            Ok(()) => return Ok(redirect_with_flash("/import", "Test webhook delivered")),
            Err(e) => {
                return Ok(redirect_with_flash(
                    "/import",
                    &format!("Webhook test failed: {e}"),
                ));
            }
        }
    }
    Ok(redirect_with_flash("/import", "Webhook not found"))
}

async fn action_delete_webhook(
    State(state): State<AppState>,
    Form(form): Form<IdForm>,
) -> Result<Redirect, AppError> {
    state.db.delete_webhook(form.id)?;
    Ok(redirect_with_flash("/import", "Deleted webhook"))
}

#[derive(Deserialize)]
struct CreateTokenForm {
    label: String,
}

async fn action_create_token(
    State(state): State<AppState>,
    Form(form): Form<CreateTokenForm>,
) -> Result<Redirect, AppError> {
    let raw_key = state.db.create_api_token(&form.label)?;
    Ok(redirect_with_flash(
        "/import",
        &format!("Generated API Key (copy now, shown once): {raw_key}"),
    ))
}

async fn action_delete_token(
    State(state): State<AppState>,
    Form(form): Form<IdForm>,
) -> Result<Redirect, AppError> {
    state.db.delete_api_token(form.id)?;
    Ok(redirect_with_flash("/import", "Revoked API key"))
}

async fn action_optimize_db(State(state): State<AppState>) -> Result<Redirect, AppError> {
    state.db.optimize_database()?;
    Ok(redirect_with_flash(
        "/import",
        "Checkpointed WAL journal, ran query planner ANALYZE, and compacted SQLite storage",
    ))
}

#[derive(Deserialize)]
struct TimeZoneForm {
    time_zone: String,
}

async fn action_set_time_zone(
    State(state): State<AppState>,
    Form(form): Form<TimeZoneForm>,
) -> Result<Redirect, AppError> {
    let Some(zone) = parse_time_zone(&form.time_zone) else {
        return Ok(redirect_with_flash(
            "/import",
            &format!(
                "Unknown time zone '{}'. Use a name from the list, such as America/Denver",
                form.time_zone.trim()
            ),
        ));
    };
    state.db.set_time_zone(zone)?;
    Ok(redirect_with_flash(
        "/import",
        &format!("Time zone set to {}", zone_label(zone)),
    ))
}

async fn action_repair_sessions(State(state): State<AppState>) -> Result<Redirect, AppError> {
    let repaired = state.db.repair_overlong_sessions()?;
    Ok(redirect_with_flash(
        "/import",
        &format!("Shortened {repaired} overlong imported sessions to their title's length"),
    ))
}

async fn action_seed_demo(State(state): State<AppState>) -> Result<Redirect, AppError> {
    let inserted = seed_demo_data(&state.db, Some(&state.engine))?;
    Ok(redirect_with_flash(
        "/",
        &format!(
            "Seeded {inserted} demo telemetry sessions (including Ferrofin users + legacy Plex/Tautulli & Jellystat profiles ready to match)"
        ),
    ))
}

async fn action_purge_demo(State(state): State<AppState>) -> Result<Redirect, AppError> {
    let deleted = state.db.purge_demo_data()?;
    state.engine.set_demo_active_streams(Vec::new());
    Ok(redirect_with_flash(
        "/",
        &format!("Purged {deleted} demo sessions — real and imported records untouched"),
    ))
}

async fn api_sse_events(
    State(state): State<AppState>,
) -> Sse<impl futures_util::Stream<Item = Result<Event, Infallible>>> {
    let rx = state.engine.subscribe_events();
    let stream = BroadcastStream::new(rx).filter_map(|msg| async move {
        match msg {
            Ok(ev) => Some(Ok(Event::default().data(ev))),
            Err(_) => None,
        }
    });
    // Let Axum drain long-lived EventSource clients on graceful shutdown.
    Sse::new(stream.take_until(async move { state.engine.shutdown_requested().await }))
        .keep_alive(KeepAlive::default())
}

fn sanitize_redirect(raw: Option<&str>, fallback: &str) -> String {
    if let Some(r) = raw
        && r.starts_with('/')
        && !r.starts_with("//")
    {
        return r.to_string();
    }
    fallback.to_string()
}

fn redirect_with_flash(base: &str, msg: &str) -> Redirect {
    let sep = if base.contains('?') { "&" } else { "?" };
    Redirect::to(&format!("{base}{sep}flash={}", url_enc(msg)))
}

pub struct AppError(anyhow::Error);

impl<E> From<E> for AppError
where
    E: Into<anyhow::Error>,
{
    fn from(err: E) -> Self {
        Self(err.into())
    }
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        tracing::error!("Request error: {:#}", self.0);
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Html(format!(
                "<h2>Internal Octistat Error</h2><pre>{}</pre><p><a href=\"/\">Return to Dashboard</a></p>",
                self.0
            )),
        )
            .into_response()
    }
}
