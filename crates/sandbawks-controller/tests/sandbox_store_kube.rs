//! `KubeSandboxStore` pool-member listing and guarded delete, against a mocked
//! `kube::Client` (no apiserver). Mirrors the `tower_test::mock` setup in
//! `pod_adapter.rs`: the store runs in a spawned task while the test plays the
//! apiserver, capturing the request and answering with a chosen status.

use http::{Request, Response};
use kube::{client::Body, Client};
use sandbawks_controller::{DeleteOutcome, KubeSandboxStore, SandboxStore, StoreError};

/// Build a store over a mock client plus the handle that plays the apiserver.
fn mocked_store() -> (
    KubeSandboxStore,
    tower_test::mock::Handle<Request<Body>, Response<Body>>,
) {
    let (service, handle) = tower_test::mock::pair::<Request<Body>, Response<Body>>();
    (
        KubeSandboxStore::new(Client::new(service, "default")),
        handle,
    )
}

/// A JSON response with the given HTTP status.
fn json_response(status: u16, body: &serde_json::Value) -> Response<Body> {
    Response::builder()
        .status(status)
        .header("content-type", "application/json")
        .body(Body::from(
            serde_json::to_vec(body).expect("serialize body"),
        ))
        .expect("build response")
}

/// A `metav1.Status` body, the shape the apiserver returns for deletes/errors.
fn status_body(code: u16, reason: &str) -> serde_json::Value {
    let ok = code < 400;
    serde_json::json!({
        "kind": "Status",
        "apiVersion": "v1",
        "status": if ok { "Success" } else { "Failure" },
        "reason": reason,
        "message": format!("synthetic {reason}"),
        "code": code,
    })
}

#[tokio::test(flavor = "current_thread")]
async fn delete_if_unchanged_sends_precondition_and_foreground_propagation() {
    let (store, mut handle) = mocked_store();
    let task =
        tokio::spawn(async move { store.delete_if_unchanged("team-a", "sbx-1", "42").await });

    let (req, send) = handle.next_request().await.expect("delete request");
    assert_eq!(req.method(), "DELETE");
    assert!(
        req.uri()
            .path()
            .ends_with("/namespaces/team-a/sandboxes/sbx-1"),
        "unexpected path: {}",
        req.uri().path()
    );
    let body = req.into_body().collect_bytes().await.expect("collect body");
    let opts: serde_json::Value = serde_json::from_slice(&body).expect("DeleteOptions JSON");
    assert_eq!(opts["preconditions"]["resourceVersion"], "42");
    assert_eq!(opts["propagationPolicy"], "Foreground");
    send.send_response(json_response(200, &status_body(200, "")));

    assert_eq!(
        task.await.expect("join").expect("200 is Ok"),
        DeleteOutcome::Deleted
    );
}

#[tokio::test(flavor = "current_thread")]
async fn delete_if_unchanged_maps_apiserver_statuses() {
    // (HTTP status, reason, expectation)
    for (code, reason) in [
        (200u16, ""),
        (404, "NotFound"),
        (409, "Conflict"),
        (500, "InternalError"),
    ] {
        let (store, mut handle) = mocked_store();
        let task = tokio::spawn(async move { store.delete_if_unchanged("ns", "sbx-1", "7").await });
        let (_req, send) = handle.next_request().await.expect("delete request");
        send.send_response(json_response(code, &status_body(code, reason)));
        let got = task.await.expect("join");
        match code {
            200 => assert!(
                matches!(got, Ok(DeleteOutcome::Deleted)),
                "200 must be Deleted, got {got:?}"
            ),
            404 => assert!(
                matches!(got, Ok(DeleteOutcome::AlreadyGone)),
                "404 must be AlreadyGone, got {got:?}"
            ),
            409 => assert!(
                matches!(got, Err(StoreError::Conflict(ref n)) if n == "sbx-1"),
                "409 must be Conflict, got {got:?}"
            ),
            _ => assert!(
                matches!(got, Err(StoreError::Kube(_))),
                "{code} must be a Kube error, got {got:?}"
            ),
        }
    }
}

#[tokio::test(flavor = "current_thread")]
async fn list_pool_members_selects_by_pool_label_in_namespace() {
    let (store, mut handle) = mocked_store();
    let task = tokio::spawn(async move { store.list_pool_members("team-a", "py-pool").await });

    let (req, send) = handle.next_request().await.expect("list request");
    assert_eq!(req.method(), "GET");
    assert!(
        req.uri().path().ends_with("/namespaces/team-a/sandboxes"),
        "unexpected path: {}",
        req.uri().path()
    );
    let query = req.uri().query().unwrap_or_default();
    assert!(
        query.contains("labelSelector=sandbawks.dev%2Fwarm-pool%3Dpy-pool")
            || query.contains("labelSelector=sandbawks.dev/warm-pool=py-pool"),
        "unexpected query: {query}"
    );
    send.send_response(json_response(
        200,
        &serde_json::json!({
            "apiVersion": "sandbawks.dev/v1alpha1",
            "kind": "SandboxList",
            "metadata": {},
            "items": [],
        }),
    ));

    let members = task.await.expect("join").expect("list ok");
    assert!(members.is_empty());
}
