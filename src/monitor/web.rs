//! The web page and the JSON API behind it.
//!
//! There is no login. Requests that change something must have a JSON content type, which
//! stops other websites from sending them through the user's browser.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Display;
use std::sync::mpsc::Sender;
use std::sync::{Arc, PoisonError};

use axum::extract::{Path, Query, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::oneshot;

use super::poller::{GatewayView, NodeView, Request, ScanResult, SharedView};
use super::sensors::{Metric, metrics};
use super::store::{Resolution, Series, Store, Timeline};
use super::{CommandRecord, now_ms};

/// Longest node label, in characters.
const MAX_LABEL: usize = 40;
/// How many entries of the command log are sent to the page.
const LOG_LIMIT: u32 = 100;

const MINUTE: i64 = 60_000;
const HOUR: i64 = 60 * MINUTE;

#[derive(Clone)]
pub struct AppState {
    pub store: Arc<Store>,
    pub view: SharedView,
    /// Goes to the poller.
    pub requests: Sender<Request>,
    /// How often nodes are polled. Samples much further apart than this are a gap.
    pub poll_ms: i64,
}

pub fn router(state: AppState) -> Router {
    Router::new()
        .route(
            "/",
            get(|| {
                asset(
                    "text/html; charset=utf-8",
                    include_str!("../../web/index.html"),
                )
            }),
        )
        .route(
            "/app.js",
            get(|| asset("text/javascript", include_str!("../../web/app.js"))),
        )
        .route(
            "/style.css",
            get(|| asset("text/css", include_str!("../../web/style.css"))),
        )
        .route("/api/state", get(state_now))
        .route("/api/scan", post(scan))
        .route("/api/nodes/{id}/history", get(history))
        .route("/api/nodes/{id}/commands", get(commands))
        .route("/api/nodes/{id}/label", put(set_label))
        .route("/api/nodes/{id}/ping", post(ping))
        .with_state(state)
}

async fn asset(content_type: &'static str, body: &'static str) -> impl IntoResponse {
    let headers = [
        (header::CONTENT_TYPE, content_type),
        // The files are part of the program, so a new build must not show old ones.
        (header::CACHE_CONTROL, "no-cache"),
        (
            header::CONTENT_SECURITY_POLICY,
            "default-src 'self'; img-src 'self' data:",
        ),
    ];
    (headers, body)
}

/// An error sent to the page as `{"error": "..."}`.
struct ApiError(StatusCode, String);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "error": self.1 }))).into_response()
    }
}

fn internal(err: impl Display) -> ApiError {
    ApiError(StatusCode::INTERNAL_SERVER_ERROR, err.to_string())
}

fn bad_request(message: String) -> ApiError {
    ApiError(StatusCode::BAD_REQUEST, message)
}

type ApiResult<T> = Result<Json<T>, ApiError>;

impl AppState {
    fn require_node(&self, id: u8) -> Result<(), ApiError> {
        let view = self.view.read().unwrap_or_else(PoisonError::into_inner);
        if view.nodes.iter().any(|node| node.id == id) {
            return Ok(());
        }
        Err(ApiError(
            StatusCode::NOT_FOUND,
            format!("There is no node {id}"),
        ))
    }

    /// Runs a database query without holding up other requests.
    async fn query<T: Send + 'static>(
        &self,
        query: impl FnOnce(&Store) -> super::store::Result<T> + Send + 'static,
    ) -> Result<T, ApiError> {
        let store = self.store.clone();
        tokio::task::spawn_blocking(move || query(&store))
            .await
            .map_err(internal)?
            .map_err(internal)
    }

    /// Sends a request to the poller and waits for the result.
    async fn ask_poller<T>(
        &self,
        request: impl FnOnce(oneshot::Sender<Result<T, String>>) -> Request,
    ) -> ApiResult<T> {
        let (reply, result) = oneshot::channel();
        let stopped = || internal("The poller has stopped. Restart the dashboard.");
        self.requests.send(request(reply)).map_err(|_| stopped())?;
        result
            .await
            .map_err(|_| stopped())?
            .map(Json)
            .map_err(|message| ApiError(StatusCode::SERVICE_UNAVAILABLE, message))
    }
}

#[derive(Serialize)]
struct StateResponse {
    /// The server's clock, so the page's durations don't depend on the browser's.
    now: i64,
    gateway: GatewayView,
    #[serde(flatten)]
    counts: ScanResult,
    metrics: Vec<&'static Metric>,
    nodes: Vec<LabelledNode>,
}

#[derive(Serialize)]
struct LabelledNode {
    label: String,
    #[serde(flatten)]
    node: NodeView,
}

async fn state_now(State(app): State<AppState>) -> ApiResult<StateResponse> {
    let rows = app.query(Store::nodes).await?;
    let mut labels: HashMap<u8, String> = rows.into_iter().map(|row| (row.id, row.label)).collect();
    let view = app
        .view
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    Ok(Json(StateResponse {
        now: now_ms(),
        counts: view.counts(),
        gateway: view.gateway,
        metrics: metrics().collect(),
        nodes: view
            .nodes
            .into_iter()
            .map(|node| LabelledNode {
                label: labels.remove(&node.id).unwrap_or_default(),
                node,
            })
            .collect(),
    }))
}

#[derive(Deserialize)]
struct HistoryQuery {
    range: String,
}

#[derive(Serialize)]
struct HistoryResponse {
    from: i64,
    to: i64,
    /// By metric key.
    series: BTreeMap<&'static str, Series>,
    timeline: Timeline,
}

async fn history(
    State(app): State<AppState>,
    Path(id): Path<u8>,
    Query(query): Query<HistoryQuery>,
) -> ApiResult<HistoryResponse> {
    app.require_node(id)?;
    // Averaging keeps a week to about 340 points, which is as many as a chart can show.
    // A period shorter than the poll interval would be empty most of the time.
    let (length, period) = match query.range.as_str() {
        "1h" => (HOUR, None),
        "24h" => (24 * HOUR, Some((5 * MINUTE).max(app.poll_ms))),
        "7d" => (7 * 24 * HOUR, Some((30 * MINUTE).max(app.poll_ms))),
        _ => return Err(bad_request("range must be 1h, 24h or 7d".to_owned())),
    };
    let to = now_ms();
    let (from, resolution) = match period {
        None => (
            to - length,
            Resolution::Raw {
                gap_ms: 3 * app.poll_ms,
            },
        ),
        // Start on a whole period, so points don't shift each time the page refreshes.
        Some(period) => ((to - length) / period * period, Resolution::Bucket(period)),
    };
    app.query(move |store| {
        let series = metrics()
            .map(|metric| {
                Ok((
                    metric.key,
                    store.history(id, metric.key, from, to, resolution)?,
                ))
            })
            .collect::<super::store::Result<_>>()?;
        Ok(HistoryResponse {
            from,
            to,
            series,
            timeline: store.timeline(id, from, to)?,
        })
    })
    .await
    .map(Json)
}

async fn commands(
    State(app): State<AppState>,
    Path(id): Path<u8>,
) -> ApiResult<Vec<CommandRecord>> {
    app.require_node(id)?;
    app.query(move |store| store.commands(id, LOG_LIMIT))
        .await
        .map(Json)
}

#[derive(Deserialize)]
struct LabelBody {
    label: String,
}

async fn set_label(
    State(app): State<AppState>,
    Path(id): Path<u8>,
    Json(body): Json<LabelBody>,
) -> ApiResult<Value> {
    app.require_node(id)?;
    let label = body.label.trim().to_owned();
    if label.chars().count() > MAX_LABEL {
        return Err(bad_request(format!("Use at most {MAX_LABEL} characters")));
    }
    let saved = json!({ "label": label });
    app.query(move |store| store.set_label(id, &label)).await?;
    Ok(Json(saved))
}

/// The body isn't used, but asking for one enforces the JSON content type.
async fn ping(
    State(app): State<AppState>,
    Path(id): Path<u8>,
    Json(_): Json<Value>,
) -> ApiResult<CommandRecord> {
    app.require_node(id)?;
    app.ask_poller(|reply| Request::Ping { node_id: id, reply })
        .await
}

/// The body isn't used, but asking for one enforces the JSON content type.
async fn scan(State(app): State<AppState>, Json(_): Json<Value>) -> ApiResult<ScanResult> {
    app.ask_poller(|reply| Request::Scan { reply }).await
}

#[cfg(test)]
mod tests;
