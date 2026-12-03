//! End-to-end reconcile tests for resumes the scheduler can't place
//! (resume-unschedulable design A1-A5, B1-B3), driven against the in-memory
//! fakes. Every test uses the compile-time defaults: eviction grace 10s and
//! schedule deadline 120s.

use std::sync::Arc;

use chrono::Utc;
use sandbawks_controller::{
    reconcile, FakeRuntimeAdapter, FakeSandboxStore, FakeSandboxTemplateStore,
    FakeSnapshotJobStore, PvcRetentionConfig, ReconcileContext,
};
use sandbawks_types::{
    PersistenceMode, PodStatusSummary, ResourceRequests, Sandbox, SandboxCondition, SandboxPhase,
    SandboxSpec, SandboxStatus, AWAITING_CAPACITY_CONDITION, INSUFFICIENT_CAPACITY_REASON,
    RESUME_BLOCKED_CONDITION,
};

/// An anchor far enough back that every resume deadline has passed.
const FAR_PAST: &str = "2000-01-01T00:00:00Z";

/// What the scheduler writes on `PodScheduled=False` for a full node.
const SCHEDULER_MESSAGE: &str = "0/1 nodes are available: 1 Insufficient cpu.";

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

/// A `Resuming` filesystem-mode sandbox (no `snapshotRef`) with a resume Pod
/// named `<name>-pod` and the given `resumeLastAttempt` anchor.
fn resuming_filesystem(name: &str, last_attempt: String) -> Sandbox {
    let mut s = base_sandbox(name);
    s.spec.persistence_mode = Some(PersistenceMode::Filesystem);
    s.spec.desired_phase = Some(SandboxPhase::Running);
    s.status = Some(SandboxStatus {
        phase: SandboxPhase::Resuming,
        pod_ref: Some(format!("default/{name}-pod")),
        resume_last_attempt: Some(last_attempt),
        ..SandboxStatus::default()
    });
    s
}

/// The projection the controller derives for a Pod the scheduler can't place.
fn unschedulable() -> PodStatusSummary {
    PodStatusSummary {
        phase: "Pending".into(),
        reason: Some("Unschedulable".into()),
        message: Some(SCHEDULER_MESSAGE.into()),
    }
}

/// An adapter whose Pod is live, never Ready, never bound, and reported
/// `Unschedulable`.
fn unschedulable_adapter() -> FakeRuntimeAdapter {
    FakeRuntimeAdapter::new("fake")
        .with_pod_ready(false)
        .with_pod_status_summary(unschedulable())
}

/// A condition of `kind` with `status`.
fn cond(kind: &str, status: &str) -> SandboxCondition {
    SandboxCondition {
        kind: kind.into(),
        status: status.into(),
        reason: Some(INSUFFICIENT_CAPACITY_REASON.into()),
        message: None,
        last_transition_time: None,
    }
}

/// `secs` seconds in the past, as RFC 3339.
fn seconds_ago(secs: i64) -> String {
    (Utc::now() - chrono::Duration::seconds(secs)).to_rfc3339()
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

/// Design A3/A4: past the schedule deadline an Unschedulable filesystem resume
/// returns to `Paused`. The Pod is deleted, its identity is cleared, and the
/// reason is recorded.
#[tokio::test(flavor = "current_thread")]
async fn filesystem_resume_unschedulable_past_deadline_reparks() {
    let store = FakeSandboxStore::new();
    store.insert(resuming_filesystem("sbx-1", FAR_PAST.to_owned()));
    let adapter = Arc::new(unschedulable_adapter());

    reconcile("default", "sbx-1", ctx(&store, adapter.clone()))
        .await
        .expect("reconcile succeeds");

    let st = store
        .peek("sbx-1")
        .expect("present")
        .status
        .expect("status");
    assert_eq!(st.phase, SandboxPhase::Paused);
    assert!(st.pod_ref.is_none() && st.envd_address.is_none() && st.assigned_node.is_none());
    assert!(
        st.pod_status.is_none(),
        "the stale Pending projection is dropped"
    );
    assert!(st.resume_parked_at.is_some());
    let blocked = st
        .conditions
        .iter()
        .find(|c| c.kind == RESUME_BLOCKED_CONDITION)
        .expect("ResumeBlocked recorded");
    assert_eq!(blocked.status, "True");
    assert_eq!(
        blocked.reason.as_deref(),
        Some(INSUFFICIENT_CAPACITY_REASON)
    );
    assert!(blocked
        .message
        .as_deref()
        .is_some_and(|m| m.contains("Insufficient cpu")));
    assert_eq!(adapter.deleted_pods(), vec!["sbx-1-pod".to_owned()]);
}

/// Design A3: between the eviction grace and the deadline, an Unschedulable
/// resume is marked `AwaitingCapacity=True` and keeps waiting. With no warm-pool
/// owner nothing is evicted.
#[tokio::test(flavor = "current_thread")]
async fn unschedulable_resume_past_grace_sets_awaiting_capacity() {
    let store = FakeSandboxStore::new();
    store.insert(resuming_filesystem("sbx-1", seconds_ago(30)));
    let adapter = Arc::new(unschedulable_adapter());

    reconcile("default", "sbx-1", ctx(&store, adapter.clone()))
        .await
        .expect("reconcile succeeds");

    let st = store
        .peek("sbx-1")
        .expect("present")
        .status
        .expect("status");
    assert_eq!(st.phase, SandboxPhase::Resuming);
    assert!(st.condition_is_true(AWAITING_CAPACITY_CONDITION));
    assert!(st.pod_ref.is_some());
    assert!(adapter.deleted_pods().is_empty());
}

/// The snapshot-mode probe shares the Unschedulable handling: an unbound
/// restore Pod past the grace is marked `AwaitingCapacity=True` and is not
/// recreated.
#[tokio::test(flavor = "current_thread")]
async fn snapshot_resume_unschedulable_past_grace_sets_awaiting_capacity() {
    let store = FakeSandboxStore::new();
    let mut s = resuming_filesystem("sbx-1", seconds_ago(30));
    s.spec.persistence_mode = None;
    s.status.as_mut().expect("status").snapshot_ref =
        Some("s3://sandbawks/sbx-1/manifest.json".into());
    store.insert(s);
    let adapter = Arc::new(unschedulable_adapter());

    reconcile("default", "sbx-1", ctx(&store, adapter.clone()))
        .await
        .expect("reconcile succeeds");

    let st = store
        .peek("sbx-1")
        .expect("present")
        .status
        .expect("status");
    assert_eq!(st.phase, SandboxPhase::Resuming);
    assert!(st.condition_is_true(AWAITING_CAPACITY_CONDITION));
    assert_eq!(st.resume_restart_count, 0, "waiting spends no retry");
    assert!(adapter.deleted_pods().is_empty());
}

/// A second pass past the grace finds `AwaitingCapacity` already true and
/// leaves the condition (and its transition time) untouched.
#[tokio::test(flavor = "current_thread")]
async fn awaiting_capacity_is_set_once() {
    let store = FakeSandboxStore::new();
    store.insert(resuming_filesystem("sbx-1", seconds_ago(30)));
    let adapter = Arc::new(unschedulable_adapter());

    reconcile("default", "sbx-1", ctx(&store, adapter.clone()))
        .await
        .expect("first pass");
    let first = store
        .peek("sbx-1")
        .expect("present")
        .status
        .expect("status");
    reconcile("default", "sbx-1", ctx(&store, adapter))
        .await
        .expect("second pass");
    let second = store
        .peek("sbx-1")
        .expect("present")
        .status
        .expect("status");

    assert_eq!(first.conditions, second.conditions);
}

/// Inside the eviction grace nothing is recorded yet.
#[tokio::test(flavor = "current_thread")]
async fn unschedulable_resume_inside_grace_just_waits() {
    let store = FakeSandboxStore::new();
    store.insert(resuming_filesystem("sbx-1", seconds_ago(2)));

    reconcile(
        "default",
        "sbx-1",
        ctx(&store, Arc::new(unschedulable_adapter())),
    )
    .await
    .expect("reconcile succeeds");

    let st = store
        .peek("sbx-1")
        .expect("present")
        .status
        .expect("status");
    assert_eq!(st.phase, SandboxPhase::Resuming);
    assert!(st
        .conditions
        .iter()
        .all(|c| c.kind != AWAITING_CAPACITY_CONDITION));
}

/// An unbound Pod the scheduler has not called Unschedulable waits past the
/// grace without claiming `AwaitingCapacity`.
#[tokio::test(flavor = "current_thread")]
async fn unbound_but_not_unschedulable_past_grace_does_not_claim_capacity() {
    let store = FakeSandboxStore::new();
    store.insert(resuming_filesystem("sbx-1", seconds_ago(30)));
    let adapter = Arc::new(FakeRuntimeAdapter::new("fake").with_pod_ready(false));

    reconcile("default", "sbx-1", ctx(&store, adapter))
        .await
        .expect("reconcile succeeds");

    let st = store
        .peek("sbx-1")
        .expect("present")
        .status
        .expect("status");
    assert_eq!(st.phase, SandboxPhase::Resuming);
    assert!(st
        .conditions
        .iter()
        .all(|c| c.kind != AWAITING_CAPACITY_CONDITION));
}

/// `AwaitingCapacity` is cleared on the first pass that finds the Pod bound.
#[tokio::test(flavor = "current_thread")]
async fn bound_resume_pod_clears_awaiting_capacity() {
    let store = FakeSandboxStore::new();
    let mut s = resuming_filesystem("sbx-1", seconds_ago(5));
    s.status.as_mut().expect("status").conditions = vec![cond(AWAITING_CAPACITY_CONDITION, "True")];
    store.insert(s);
    let adapter = Arc::new(
        FakeRuntimeAdapter::new("fake")
            .with_pod_ready(false)
            .with_scheduled_node("node-a"),
    );

    reconcile("default", "sbx-1", ctx(&store, adapter))
        .await
        .expect("reconcile succeeds");

    let st = store
        .peek("sbx-1")
        .expect("present")
        .status
        .expect("status");
    assert_eq!(st.phase, SandboxPhase::Resuming);
    let awaiting = st
        .conditions
        .iter()
        .find(|c| c.kind == AWAITING_CAPACITY_CONDITION)
        .expect("condition kept, flipped to False");
    assert_eq!(awaiting.status, "False");
}

/// A failed re-park delete leaves a parked sandbox whose Pod survives. The next
/// pass re-drives the delete without moving the park instant.
#[tokio::test(flavor = "current_thread")]
async fn failed_repark_delete_is_redriven() {
    let store = FakeSandboxStore::new();
    store.insert(resuming_filesystem("sbx-1", FAR_PAST.to_owned()));

    let failing = Arc::new(unschedulable_adapter().with_delete_pod_error());
    reconcile("default", "sbx-1", ctx(&store, failing))
        .await
        .expect("a failed re-park delete does not fail the reconcile");
    let parked = store
        .peek("sbx-1")
        .expect("present")
        .status
        .expect("status");
    assert_eq!(parked.phase, SandboxPhase::Paused);
    assert!(
        parked.pod_ref.is_some(),
        "the delete failed, so the Pod survives"
    );
    assert!(parked.condition_is_true(RESUME_BLOCKED_CONDITION));
    let parked_at = parked.resume_parked_at.clone();

    let healthy = Arc::new(FakeRuntimeAdapter::new("fake"));
    reconcile("default", "sbx-1", ctx(&store, healthy.clone()))
        .await
        .expect("re-drive succeeds");
    let after = store
        .peek("sbx-1")
        .expect("present")
        .status
        .expect("status");
    assert_eq!(after.phase, SandboxPhase::Paused);
    assert!(after.pod_ref.is_none());
    assert_eq!(healthy.deleted_pods(), vec!["sbx-1-pod".to_owned()]);
    assert_eq!(
        after.resume_parked_at, parked_at,
        "the re-drive keeps the park instant"
    );
}

/// A failed re-park delete, then a fresh `/connect` (activity newer than the
/// park), then the next reconcile: the surviving Pod's delete is re-driven
/// first, and only the pass after that starts the new resume.
#[tokio::test(flavor = "current_thread")]
async fn redrive_outranks_a_fresh_connect_after_a_failed_repark_delete() {
    let store = FakeSandboxStore::new();
    store.insert(resuming_filesystem("sbx-1", FAR_PAST.to_owned()));
    let failing = Arc::new(unschedulable_adapter().with_delete_pod_error());
    reconcile("default", "sbx-1", ctx(&store, failing))
        .await
        .expect("a failed re-park delete does not fail the reconcile");

    // Simulate `/connect`: activity stamped after the park.
    let mut s = store.peek("sbx-1").expect("present");
    s.status.as_mut().expect("status").last_activity_timestamp =
        Some((Utc::now() + chrono::Duration::seconds(1)).to_rfc3339());
    store.insert(s);

    let healthy = Arc::new(FakeRuntimeAdapter::new("fake"));
    reconcile("default", "sbx-1", ctx(&store, healthy.clone()))
        .await
        .expect("re-drive succeeds");
    let after = store
        .peek("sbx-1")
        .expect("present")
        .status
        .expect("status");
    assert_eq!(
        after.phase,
        SandboxPhase::Paused,
        "cleanup first, not a resume"
    );
    assert!(after.pod_ref.is_none());
    assert_eq!(healthy.deleted_pods(), vec!["sbx-1-pod".to_owned()]);

    reconcile("default", "sbx-1", ctx(&store, healthy))
        .await
        .expect("fresh resume");
    let resumed = store
        .peek("sbx-1")
        .expect("present")
        .status
        .expect("status");
    assert_eq!(resumed.phase, SandboxPhase::Resuming);
}

/// Design A5: after a re-park, `desiredPhase=Running` alone does not resume
/// again. Fresher activity (what `/connect` stamps) allows one new attempt, and
/// that attempt arms a fresh resume clock (A1).
#[tokio::test(flavor = "current_thread")]
async fn reparked_sandbox_waits_for_fresh_activity_before_resuming() {
    let store = FakeSandboxStore::new();
    store.insert(resuming_filesystem("sbx-1", FAR_PAST.to_owned()));
    let adapter = Arc::new(unschedulable_adapter());

    reconcile("default", "sbx-1", ctx(&store, adapter.clone()))
        .await
        .expect("re-park");
    assert_eq!(
        store
            .peek("sbx-1")
            .expect("present")
            .status
            .expect("status")
            .phase,
        SandboxPhase::Paused
    );

    reconcile("default", "sbx-1", ctx(&store, adapter.clone()))
        .await
        .expect("idle pass");
    let idle = store
        .peek("sbx-1")
        .expect("present")
        .status
        .expect("status");
    assert_eq!(
        idle.phase,
        SandboxPhase::Paused,
        "no resume without fresh activity"
    );
    assert!(idle.pod_ref.is_none());

    // Simulate `/connect`: activity stamped after the park.
    let mut s = store.peek("sbx-1").expect("present");
    s.status.as_mut().expect("status").last_activity_timestamp =
        Some((Utc::now() + chrono::Duration::seconds(1)).to_rfc3339());
    store.insert(s);

    reconcile("default", "sbx-1", ctx(&store, adapter))
        .await
        .expect("fresh resume");
    let resumed = store
        .peek("sbx-1")
        .expect("present")
        .status
        .expect("status");
    assert_eq!(resumed.phase, SandboxPhase::Resuming);
    assert!(resumed.pod_ref.is_some());
    assert_ne!(resumed.resume_last_attempt.as_deref(), Some(FAR_PAST));
}

/// Seed a `Resuming` sandbox carrying every capacity breadcrumb.
fn resuming_with_capacity_state(snapshot_mode: bool) -> Sandbox {
    let mut s = resuming_filesystem("sbx-1", Utc::now().to_rfc3339());
    if snapshot_mode {
        s.spec.persistence_mode = None;
        s.status.as_mut().expect("status").snapshot_ref =
            Some("s3://sandbawks/sbx-1/manifest.json".into());
    }
    let st = s.status.as_mut().expect("status");
    st.resume_parked_at = Some(FAR_PAST.to_owned());
    st.capacity_evicted_member = Some("sbx-p-0".to_owned());
    st.conditions = vec![
        cond(RESUME_BLOCKED_CONDITION, "True"),
        cond(AWAITING_CAPACITY_CONDITION, "True"),
    ];
    s
}

/// Promote a seeded sandbox and assert every capacity breadcrumb is gone.
async fn assert_promotion_clears_capacity_state(snapshot_mode: bool) {
    let store = FakeSandboxStore::new();
    store.insert(resuming_with_capacity_state(snapshot_mode));

    // Scheduled, Ready and serving: the pre-trigger probe yields `PodReady`
    // directly, bypassing the filesystem resume probe's re-park/await logic.
    let adapter = Arc::new(FakeRuntimeAdapter::new("fake").with_scheduled_node("node-a"));
    reconcile("default", "sbx-1", ctx(&store, adapter))
        .await
        .expect("promotion");

    let st = store
        .peek("sbx-1")
        .expect("present")
        .status
        .expect("status");
    assert_eq!(st.phase, SandboxPhase::Running);
    assert!(!st.condition_is_true(RESUME_BLOCKED_CONDITION));
    assert!(!st.condition_is_true(AWAITING_CAPACITY_CONDITION));
    assert_eq!(st.resume_parked_at, None);
    assert_eq!(st.capacity_evicted_member, None);
}

/// A successful filesystem-mode promotion clears `ResumeBlocked`,
/// `AwaitingCapacity`, `resumeParkedAt` and `capacityEvictedMember`, including
/// when the Pod goes straight to Ready with `AwaitingCapacity=True` still set.
#[tokio::test(flavor = "current_thread")]
async fn promotion_to_running_clears_resume_capacity_state() {
    assert_promotion_clears_capacity_state(false).await;
}

/// The same clearing on the snapshot-mode promotion path.
#[tokio::test(flavor = "current_thread")]
async fn snapshot_promotion_to_running_clears_resume_capacity_state() {
    assert_promotion_clears_capacity_state(true).await;
}
