use axum::body::{Body, to_bytes};
use axum::http::Request as HttpRequest;
use serde_json::{Value, json};
use tower::ServiceExt;

use super::*;
use crate::monitor::poller::{Config, Connection, Poller};
use crate::monitor::simulate::SimulatedGateway;

/// The real router and poller, with a simulated gateway stopped at time 0: node 1
/// answers and node 2 doesn't.
struct Site {
    app: Router,
    store: Arc<Store>,
}

fn site() -> Site {
    let store = Arc::new(Store::in_memory().unwrap());
    let view = SharedView::default();
    let connect = Box::new(|| {
        let link = Box::new(SimulatedGateway::new(Arc::new(|| 0)));
        Ok(Connection {
            link,
            name: "simulated".into(),
        })
    });
    let mut poller = Poller::new(
        Config::default(),
        store.clone(),
        view.clone(),
        connect,
        Arc::new(now_ms),
    )
    .unwrap();
    poller.tick();
    let (requests, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || poller.run(receiver));
    let app = router(AppState {
        store: store.clone(),
        view,
        requests,
        poll_ms: 30_000,
    });
    Site { app, store }
}

impl Site {
    async fn send(&self, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
        let mut request = HttpRequest::builder().method(method).uri(uri);
        if body.is_some() {
            request = request.header("content-type", "application/json");
        }
        let body = body.map_or(Body::empty(), |body| Body::from(body.to_string()));
        let response = self
            .app
            .clone()
            .oneshot(request.body(body).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }
}

#[tokio::test]
async fn state_has_counts_nodes_and_metrics() {
    let (status, state) = site().send("GET", "/api/state", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(state["found"], 1);
    assert_eq!(state["expected"], 2);
    assert_eq!(state["online"], 1);
    assert_eq!(state["gateway"]["connected"], true);
    assert_eq!(state["metrics"][0]["key"], "temp_c");
    assert_eq!(state["nodes"][0]["status"], "online");
    assert_eq!(state["nodes"][0]["label"], "");
    assert_eq!(state["nodes"][0]["last_reply"]["outcome"], "ACK");
    assert_eq!(state["nodes"][1]["found"], false);
}

#[tokio::test]
async fn label_is_trimmed_and_shown() {
    let site = site();
    let body = json!({"label": "  Living room "});
    let (status, _) = site.send("PUT", "/api/nodes/1/label", Some(body)).await;
    assert_eq!(status, StatusCode::OK);
    let (_, state) = site.send("GET", "/api/state", None).await;
    assert_eq!(state["nodes"][0]["label"], "Living room");
}

#[tokio::test]
async fn label_length_is_counted_in_characters() {
    let site = site();
    let send =
        |label: String| site.send("PUT", "/api/nodes/1/label", Some(json!({"label": label})));
    assert_eq!(send("é".repeat(40)).await.0, StatusCode::OK);
    assert_eq!(send("é".repeat(41)).await.0, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn writes_without_a_json_content_type_are_refused() {
    let site = site();
    for (method, uri) in [
        ("PUT", "/api/nodes/1/label"),
        ("POST", "/api/nodes/1/ping"),
        ("POST", "/api/scan"),
    ] {
        let (status, _) = site.send(method, uri, None).await;
        assert_eq!(status, StatusCode::UNSUPPORTED_MEDIA_TYPE, "{uri}");
    }
}

#[tokio::test]
async fn unknown_node_is_not_found() {
    let site = site();
    let label = Some(json!({"label": "x"}));
    assert_eq!(
        site.send("PUT", "/api/nodes/9/label", label).await.0,
        StatusCode::NOT_FOUND
    );
    let ping = Some(json!({}));
    assert_eq!(
        site.send("POST", "/api/nodes/9/ping", ping).await.0,
        StatusCode::NOT_FOUND
    );
    for uri in ["/api/nodes/9/history?range=1h", "/api/nodes/9/commands"] {
        assert_eq!(
            site.send("GET", uri, None).await.0,
            StatusCode::NOT_FOUND,
            "{uri}"
        );
    }
}

#[tokio::test]
async fn history_has_a_series_per_metric_and_a_timeline() {
    let site = site();
    let now = now_ms();
    // Let the clock move on from the status change, or the timeline has no length.
    std::thread::sleep(std::time::Duration::from_millis(5));
    site.store
        .add_sample(1, "temp_c", now - 60_000, 12.0)
        .unwrap();
    for range in ["1h", "24h", "7d"] {
        let uri = format!("/api/nodes/1/history?range={range}");
        let (status, history) = site.send("GET", &uri, None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(history["series"]["temp_c"]["stats"]["min"], 12.0, "{range}");
        assert!(history["series"]["humidity"]["points"].is_array());
        assert_eq!(history["timeline"]["segments"][0]["status"], "online");
    }
}

#[tokio::test]
async fn bad_range_is_refused() {
    let (status, body) = site()
        .send("GET", "/api/nodes/1/history?range=2y", None)
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["error"].as_str().unwrap().contains("7d"));
}

#[tokio::test]
async fn ping_returns_the_reply_and_logs_it() {
    let site = site();
    let (status, reply) = site
        .send("POST", "/api/nodes/2/ping", Some(json!({})))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(reply["outcome"], "NACK");
    assert_eq!(reply["reason"], "node did not answer");
    let (_, log) = site.send("GET", "/api/nodes/2/commands", None).await;
    assert_eq!(log[0], reply);
}

#[tokio::test]
async fn scan_returns_the_counts() {
    let (status, result) = site().send("POST", "/api/scan", Some(json!({}))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(result, json!({"found": 1, "expected": 2, "online": 1}));
}

#[tokio::test]
async fn page_and_its_files_are_served() {
    for uri in ["/", "/app.js", "/style.css"] {
        assert_eq!(
            site().send("GET", uri, None).await.0,
            StatusCode::OK,
            "{uri}"
        );
    }
}
