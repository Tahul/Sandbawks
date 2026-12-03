//! End-to-end reconcile tests for resumes the scheduler can't place
//! (resume-unschedulable design A1-A5, B1-B3), driven against the in-memory
//! fakes. Every test uses the compile-time defaults: eviction grace 10s and
//! schedule deadline 120s.

use std::sync::Arc;

use sandbawks_controller::{
    reconcile, FakeRuntimeAdapter, FakeSandboxStore, FakeSandboxTemplateStore,
    FakeSnapshotJobStore, PvcRetentionConfig, ReconcileContext,
};
use sandbawks_types::{
    PersistenceMode, ResourceRequests, Sandbox, SandboxPhase, SandboxSpec, SandboxStatus,
};

/// A minimal valid Sandbox. `templateRef` is `tpl`, matching the warm-pool
/// fixtures added in later tasks.
fn base_sandbox(name: &str) -> Sandbox {
    Sandbox::new(
        name,
        SandboxSpec {
            template_ref: "tpl".into(),
            runtime_class_name: None,
            resources: ResourceRequests {
                cpu: "1".parse().expect("valid cpu"),
                memory: "1Gi".parse().expect("valid memory"),
                ephemeral_storage: None,
            },
            timeout_seconds: 60,
            auto_pause: false,
            desired_phase: None,
            env: Default::default(),
            metadata: Default::default(),
            network_policy: None,
            snapshot_retention: None,
            pvc_retention: None,
            tolerations: None,
            node_selector: None,
            security_context: None,
            container_security_context: None,
            volumes: None,
            services: None,
            default_user: None,
            persistence_mode: None,
            volume_claim_templates: None,
            restore_from: None,
        },
    )
}

/// Build the `Arc<ReconcileContext>` that `reconcile` expects. The store is
/// cloned, and clones share state, so the test can still `peek` it.
fn ctx(store: &FakeSandboxStore, adapter: Arc<FakeRuntimeAdapter>) -> Arc<ReconcileContext> {
    Arc::new(ReconcileContext {
        store: Arc::new(store.clone()),
        adapter,
        snapshot_jobs: Arc::new(FakeSnapshotJobStore::new()),
        templates: Arc::new(FakeSandboxTemplateStore::new()),
        client: None,
        pvc_retention: PvcRetentionConfig::default(),
        usage_sink: Arc::new(sandbawks_controller::usage::NoopUsageSink),
        usage_spill: Arc::new(sandbawks_controller::usage_spill::NoopUsageSpillQueue),
    })
}

/// Design A1: a filesystem resume runs `Action::CreatePod`, which must arm the
/// resume clock exactly as `CreateRestorePod` does. Otherwise the readiness and
/// schedule deadlines are never measurable.
#[tokio::test(flavor = "current_thread")]
async fn filesystem_resume_stamps_resume_last_attempt_and_resets_count() {
    let store = FakeSandboxStore::new();
    let mut s = base_sandbox("sbx-1");
    s.spec.persistence_mode = Some(PersistenceMode::Filesystem);
    s.spec.desired_phase = Some(SandboxPhase::Running);
    s.status = Some(SandboxStatus {
        phase: SandboxPhase::Paused,
        // Stale count left by an earlier resume cycle.
        resume_restart_count: 3,
        ..SandboxStatus::default()
    });
    store.insert(s);

    reconcile(
        "default",
        "sbx-1",
        ctx(&store, Arc::new(FakeRuntimeAdapter::new("fake"))),
    )
    .await
    .expect("reconcile succeeds");

    let st = store
        .peek("sbx-1")
        .expect("present")
        .status
        .expect("status");
    assert_eq!(st.phase, SandboxPhase::Resuming);
    assert!(
        st.resume_last_attempt.is_some(),
        "a filesystem resume must stamp resumeLastAttempt"
    );
    assert_eq!(
        st.resume_restart_count, 0,
        "a fresh resume resets the budget"
    );
}
