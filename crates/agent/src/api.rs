//! Local HTTP and WebSocket API, on the named pipe and on 127.0.0.1. On the pipe, Windows has
//! already checked the caller's account; on the port, the agent token is required.

use crate::pipe::Caller;
use crate::supervisor::{SupError, Supervisor};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, Path, Query, Request, State};
use axum::http::{header, HeaderValue, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use keeprun_core::model::{
    ApiError, AppView, Event, FreePort, FreePortRequest, Health, IssueReport, NewApp, PortsReport,
    RunTask, UpdateApp,
};
use keeprun_core::{update, Env, Settings};
use serde::Deserialize;
use std::sync::Arc;
use tokio::sync::broadcast::error::RecvError;
use tower_http::cors::{AllowOrigin, CorsLayer};

#[derive(Clone)]
pub struct AppState {
    pub sup: Arc<Supervisor>,
    pub settings: Arc<Settings>,
    pub token: Arc<str>,
}

pub fn router(state: AppState) -> Router {
    let protected = Router::new()
        .route("/apps", get(list_apps).post(add_app))
        .route(
            "/apps/{id}",
            get(get_app).patch(update_app).delete(remove_app),
        )
        .route("/apps/{id}/events", get(app_events))
        .route("/events", get(all_events))
        .route("/apps/{id}/start", post(start_app))
        .route("/apps/{id}/stop", post(stop_app))
        .route("/apps/{id}/restart", post(restart_app))
        .route("/apps/{id}/outside/end", post(end_outside))
        .route("/apps/{id}/tasks/run", post(run_task))
        .route("/apps/{id}/tasks/stop", post(stop_task))
        .route("/apps/{id}/update", post(start_update))
        .route("/apps/{id}/logs", get(logs_ws))
        .route("/apps/{id}/logs/recent", get(recent_logs))
        .route("/apps/{id}/issue", get(app_issue).delete(clear_issue))
        .route("/apps/{id}/migration", delete(dismiss_migration))
        .route("/apps/{id}/build", delete(dismiss_build))
        .route("/unreadable", get(unreadable))
        .route("/ports", get(list_ports))
        .route("/ports/free", post(free_port))
        .route_layer(middleware::from_fn_with_state(state.clone(), auth));

    Router::new()
        .route("/health", get(health))
        .merge(protected)
        .layer(cors(state.settings.env))
        .with_state(state)
}

/// The desktop UI calls the API from its webview. Allow only the Tauri origins, plus the
/// Vite dev server in the dev environment.
fn cors(env: Env) -> CorsLayer {
    let mut origins = vec![
        "tauri://localhost",
        "http://tauri.localhost",
        "https://tauri.localhost",
    ];
    if env == Env::Dev {
        origins.extend(["http://localhost:1420", "http://127.0.0.1:1420"]);
    }
    let origins: Vec<HeaderValue> = origins.into_iter().map(HeaderValue::from_static).collect();
    CorsLayer::new()
        .allow_origin(AllowOrigin::list(origins))
        .allow_methods([Method::GET, Method::POST, Method::PATCH, Method::DELETE])
        .allow_headers([header::AUTHORIZATION, header::CONTENT_TYPE])
}

#[derive(Deserialize)]
struct TokenQuery {
    token: Option<String>,
}

tokio::task_local! {
    /// The Windows account of the pipe caller whose request is being handled.
    static CALLER: String;
}

/// The account of the pipe caller whose request is being handled, for its events. None while
/// the agent acts on its own, in tasks it spawned, and for requests made with the token.
pub fn caller() -> Option<String> {
    CALLER.try_with(|c| c.clone()).ok()
}

async fn auth(
    State(st): State<AppState>,
    Query(q): Query<TokenQuery>,
    req: Request,
    next: Next,
) -> Response {
    // A pipe caller passed the pipe's access list. Record who changes what.
    if let Some(ConnectInfo(caller)) = req.extensions().get::<ConnectInfo<Caller>>() {
        if req.method() != Method::GET {
            tracing::info!(user = %caller.user, "{} {}", req.method(), req.uri().path());
        }
        let user = caller.user.clone();
        return CALLER.scope(user, next.run(req)).await;
    }
    // Browsers cannot set headers on WebSocket requests, so `?token=` is accepted too.
    let given = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(str::to_string)
        .or(q.token);
    match given {
        Some(t) if constant_eq(t.as_bytes(), st.token.as_bytes()) => {
            if req.method() != Method::GET {
                tracing::info!(
                    user = "token holder",
                    "{} {}",
                    req.method(),
                    req.uri().path()
                );
            }
            next.run(req).await
        }
        _ => err(
            StatusCode::UNAUTHORIZED,
            "Missing or wrong agent token. Restart the UI or CLI to reload it.",
        ),
    }
}

fn constant_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn err(code: StatusCode, msg: impl Into<String>) -> Response {
    (code, Json(ApiError { error: msg.into() })).into_response()
}

impl IntoResponse for SupError {
    fn into_response(self) -> Response {
        let code = match &self {
            SupError::NotFound(_) => StatusCode::NOT_FOUND,
            SupError::Conflict(_) => StatusCode::CONFLICT,
            SupError::BadRequest(_) => StatusCode::BAD_REQUEST,
            SupError::Internal(e) => {
                tracing::error!("{e:#}");
                StatusCode::INTERNAL_SERVER_ERROR
            }
        };
        err(code, self.to_string())
    }
}

type ApiResult<T> = Result<Json<T>, SupError>;

/// Run a call that reads files or waits on processes away from the threads that serve
/// requests: an app folder on a network share that is offline can hold it for a long time.
async fn blocking<T: Send + 'static>(
    st: &AppState,
    f: impl FnOnce(&Arc<Supervisor>) -> Result<T, SupError> + Send + 'static,
) -> ApiResult<T> {
    let sup = st.sup.clone();
    off_thread(move || f(&sup)).await.map(Json)
}

/// Run `f` on a thread that may wait, still as the caller whose request is being handled.
pub async fn off_thread<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, SupError> + Send + 'static,
) -> Result<T, SupError> {
    let user = caller();
    tokio::task::spawn_blocking(move || match user {
        Some(u) => CALLER.sync_scope(u, f),
        None => f(),
    })
    .await
    .map_err(|e| SupError::Internal(e.into()))?
}

async fn health(State(st): State<AppState>) -> Json<Health> {
    Json(Health {
        ok: true,
        env: st.settings.env.to_string(),
        version: env!("CARGO_PKG_VERSION").into(),
    })
}

/// Ids of saved apps the agent could not load, e.g. a secret it cannot decrypt. They are
/// missing from the app list. Why is in agent.log.
async fn unreadable(State(st): State<AppState>) -> Json<Vec<String>> {
    Json(st.sup.unreadable())
}

async fn list_apps(State(st): State<AppState>) -> ApiResult<Vec<keeprun_core::model::AppView>> {
    blocking(&st, |s| Ok(s.list())).await
}

async fn add_app(
    State(st): State<AppState>,
    Json(body): Json<NewApp>,
) -> Result<Response, SupError> {
    let v = blocking(&st, |s| s.add(body)).await?;
    Ok((StatusCode::CREATED, v).into_response())
}

async fn get_app(
    State(st): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<keeprun_core::model::AppView> {
    blocking(&st, move |s| s.view(&id)).await
}

async fn remove_app(
    State(st): State<AppState>,
    Path(id): Path<String>,
) -> Result<StatusCode, SupError> {
    let _ = blocking(&st, move |s| s.remove(&id)).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn start_app(
    State(st): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<keeprun_core::model::AppView> {
    blocking(&st, move |s| s.start(&id)).await
}

async fn stop_app(
    State(st): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<keeprun_core::model::AppView> {
    st.sup.stop(&id).await.map(Json)
}

/// End copies of the app running outside Keeprun.
async fn end_outside(
    State(st): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<keeprun_core::model::AppView> {
    st.sup.end_outside(&id).await.map(Json)
}

async fn restart_app(
    State(st): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<keeprun_core::model::AppView> {
    st.sup.restart(&id).await.map(Json)
}

async fn run_task(
    State(st): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<RunTask>,
) -> ApiResult<AppView> {
    blocking(&st, move |s| s.run_task(&id, body)).await
}

/// The code was pulled: run what the app needs for it, then restart. Answers at once; the
/// app's `update` says how it goes.
async fn start_update(
    State(st): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<update::Request>,
) -> ApiResult<update::Started> {
    blocking(&st, move |s| s.start_update(&id, body)).await
}

/// The database is up to date: forget the migration files and errors seen so far.
async fn dismiss_migration(
    State(st): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<AppView> {
    blocking(&st, move |s| s.dismiss_migration(&id)).await
}

async fn dismiss_build(State(st): State<AppState>, Path(id): Path<String>) -> ApiResult<AppView> {
    blocking(&st, move |s| s.dismiss_build(&id)).await
}

async fn stop_task(State(st): State<AppState>, Path(id): Path<String>) -> ApiResult<AppView> {
    blocking(&st, move |s| s.stop_task(&id)).await
}

async fn app_issue(State(st): State<AppState>, Path(id): Path<String>) -> ApiResult<IssueReport> {
    st.sup.issue(&id).map(Json)
}

async fn clear_issue(State(st): State<AppState>, Path(id): Path<String>) -> ApiResult<AppView> {
    blocking(&st, move |s| s.clear_issue(&id)).await
}

#[derive(Deserialize)]
struct TailQuery {
    tail: Option<usize>,
    /// "previous" for the app output of the run before the current one.
    run: Option<String>,
}

async fn recent_logs(
    State(st): State<AppState>,
    Path(id): Path<String>,
    Query(q): Query<TailQuery>,
) -> ApiResult<Vec<keeprun_core::model::LogLine>> {
    let tail = q.tail.unwrap_or(200);
    match q.run.as_deref() {
        None | Some("current") => st.sup.recent_logs(&id, tail).map(Json),
        Some("previous") => st.sup.previous_logs(&id, tail).map(Json),
        Some(o) => Err(SupError::BadRequest(format!(
            "Run \"{o}\" is not valid. Use current or previous."
        ))),
    }
}

async fn logs_ws(
    State(st): State<AppState>,
    Path(id): Path<String>,
    ws: WebSocketUpgrade,
) -> Result<Response, SupError> {
    let (history, rx) = st.sup.subscribe_logs(&id)?;
    Ok(ws.on_upgrade(move |socket| stream_logs(socket, history, rx)))
}

async fn stream_logs(
    mut socket: WebSocket,
    history: Vec<keeprun_core::model::LogLine>,
    mut rx: tokio::sync::broadcast::Receiver<keeprun_core::model::LogLine>,
) {
    for line in history {
        if send(&mut socket, &line).await.is_err() {
            return;
        }
    }
    loop {
        tokio::select! {
            msg = rx.recv() => match msg {
                Ok(line) => if send(&mut socket, &line).await.is_err() { return },
                Err(RecvError::Lagged(n)) => {
                    let note = keeprun_core::model::LogLine {
                        ts: crate::supervisor::now_ms(),
                        stream: keeprun_core::model::Stream::System,
                        text: format!("{n} lines skipped because the client was too slow."),
                        task: false,
                        level: None,
                        new_run: false,
                    };
                    if send(&mut socket, &note).await.is_err() { return }
                }
                Err(RecvError::Closed) => return,
            },
            incoming = socket.recv() => match incoming {
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => return,
                _ => {}
            },
        }
    }
}

async fn send(
    socket: &mut WebSocket,
    line: &keeprun_core::model::LogLine,
) -> Result<(), axum::Error> {
    let json = serde_json::to_string(line).unwrap_or_default();
    socket.send(Message::Text(json.into())).await
}

async fn update_app(
    State(st): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<UpdateApp>,
) -> ApiResult<keeprun_core::model::AppView> {
    blocking(&st, move |s| s.update(&id, body)).await
}

#[derive(Deserialize)]
struct LimitQuery {
    limit: Option<u32>,
}

async fn app_events(
    State(st): State<AppState>,
    Path(id): Path<String>,
    Query(q): Query<LimitQuery>,
) -> ApiResult<Vec<Event>> {
    st.sup.events(Some(&id), q.limit.unwrap_or(100)).map(Json)
}

async fn all_events(
    State(st): State<AppState>,
    Query(q): Query<LimitQuery>,
) -> ApiResult<Vec<Event>> {
    st.sup.events(None, q.limit.unwrap_or(100)).map(Json)
}

#[derive(Deserialize)]
struct PortQuery {
    port: Option<u16>,
}

/// Who listens on which port, and the ports held for coding agents. `?port=` keeps one.
async fn list_ports(
    State(st): State<AppState>,
    Query(q): Query<PortQuery>,
) -> ApiResult<PortsReport> {
    let sup = st.sup.clone();
    tokio::task::spawn_blocking(move || sup.ports(q.port))
        .await
        .map(Json)
        .map_err(|e| SupError::Internal(e.into()))
}

/// A free port for a server a coding agent starts itself, held for a few minutes.
async fn free_port(
    State(st): State<AppState>,
    body: Option<Json<FreePortRequest>>,
) -> ApiResult<FreePort> {
    let sup = st.sup.clone();
    let req = body.map(|Json(b)| b).unwrap_or_default();
    tokio::task::spawn_blocking(move || sup.free_port(req))
        .await
        .map_err(|e| SupError::Internal(e.into()))?
        .map(Json)
}
