//! The HTTP surface: the REST API under `/api`, the WebSocket, and the dashboard files.
//!
//! Every handler names the permission it needs before it does anything; the `Auth`
//! extractor guarantees a valid session and, for unsafe methods, the CSRF token.

use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use axum::extract::{ws::Message, ConnectInfo, Multipart, Path, Query, State, WebSocketUpgrade};
use axum::http::{header, HeaderValue, Request, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use cadence_core::models::RepeatMode;
use cadence_core::{Permission, RadioStation, SoundClip, Track};
const SECTIONS: [&str; 9] = ["teamspeak", "proxy", "audio", "providers", "queue", "commands", "automation", "radio", "extras"];
use serde_json::{json, Value};
use tower_http::services::{ServeDir, ServeFile};

use crate::app::App;
use crate::auth::{clear_cookie, session_cookie, AUTH_ATTEMPTS, AUTH_WINDOW};
use crate::error::{ApiError, ApiResult};
use crate::logs;
use crate::secrets;
use crate::service::StartupType;
use crate::{tts, updates};

/// WebSocket connections served at the same time.
pub const MAX_SOCKETS: usize = 32;

/// Soundboard uploads: accepted formats and size.
const AUDIO_EXTENSIONS: [&str; 8] = ["wav", "mp3", "ogg", "oga", "flac", "m4a", "aac", "opus"];
const MAX_UPLOAD_BYTES: usize = 20 * 1024 * 1024;

pub fn router(app: Arc<App>) -> Router {
    let api = Router::new()
        .route("/health", get(health))
        .route("/auth/setup", get(setup_required).post(setup))
        .route("/auth/login", post(login))
        .route("/auth/logout", post(logout))
        .route("/auth/me", get(me))
        .route("/state", get(state))
        .route("/ws", get(socket))
        .route("/player", get(player))
        .route("/player/pause", post(player_pause))
        .route("/player/resume", post(player_resume))
        .route("/player/toggle", post(player_toggle))
        .route("/player/stop", post(player_stop))
        .route("/player/skip", post(player_skip))
        .route("/player/previous", post(player_previous))
        .route("/player/seek", post(player_seek))
        .route("/player/volume", post(player_volume))
        .route("/player/repeat", post(player_repeat))
        .route("/player/shuffle", post(player_shuffle))
        .route("/queue", get(queue).post(queue_add).delete(queue_clear))
        .route("/queue/move", post(queue_move))
        .route("/queue/shuffle", post(queue_shuffle))
        .route("/queue/{position}", axum::routing::delete(queue_remove))
        .route("/history", get(history).delete(history_clear))
        .route("/history/{id}", post(history_play))
        .route("/search", get(search))
        .route("/resolve", get(resolve))
        .route("/play", post(play))
        .route("/radio", get(radio_list).post(radio_add))
        .route("/radio/probe", get(radio_probe))
        .route("/radio/stop", post(radio_stop))
        .route("/radio/{id}", put(radio_update).delete(radio_delete))
        .route("/radio/{id}/play", post(radio_play))
        .route("/playlists", get(playlists).post(playlists_create))
        .route("/playlists/import", post(playlists_import))
        .route("/playlists/{id}", get(playlist).delete(playlist_delete))
        .route("/playlists/{id}/rename", post(playlist_rename))
        .route("/playlists/{id}/tracks", post(playlist_tracks))
        .route("/playlists/{id}/play", post(playlist_play))
        .route("/playlists/{id}/export", get(playlist_export))
        .route("/soundboard", get(soundboard_list).post(soundboard_upload))
        .route("/soundboard/{id}", put(soundboard_update).delete(soundboard_delete))
        .route("/soundboard/{id}/play", post(soundboard_play))
        .route("/soundboard/{id}/audio", get(soundboard_audio))
        .route("/tts", post(speak))
        .route("/tts/voices", get(voices))
        .route("/teamspeak", get(teamspeak))
        .route("/teamspeak/connect", post(teamspeak_connect))
        .route("/teamspeak/disconnect", post(teamspeak_disconnect))
        .route("/teamspeak/move", post(teamspeak_move))
        .route("/teamspeak/say", post(teamspeak_say))
        .route("/teamspeak/identity", get(teamspeak_identity))
        .route("/teamspeak/identity/import", post(teamspeak_identity_import))
        .route("/proxy", get(proxy).put(proxy_update))
        .route("/proxy/test", post(proxy_test))
        .route("/settings", get(settings).patch(settings_patch))
        .route("/settings/{section}", put(settings_section))
        .route("/settings/export", get(settings_export))
        .route("/settings/import", post(settings_import))
        .route("/commands", get(commands))
        .route("/roles", get(roles).post(roles_create))
        .route("/roles/{id}", put(roles_update).delete(roles_delete))
        .route("/permissions", get(permissions))
        .route("/users", get(users).post(users_create))
        .route("/users/{id}", put(users_update).delete(users_delete))
        .route("/account/password", post(account_password))
        .route("/service", get(service))
        .route("/service/stop", post(service_stop))
        .route("/service/restart", post(service_restart))
        .route("/service/install", post(service_install))
        .route("/service/uninstall", post(service_uninstall))
        .route("/service/startup", post(service_startup))
        .route("/system", get(system))
        .route("/cache", get(cache).delete(cache_clear))
        .route("/cache/enforce", post(cache_enforce))
        .route("/cache/{key}", delete(cache_remove))
        .route("/logs", get(logs_ring))
        .route("/logs/files", get(logs_files))
        .route("/logs/download", get(logs_download))
        .route("/logs/files/{name}", get(logs_file))
        .route("/activity", get(activity).delete(activity_clear))
        .route("/backups", get(backups).post(backups_create))
        .route("/backups/{name}", get(backup_download).delete(backup_delete))
        .route("/backups/{name}/restore", post(backup_restore))
        .route("/updates", get(updates_cached).post(updates_check))
        .fallback(not_found)
        .layer(axum::middleware::from_fn_with_state(
            app.clone(),
            origin_guard,
        ))
        .with_state(app.clone());

    let dashboard = match app.dashboard_dir.clone().filter(|dir| dir.join("index.html").is_file())
    {
        Some(dir) => Router::new().fallback_service(
            ServeDir::new(dir.clone()).not_found_service(ServeFile::new(dir.join("index.html"))),
        ),
        None => Router::new().fallback(missing_dashboard),
    };
    Router::new()
        .nest("/api", api)
        .fallback_service(dashboard)
        .layer(axum::middleware::from_fn(security_headers))
}

async fn security_headers(request: Request<axum::body::Body>, next: axum::middleware::Next) -> Response {
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    headers.insert("x-content-type-options", HeaderValue::from_static("nosniff"));
    headers.insert("x-frame-options", HeaderValue::from_static("DENY"));
    headers.insert("referrer-policy", HeaderValue::from_static("no-referrer"));
    headers.insert(
        "content-security-policy",
        HeaderValue::from_static(
            "default-src 'self'; img-src 'self' https: data:; media-src 'self' blob:; \
             style-src 'self' 'unsafe-inline'; script-src 'self' 'wasm-unsafe-eval'; \
             connect-src 'self' ws: wss:",
        ),
    );
    response
}

/// Cross-site requests are refused; an `Origin` must be this server or a trusted one.
async fn origin_guard(
    State(app): State<Arc<App>>,
    request: Request<axum::body::Body>,
    next: axum::middleware::Next,
) -> Response {
    let host = request
        .headers()
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_string();
    let trusted = |origin: &str| -> bool {
        app.bootstrap.server.trusted_origins.iter().any(|t| t == origin)
            || url::Url::parse(origin).is_ok_and(|url| {
                let host_name = host.split(':').next().unwrap_or_default();
                url.host_str() == Some(host_name)
            })
    };
    if request
        .headers()
        .get("sec-fetch-site")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|site| site == "cross-site")
    {
        return ApiError::forbidden("cross-site requests are not allowed").into_response();
    }
    if let Some(origin) = request
        .headers()
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok())
    {
        if !trusted(origin) {
            tracing::warn!(target: "cadence::security", "refused origin {origin}");
            return ApiError::forbidden("this origin is not allowed").into_response();
        }
    }
    next.run(request).await
}

async fn not_found() -> ApiError {
    ApiError::not_found("unknown API route")
}

async fn health(State(app): State<Arc<App>>) -> Json<Value> {
    let setup_required = app
        .storage
        .count_users()
        .await
        .map(|count| count == 0)
        .unwrap_or(true);
    Json(json!({
        "ok": true,
        "version": env!("CARGO_PKG_VERSION"),
        "uptime_seconds": (chrono::Utc::now() - app.started_at).num_seconds().max(0),
        "setup_required": setup_required,
    }))
}

// ---- auth ----

fn session_response(app: &App, session: cadence_core::Session, actor: cadence_core::Actor) -> Response {
    let cookie = session_cookie(&session.token, session.expires_at);
    let body = json!({
        "user": { "id": actor.name.clone(), "name": actor.name, "is_admin": actor.is_admin, "permissions": actor.permissions.names() },
        "csrf_token": csrf_token,
    });
    let mut response = (StatusCode::OK, Json(body)).into_response();
    if let Ok(value) = HeaderValue::from_str(&cookie) {
        response
            .headers_mut()
            .insert(header::SET_COOKIE, value);
    }
    let _ = app;
    response
}

async fn setup_required(State(app): State<Arc<App>>) -> ApiResult<Json<Value>> {
    let count = app.storage.count_users().await?;
    Ok(Json(json!({ "required": count == 0 })))
}

async fn setup(
    State(app): State<Arc<App>>,
    ConnectInfo(address): ConnectInfo<std::net::SocketAddr>,
    Json(body): Json<Value>,
) -> ApiResult<Response> {
    if !app.rate.allow(address.ip(), AUTH_ATTEMPTS, AUTH_WINDOW) {
        return Err(ApiError::too_many_requests("too many attempts, wait a minute"));
    }
    if app.storage.count_users().await? != 0 {
        return Err(ApiError::conflict("the administrator account already exists"));
    }
    let username = text(&body, "username", 3, 32)?;
    let password = text(&body, "password", 8, 128)?;
    app.storage
        .create_user(&username, &password, cadence_core::ROLE_ADMIN)
        .await?;
    tracing::info!(target: "cadence::security", "administrator account created for {username}");
    let session = app.storage.login(&username, &password, &address.to_string()).await?;
    let actor = app.storage.actor_for_session(&session).await?;
    Ok(session_response(&app, &session.token, &session.csrf_token, session.expires_at, actor))
}

async fn login(
    State(app): State<Arc<App>>,
    ConnectInfo(address): ConnectInfo<std::net::SocketAddr>,
    Json(body): Json<Value>,
) -> ApiResult<Response> {
    if !app.rate.allow(address.ip(), AUTH_ATTEMPTS, AUTH_WINDOW) {
        return Err(ApiError::too_many_requests("too many attempts, wait a minute"));
    }
    let username = text(&body, "username", 1, 64)?;
    let password = text(&body, "password", 1, 128)?;
    match app
        .storage
        .login(&username, &password, &address.to_string())
        .await
    {
        Ok(session) => {
            let actor = app.storage.actor_for_session(&session).await?;
            tracing::info!(target: "cadence::security", "{username} signed in from {}", address.ip());
            Ok(session_response(&app, &session.token, &session.csrf_token, session.expires_at, actor))
        }
        Err(error) => {
            tracing::warn!(target: "cadence::security", "sign-in failed for {username} from {}", address.ip());
            Err(error.into())
        }
    }
}

async fn logout(State(app): State<Arc<App>>, auth: Auth) -> ApiResult<Response> {
    app.storage.delete_session(&auth.token).await?;
    let mut response = (StatusCode::OK, Json(json!({ "ok": true }))).into_response();
    if let Ok(value) = HeaderValue::from_str(&clear_cookie()) {
        response
            .headers_mut()
            .insert(header::SET_COOKIE, value);
    }
    Ok(response)
}

async fn me(State(_app): State<Arc<App>>, auth: Auth) -> Json<Value> {
    Json(json!({
        "name": auth.actor.name,
        "is_admin": auth.actor.is_admin,
        "is_dashboard": auth.actor.is_dashboard,
        "permissions": auth.actor.permissions.names(),
        "csrf_token": auth.csrf_token,
        "expires_at": auth.expires_at,
    }))
}

use crate::auth::Auth;

fn text(body: &Value, field: &str, min: usize, max: usize) -> ApiResult<String> {
    let value = body
        .get(field)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| value.chars().count() >= min)
        .ok_or_else(|| ApiError::bad_request(format!("{field} must have at least {min} characters")))?;
    if value.chars().count() > max {
        return Err(ApiError::bad_request(format!("{field} is too long")));
    }
    Ok(value.to_string())
}

// ---- state ----

async fn state(State(app): State<Arc<App>>) -> Json<Value> {
    let latest = app.snapshots.borrow().clone();
    if latest.is_null() {
        return Json(app.snapshot().await);
    }
    Json((*latest).clone())
}

async fn socket(
    State(app): State<Arc<App>>,
    auth: Auth,
    upgrade: WebSocketUpgrade,
) -> Response {
    if let Err(error) = auth.actor.require(Permission::ViewQueue) {
        return ApiError::from(error).into_response();
    }
    if app.ws_connections.fetch_add(1, Ordering::SeqCst) >= MAX_SOCKETS {
        app.ws_connections.fetch_sub(1, Ordering::SeqCst);
        return ApiError::too_many_requests("too many open dashboard connections").into_response();
    }
    upgrade.on_upgrade(move |socket| stream(app, socket))
}

async fn stream(app: Arc<App>, mut socket: axum::extract::ws::WebSocket) {
    let mut snapshots = app.snapshots.subscribe();
    let _ = socket
        .send(Message::Text((**snapshots.borrow()).to_string().into()))
        .await;
    loop {
        tokio::select! {
            changed = snapshots.changed() => {
                if changed.is_err() { break; }
                let snapshot = snapshots.borrow_and_update().clone();
                if socket.send(Message::Text(snapshot.to_string().into())).await.is_err() { break; }
            }
            message = socket.recv() => match message {
                Some(Ok(Message::Text(text))) if text.as_str() == "ping" => {
                    if socket.send(Message::Text("\"pong\"".into())).await.is_err() { break; }
                }
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                _ => {}
            }
        }
    }
    app.ws_connections.fetch_sub(1, Ordering::SeqCst);
}

// ---- player, queue, history ----

async fn player(State(app): State<Arc<App>>, auth: Auth) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::ViewQueue)?;
    Ok(Json(json!({ "player": app.player.state().clone() })))
}

async fn player_pause(State(app): State<Arc<App>>, auth: Auth) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::ControlPlayback)?;
    app.player.pause().await;
    app.activity(&auth.actor, "player", "paused playback").await;
    Ok(Json(json!({ "ok": true })))
}

async fn player_resume(State(app): State<Arc<App>>, auth: Auth) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::ControlPlayback)?;
    app.player.resume().await;
    app.activity(&auth.actor, "player", "resumed playback").await;
    Ok(Json(json!({ "ok": true })))
}

async fn player_toggle(State(app): State<Arc<App>>, auth: Auth) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::ControlPlayback)?;
    use cadence_playback::PlayerCommand;
    let _ = app.player.send(PlayerCommand::TogglePause).await;
    Ok(Json(json!({ "ok": true })))
}

async fn player_stop(State(app): State<Arc<App>>, auth: Auth) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::ControlPlayback)?;
    app.player.stop().await;
    app.activity(&auth.actor, "player", "stopped playback").await;
    Ok(Json(json!({ "ok": true })))
}

async fn player_skip(State(app): State<Arc<App>>, auth: Auth) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::SkipTrack)?;
    app.player.skip().await;
    Ok(Json(json!({ "ok": true })))
}

async fn player_previous(State(app): State<Arc<App>>, auth: Auth) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::PreviousTrack)?;
    let _ = app.player.send(cadence_playback::PlayerCommand::Previous).await;
    Ok(Json(json!({ "ok": true })))
}

async fn player_seek(
    State(app): State<Arc<App>>,
    auth: Auth,
    Json(body): Json<Value>,
) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::ControlPlayback)?;
    let position = number(&body, "position_ms")?;
    app.player.seek(position).await?;
    Ok(Json(json!({ "ok": true })))
}

async fn player_volume(
    State(app): State<Arc<App>>,
    auth: Auth,
    Json(body): Json<Value>,
) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::ControlPlayback)?;
    let volume = number(&body, "volume")? as u64;
    if volume > 150 {
        return Err(ApiError::bad_request("volume is 0-150"));
    }
    let applied = app.player.set_volume(volume as u8).await?;
    let _ = app
        .apply_patch(json!({ "audio": { "volume": applied } }))
        .await;
    Ok(Json(json!({ "volume": applied })))
}

async fn player_repeat(
    State(app): State<Arc<App>>,
    auth: Auth,
    Json(body): Json<Value>,
) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::ControlQueueMode)?;
    let mode = match body.get("mode").and_then(Value::as_str) {
        Some("off") => RepeatMode::Off,
        Some("track") => RepeatMode::Track,
        Some("queue") => RepeatMode::Queue,
        _ => return Err(ApiError::bad_request("mode is off, track or queue")),
    };
    let _ = app.player.set_repeat(mode);
    Ok(Json(json!({ "ok": true })))
}

async fn player_shuffle(
    State(app): State<Arc<App>>,
    auth: Auth,
    Json(body): Json<Value>,
) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::ControlQueueMode)?;
    let enabled = body.get("enabled").and_then(Value::as_bool).ok_or_else(|| ApiError::bad_request("enabled is required"))?;
    let _ = app.player.set_shuffle(enabled);
    Ok(Json(json!({ "ok": true })))
}

fn number(body: &Value, field: &str) -> ApiResult<u64> {
    body.get(field)
        .and_then(Value::as_u64)
        .ok_or_else(|| ApiError::bad_request(format!("{field} must be a number")))
}

async fn queue(State(app): State<Arc<App>>, auth: Auth) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::ViewQueue)?;
    Ok(Json(json!({ "queue": app.player.state().queue.clone() })))
}

async fn queue_add(
    State(app): State<Arc<App>>,
    auth: Auth,
    Json(body): Json<Value>,
) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::RequestMusic)?;
    let track: Track = decode(body.get("track"), "track")?;
    let next = body.get("next").and_then(Value::as_bool).unwrap_or(false);
    let outcome = if next {
        auth.actor.require(Permission::PlayNext)?;
        app.player
            .queue_add_next(track, Some(auth.actor.name.clone()), Some(auth.actor.name.clone()))
            .await?
    } else {
        app.player
            .queue_add(track, Some(auth.actor.name.clone()), Some(auth.actor.name.clone()))
            .await?
    };
    Ok(Json(json!({ "outcome": format!("{outcome:?}") })))
}

async fn queue_remove(
    State(app): State<Arc<App>>,
    auth: Auth,
    Path(position): Path<i64>,
) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::ManageQueue)?;
    let entry = app.player.queue_remove(position).await?;
    Ok(Json(json!({ "removed": entry })))
}

async fn queue_move(
    State(app): State<Arc<App>>,
    auth: Auth,
    Json(body): Json<Value>,
) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::ManageQueue)?;
    let from = body.get("from").and_then(Value::as_i64).ok_or_else(|| ApiError::bad_request("from is required"))?;
    let to = body.get("to").and_then(Value::as_i64).ok_or_else(|| ApiError::bad_request("to is required"))?;
    app.player.queue_move(from, to).await?;
    Ok(Json(json!({ "ok": true })))
}

async fn queue_clear(State(app): State<Arc<App>>, auth: Auth) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::ManageQueue)?;
    app.player.queue_clear().await?;
    Ok(Json(json!({ "ok": true })))
}

async fn queue_shuffle(State(app): State<Arc<App>>, auth: Auth) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::ManageQueue)?;
    use cadence_playback::PlayerCommand;
    let _ = app.player.send(PlayerCommand::QueueShuffle).await;
    Ok(Json(json!({ "ok": true })))
}

async fn history(
    State(app): State<Arc<App>>,
    auth: Auth,
    Query(query): Query<HashMap<String, String>>,
) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::ViewQueue)?;
    let limit = query.get("limit").and_then(|v| v.parse::<usize>().ok()).unwrap_or(50).min(500);
    Ok(Json(json!({ "history": app.storage.history(limit).await? })))
}

async fn history_clear(State(app): State<Arc<App>>, auth: Auth) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::ManageQueue)?;
    app.storage.history_clear().await?;
    Ok(Json(json!({ "ok": true })))
}

async fn history_play(
    State(app): State<Arc<App>>,
    auth: Auth,
    Path(id): Path<i64>,
) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::RequestMusic)?;
    let entry = app
        .storage
        .history(500)
        .await?
        .into_iter()
        .find(|entry| entry.id == id)
        .ok_or_else(|| ApiError::not_found("no such history entry"))?;
    let outcome = app
        .player
        .queue_add(entry.track, Some(auth.actor.name.clone()), Some(auth.actor.name.clone()))
        .await?;
    Ok(Json(json!({ "outcome": format!("{outcome:?}") })))
}

fn decode<T: serde::de::DeserializeOwned>(value: Option<&Value>, field: &str) -> ApiResult<T> {
    serde_json::from_value(value.cloned().ok_or_else(|| ApiError::bad_request(format!("{field} is required")))?)
        .map_err(|e| ApiError::bad_request(format!("{field} is invalid: {e}")))
}

// ---- search, resolve, play ----

async fn search(
    State(app): State<Arc<App>>,
    auth: Auth,
    Query(query): Query<HashMap<String, String>>,
) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::RequestMusic)?;
    let q = query.get("q").cloned().unwrap_or_default();
    if q.trim().is_empty() {
        return Err(ApiError::bad_request("q is required"));
    }
    let limit = query.get("limit").and_then(|v| v.parse::<usize>().ok()).unwrap_or(20).min(50);
    let registry = app.registry.read().await;
    let tracks = registry.search(q.trim(), limit).await?;
    Ok(Json(json!({ "tracks": tracks })))
}

async fn resolve(
    State(app): State<Arc<App>>,
    auth: Auth,
    Query(query): Query<HashMap<String, String>>,
) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::RequestMusic)?;
    let url = query.get("url").cloned().unwrap_or_default();
    let url = url::Url::parse(&url).map_err(|_| ApiError::bad_request("url is invalid"))?;
    let registry = app.registry.read().await;
    let tracks = registry.resolve_url(&url).await?;
    Ok(Json(json!({ "tracks": tracks })))
}

async fn play(
    State(app): State<Arc<App>>,
    auth: Auth,
    Json(body): Json<Value>,
) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::RequestMusic)?;
    let next = body.get("next").and_then(Value::as_bool).unwrap_or(false);
    let tracks = if let Some(url) = body.get("url").and_then(Value::as_str) {
        let url = url::Url::parse(url).map_err(|_| ApiError::bad_request("url is invalid"))?;
        app.registry.read().await
            .resolve_url(&url)
            .await?
    } else {
        vec![decode(body.get("track"), "track")?]
    };
    let mut outcomes = Vec::new();
    for track in tracks {
        let outcome = if next {
            app.player
                .queue_add_next(track, Some(auth.actor.name.clone()), Some(auth.actor.name.clone()))
                .await?
        } else {
            app.player
                .queue_add(track, Some(auth.actor.name.clone()), Some(auth.actor.name.clone()))
                .await?
        };
        outcomes.push(format!("{outcome:?}"));
    }
    Ok(Json(json!({ "outcomes": outcomes })))
}

// ---- radio ----

async fn radio_list(State(app): State<Arc<App>>, auth: Auth) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::ControlRadio)?;
    Ok(Json(json!({ "stations": app.storage.radio_stations().await? })))
}

async fn radio_add(
    State(app): State<Arc<App>>,
    auth: Auth,
    Json(body): Json<Value>,
) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::ManageRadio)?;
    let name = text(&body, "name", 1, 60)?;
    let url = text(&body, "url", 1, 500)?;
    let station = RadioStation {
        id: uuid::Uuid::new_v4().to_string(),
        name,
        url,
        genre: body.get("genre").and_then(Value::as_str).unwrap_or_default().to_string(),
        notes: body.get("notes").and_then(Value::as_str).unwrap_or_default().to_string(),
        added_at: Some(chrono::Utc::now()),
    };
    app.storage.radio_save(&station).await?;
    app.activity(&auth.actor, "radio", format!("added station {}", station.name)).await;
    Ok(Json(json!({ "station": station })))
}

async fn radio_update(
    State(app): State<Arc<App>>,
    auth: Auth,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::ManageRadio)?;
    let mut station = app.storage.radio_station(&id).await?;
    if let Some(name) = body.get("name").and_then(Value::as_str) {
        station.name = name.trim().to_string();
    }
    if let Some(url) = body.get("url").and_then(Value::as_str) {
        station.url = url.trim().to_string();
    }
    if let Some(genre) = body.get("genre").and_then(Value::as_str) {
        station.genre = genre.trim().to_string();
    }
    if let Some(notes) = body.get("notes").and_then(Value::as_str) {
        station.notes = notes.trim().to_string();
    }
    app.storage.radio_save(&station).await?;
    Ok(Json(json!({ "station": station })))
}

async fn radio_delete(State(app): State<Arc<App>>, auth: Auth, Path(id): Path<String>) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::ManageRadio)?;
    app.storage.radio_delete(&id).await?;
    Ok(Json(json!({ "ok": true })))
}

async fn radio_play(State(app): State<Arc<App>>, auth: Auth, Path(id): Path<String>) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::ControlRadio)?;
    app.player.radio_start(id).await?;
    Ok(Json(json!({ "ok": true })))
}

async fn radio_stop(State(app): State<Arc<App>>, auth: Auth) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::ControlRadio)?;
    app.player.radio_stop().await;
    Ok(Json(json!({ "ok": true })))
}

async fn radio_probe(
    State(app): State<Arc<App>>,
    auth: Auth,
    Query(query): Query<HashMap<String, String>>,
) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::ManageRadio)?;
    let url = query.get("url").cloned().unwrap_or_default();
    let url = url::Url::parse(&url).map_err(|_| ApiError::bad_request("url is invalid"))?;
    let track = app
        .registry.read().await
        .radio(&url)
        .await?;
    Ok(Json(json!({ "track": track })))
}

// ---- playlists ----

async fn playlists(State(app): State<Arc<App>>, auth: Auth) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::ManagePlaylists)?;
    let list = if auth.actor.is_admin {
        app.storage.playlists(None).await?
    } else {
        app.storage.playlists(Some(&auth.actor.name)).await?
    };
    Ok(Json(json!({ "playlists": list })))
}

async fn playlists_create(
    State(app): State<Arc<App>>,
    auth: Auth,
    Json(body): Json<Value>,
) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::ManagePlaylists)?;
    let name = text(&body, "name", 1, 100)?;
    let tracks: Vec<Track> = body
        .get("tracks")
        .cloned()
        .map(|v| serde_json::from_value(v).map_err(|e| ApiError::bad_request(format!("tracks: {e}"))))
        .transpose()?
        .unwrap_or_default();
    let owner = (!auth.actor.is_admin).then(|| auth.actor.name.clone());
    let id = app.storage.playlist_create(&name, owner.as_deref(), &tracks).await?;
    let playlist = app.storage.playlist(id).await?;
    Ok(Json(json!({ "playlist": playlist })))
}

async fn playlists_import(
    State(app): State<Arc<App>>,
    auth: Auth,
    Json(body): Json<Value>,
) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::ManagePlaylists)?;
    let name = text(&body, "name", 1, 100)?;
    let tracks: Vec<Track> = decode(body.get("tracks"), "tracks")?;
    let owner = (!auth.actor.is_admin).then(|| auth.actor.name.clone());
    let id = app.storage.playlist_create(&name, owner.as_deref(), &tracks).await?;
    Ok(Json(json!({ "id": id })))
}

async fn playlist(State(app): State<Arc<App>>, auth: Auth, Path(id): Path<i64>) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::LoadPlaylists)?;
    let playlist = app.storage.playlist(id).await?;
    if !auth.actor.is_admin && !app.storage.playlist_owned_by(id, &auth.actor.name).await? {
        return Err(ApiError::forbidden("not your playlist"));
    }
    Ok(Json(json!({ "playlist": playlist })))
}

async fn playlist_delete(State(app): State<Arc<App>>, auth: Auth, Path(id): Path<i64>) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::ManagePlaylists)?;
    if !auth.actor.is_admin && !app.storage.playlist_owned_by(id, &auth.actor.name).await? {
        return Err(ApiError::forbidden("not your playlist"));
    }
    app.storage.playlist_delete(id).await?;
    Ok(Json(json!({ "ok": true })))
}

async fn playlist_rename(
    State(app): State<Arc<App>>,
    auth: Auth,
    Path(id): Path<i64>,
    Json(body): Json<Value>,
) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::ManagePlaylists)?;
    if !auth.actor.is_admin && !app.storage.playlist_owned_by(id, &auth.actor.name).await? {
        return Err(ApiError::forbidden("not your playlist"));
    }
    app.storage.playlist_rename(id, &text(&body, "name", 1, 100)?).await?;
    Ok(Json(json!({ "ok": true })))
}

async fn playlist_tracks(
    State(app): State<Arc<App>>,
    auth: Auth,
    Path(id): Path<i64>,
    Json(body): Json<Value>,
) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::ManagePlaylists)?;
    if !auth.actor.is_admin && !app.storage.playlist_owned_by(id, &auth.actor.name).await? {
        return Err(ApiError::forbidden("not your playlist"));
    }
    let tracks: Vec<Track> = decode(body.get("tracks"), "tracks")?;
    let added = app.storage.playlist_add_tracks(id, &tracks).await?;
    Ok(Json(json!({ "added": added })))
}

async fn playlist_play(
    State(app): State<Arc<App>>,
    auth: Auth,
    Path(id): Path<i64>,
    Json(body): Json<Value>,
) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::LoadPlaylists)?;
    let playlist = app.storage.playlist(id).await?;
    if !auth.actor.is_admin && !app.storage.playlist_owned_by(id, &auth.actor.name).await? {
        return Err(ApiError::forbidden("not your playlist"));
    }
    let next = body.get("next").and_then(Value::as_bool).unwrap_or(false);
    let mut tracks = playlist.tracks;
    if body.get("shuffle").and_then(Value::as_bool).unwrap_or(false) {
        shuffle(&mut tracks);
    }
    for track in tracks {
        let _ = app
            .player
            .queue_add(track, Some(auth.actor.name.clone()), Some(auth.actor.name.clone()))
            .await?;
        let _ = next;
    }
    Ok(Json(json!({ "queued": playlist.tracks.len() })))
}

fn shuffle(tracks: &mut [Track]) {
    use rand::seq::SliceRandom;
    tracks.shuffle(&mut rand::thread_rng());
}

async fn playlist_export(State(app): State<Arc<App>>, auth: Auth, Path(id): Path<i64>) -> ApiResult<Response> {
    auth.actor.require(Permission::LoadPlaylists)?;
    let playlist = app.storage.playlist(id).await?;
    let body = serde_json::to_vec_pretty(&playlist).map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "internal", e.to_string()))?;
    Ok(attachment(&format!("{}.json", playlist.name), body))
}

fn attachment(name: &str, body: Vec<u8>) -> Response {
    let mut response = body.into_response();
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/octet-stream"));
    if let Ok(value) = HeaderValue::from_str(&format!("attachment; filename=\"{name}\"")) {
        headers.insert(header::CONTENT_DISPOSITION, value);
    }
    response
}

// ---- soundboard and spoken messages ----

async fn soundboard_list(State(app): State<Arc<App>>, auth: Auth) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::ViewQueue)?;
    Ok(Json(json!({
        "enabled": app.settings().await.extras.soundboard_enabled,
        "clips": app.storage.sound_clips().await?,
    })))
}

async fn soundboard_upload(
    State(app): State<Arc<App>>,
    auth: Auth,
    mut multipart: Multipart,
) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::ManageSoundboard)?;
    if !app.settings().await.extras.soundboard_enabled {
        return Err(ApiError::new(StatusCode::SERVICE_UNAVAILABLE, "unavailable", "the soundboard is disabled"));
    }
    let mut name: Option<String> = None;
    let mut category = String::new();
    let mut volume = 100u8;
    let mut file: Option<(String, axum::body::Bytes)> = None;
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| ApiError::bad_request(e.to_string()))?
    {
        match field.name().unwrap_or_default() {
            "name" => name = Some(field.text().await.map_err(|e| ApiError::bad_request(e.to_string()))?),
            "category" => category = field.text().await.map_err(|e| ApiError::bad_request(e.to_string()))?,
            "volume" => {
                volume = field
                    .text()
                    .await
                    .map_err(|e| ApiError::bad_request(e.to_string()))?
                    .trim()
                    .parse()
                    .unwrap_or(100)
            }
            "file" => {
                let file_name = field.file_name().unwrap_or_default().to_string();
                let bytes = field.bytes().await.map_err(|e| ApiError::bad_request(e.to_string()))?;
                file = Some((file_name, bytes));
            }
            _ => {}
        }
    }
    let (file_name, bytes) = file.ok_or_else(|| ApiError::bad_request("file is required"))?;
    let name = name.map(|n| n.trim().to_string()).filter(|n| !n.is_empty() && n.chars().count() <= 60)
        .ok_or_else(|| ApiError::bad_request("name must have 1-60 characters"))?;
    if bytes.is_empty() || bytes.len() > MAX_UPLOAD_BYTES {
        return Err(ApiError::bad_request("the file is empty or larger than 20 MiB"));
    }
    let extension = std::path::Path::new(&file_name)
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .filter(|ext| AUDIO_EXTENSIONS.contains(&ext.as_str()))
        .ok_or_else(|| ApiError::bad_request("wav, mp3, ogg, flac, m4a, aac or opus only"))?;
    let stored = format!("{}.{}", uuid::Uuid::new_v4(), extension);
    std::fs::create_dir_all(app.paths.soundboard_dir()).map_err(cadence_core::Error::Io)?;
    std::fs::write(app.paths.soundboard_dir().join(&stored), &bytes).map_err(cadence_core::Error::Io)?;
    let clip = SoundClip {
        id: uuid::Uuid::new_v4().to_string(),
        name,
        category: category.trim().chars().take(40).collect(),
        volume: volume.min(150),
        file_name: stored,
        duration_ms: 0,
    };
    app.storage.sound_clip_save(&clip).await?;
    app.activity(&auth.actor, "soundboard", format!("uploaded clip {}", clip.name)).await;
    Ok(Json(json!({ "clip": clip })))
}

async fn soundboard_update(
    State(app): State<Arc<App>>,
    auth: Auth,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::ManageSoundboard)?;
    let mut clip = app.storage.sound_clip(&id).await?;
    if let Some(name) = body.get("name").and_then(Value::as_str) {
        let name = name.trim().to_string();
        if name.is_empty() || name.chars().count() > 60 {
            return Err(ApiError::bad_request("name must have 1-60 characters"));
        }
        clip.name = name;
    }
    if let Some(category) = body.get("category").and_then(Value::as_str) {
        clip.category = category.trim().chars().take(40).collect();
    }
    if let Some(volume) = body.get("volume").and_then(Value::as_u64) {
        clip.volume = volume.min(150) as u8;
    }
    app.storage.sound_clip_save(&clip).await?;
    Ok(Json(json!({ "clip": clip })))
}

async fn soundboard_delete(State(app): State<Arc<App>>, auth: Auth, Path(id): Path<String>) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::ManageSoundboard)?;
    let clip = app.storage.sound_clip_delete(&id).await?;
    let _ = std::fs::remove_file(app.paths.soundboard_dir().join(&clip.file_name));
    Ok(Json(json!({ "ok": true })))
}

async fn soundboard_play(State(app): State<Arc<App>>, auth: Auth, Path(id): Path<String>) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::UseSoundboard)?;
    let clip = app.storage.sound_clip(&id).await?;
    app.player
        .play_clip(app.paths.soundboard_dir().join(&clip.file_name), &clip.name, clip.volume, true)
        .await?;
    Ok(Json(json!({ "ok": true })))
}

async fn soundboard_audio(State(app): State<Arc<App>>, auth: Auth, Path(id): Path<String>) -> ApiResult<Response> {
    auth.actor.require(Permission::ViewQueue)?;
    let clip = app.storage.sound_clip(&id).await?;
    let bytes = std::fs::read(app.paths.soundboard_dir().join(&clip.file_name)).map_err(cadence_core::Error::Io)?;
    let mut response = bytes.into_response();
    let mime = match std::path::Path::new(&clip.file_name)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
    {
        "mp3" => "audio/mpeg",
        "ogg" | "oga" => "audio/ogg",
        "flac" => "audio/flac",
        "m4a" => "audio/mp4",
        _ => "audio/wav",
    };
    if let Ok(value) = HeaderValue::from_str(mime) {
        response.headers_mut().insert(header::CONTENT_TYPE, value);
    }
    Ok(response)
}

async fn speak(
    State(app): State<Arc<App>>,
    auth: Auth,
    Json(body): Json<Value>,
) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::UseTts)?;
    if !app.settings().await.extras.tts_enabled {
        return Err(ApiError::new(StatusCode::SERVICE_UNAVAILABLE, "unavailable", "spoken messages are disabled"));
    }
    let text = text(&body, "text", 1, 500)?;
    let voice = body.get("voice").and_then(Value::as_str).unwrap_or_default();
    let volume = body.get("volume").and_then(Value::as_u64).unwrap_or(100).min(150) as u8;
    let bytes = tokio::task::spawn_blocking(move || tts::synthesize(&text, voice)).await.map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "internal", e.to_string()))??;
    let dir = app.paths.soundboard_dir().join("tts");
    std::fs::create_dir_all(&dir).map_err(cadence_core::Error::Io)?;
    prune_spoken(&dir);
    let path = dir.join(format!("message-{}.wav", uuid::Uuid::new_v4()));
    std::fs::write(&path, &bytes).map_err(cadence_core::Error::Io)?;
    app.player
        .play_clip(&path, "Spoken message", volume, false)
        .await?;
    app.activity(&auth.actor, "tts", format!("spoke: {}", text.chars().take(60).collect::<String>())).await;
    Ok(Json(json!({ "ok": true })))
}

/// Spoken message files are removed an hour after they were written.
fn prune_spoken(dir: &std::path::Path) {
    let Ok(read) = std::fs::read_dir(dir) else { return };
    let hour = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
    for entry in read.flatten() {
        let old = entry.metadata().ok().and_then(|m| m.modified().ok()).is_some_and(|t| t < hour);
        if old {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

async fn voices(State(_app): State<Arc<App>>, auth: Auth) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::UseTts)?;
    Ok(Json(json!({ "voices": tts::voices()? })))
}

// ---- TeamSpeak ----

async fn teamspeak(State(app): State<Arc<App>>, auth: Auth) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::ViewQueue)?;
    Ok(Json(json!({ "teamspeak": app.engine.status().clone() })))
}

async fn teamspeak_connect(State(app): State<Arc<App>>, auth: Auth) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::ControlBot)?;
    let _ = app.engine.send(cadence_ts3::EngineCommand::Connect).await;
    Ok(Json(json!({ "ok": true })))
}

async fn teamspeak_disconnect(State(app): State<Arc<App>>, auth: Auth) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::ControlBot)?;
    let _ = app.engine.send(cadence_ts3::EngineCommand::Disconnect).await;
    Ok(Json(json!({ "ok": true })))
}

async fn teamspeak_move(
    State(app): State<Arc<App>>,
    auth: Auth,
    Json(body): Json<Value>,
) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::ControlBot)?;
    let channel = text(&body, "channel", 1, 200)?;
    let _ = app
        .engine
        .send(cadence_ts3::EngineCommand::MoveToChannel { channel })
        .await;
    app.activity(&auth.actor, "teamspeak", "moved the bot").await;
    Ok(Json(json!({ "ok": true })))
}

async fn teamspeak_say(
    State(app): State<Arc<App>>,
    auth: Auth,
    Json(body): Json<Value>,
) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::SendMessages)?;
    let text = text(&body, "text", 1, 500)?;
    let target = match body.get("target").and_then(Value::as_str) {
        Some("server") => cadence_ts3::engine::MessageKind::Server,
        _ => cadence_ts3::engine::MessageKind::Channel,
    };
    app.engine
        .send(cadence_ts3::EngineCommand::SendMessage { target, text })
        .await
        .map_err(|_| cadence_core::Error::TeamSpeak)?;
    Ok(Json(json!({ "ok": true })))
}

async fn teamspeak_identity(State(app): State<Arc<App>>, auth: Auth) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::ManageSettings)?;
    let (unique_id, exported) = app.identity();
    Ok(Json(json!({ "unique_id": unique_id, "exported": exported })))
}

async fn teamspeak_identity_import(
    State(app): State<Arc<App>>,
    auth: Auth,
    Json(body): Json<Value>,
) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::ManageSettings)?;
    let exported = text(&body, "exported", 1, 4096)?;
    let unique_id = app.import_identity(&exported)?;
    Ok(Json(json!({ "unique_id": unique_id })))
}

// ---- proxy ----

async fn proxy(State(app): State<Arc<App>>, auth: Auth) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::ViewQueue)?;
    let settings = app.settings().await;
    Ok(Json(json!({
        "settings": { "enabled": settings.proxy.enabled, "endpoint": settings.proxy.endpoint, "protocol": settings.proxy.protocol.as_str(), "username": settings.proxy.username, "password": if settings.proxy.password.is_empty() { "" } else { secrets::MASK } },
        "status": app.http.monitor().get(),
        "route": app.http.route_description(),
    })))
}

async fn proxy_update(
    State(app): State<Arc<App>>,
    auth: Auth,
    Json(body): Json<Value>,
) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::ManageProxy)?;
    let settings = app.apply_patch(json!({ "proxy": body })).await?;
    app.activity(&auth.actor, "proxy", "changed the proxy settings").await;
    Ok(Json(json!({ "settings": secrets::masked(&settings)?["proxy"], "status": app.http.monitor().get() })))
}

async fn proxy_test(State(app): State<Arc<App>>, auth: Auth) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::ManageProxy)?;
    Ok(Json(json!({ "status": app.http.test_proxy().await })))
}

// ---- settings ----

async fn settings(State(app): State<Arc<App>>, auth: Auth) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::ManageSettings)?;
    Ok(Json(json!({ "settings": secrets::masked(&app.settings().await)?, "sections": SECTIONS })))
}

async fn settings_patch(
    State(app): State<Arc<App>>,
    auth: Auth,
    Json(body): Json<Value>,
) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::ManageSettings)?;
    let settings = app.apply_patch(body).await?;
    app.activity(&auth.actor, "settings", "changed settings").await;
    Ok(Json(json!({ "settings": secrets::masked(&settings)? })))
}

async fn settings_section(
    State(app): State<Arc<App>>,
    auth: Auth,
    Path(section): Path<String>,
    Json(body): Json<Value>,
) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::ManageSettings)?;
    if !SECTIONS.contains(&section.as_str()) {
        return Err(ApiError::not_found("unknown settings section"));
    }
    let settings = app.apply_patch(json!({ &section: body })).await?;
    Ok(Json(json!({ "settings": secrets::masked(&settings)? })))
}

// ---- account ----

async fn account_password(
    State(app): State<Arc<App>>,
    auth: Auth,
    Json(body): Json<Value>,
) -> ApiResult<Json<Value>> {
    let current = text(&body, "current", 1, 128)?;
    let new = text(&body, "new", 8, 128)?;
    let user = app.storage.find_user_by_name(&auth.actor.name).await?.ok_or(cadence_core::Error::Unauthenticated)?;
    let check = app.storage.login(&user.username, &current, "password change").await;
    if check.is_err() {
        tracing::warn!(target: "cadence::security", "wrong current password for {}", user.username);
        return Err(ApiError::forbidden("the current password is wrong"));
    }
    app.storage.update_user(user.id, None, None, Some(&new)).await?;
    Ok(Json(json!({ "ok": true })))
}

async fn settings_export(State(app): State<Arc<App>>, auth: Auth) -> ApiResult<Response> {
    auth.actor.require(Permission::ManageSettings)?;
    let body = serde_json::to_vec_pretty(&secrets::masked(&app.settings().await)?).map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "internal", e.to_string()))?;
    Ok(attachment("cadence-settings.json", body))
}

async fn settings_import(
    State(app): State<Arc<App>>,
    auth: Auth,
    Json(body): Json<Value>,
) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::ManageSettings)?;
    let imported: cadence_core::Settings = decode(Some(&body), "settings")?;
    let settings = app.apply_settings(imported).await?;
    Ok(Json(json!({ "settings": secrets::masked(&settings)? })))
}

// ---- commands ----

const COMMANDS: [(&str, &str, &str); 24] = [
    ("play <query or link>", "request_music", "add a track"),
    ("skip", "skip_track", "skip the current track"),
    ("previous", "previous_track", "play the previous track again"),
    ("pause", "control_playback", "pause playback"),
    ("resume", "control_playback", "resume playback"),
    ("stop", "control_playback", "stop playback"),
    ("volume <0-150>", "control_playback", "set the volume"),
    ("queue", "view_queue", "show the queue"),
    ("queue remove <n>", "manage_queue", "remove a queue entry"),
    ("queue move <from> <to>", "manage_queue", "move a queue entry"),
    ("queue clear", "manage_queue", "clear the queue"),
    ("queue shuffle", "manage_queue", "shuffle the queue"),
    ("next <query or link>", "play_next", "play a track next"),
    ("search <query>", "request_music", "search and pick a result"),
    ("history", "view_queue", "show recently played tracks"),
    ("playlist <list|play|create|add|delete>", "manage_playlists", "work with playlists"),
    ("radio <list|play|add|remove>", "control_radio", "work with radio stations"),
    ("clip [list|<name>]", "use_soundboard", "play a soundboard clip over the music"),
    ("say <text>", "use_tts", "speak a message over the music"),
    ("stats", "view_queue", "bot statistics"),
    ("help [command]", "view_queue", "list the commands"),
    ("voteskip", "vote_skip", "vote to skip the track"),
    ("repeat <off|track|queue>", "control_queue_mode", "set the repeat mode"),
    ("shuffle", "control_queue_mode", "toggle shuffle"),
];

async fn commands(State(app): State<Arc<App>>, auth: Auth) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::ViewQueue)?;
    let settings = app.settings().await;
    let commands: Vec<Value> = COMMANDS
        .iter()
        .map(|(usage, permission, description)| json!({ "usage": format!("{}{}", settings.commands.prefix, usage), "permission": permission, "description": description }))
        .collect();
    Ok(Json(json!({
        "prefix": settings.commands.prefix,
        "reply_in_channel": settings.commands.reply_in_channel,
        "ignore_bots": settings.commands.ignore_bots,
        "show_requester": settings.commands.show_requester,
        "commands": commands,
    })))
}

// ---- roles and users ----

async fn roles(State(app): State<Arc<App>>, auth: Auth) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::ManageRoles)?;
    Ok(Json(json!({ "roles": app.storage.list_roles().await? })))
}

async fn roles_create(
    State(app): State<Arc<App>>,
    auth: Auth,
    Json(body): Json<Value>,
) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::ManageRoles)?;
    let permissions = cadence_core::PermissionSet::from_names(&names(&body)?);
    let role = cadence_core::Role {
        id: uuid::Uuid::new_v4().simple().to_string(),
        name: text(&body, "name", 1, 40)?,
        description: body.get("description").and_then(Value::as_str).unwrap_or_default().chars().take(200).collect(),
        permissions,
        ts_server_groups: body.get("ts_server_groups").and_then(Value::as_array).map(|groups| groups.iter().filter_map(Value::as_str).map(|v| v.parse().ok()).collect()).unwrap_or_default(),
        ts_unique_ids: body.get("ts_unique_ids").and_then(Value::as_array).map(|ids| ids.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default(),
        built_in: false,
        default_for_unknown: false,
    };
    app.storage.save_role(&role).await?;
    Ok(Json(json!({ "role": role })))
}

async fn roles_update(
    State(app): State<Arc<App>>,
    auth: Auth,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::ManageRoles)?;
    let mut role = app.storage.get_role(&id).await?;
    if role.built_in && body.get("permissions").is_none() {
        return Err(ApiError::forbidden("built-in roles keep their permissions"));
    }
    if let Some(name) = body.get("name").and_then(Value::as_str) {
        role.name = name.trim().chars().take(40).collect();
    }
    if let Some(description) = body.get("description").and_then(Value::as_str) {
        role.description = description.chars().take(200).collect();
    }
    if let Some(groups) = body.get("ts_server_groups").and_then(Value::as_array) {
        role.ts_server_groups = groups.iter().filter_map(Value::as_str).map(|v| v.parse().ok()).collect();
    }
    if let Some(ids) = body.get("ts_unique_ids").and_then(Value::as_array) {
        role.ts_unique_ids = ids.iter().filter_map(Value::as_str).map(str::to_string).collect();
    }
    if body.get("permissions").is_some() {
        role.permissions = cadence_core::PermissionSet::from_names(&names(&body)?);
    }
    app.storage.save_role(&role).await?;
    Ok(Json(json!({ "role": role })))
}

async fn roles_delete(State(app): State<Arc<App>>, auth: Auth, Path(id): Path<String>) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::ManageRoles)?;
    app.storage.delete_role(&id).await?;
    Ok(Json(json!({ "ok": true })))
}

fn names(body: &Value) -> ApiResult<Vec<String>> {
    body.get("permissions")
        .and_then(Value::as_array)
        .ok_or_else(|| ApiError::bad_request("permissions is required"))?
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect::<Vec<_>>();
    Ok(names)
}

async fn permissions(State(_app): State<Arc<App>>, auth: Auth) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::ManageRoles)?;
    let all: Vec<Value> = cadence_core::PermissionSet::all()
        .names()
        .into_iter()
        .map(|name| {
            let permission = cadence_core::Permission::parse(name).expect("a known permission");
            json!({ "name": name, "description": permission.description() })
        })
        .collect();
    Ok(Json(json!({ "permissions": all })))
}

async fn users(State(app): State<Arc<App>>, auth: Auth) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::ManageUsers)?;
    let users = app
        .storage
        .list_users()
        .await?
        .iter()
        .map(user_view)
        .collect::<Vec<_>>();
    Ok(Json(json!({ "users": users })))
}

async fn users_create(
    State(app): State<Arc<App>>,
    auth: Auth,
    Json(body): Json<Value>,
) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::ManageUsers)?;
    let username = text(&body, "username", 3, 32)?;
    let password = text(&body, "password", 8, 128)?;
    let role = text(&body, "role", 1, 64)?;
    let id = app.storage.create_user(&username, &password, &role).await?;
    let user = app.storage.get_user(id).await?;
    app.activity(&auth.actor, "users", format!("created user {}", user.username)).await;
    Ok(Json(json!({ "user": user_view(&user) })))
}

fn user_view(user: &cadence_core::UserAccount) -> Value {
    json!({
        "id": user.id,
        "username": user.username,
        "role_id": user.role_id,
        "enabled": user.enabled,
        "created_at": user.created_at,
        "last_login_at": user.last_login_at,
    })
}

async fn users_update(
    State(app): State<Arc<App>>,
    auth: Auth,
    Path(id): Path<i64>,
    Json(body): Json<Value>,
) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::ManageUsers)?;
    let user = app.storage.get_user(id).await?;
    let role = body.get("role").and_then(Value::as_str);
    let enabled = body.get("enabled").and_then(Value::as_bool);
    let password = body.get("password").and_then(Value::as_str).filter(|p| !p.is_empty());
    app.storage.update_user(user.id, role, enabled, password).await?;
    Ok(Json(json!({ "user": user_view(&app.storage.get_user(id).await?) })))
}

async fn users_delete(State(app): State<Arc<App>>, auth: Auth, Path(id): Path<i64>) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::ManageUsers)?;
    app.storage.delete_user(id).await?;
    Ok(Json(json!({ "ok": true })))
}

// ---- service, system, cache, logs, backups, updates ----

async fn service(State(app): State<Arc<App>>, auth: Auth) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::ManageService)?;
    Ok(Json(json!({ "service": app.service_status().await })))
}

async fn service_stop(State(app): State<Arc<App>>, auth: Auth) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::ManageService)?;
    app.activity(&auth.actor, "service", "stopped the bot").await;
    app.service.stop().await;
    Ok(Json(json!({ "ok": true })))
}

async fn service_restart(State(app): State<Arc<App>>, auth: Auth) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::ManageService)?;
    app.activity(&auth.actor, "service", "restarted the bot").await;
    app.service.restart().await;
    Ok(Json(json!({ "ok": true })))
}

async fn service_install(
    State(app): State<Arc<App>>,
    auth: Auth,
    Json(body): Json<Value>,
) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::ManageService)?;
    let startup = startup_type(&body)?;
    app.service.install(startup).await?;
    Ok(Json(json!({ "ok": true })))
}

async fn service_uninstall(State(app): State<Arc<App>>, auth: Auth) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::ManageService)?;
    app.service.uninstall().await?;
    Ok(Json(json!({ "ok": true })))
}

async fn service_startup(
    State(app): State<Arc<App>>,
    auth: Auth,
    Json(body): Json<Value>,
) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::ManageService)?;
    let startup = startup_type(&body)?;
    app.service.set_startup(startup).await?;
    Ok(Json(json!({ "ok": true })))
}

fn startup_type(body: &Value) -> ApiResult<StartupType> {
    StartupType::parse(body.get("startup").and_then(Value::as_str).unwrap_or_default())
        .ok_or_else(|| ApiError::bad_request("startup is automatic, manual or disabled"))
}

async fn system(State(app): State<Arc<App>>, auth: Auth) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::ViewQueue)?;
    let cache = app.cache.stats().ok();
    let database = app.storage.size_bytes().await.unwrap_or(0);
    Ok(Json(json!({
        "system": app.system.snapshot(&app.paths.root),
        "cache_bytes": cache.as_ref().map(|s| s.bytes),
        "database_bytes": database,
        "version": env!("CARGO_PKG_VERSION"),
        "data_dir": app.paths.root,
    })))
}

async fn cache(State(app): State<Arc<App>>, auth: Auth) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::ViewQueue)?;
    Ok(Json(json!({ "stats": app.cache.stats()?, "entries": app.cache.list()? })))
}

async fn cache_clear(State(app): State<Arc<App>>, auth: Auth) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::ManageQueue)?;
    let removed = app.cache.clear()?;
    app.activity(&auth.actor, "cache", format!("cleared the audio cache ({removed} entries)")).await;
    Ok(Json(json!({ "removed": removed })))
}

async fn cache_enforce(State(app): State<Arc<App>>, auth: Auth) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::ManageQueue)?;
    Ok(Json(json!({ "evicted": app.cache.enforce_limits()? })))
}

async fn cache_remove(
    State(app): State<Arc<App>>,
    auth: Auth,
    Path(key): Path<String>,
) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::ManageQueue)?;
    Ok(Json(json!({ "removed": app.cache.remove(&key)? })))
}

#[derive(serde::Deserialize)]
struct LogQuery {
    #[serde(default)]
    category: String,
    #[serde(default = "default_level")]
    level: String,
    #[serde(default)]
    q: String,
    #[serde(default = "default_limit")]
    limit: usize,
}

fn default_level() -> String {
    "info".to_string()
}

fn default_limit() -> usize {
    200
}

async fn logs_ring(
    State(app): State<Arc<App>>,
    auth: Auth,
    Query(query): Query<LogQuery>,
) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::ViewLogs)?;
    Ok(Json(json!({ "entries": app.logs.entries(&query.category, &query.level, &query.q, query.limit.min(2000)) })))
}

async fn logs_files(State(app): State<Arc<App>>, auth: Auth) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::ViewLogs)?;
    Ok(Json(json!({ "files": logs::list_files(&app.paths.logs_dir()) })))
}

async fn logs_download(
    State(app): State<Arc<App>>,
    auth: Auth,
    Query(query): Query<LogQuery>,
) -> ApiResult<Response> {
    auth.actor.require(Permission::ViewLogs)?;
    let entries = app.logs.entries(&query.category, &query.level, &query.q, RING_LIMIT);
    let mut text = String::new();
    for entry in entries {
        text.push_str(&format!("{} [{}] {} {}\n", entry.at, entry.level, entry.category, entry.message));
    }
    Ok(attachment("cadence-logs.txt", text.into_bytes()))
}

const RING_LIMIT: usize = 2000;

async fn logs_file(
    State(app): State<Arc<App>>,
    auth: Auth,
    Path(name): Path<String>,
) -> ApiResult<Response> {
    auth.actor.require(Permission::ViewLogs)?;
    let bytes = logs::read_file(&app.paths.logs_dir(), &name).ok_or_else(|| ApiError::not_found("no such log file"))?;
    Ok(attachment(&name, bytes))
}

async fn activity(State(app): State<Arc<App>>, auth: Auth) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::ViewQueue)?;
    Ok(Json(json!({ "activity": app.storage.activity(100).await? })))
}

async fn activity_clear(State(app): State<Arc<App>>, auth: Auth) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::ManageQueue)?;
    app.storage.activity_clear().await?;
    Ok(Json(json!({ "ok": true })))
}

fn backup_name(name: &str) -> ApiResult<String> {
    let valid = !name.is_empty()
        && name.len() <= 80
        && name.starts_with("cadence-")
        && name.ends_with(".db")
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.');
    valid
        .then(|| name.to_string())
        .ok_or_else(|| ApiError::not_found("no such backup"))
}

async fn backups(State(app): State<Arc<App>>, auth: Auth) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::ManageBackups)?;
    let dir = app.paths.backup_dir();
    let mut list: Vec<Value> = std::fs::read_dir(&dir)
        .map(|read| {
            read.flatten()
                .filter_map(|entry| {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    let metadata = entry.metadata().ok()?;
                    backup_name(&name).ok()?;
                    Some(json!({ "name": name, "bytes": metadata.len(), "modified": metadata.modified().ok() }))
                })
                .collect()
        })
        .unwrap_or_default();
    list.sort_by(|a, b| b["name"].as_str().cmp(&a["name"].as_str()));
    Ok(Json(json!({ "backups": list })))
}

async fn backups_create(State(app): State<Arc<App>>, auth: Auth) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::ManageBackups)?;
    let name = format!("cadence-{}.db", chrono::Utc::now().format("%Y%m%d-%H%M%S"));
    let path = app.paths.backup_dir().join(&name);
    std::fs::create_dir_all(app.paths.backup_dir()).map_err(cadence_core::Error::Io)?;
    app.storage.backup_to(&path).await?;
    app.activity(&auth.actor, "backup", format!("created backup {name}")).await;
    Ok(Json(json!({ "name": name })))
}

async fn backup_download(
    State(app): State<Arc<App>>,
    auth: Auth,
    Path(name): Path<String>,
) -> ApiResult<Response> {
    auth.actor.require(Permission::ManageBackups)?;
    let name = backup_name(&name)?;
    let bytes = std::fs::read(app.paths.backup_dir().join(&name)).map_err(|_| ApiError::not_found("no such backup"))?;
    Ok(attachment(&name, bytes))
}

async fn backup_delete(
    State(app): State<Arc<App>>,
    auth: Auth,
    Path(name): Path<String>,
) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::ManageBackups)?;
    let name = backup_name(&name)?;
    std::fs::remove_file(app.paths.backup_dir().join(&name)).map_err(|_| ApiError::not_found("no such backup"))?;
    Ok(Json(json!({ "ok": true })))
}

async fn backup_restore(
    State(app): State<Arc<App>>,
    auth: Auth,
    Path(name): Path<String>,
) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::ManageBackups)?;
    let name = backup_name(&name)?;
    // A safety copy first: the restore can be undone.
    let safety = app.paths.backup_dir().join(format!("cadence-{}.db", chrono::Utc::now().format("%Y%m%d-%H%M%S")));
    app.storage.backup_to(&safety).await?;
    app.storage.restore_from(&app.paths.backup_dir().join(&name)).await?;
    let _ = app.reload_settings().await;
    app.activity(&auth.actor, "backup", format!("restored backup {name}")).await;
    Ok(Json(json!({ "ok": true })))
}

async fn updates_cached(State(app): State<Arc<App>>, auth: Auth) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::ManageService)?;
    let cached = app.updates.lock().await.clone();
    Ok(Json(match cached {
        Some(check) => json!({ "update": check }),
        None => {
            let check = updates::check(&app.http, env!("CARGO_PKG_VERSION")).await;
            *app.updates.lock().await = Some(check.clone());
            json!({ "update": check })
        }
    }))
}

async fn updates_check(State(app): State<Arc<App>>, auth: Auth) -> ApiResult<Json<Value>> {
    auth.actor.require(Permission::ManageService)?;
    let check = updates::check(&app.http, env!("CARGO_PKG_VERSION")).await;
    *app.updates.lock().await = Some(check.clone());
    Ok(Json(json!({ "update": check })))
}

async fn missing_dashboard() -> Html<&'static str> {
    Html(
        "<!doctype html><html lang=\"en\"><meta charset=\"utf-8\"><title>Cadence</title>\
         <body style=\"font-family:system-ui;max-width:40rem;margin:3rem auto;line-height:1.5\">\
         <h1>Cadence music bot</h1>\
         <p>The dashboard has not been built. The REST API and the WebSocket under <code>/api</code> \
         are running.</p></body></html>",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backup_names_are_strict() {
        assert!(backup_name("cadence-20260101-000000.db").is_ok());
        assert!(backup_name("cadence.db").is_ok());
        assert!(backup_name("../cadence.db").is_err());
        assert!(backup_name("cadence-../x.db").is_err());
        assert!(backup_name("cadence-x.txt").is_err());
    }
}
