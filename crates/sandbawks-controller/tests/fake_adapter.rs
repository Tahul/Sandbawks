//! Behavioral tests for `FakeRuntimeAdapter`.
//!
//! After Plan 05 T4 the controller no longer calls `pause()`/`resume()`
//! through the adapter — those are mediated by `SnapshotJob` CRs. The
//! fake therefore only needs to expose `runtime_class` and inherit the
//! default-impl Pod lifecycle methods.

use std::sync::Arc;

use sandbawks_controller::FakeRuntimeAdapter;
use sandbawks_types::{PodRef, PodStatusSummary, RuntimeAdapter};

#[test]
fn runtime_class_matches_constructor() {
    let a = FakeRuntimeAdapter::new("kata-fc");
    assert_eq!(a.runtime_class(), "kata-fc");
}

/// Compile-time check that `Arc<FakeRuntimeAdapter>` coerces to
/// `Arc<dyn RuntimeAdapter>` — the call site shape the controller's
/// reconcile loop uses to hold a polymorphic adapter.
#[test]
fn arc_dyn_runtime_adapter_object_safety() {
    let adapter: Arc<dyn RuntimeAdapter> = Arc::new(FakeRuntimeAdapter::new("fake"));
    assert_eq!(adapter.runtime_class(), "fake");
}

fn pod_ref() -> PodRef {
    PodRef {
        name: "p".into(),
        namespace: "default".into(),
    }
}

#[tokio::test]
async fn pod_status_summary_reports_configured_value() {
    let summary = PodStatusSummary {
        phase: "Pending".into(),
        reason: Some("Unschedulable".into()),
        message: Some("0/1 nodes are available".into()),
    };
    let a = FakeRuntimeAdapter::new("fake").with_pod_status_summary(summary.clone());
    assert_eq!(
        a.pod_status_summary(&pod_ref()).await.expect("ok"),
        Some(summary)
    );
    assert_eq!(
        FakeRuntimeAdapter::new("fake")
            .pod_status_summary(&pod_ref())
            .await
            .expect("ok"),
        None,
        "unset means no projection, like the trait default"
    );
}

#[tokio::test]
async fn delete_pod_records_names_and_can_fail() {
    let a = FakeRuntimeAdapter::new("fake");
    a.delete_pod(&pod_ref()).await.expect("delete ok");
    assert_eq!(a.deleted_pods(), vec!["p".to_owned()]);

    let failing = FakeRuntimeAdapter::new("fake").with_delete_pod_error();
    assert!(failing.delete_pod(&pod_ref()).await.is_err());
    assert!(failing.deleted_pods().is_empty());
}
