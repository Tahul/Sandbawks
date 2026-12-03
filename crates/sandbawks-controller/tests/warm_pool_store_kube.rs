//! `KubeWarmPoolStore::list_owned` against a mocked `kube::Client` (no
//! apiserver). Same `tower_test::mock` setup as `sandbox_store_kube.rs`: the
//! store runs in a spawned task while the test plays the apiserver, capturing
//! the request and answering with a chosen list.

use http::{Request, Response};
use kube::{client::Body, Client};
use sandbawks_controller::{KubeWarmPoolStore, WarmPoolStore};

/// Build a store over a mock client plus the handle that plays the apiserver.
fn mocked_store() -> (
    KubeWarmPoolStore,
    tower_test::mock::Handle<Request<Body>, Response<Body>>,
) {
    let (service, handle) = tower_test::mock::pair::<Request<Body>, Response<Body>>();
    (
        KubeWarmPoolStore::new(Client::new(service, "default")),
        handle,
    )
}

/// A `Sandbox` JSON object with the given owner references and labels.
fn sandbox(name: &str, owners: &[(&str, bool)], labels: &serde_json::Value) -> serde_json::Value {
    let owner_refs: Vec<_> = owners
        .iter()
        .map(|(uid, controller)| {
            serde_json::json!({
                "apiVersion": "sandbawks.dev/v1alpha1",
                "kind": "SandboxWarmPool",
                "name": "p",
                "uid": uid,
                "controller": controller,
            })
        })
        .collect();
    serde_json::json!({
        "apiVersion": "sandbawks.dev/v1alpha1",
        "kind": "Sandbox",
        "metadata": { "name": name, "labels": labels, "ownerReferences": owner_refs },
        "spec": {
            "templateRef": "py",
            "resources": { "cpu": "1", "memory": "1Gi" },
            "timeoutSeconds": 0,
        },
    })
}

#[tokio::test(flavor = "current_thread")]
async fn list_owned_lists_the_namespace_unfiltered_and_keeps_controller_owned_members() {
    let (store, mut handle) = mocked_store();
    let task = tokio::spawn(async move { store.list_owned("team-a", "pool-uid").await });

    let (req, send) = handle.next_request().await.expect("list request");
    assert_eq!(req.method(), "GET");
    assert_eq!(
        req.uri().path(),
        "/apis/sandbawks.dev/v1alpha1/namespaces/team-a/sandboxes"
    );
    // Claimed sandboxes lost the pool label, so no label selector may be sent.
    assert!(
        !req.uri()
            .query()
            .unwrap_or_default()
            .contains("labelSelector"),
        "unexpected query: {:?}",
        req.uri().query()
    );
    let labelled = serde_json::json!({ "sandbawks.dev/warm-pool": "p" });
    let body = serde_json::json!({
        "apiVersion": "sandbawks.dev/v1alpha1",
        "kind": "SandboxList",
        "metadata": {},
        "items": [
            sandbox("claimed", &[("pool-uid", true)], &serde_json::json!({})),
            sandbox("warm", &[("pool-uid", true)], &labelled),
            sandbox("other-pool", &[("other-uid", true)], &labelled),
            sandbox("non-controller-ref", &[("pool-uid", false)], &serde_json::json!({})),
            sandbox("unowned", &[], &serde_json::json!({})),
        ],
    });
    send.send_response(
        Response::builder()
            .status(200)
            .header("content-type", "application/json")
            .body(Body::from(serde_json::to_vec(&body).expect("serialize")))
            .expect("build response"),
    );

    let owned = task.await.expect("join").expect("list ok");
    let names: Vec<_> = owned
        .iter()
        .map(|s| s.metadata.name.clone().expect("name"))
        .collect();
    assert_eq!(names, ["claimed", "warm"]);
}
