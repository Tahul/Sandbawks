# Resume Unschedulable Capacity Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** If a resume Pod can't be scheduled, the sandbox no longer waits in `Resuming` forever. After a bounded wait it goes back to `Paused`. Its data stays intact, a `ResumeBlocked` condition explains why, and nothing resumes it again until the client connects. While the resume waits, the controller frees one slot by deleting an unclaimed member of the sandbox's own warm pool, and the pool holds its refills until the waiting sandbox clears.

**Architecture:**
- **Pure decision logic.** Small clock-injected functions in `reconcile.rs` make the decisions:
  - the deadline anchor
  - the Unschedulable verdict
  - re-park stamping
  - the re-drive probe
  - the A5 resume gate
  - clearing on promotion

  Two further pure pieces live elsewhere:
  - `capacity_eviction.rs` (new) picks the eviction candidate.
  - `warm_pool.rs` decides the refill hold.
- **Async glue.** The async code only reads state, calls the pure functions, and patches status. The existing invariant #1 still holds: status is patched before any side effect.
- **State machine.** One new edge, `(Resuming, ResumeUnschedulable) -> (Paused, ReparkUnschedulable)`, plus a re-drive self-loop, `(Paused, ResumeUnschedulable) -> (Paused, ReparkUnschedulable)`, for a re-park whose Pod delete failed.
- **Eviction safety.** Evictions go through a new `SandboxStore::delete_if_unchanged`, a delete with a `resourceVersion` precondition, so a claim that lands mid-eviction makes the delete fail with 409. The delete is foreground, and claims skip members whose deletion has started. Each resuming sandbox has at most one eviction in flight, judged from members' `deletionTimestamp`, not from bookkeeping. Concurrent resumes in one pool may each evict one member, because each needs its own slot.

**Tech Stack:** Rust workspace (`sandbawks-types`, `sandbawks-controller`, `sandbawks-api`), kube-rs 0.97 (`kube::api::{DeleteParams, ListParams, Preconditions}`), k8s-openapi, chrono, thiserror, async-trait, tokio tests, proptest. Gates: `just check` (fmt-check, clippy `-D warnings`, `cargo test --workspace --all-targets`) and the CI CRD drift check (`cargo run -p sandbawks-types --bin crdgen -- deploy/crds` must produce no diff).

**Run every command from the repository root.** Line numbers are as of the base commit. Earlier tasks shift later line numbers, so find each edit by the quoted anchor text.

**Deviations from the design doc. These are intentional, so state them in the PR description.**
1. **Re-park delete failure.** The design says "Re-park `delete_pod` failure: return the error so the reconcile retries; the phase transition is only committed on success (existing invariant)."
   - The real invariant #1 is the reverse: `reconcile` patches the next phase **before** `dispatch` runs.
   - This plan keeps invariant #1. It stamps `ResumeBlocked` and `resumeParkedAt` before the patch.
   - It adds a re-drive: a `Paused` sandbox with `ResumeBlocked=True`, `resumeParkedAt` set and a surviving `podRef` re-emits `ResumeUnschedulable`. The self-loop edge then re-runs the idempotent delete.
2. **"Bound to a node that satisfies the resume Pod's `nodeSelector`."** The controller has no Node read path. This plan approximates the check as: the candidate has `status.assignedNode`, and the resuming sandbox's `spec.nodeSelector` is a subset of the candidate's `spec.nodeSelector`.
3. **`podStatus` is cleared on re-park.** For that clear to reach the apiserver, `podStatus` joins the merge-patch null-injection list. This also fixes a latent bug: an existing projection clear never cleared it on a real apiserver.
4. **The envd proxy skips its silent park for a resume-blocked `Paused` sandbox.** `NotReady::can_serve_within_silent_window` returns `false` for it, so the "no capacity" notice is sent immediately.

---

## File structure

| File | Responsibility |
|---|---|
| `crates/sandbawks-types/src/sandbox.rs` (modify) | New `SandboxStatus` fields `resume_parked_at` and `capacity_evicted_member`. Condition constants `RESUME_BLOCKED_CONDITION`, `AWAITING_CAPACITY_CONDITION` and `INSUFFICIENT_CAPACITY_REASON`. Helper `SandboxStatus::condition_is_true`. |
| `crates/sandbawks-types/src/lib.rs` (modify) | Re-export the constants. |
| `crates/sandbawks-types/tests/sandbox.rs` (modify) | Tests for serde, the helper and the CRD schema. |
| `deploy/crds/sandboxes.sandbawks.dev.yaml` (regenerate) | Status schema gains the two fields. |
| `crates/sandbawks-controller/src/state_machine.rs` (modify) | `Trigger::ResumeUnschedulable`, `Action::ReparkUnschedulable`, the two edges and the label. |
| `crates/sandbawks-controller/tests/state_machine_unit.rs` / `state_machine_properties.rs` (modify) | Edge tests, the fuzzed trigger and the self-loop exemption. |
| `crates/sandbawks-controller/src/sandbox_recovery_metrics.rs` (modify) | `RecoveryOutcome::ResumeReparked` and `CapacityEviction`. |
| `crates/sandbawks-controller/src/fake_adapter.rs` (modify) | A configurable `pod_status_summary`, a `delete_pod` recorder and a failure switch. |
| `crates/sandbawks-controller/tests/fake_adapter.rs` (modify) | Tests for the new fake behaviours. |
| `crates/sandbawks-controller/src/reconcile.rs` (modify) | The A1 stamp, A2 anchor, eviction-grace tunable, Unschedulable verdict and shared probe, re-park stamping and dispatch, re-drive probe, A5 gate, clearing on promotion and the capacity eviction glue. |
| `crates/sandbawks-controller/src/capacity_eviction.rs` (create) | Pure B1 logic: the pool owner lookup, candidate filter, the bound node-match requirement and ranking. |
| `crates/sandbawks-controller/src/lib.rs` (modify) | `pub mod capacity_eviction;` |
| `crates/sandbawks-controller/src/store.rs` (modify) | `StoreError::Conflict`, `SandboxStore::list_pool_members` and `delete_if_unchanged` (Kube and fake impls), plus a testable `status_merge_patch` with the null-injection list extended. |
| `crates/sandbawks-api/src/warm_claim.rs` (modify) | `claim_for` skips candidates whose deletion has started. |
| `crates/sandbawks-controller/src/warm_pool.rs` (modify) | `WarmPoolStore::list_owned`, `is_controlled_by`, `refill_held`, and the refill hold in `reconcile_pool`. |
| `crates/sandbawks-controller/tests/resume_capacity.rs` (create) | End-to-end reconcile tests for A1 to A5 and B1 to B3 against the fakes. |
| `crates/sandbawks-controller/tests/reconcile.rs`, `tests/restore_config.rs` (modify) | Update the two tests that relied on "Pending past deadline → recreate". |
| `crates/sandbawks-api/src/envd_cache.rs` (modify) | `resume_blocked` on `CachedSandbox` and `NotReady`. |
| `crates/sandbawks-api/src/routes/envd_proxy.rs` (modify) | The "no capacity" message. |
| `deploy/helm/sandbawks/values.yaml`, `deploy/helm/sandbawks/templates/controller-deployment.yaml` (modify) | `controller.restore.evictionGraceSeconds` and `SANDBAWKS_RESUME_EVICTION_GRACE_SECS`. |
| `site/src/content/docs/reference/helm-chart.md`, `site/src/content/docs/reference/custom-resources/sandbox.md` (modify) | Reference docs. |
| `changelog/20261203T120000Z-resume-unschedulable-capacity.md` (create) | Changelog entry. |

---

## Task 1: Status fields and condition constants in sandbawks-types

**Files:**
- Modify: `crates/sandbawks-types/src/sandbox.rs`. In `SandboxStatus` (lines 1672-1877), insert after `pub pod_status: Option<PodStatusSummary>,` (line 1873). Put the new items after the struct's closing `}` (line 1877).
- Modify: `crates/sandbawks-types/src/lib.rs`, the `pub use sandbox::{...}` block (lines 41-52).
- Modify: `crates/sandbawks-types/tests/sandbox.rs`. The imports are at lines 1-5; append the tests at the end (line 243).
- Regenerate: `deploy/crds/sandboxes.sandbawks.dev.yaml`.

- [ ] **Step 1: Write the failing tests.** In `crates/sandbawks-types/tests/sandbox.rs`, replace the import block (lines 1-5) with:

```rust
use kube::CustomResourceExt;
use sandbawks_types::{
    merge_egress_policies, NetworkPolicy, PersistenceMode, ResourceRequests, Sandbox,
    SandboxCondition, SandboxPhase, SandboxSpec, SandboxStatus, VolumeClaimSpec,
    VolumeClaimTemplate, VolumeClaimTemplateMetadata, AWAITING_CAPACITY_CONDITION,
    RESUME_BLOCKED_CONDITION,
};
```

Append at the end of the file:

```rust
#[test]
fn resume_capacity_status_fields_serialize_camel_case() {
    let status = SandboxStatus {
        resume_parked_at: Some("2026-12-03T00:00:00+00:00".into()),
        capacity_evicted_member: Some("sbx-p-1".into()),
        ..SandboxStatus::default()
    };
    let v = serde_json::to_value(&status).expect("status serializes");
    assert_eq!(v["resumeParkedAt"], "2026-12-03T00:00:00+00:00");
    assert_eq!(v["capacityEvictedMember"], "sbx-p-1");

    // Unset fields are omitted, like every other optional status field.
    let empty = serde_json::to_value(SandboxStatus::default()).expect("status serializes");
    assert!(empty.get("resumeParkedAt").is_none());
    assert!(empty.get("capacityEvictedMember").is_none());
}

#[test]
fn resume_capacity_condition_is_true_matches_type_and_status() {
    let mut status = SandboxStatus::default();
    assert!(!status.condition_is_true(RESUME_BLOCKED_CONDITION));

    status.conditions.push(SandboxCondition {
        kind: RESUME_BLOCKED_CONDITION.into(),
        status: "False".into(),
        reason: None,
        message: None,
        last_transition_time: None,
    });
    assert!(
        !status.condition_is_true(RESUME_BLOCKED_CONDITION),
        "a cleared (False) condition is not true"
    );

    status.conditions[0].status = "True".into();
    assert!(status.condition_is_true(RESUME_BLOCKED_CONDITION));
    assert!(
        !status.condition_is_true(AWAITING_CAPACITY_CONDITION),
        "only the named condition type matches"
    );
}

#[test]
fn resume_capacity_fields_in_crd_schema() {
    let crd = serde_json::to_string(&Sandbox::crd()).expect("CRD serializes");
    assert!(crd.contains("resumeParkedAt"), "status schema must carry resumeParkedAt");
    assert!(
        crd.contains("capacityEvictedMember"),
        "status schema must carry capacityEvictedMember"
    );
}
```

- [ ] **Step 2: Run the tests and watch them fail.**

```bash
cargo test -p sandbawks-types --test sandbox resume_capacity
```

Expected: a compile error with `unresolved imports sandbawks_types::AWAITING_CAPACITY_CONDITION, sandbawks_types::RESUME_BLOCKED_CONDITION`, `struct SandboxStatus has no field named resume_parked_at`, and `no method named condition_is_true`.

- [ ] **Step 3: Implement.** In `crates/sandbawks-types/src/sandbox.rs`, insert directly after `pub pod_status: Option<PodStatusSummary>,` (line 1873) and before the `/// Free-form conditions` doc comment:

```rust

    /// RFC 3339 instant the controller last re-parked this sandbox because its
    /// resume Pod could not be scheduled (resume-unschedulable design A4).
    ///
    /// While this is at or after [`Self::last_activity_timestamp`] the
    /// controller withholds a new resume, so a `desiredPhase=Running` sandbox
    /// doesn't loop through resumes that can't be placed. The API gateway's
    /// `/connect` stamps fresher activity, which allows exactly one new attempt.
    /// Cleared when a resume reaches `Running`.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub resume_parked_at: Option<String>,

    /// Name of the warm-pool member the controller deleted to free capacity
    /// for this sandbox's resume (resume-unschedulable design B3).
    ///
    /// While that member still exists, no further eviction runs for this
    /// resume. Cleared on promotion to `Running` and on re-park.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub capacity_evicted_member: Option<String>,
```

Directly after the closing `}` of `pub struct SandboxStatus` (line 1877), insert:

```rust

/// Condition type set to `"True"` when a resume was abandoned because no node
/// had capacity for the resume Pod and the sandbox went back to `Paused`
/// (resume-unschedulable design A4). Flipped to `"False"` on the next
/// successful promotion to `Running`.
pub const RESUME_BLOCKED_CONDITION: &str = "ResumeBlocked";

/// Condition type set to `"True"` while a resume Pod is `Unschedulable` and the
/// controller is trying to free capacity for it (design A3 and B). The owning
/// warm pool holds its refills while any sandbox it owns carries this
/// condition (design B4).
pub const AWAITING_CAPACITY_CONDITION: &str = "AwaitingCapacity";

/// Condition reason used on [`RESUME_BLOCKED_CONDITION`] and
/// [`AWAITING_CAPACITY_CONDITION`] when the scheduler reports no capacity.
pub const INSUFFICIENT_CAPACITY_REASON: &str = "InsufficientCapacity";

impl SandboxStatus {
    /// Whether `conditions` holds a condition of type `kind` with status
    /// `"True"`.
    ///
    /// The controller never removes a condition. It "clears" one by flipping
    /// its status to `"False"`, because an empty `conditions` array is skipped
    /// when serialized and a merge patch would then leave the old entries in
    /// place. So checking only for presence would be wrong.
    ///
    /// # Parameters
    ///
    /// - `kind`: the condition type to look up, for example
    ///   [`RESUME_BLOCKED_CONDITION`].
    ///
    /// # Returns
    ///
    /// `true` only when a condition of that type exists with status `"True"`.
    pub fn condition_is_true(&self, kind: &str) -> bool {
        self.conditions
            .iter()
            .any(|c| c.kind == kind && c.status == "True")
    }
}
```

In `crates/sandbawks-types/src/lib.rs`, replace the `pub use sandbox::{...};` block (lines 41-52) with:

```rust
pub use sandbox::{
    canonical_capability_name, clone_needs_guest_identity_reset, is_dns1123_label,
    is_kata_runtime_class, merge_egress_policies, merge_volume_claim_templates,
    resolve_effective_persistence_mode, validate_services, validate_volumes, vct_mount_path,
    ContainerCapabilities, ContainerSecurityContext, EmptyDirMedium, EmptyDirSource,
    EmptyDirVolume, InvalidServices, InvalidVolumes, NetworkPolicy, PersistenceMode,
    PodSecurityContext, PodStatusSummary, RestoreSource, Sandbox, SandboxCondition, SandboxPhase,
    SandboxSpec, SandboxStatus, ServiceReady, ServiceSpec, Toleration,
    UnsupportedContainerSecurityContext, UnsupportedPersistenceMode, VctMergeOutcome,
    VctSuppression, VctSuppressionReason, VolumeClaimSpec, VolumeClaimTemplate,
    VolumeClaimTemplateMetadata, VolumeClaimTemplatesPolicy, AWAITING_CAPACITY_CONDITION,
    INSUFFICIENT_CAPACITY_REASON, RESUME_BLOCKED_CONDITION,
};
```

- [ ] **Step 4: Run the tests and watch them pass, then regenerate the CRDs.**

```bash
cargo test -p sandbawks-types --test sandbox resume_capacity
cargo run -p sandbawks-types --bin crdgen -- deploy/crds
git diff --stat deploy/crds
```

Expected:
- All 3 tests pass.
- Only `deploy/crds/sandboxes.sandbawks.dev.yaml` changes. It gains `capacityEvictedMember` and `resumeParkedAt` (both `nullable: true`, `type: string`) under `status.properties`.

Then run `cargo test -p sandbawks-types`. Expected: it is green.

- [ ] **Step 5: Commit.**

```bash
cargo fmt --all
git add crates/sandbawks-types/src/sandbox.rs crates/sandbawks-types/src/lib.rs \
  crates/sandbawks-types/tests/sandbox.rs deploy/crds/sandboxes.sandbawks.dev.yaml
git commit -m "types: add resumeParkedAt, capacityEvictedMember and resume capacity conditions" \
  -m "Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

## Task 2: A1 resume stamp for filesystem resumes and A2 legacy anchor

**Files:**
- Modify: `crates/sandbawks-controller/src/reconcile.rs`:
  - `filesystem_resuming_trigger`: doc comment at lines 1588-1624, elapsed computation at lines 1639-1643.
  - `resuming_trigger`: elapsed computation at lines 1839-1847.
  - Add the helpers after `past_deadline` (lines 1901-1909).
  - `Action::CreatePod` dispatch arm: lines 3756-3797.
  - Test module imports: lines 4152-4161.
  - Filesystem resume tests: lines 5140-5240.
- Create: `crates/sandbawks-controller/tests/resume_capacity.rs`.

- [ ] **Step 1: Write the failing tests.**

In `crates/sandbawks-controller/src/reconcile.rs`, in `mod tests`, add `resume_wait_anchor` to the `use super::{...}` list (lines 4152-4161). `cargo fmt` re-sorts it. Then add the two tests below directly after `filesystem_resume_vanished_pod_fails` (ends at about line 5240):

```rust
    /// Design A2: a `Resuming` sandbox written before filesystem resumes stamped
    /// `resumeLastAttempt` measures its deadlines from `lastTransitionTime`, so
    /// a sandbox stuck before the upgrade recovers on the first reconcile.
    #[tokio::test]
    async fn filesystem_resume_without_last_attempt_measures_from_transition_time() {
        let now = created_at();
        let ctx = fs_resume_ctx();
        let mut sb = fs_resuming_sandbox(now, Duration::from_secs(5));
        let status = sb.status.as_mut().expect("status present");
        status.resume_last_attempt = None;
        status.last_transition_time = Some((now - chrono::Duration::seconds(600)).to_rfc3339());
        assert_eq!(
            super::filesystem_resuming_trigger(&ctx, &sb, "sbx-test", now).await,
            Some(Trigger::RestorePodLost),
            "the legacy anchor must make the readiness deadline measurable"
        );
    }

    #[test]
    fn resume_wait_anchor_prefers_last_attempt_then_transition_time() {
        let t1 = created_at();
        let t2 = t1 + chrono::Duration::seconds(60);
        let both = SandboxStatus {
            resume_last_attempt: Some(t2.to_rfc3339()),
            last_transition_time: Some(t1.to_rfc3339()),
            ..Default::default()
        };
        assert_eq!(resume_wait_anchor(&both), Some(t2));
        let legacy = SandboxStatus {
            last_transition_time: Some(t1.to_rfc3339()),
            ..Default::default()
        };
        assert_eq!(resume_wait_anchor(&legacy), Some(t1));
        let malformed = SandboxStatus {
            resume_last_attempt: Some("not-a-time".into()),
            last_transition_time: Some(t1.to_rfc3339()),
            ..Default::default()
        };
        assert_eq!(
            resume_wait_anchor(&malformed),
            Some(t1),
            "a malformed stamp counts as absent"
        );
        assert_eq!(resume_wait_anchor(&SandboxStatus::default()), None);
    }
```

Create `crates/sandbawks-controller/tests/resume_capacity.rs`:

```rust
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

    let st = store.peek("sbx-1").expect("present").status.expect("status");
    assert_eq!(st.phase, SandboxPhase::Resuming);
    assert!(
        st.resume_last_attempt.is_some(),
        "a filesystem resume must stamp resumeLastAttempt"
    );
    assert_eq!(st.resume_restart_count, 0, "a fresh resume resets the budget");
}
```

- [ ] **Step 2: Run the tests and watch them fail.**

```bash
cargo test -p sandbawks-controller --lib resume_wait_anchor
cargo test -p sandbawks-controller --test resume_capacity filesystem_resume_stamps
```

Expected:
- The first command fails to compile: `unresolved import super::resume_wait_anchor`.
- The second fails with `assertion failed: a filesystem resume must stamp resumeLastAttempt`.

- [ ] **Step 3: Implement.**

(a) Directly after `fn past_deadline` (ends at line 1909), add:

```rust

/// The instant the current resume started waiting. Every resume deadline
/// measures from it (resume-unschedulable design A1/A2).
///
/// Prefers `status.resumeLastAttempt`, which is stamped on every resume Pod
/// (re)creation in both persistence modes. A `Resuming` sandbox written before
/// filesystem resumes stamped that field has none, so the fallback is
/// `status.lastTransitionTime`, which the reconcile stamps when the sandbox
/// enters `Resuming`. A malformed timestamp counts as absent.
///
/// # Parameters
///
/// - `status`: the sandbox's observed status.
///
/// # Returns
///
/// The anchor instant, or `None` when neither field holds a valid RFC 3339
/// timestamp. The deadlines then can't fire.
fn resume_wait_anchor(status: &SandboxStatus) -> Option<DateTime<Utc>> {
    // A closure that captures nothing is `Copy` in Rust, so the same `parse`
    // can be handed to two `and_then` calls without cloning it.
    let parse = |ts: &str| {
        DateTime::parse_from_rfc3339(ts)
            .ok()
            .map(|dt| dt.with_timezone(&Utc))
    };
    status
        .resume_last_attempt
        .as_deref()
        .and_then(parse)
        .or_else(|| status.last_transition_time.as_deref().and_then(parse))
}

/// Time the current resume has been waiting at `now`, measured from
/// [`resume_wait_anchor`].
///
/// # Parameters
///
/// - `status`: the sandbox's observed status.
/// - `now`: the reconcile's single wall-clock read.
///
/// # Returns
///
/// `None` when no anchor exists. The result can be negative under clock skew;
/// [`past_deadline`] treats that as "not yet".
fn resume_elapsed(status: &SandboxStatus, now: DateTime<Utc>) -> Option<chrono::Duration> {
    resume_wait_anchor(status).map(|anchor| now.signed_duration_since(anchor))
}
```

(b) In `resuming_trigger`, replace the comment and `let elapsed = status.resume_last_attempt ... ;` block (lines 1839-1847) with:

```rust
    // Time the current restore Pod has been waiting. Both the schedule and the
    // readiness deadline measure from it. The anchor is the last (re)creation
    // attempt, or `lastTransitionTime` for a sandbox written before that stamp
    // existed (design A2).
    let elapsed = resume_elapsed(status, now);
```

(c) In `filesystem_resuming_trigger`, replace the `let elapsed = status.resume_last_attempt ... ;` block (lines 1639-1643) with:

```rust
    let elapsed = resume_elapsed(status, now);
```

Then replace the wrong doc paragraph (lines 1608-1611, starting `/// The \`resume_last_attempt\` anchor is stamped on the resume edge`) with:

```rust
/// The deadline anchor is [`resume_wait_anchor`]: `resumeLastAttempt`, which
/// the `Paused → Resuming` edge stamps in `Action::CreatePod` for filesystem
/// resumes (design A1), or `lastTransitionTime` for a sandbox that entered
/// `Resuming` before that stamp existed (design A2). In priority order:
```

(d) In the `Action::CreatePod` dispatch arm, directly after `validate_filesystem_restore_source(ctx, namespace, sandbox).await?;` (line 3764), insert:

```rust
            // Design A1: a filesystem resume (`Paused → Resuming`) runs this arm,
            // not `CreateRestorePod`. Arm the resume clock and reset the
            // per-resume budget exactly as `CreateRestorePod` does, so the
            // schedule and readiness deadlines in `filesystem_resuming_trigger`
            // measure from a real instant. `sandbox` still holds the
            // *pre-transition* phase: the invariant-#1 patch only changed
            // `new_status`.
            if current_phase(sandbox) == SandboxPhase::Paused {
                new_status.resume_restart_count = 0;
                new_status.resume_last_attempt = Some(now.to_rfc3339());
            }
```

- [ ] **Step 4: Run the tests and watch them pass.**

```bash
cargo test -p sandbawks-controller --lib resume_wait_anchor
cargo test -p sandbawks-controller --lib filesystem_resume
cargo test -p sandbawks-controller --test resume_capacity
cargo test -p sandbawks-controller
```

Expected: all pass. The existing `filesystem_resume_*` and recovery tests are unchanged in behaviour.

- [ ] **Step 5: Commit.**

```bash
cargo fmt --all
git add crates/sandbawks-controller/src/reconcile.rs crates/sandbawks-controller/tests/resume_capacity.rs
git commit -m "controller: arm resume clock for filesystem resumes and fall back to lastTransitionTime" \
  -m "Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

## Task 3: Trigger, Action, state-machine edges and the re-park dispatch arm

**Files:**
- Modify: `crates/sandbawks-controller/src/state_machine.rs`:
  - `Trigger`: insert before `/// Any unrecoverable error during pod creation, pause, or resume.` (line ~257).
  - `Action`: insert before the `/// Record an unrecoverable failure` doc of `RecordFailure` (line ~347).
  - `label()`: lines 367-382.
  - Paused edges: line 523.
  - Resuming edges: line 549.
- Modify: `crates/sandbawks-controller/src/sandbox_recovery_metrics.rs`: enum at lines 56-71, `label()` at lines 75-82, test at lines 129-143.
- Modify: `crates/sandbawks-controller/src/reconcile.rs`:
  - `phase_transition_event`: insert before the `Trigger::Failure { reason, message } => (` arm (line 3174).
  - `dispatch`: insert after the `Action::GcOrphanedPod` arm (ends at about line 4132).
  - Event tests: near line 5440.
- Modify: `crates/sandbawks-controller/tests/state_machine_unit.rs` (append after line 428) and `crates/sandbawks-controller/tests/state_machine_properties.rs` (`any_trigger` at lines 33-58, `no_self_loops` at lines 136-175).

- [ ] **Step 1: Write the failing tests.** Append to `crates/sandbawks-controller/tests/state_machine_unit.rs`:

```rust

#[test]
fn resuming_resume_unschedulable_reparks_in_both_modes() {
    // Design A4: an unschedulable resume returns to `Paused` in either mode.
    for mode in [SNAP, FS] {
        let r = transition(
            SandboxPhase::Resuming,
            Trigger::ResumeUnschedulable {
                message: "0/1 nodes are available: 1 Insufficient cpu.".into(),
            },
            mode,
        );
        assert_eq!(
            r,
            Some((SandboxPhase::Paused, Action::ReparkUnschedulable)),
            "mode {mode:?}"
        );
    }
}

#[test]
fn paused_resume_unschedulable_redrives_the_repark() {
    // Re-drive self-loop: a re-park whose Pod delete failed re-runs the delete.
    for mode in [SNAP, FS] {
        let r = transition(
            SandboxPhase::Paused,
            Trigger::ResumeUnschedulable {
                message: "re-drive".into(),
            },
            mode,
        );
        assert_eq!(r, Some((SandboxPhase::Paused, Action::ReparkUnschedulable)));
    }
}

#[test]
fn resuming_pause_requested_is_still_absent_with_unschedulable_edge() {
    for mode in [SNAP, FS] {
        assert_eq!(
            transition(SandboxPhase::Resuming, Trigger::PauseRequested, mode),
            None
        );
    }
}

#[test]
fn repark_unschedulable_action_label_is_stable() {
    assert_eq!(Action::ReparkUnschedulable.label(), "repark_unschedulable");
}
```

In `crates/sandbawks-controller/tests/state_machine_properties.rs`:
- In `any_trigger()`, insert before the `"[a-z]{1,16}".prop_map(|message| Trigger::Failure {` arm:

```rust
        "[a-z]{1,16}".prop_map(|message| Trigger::ResumeUnschedulable { message }),
```

- In the `no_self_loops` doc list, add item 6:

```rust
    /// 6. `(Paused, ResumeUnschedulable) -> Paused` — the re-park re-drive
    ///    re-runs the idempotent resume-Pod delete while the sandbox stays
    ///    `Paused` (resume-unschedulable design A4).
```

- In the `matches!` list, add after `| (SandboxPhase::Failed, Trigger::FailedPodOrphaned)`:

```rust
                        | (SandboxPhase::Paused, Trigger::ResumeUnschedulable { .. })
```

In `crates/sandbawks-controller/src/sandbox_recovery_metrics.rs`, at the end of `outcome_label_covers_every_variant` (after the `EvictionStateLost` assertion), add:

```rust
        assert_eq!(
            RecoveryOutcome::ResumeReparked.label(),
            "resume_reparked"
        );
```

In `crates/sandbawks-controller/src/reconcile.rs` `mod tests`, after `eviction_with_snapshot_yields_warning_with_detail`, add:

```rust
    #[test]
    fn resume_unschedulable_yields_warning_naming_the_cause() {
        let msg = "0/1 nodes are available: 1 Insufficient cpu.";
        let (ty, reason, note) = phase_transition_event(
            SandboxPhase::Resuming,
            SandboxPhase::Paused,
            &Trigger::ResumeUnschedulable {
                message: msg.into(),
            },
        );
        assert_eq!(ty, EventType::Warning);
        assert_eq!(reason, "ResumeUnschedulable");
        assert!(note.contains(msg), "note must carry the scheduler message; got: {note}");

        let (ty, reason, _) = phase_transition_event(
            SandboxPhase::Paused,
            SandboxPhase::Paused,
            &Trigger::ResumeUnschedulable {
                message: msg.into(),
            },
        );
        assert_eq!(ty, EventType::Warning);
        assert_eq!(reason, "ReparkCleanupRetried");
    }
```

- [ ] **Step 2: Run the tests and watch them fail.**

```bash
cargo test -p sandbawks-controller --test state_machine_unit unschedulable
```

Expected: a compile error with `no variant named ResumeUnschedulable found for enum Trigger` and `no variant named ReparkUnschedulable found for enum Action`.

- [ ] **Step 3: Implement.**

`state_machine.rs`, in `Trigger`, before `/// Any unrecoverable error during pod creation, pause, or resume.`:

```rust
    /// The resume Pod stayed unbound past the schedule deadline
    /// (resume-unschedulable design A3/A4), or a previous re-park left the Pod
    /// behind and its delete must be re-driven.
    ///
    /// Folds `Resuming` (and the `Paused` re-drive) into
    /// [`Action::ReparkUnschedulable`]: delete the Pod and wait in `Paused`
    /// with every piece of persisted state intact. `message` carries the
    /// scheduler's explanation (for example
    /// `0/3 nodes are available: 3 Insufficient cpu.`) for the `ResumeBlocked`
    /// condition and the Event. The state machine ignores it, as it ignores
    /// [`Self::Failure`]'s `message`.
    ResumeUnschedulable {
        /// Scheduler or controller explanation recorded on `ResumeBlocked`.
        message: String,
    },
```

In `Action`, directly before the `RecordFailure` doc comment:

```rust
    /// Re-park a resume that could not be scheduled (resume-unschedulable
    /// design A4): delete the resume Pod, clear its identity fields, and leave
    /// the sandbox `Paused` with its PVCs and `snapshotRef` intact. Running it
    /// against a Pod that is already gone is a no-op, which the
    /// `(Paused, ResumeUnschedulable)` re-drive relies on.
    ReparkUnschedulable,
```

In `Action::label()`, after `Self::GcOrphanedPod => "gc_orphaned_pod",`:

```rust
            Self::ReparkUnschedulable => "repark_unschedulable",
```

In `transition`, after `(Paused, KillRequested) => Some((Terminating, Action::Terminate)),`:

```rust
        // Resume-unschedulable design A4, re-drive: a re-park whose Pod delete
        // failed still committed `Paused` first (invariant #1). The reconcile
        // re-emits `ResumeUnschedulable` while a Pod survives, and this
        // self-loop re-runs the idempotent delete.
        (Paused, ResumeUnschedulable { .. }) => Some((Paused, Action::ReparkUnschedulable)),
```

After `(Resuming, PodReady) => Some((Running, Action::ResumeToRunning)),`:

```rust
        // Resume-unschedulable design A3/A4: the resume Pod stayed unbound past
        // the schedule deadline. Recreating it can't help, because placement
        // constraints are unchanged. Drop it and wait in `Paused`. Both
        // persistence modes take this edge. Nothing is staged before
        // `NodeAssigned`, so nothing is lost.
        (Resuming, ResumeUnschedulable { .. }) => Some((Paused, Action::ReparkUnschedulable)),
```

`sandbox_recovery_metrics.rs`, after the `EvictionStateLost,` variant:

```rust
    /// A `Resuming` Sandbox whose resume Pod could not be scheduled within the
    /// schedule deadline was re-parked to `Paused` with its state intact
    /// (resume-unschedulable design A4).
    ResumeReparked,
```

And in `label()`, after `Self::EvictionStateLost => "eviction_state_lost",`:

```rust
            Self::ResumeReparked => "resume_reparked",
```

`reconcile.rs`, in `phase_transition_event`, before the `Trigger::Failure { reason, message } => (` arm:

```rust
        Trigger::ResumeUnschedulable { message } => match from {
            // The re-drive self-loop: only the Pod delete is being retried.
            SandboxPhase::Paused => (
                EventType::Warning,
                "ReparkCleanupRetried",
                format!("Retrying deletion of the unschedulable resume Pod ({message})"),
            ),
            _ => (
                EventType::Warning,
                "ResumeUnschedulable",
                format!("Resume Pod could not be scheduled; sandbox re-parked ({message})"),
            ),
        },
```

In `dispatch`, after the closing `}` of the `Action::GcOrphanedPod => { ... }` arm:

```rust
        Action::ReparkUnschedulable => {
            // Resume-unschedulable design A4. The invariant-#1 patch already
            // committed `Paused` and the `ResumeBlocked` condition, so if the
            // delete below fails the sandbox stays parked with a surviving
            // Pod, and `repark_redrive_trigger` re-drives this arm on a later
            // pass.
            //
            // Count the committed `Resuming -> Paused` transition here, before
            // the fallible delete: `sandbox` is the pre-patch object, so only
            // the first dispatch observes `Resuming`. A failed delete must not
            // lose the count, because the re-drive observes `Paused` and is
            // deliberately not counted.
            if current_phase(sandbox) == SandboxPhase::Resuming {
                crate::sandbox_recovery_metrics::record_recovery(
                    crate::sandbox_recovery_metrics::RecoveryOutcome::ResumeReparked,
                );
            }
            // `delete_pod` treats a 404 as success and waits until the
            // apiserver confirms the Pod is gone.
            if let Some(pr) = new_status.pod_ref.as_deref().and_then(parse_pod_ref) {
                tracing::warn!(
                    sandbox = %name,
                    pod = %pr.name,
                    "deleting unschedulable resume Pod; re-parking Sandbox"
                );
                ctx.adapter.delete_pod(&pr).await?;
            }
            // Only the Pod's identity goes. PVCs, `snapshotRef` and every
            // other persisted field stay, so the next resume starts from the
            // same state.
            new_status.pod_ref = None;
            new_status.pod_uid = None;
            new_status.envd_address = None;
            new_status.assigned_node = None;
            new_status.pod_status = None;
            Ok(())
        }
```

> **Corrected (issue #84, 2026-12-03).** Two changes to the dispatch arm above, from review of PR #95. (1) The `ResumeReparked` increment moved from after `delete_pod` to before it. The original placement lost the count when the first `delete_pod` failed, because the re-drive observes `Paused` and the `Resuming` guard then skips it. Counting before the fallible delete counts the committed `Resuming -> Paused` transition once, and the re-drive stays uncounted. (2) The arm is now covered by direct dispatch tests in Task 3 (`repark_dispatch_table_phase_by_delete_outcome`, `repark_dispatch_without_pod_ref_is_harmless`, `repark_counted_once_when_first_delete_fails_and_retry_succeeds` in `reconcile.rs` `mod tests`), observed through the `#[cfg(test)]` `sandbox_recovery_metrics::test_counts` tally. Task 4 tests exercise the arm through the reconcile loop but need not re-prove the counter placement.

(No probe emits `ResumeUnschedulable` until Task 4.)

- [ ] **Step 4: Run the tests and watch them pass.**

```bash
cargo test -p sandbawks-controller --test state_machine_unit unschedulable
cargo test -p sandbawks-controller --test state_machine_properties
cargo test -p sandbawks-controller --lib resume_unschedulable_yields_warning
cargo test -p sandbawks-controller --lib outcome_label_covers_every_variant
```

Expected: all pass.

- [ ] **Step 5: Commit.**

```bash
cargo fmt --all
git add crates/sandbawks-controller/src/state_machine.rs \
  crates/sandbawks-controller/src/sandbox_recovery_metrics.rs \
  crates/sandbawks-controller/src/reconcile.rs \
  crates/sandbawks-controller/tests/state_machine_unit.rs \
  crates/sandbawks-controller/tests/state_machine_properties.rs
git commit -m "controller: add ResumeUnschedulable re-park edge and ReparkUnschedulable action" \
  -m "Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

## Task 4: Shared Unschedulable probe, pre-patch re-park stamping and the re-drive

**Files:**
- Modify: `crates/sandbawks-controller/src/fake_adapter.rs` (whole file, 312 lines): struct at lines 36-88, `new` at lines 94-106, impl at lines 222-312.
- Modify: `crates/sandbawks-controller/tests/fake_adapter.rs` (append after line 26).
- Modify: `crates/sandbawks-controller/src/reconcile.rs`:
  - Imports: lines 38-42.
  - Tunables: after line 98 and after `resume_ready_deadline` (lines 161-172).
  - Resuming probe arm: lines 860-871.
  - `derive_trigger` kill check: lines 1296-1299.
  - Pre-patch stamp: after line 1015.
  - `filesystem_resuming_trigger`: lines 1624-1652.
  - `resuming_trigger`: lines 1812-1899.
  - Test module imports and fs tests: lines 5140-5240.
- Modify: `crates/sandbawks-controller/tests/resume_capacity.rs`.
- Modify: `crates/sandbawks-controller/tests/reconcile.rs`: replace `restore_pod_pending_past_deadline_is_bounded_to_failed` (lines 2488-2546).
- Modify: `crates/sandbawks-controller/tests/restore_config.rs`: doc at lines 1-15, test body at lines 117-126.

- [ ] **Step 1: Write the failing fake-adapter tests.** Replace the imports of `crates/sandbawks-controller/tests/fake_adapter.rs` (lines 8-11) with:

```rust
use std::sync::Arc;

use sandbawks_controller::FakeRuntimeAdapter;
use sandbawks_types::{PodRef, PodStatusSummary, RuntimeAdapter};
```

Append:

```rust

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
```

- [ ] **Step 2: Run them and watch them fail.**

```bash
cargo test -p sandbawks-controller --test fake_adapter
```

Expected: a compile error with `no method named with_pod_status_summary`, `deleted_pods` and `with_delete_pod_error`.

- [ ] **Step 3: Implement the fake additions.** In `crates/sandbawks-controller/src/fake_adapter.rs`:
- Change line 12 to `use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};` followed by a new line `use std::sync::Mutex;`.
- Change the `sandbawks_types` import to:

```rust
use sandbawks_types::{
    PodReadiness, PodRef, PodStatusSummary, PodTerminationCause, RuntimeAdapter, RuntimeError,
    Sandbox,
};
```

Add these fields after `ensure_egress_fails: bool,` (line 87):

```rust
    /// Projection [`RuntimeAdapter::pod_status_summary`] returns. `None` (the
    /// default) matches the trait default. Set it to model a resume Pod the
    /// scheduler reports `Unschedulable`. Set via
    /// [`FakeRuntimeAdapter::with_pod_status_summary`].
    pod_status_summary: Option<PodStatusSummary>,
    /// Pod names passed to [`RuntimeAdapter::delete_pod`], in call order. Read
    /// via [`FakeRuntimeAdapter::deleted_pods`].
    deleted_pods: Mutex<Vec<String>>,
    /// When `true`, [`RuntimeAdapter::delete_pod`] returns an `Err` and records
    /// nothing. Set via [`FakeRuntimeAdapter::with_delete_pod_error`].
    delete_pod_fails: bool,
```

In `new`, after `ensure_egress_fails: false,` add:

```rust
            pod_status_summary: None,
            deleted_pods: Mutex::new(Vec::new()),
            delete_pod_fails: false,
```

After `with_ensure_egress_error` add:

```rust

    /// Make [`RuntimeAdapter::pod_status_summary`] report `summary` (for
    /// example a `Pending` Pod with reason `Unschedulable`).
    #[must_use]
    pub fn with_pod_status_summary(mut self, summary: PodStatusSummary) -> Self {
        self.pod_status_summary = Some(summary);
        self
    }

    /// Make [`RuntimeAdapter::delete_pod`] fail with a transient error, so a
    /// test can prove a failed re-park delete is re-driven.
    #[must_use]
    pub fn with_delete_pod_error(mut self) -> Self {
        self.delete_pod_fails = true;
        self
    }

    /// Names of the Pods [`RuntimeAdapter::delete_pod`] deleted, in call order.
    ///
    /// # Panics
    ///
    /// Panics only if a previous holder of the internal lock panicked (a test
    /// bug, not a runtime condition).
    pub fn deleted_pods(&self) -> Vec<String> {
        self.deleted_pods
            .lock()
            .expect("deleted_pods mutex poisoned")
            .clone()
    }
```

In the `impl RuntimeAdapter for FakeRuntimeAdapter` block, change the comment line `// \`create_pod\`, \`delete_pod\`, \`pause\`, \`resume\` inherit the` to `// \`create_pod\`, \`pause\`, \`resume\` inherit the`. Then add before `async fn ensure_egress_policy`:

```rust
    /// Records the Pod name and succeeds, unless
    /// [`with_delete_pod_error`](Self::with_delete_pod_error) armed a failure.
    async fn delete_pod(&self, pod_ref: &PodRef) -> Result<(), RuntimeError> {
        if self.delete_pod_fails {
            return Err(RuntimeError::Transient(
                "synthetic delete_pod failure (test)".into(),
            ));
        }
        self.deleted_pods
            .lock()
            .expect("deleted_pods mutex poisoned")
            .push(pod_ref.name.clone());
        Ok(())
    }

    /// Reports the configured projection (`None` by default).
    async fn pod_status_summary(
        &self,
        _pod_ref: &PodRef,
    ) -> Result<Option<PodStatusSummary>, RuntimeError> {
        Ok(self.pod_status_summary.clone())
    }
```

Run `cargo test -p sandbawks-controller --test fake_adapter`. Expected: it passes.

- [ ] **Step 4: Write the failing probe tests.**

**(a) reconcile.rs `mod tests`.**
- Extend the `sandbawks_types` import to `ResourceRequests, Sandbox, SandboxCondition, SandboxPhase, SandboxSpec, SandboxStatus, AWAITING_CAPACITY_CONDITION, INSUFFICIENT_CAPACITY_REASON, RESUME_BLOCKED_CONDITION`.
- Add `repark_redrive_trigger, stamp_repark, unschedulable_verdict, UnschedulableVerdict, DEFAULT_RESUME_SCHEDULE_DEADLINE` to `use super::{...}`.

Change `fs_resume_ctx` so the restore Pod is bound. The existing fs tests model a live, scheduled Pod:

```rust
            adapter: Arc::new(
                FakeRuntimeAdapter::new("fake")
                    .with_pod_terminated(false)
                    .with_scheduled_node("node-a"),
            ),
```

Update the four existing `filesystem_resuming_trigger` tests to the new signature:
- `filesystem_resume_past_deadline_recovers`
- `filesystem_resume_within_deadline_idles`
- `filesystem_resume_vanished_pod_fails`
- `filesystem_resume_without_last_attempt_measures_from_transition_time` (from Task 2)

In each:
- `let sb = ...` becomes `let mut sb = ...`.
- Each call becomes `super::filesystem_resuming_trigger(&ctx, "ns", &mut sb, "sbx-test", now).await.expect("probe ok")`.

The expected values are unchanged. Then add:

```rust
    #[test]
    fn unschedulable_verdict_waits_inside_grace() {
        let grace = Duration::from_secs(10);
        let deadline = Duration::from_secs(120);
        assert_eq!(
            unschedulable_verdict(Some(chrono::Duration::seconds(5)), true, grace, deadline),
            UnschedulableVerdict::Wait
        );
        assert_eq!(
            unschedulable_verdict(None, true, grace, deadline),
            UnschedulableVerdict::Wait,
            "no anchor: nothing is measurable, so never act"
        );
    }

    #[test]
    fn unschedulable_verdict_seeks_capacity_between_grace_and_deadline() {
        let grace = Duration::from_secs(10);
        let deadline = Duration::from_secs(120);
        assert_eq!(
            unschedulable_verdict(Some(chrono::Duration::seconds(30)), true, grace, deadline),
            UnschedulableVerdict::SeekCapacity
        );
        assert_eq!(
            unschedulable_verdict(Some(chrono::Duration::seconds(30)), false, grace, deadline),
            UnschedulableVerdict::Wait,
            "an unbound Pod the scheduler has not called Unschedulable just waits"
        );
    }

    #[test]
    fn unschedulable_verdict_reparks_past_deadline_regardless_of_reason() {
        let grace = Duration::from_secs(10);
        let deadline = Duration::from_secs(120);
        assert_eq!(
            unschedulable_verdict(Some(chrono::Duration::seconds(120)), true, grace, deadline),
            UnschedulableVerdict::Repark
        );
        assert_eq!(
            unschedulable_verdict(Some(chrono::Duration::seconds(121)), false, grace, deadline),
            UnschedulableVerdict::Repark
        );
    }

    #[test]
    fn stamp_repark_sets_blocked_and_clears_capacity_bookkeeping() {
        let now = created_at();
        let mut status = SandboxStatus {
            capacity_evicted_member: Some("sbx-p-0".into()),
            conditions: vec![SandboxCondition {
                kind: AWAITING_CAPACITY_CONDITION.into(),
                status: "True".into(),
                reason: Some(INSUFFICIENT_CAPACITY_REASON.into()),
                message: None,
                last_transition_time: None,
            }],
            ..Default::default()
        };
        stamp_repark(&mut status, "0/1 nodes are available: 1 Insufficient cpu.", now);
        assert!(status.condition_is_true(RESUME_BLOCKED_CONDITION));
        assert!(!status.condition_is_true(AWAITING_CAPACITY_CONDITION));
        let blocked = status
            .conditions
            .iter()
            .find(|c| c.kind == RESUME_BLOCKED_CONDITION)
            .expect("ResumeBlocked present");
        assert_eq!(blocked.reason.as_deref(), Some(INSUFFICIENT_CAPACITY_REASON));
        assert!(blocked
            .message
            .as_deref()
            .is_some_and(|m| m.contains("Insufficient cpu")));
        assert_eq!(status.resume_parked_at, Some(now.to_rfc3339()));
        assert_eq!(status.capacity_evicted_member, None);
    }

    #[test]
    fn repark_redrive_fires_only_for_parked_sandbox_with_surviving_pod() {
        let now = created_at();
        let mut sb = sandbox_with(0, false, Some(now));
        let mut status = SandboxStatus {
            phase: SandboxPhase::Paused,
            pod_ref: Some("ns/sbx-test-pod".into()),
            ..Default::default()
        };
        sb.status = Some(status.clone());
        assert_eq!(
            repark_redrive_trigger(&sb),
            None,
            "an ordinary paused sandbox (even with a stale pod_ref) is never re-driven"
        );
        stamp_repark(&mut status, "no capacity", now);
        sb.status = Some(status.clone());
        assert!(matches!(
            repark_redrive_trigger(&sb),
            Some(Trigger::ResumeUnschedulable { .. })
        ));
        status.pod_ref = None;
        sb.status = Some(status);
        assert_eq!(repark_redrive_trigger(&sb), None, "nothing left to delete");
    }

    /// Design A3 in filesystem mode: an unbound resume Pod past the schedule
    /// deadline re-parks. Before this change filesystem resumes had no
    /// schedule deadline at all.
    #[tokio::test]
    async fn filesystem_resume_unbound_past_schedule_deadline_reparks() {
        use crate::FakeRuntimeAdapter;
        let now = created_at();
        let mut ctx = fs_resume_ctx();
        // Live but never bound to a node.
        ctx.adapter =
            std::sync::Arc::new(FakeRuntimeAdapter::new("fake").with_pod_terminated(false));
        let mut sb = fs_resuming_sandbox(
            now,
            DEFAULT_RESUME_SCHEDULE_DEADLINE + Duration::from_secs(30),
        );
        let got = super::filesystem_resuming_trigger(&ctx, "ns", &mut sb, "sbx-test", now)
            .await
            .expect("probe ok");
        assert!(
            matches!(got, Some(Trigger::ResumeUnschedulable { .. })),
            "got {got:?}"
        );
    }
```

**(b)** In `crates/sandbawks-controller/tests/resume_capacity.rs`, replace the import block with:

```rust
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
```

Append these helpers after `ctx`:

```rust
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

/// `anchor` seconds in the past, as RFC 3339.
fn seconds_ago(secs: i64) -> String {
    (Utc::now() - chrono::Duration::seconds(secs)).to_rfc3339()
}
```

Append these tests:

```rust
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

    let st = store.peek("sbx-1").expect("present").status.expect("status");
    assert_eq!(st.phase, SandboxPhase::Paused);
    assert!(st.pod_ref.is_none() && st.envd_address.is_none() && st.assigned_node.is_none());
    assert!(st.pod_status.is_none(), "the stale Pending projection is dropped");
    assert!(st.resume_parked_at.is_some());
    let blocked = st
        .conditions
        .iter()
        .find(|c| c.kind == RESUME_BLOCKED_CONDITION)
        .expect("ResumeBlocked recorded");
    assert_eq!(blocked.status, "True");
    assert_eq!(blocked.reason.as_deref(), Some(INSUFFICIENT_CAPACITY_REASON));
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

    let st = store.peek("sbx-1").expect("present").status.expect("status");
    assert_eq!(st.phase, SandboxPhase::Resuming);
    assert!(st.condition_is_true(AWAITING_CAPACITY_CONDITION));
    assert!(st.pod_ref.is_some());
    assert!(adapter.deleted_pods().is_empty());
}

/// Inside the eviction grace nothing is recorded yet.
#[tokio::test(flavor = "current_thread")]
async fn unschedulable_resume_inside_grace_just_waits() {
    let store = FakeSandboxStore::new();
    store.insert(resuming_filesystem("sbx-1", seconds_ago(2)));

    reconcile("default", "sbx-1", ctx(&store, Arc::new(unschedulable_adapter())))
        .await
        .expect("reconcile succeeds");

    let st = store.peek("sbx-1").expect("present").status.expect("status");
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
    s.status.as_mut().expect("status").conditions =
        vec![cond(AWAITING_CAPACITY_CONDITION, "True")];
    store.insert(s);
    let adapter = Arc::new(
        FakeRuntimeAdapter::new("fake")
            .with_pod_ready(false)
            .with_scheduled_node("node-a"),
    );

    reconcile("default", "sbx-1", ctx(&store, adapter))
        .await
        .expect("reconcile succeeds");

    let st = store.peek("sbx-1").expect("present").status.expect("status");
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
    let parked = store.peek("sbx-1").expect("present").status.expect("status");
    assert_eq!(parked.phase, SandboxPhase::Paused);
    assert!(parked.pod_ref.is_some(), "the delete failed, so the Pod survives");
    assert!(parked.condition_is_true(RESUME_BLOCKED_CONDITION));
    let parked_at = parked.resume_parked_at.clone();

    let healthy = Arc::new(FakeRuntimeAdapter::new("fake"));
    reconcile("default", "sbx-1", ctx(&store, healthy.clone()))
        .await
        .expect("re-drive succeeds");
    let after = store.peek("sbx-1").expect("present").status.expect("status");
    assert_eq!(after.phase, SandboxPhase::Paused);
    assert!(after.pod_ref.is_none());
    assert_eq!(healthy.deleted_pods(), vec!["sbx-1-pod".to_owned()]);
    assert_eq!(after.resume_parked_at, parked_at, "the re-drive keeps the park instant");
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
    let after = store.peek("sbx-1").expect("present").status.expect("status");
    assert_eq!(after.phase, SandboxPhase::Paused, "cleanup first, not a resume");
    assert!(after.pod_ref.is_none());
    assert_eq!(healthy.deleted_pods(), vec!["sbx-1-pod".to_owned()]);

    reconcile("default", "sbx-1", ctx(&store, healthy))
        .await
        .expect("fresh resume");
    let resumed = store.peek("sbx-1").expect("present").status.expect("status");
    assert_eq!(resumed.phase, SandboxPhase::Resuming);
}
```

**(c)** In `crates/sandbawks-controller/tests/reconcile.rs`, replace the whole `restore_pod_pending_past_deadline_is_bounded_to_failed` test (lines 2487-2546, from its `#[tokio::test(flavor = "current_thread")]` attribute through its closing `}`) with:

```rust
#[tokio::test(flavor = "current_thread")]
async fn restore_pod_pending_past_deadline_reparks_instead_of_recreating() {
    // Resume-unschedulable design A3/A4: a restore Pod no node can place is no
    // longer recreated. Placement constraints are unchanged, so a recreate
    // couldn't fit either. Past the schedule deadline the sandbox returns to
    // `Paused` with its snapshot intact and no retry spent.
    let store = FakeSandboxStore::new();
    store.insert(resuming_mid_restore("sbx-1", 0));
    let jobs = FakeSnapshotJobStore::new();
    // Never scheduled, never Ready: always Pending.
    let adapter = Arc::new(FakeRuntimeAdapter::new("fake").with_pod_ready(false));

    reconcile(
        "default",
        "sbx-1",
        ctx(store.clone(), adapter.clone(), jobs.clone()),
    )
    .await
    .unwrap();

    let s = store.peek("sbx-1").unwrap().status.unwrap();
    assert_eq!(s.phase, SandboxPhase::Paused);
    assert_eq!(s.resume_restart_count, 0, "a re-park spends no retry");
    assert_eq!(
        s.snapshot_ref.as_deref(),
        Some("s3://sandbawks/sbx-1/manifest.json"),
        "the snapshot survives the re-park"
    );
    assert!(s.pod_ref.is_none());
    assert!(s
        .conditions
        .iter()
        .any(|c| c.kind == "ResumeBlocked" && c.status == "True"));
    assert_eq!(adapter.deleted_pods(), vec!["sbx-1-old".to_owned()]);
}
```

> **Corrected (issue #85, 2026-12-03).** Replacing the test in (c) leaves the `rewind_resume_anchor` helper in `tests/reconcile.rs` with no caller, and `just check` (clippy `-D warnings`) rejects dead code. Delete that helper (and its doc comment) in the same edit. `tests/restore_config.rs` keeps its own copy, which stays in use.

**(d)** In `crates/sandbawks-controller/tests/restore_config.rs`, this test now drives the deadline-independent "restore Pod went terminal" recovery. Make these edits:
- Replace doc lines 7-10 (from `//! test closes the wiring gap` through `//! *overridden* number of restarts — not the default 5.`) with:

```rust
//! test closes the wiring gap the deploy phase owns: it overrides the budget via
//! env, then drives a restore Pod that keeps going terminal and asserts the
//! Sandbox folds to `Failed (ResumeExhausted)` after the *overridden* number of
//! restarts — not the default 5. (A Pod that merely stays unscheduled no longer
//! spends retries: it re-parks, see `tests/resume_capacity.rs`.)
```

- Delete lines 117-119 (the schedule-deadline comment and `std::env::set_var("SANDBAWKS_RESUME_SCHEDULE_DEADLINE_SECS", "1");`).
- Replace lines 124-126 with:

```rust
    // The restore Pod goes terminal on every pass, so each pass spends one retry
    // through the deadline-independent "restore Pod went terminal" recovery.
    let adapter = Arc::new(
        FakeRuntimeAdapter::new("fake")
            .with_pod_terminated(true)
            .with_pod_ready(false),
    );
```

- On line 148, change the assertion message `"each Pending-past-deadline pass spends exactly one retry"` to `"each terminal-Pod pass spends exactly one retry"`.

- [ ] **Step 5: Run the tests and watch them fail.**

```bash
cargo test -p sandbawks-controller --lib unschedulable
cargo test -p sandbawks-controller --test resume_capacity
```

Expected:
- The first command fails to compile: `cannot find function unschedulable_verdict` and `stamp_repark`, and `filesystem_resuming_trigger` takes 4 arguments but 5 were supplied.
- The second command compiles, then fails. `filesystem_resume_unschedulable_past_deadline_reparks` fails on `assertion left == right` with left `Resuming` (today `RestorePodLost` recreates the Pod). `unschedulable_resume_past_grace_sets_awaiting_capacity` also fails.

- [ ] **Step 6: Implement the probe.** In `crates/sandbawks-controller/src/reconcile.rs`:

(a) Imports (lines 38-42) become:

```rust
use sandbawks_types::{
    merge_volume_claim_templates, PersistenceMode, PodRef, PodTerminationCause, RestorePlacement,
    RestoreSource, RuntimeAdapter, Sandbox, SandboxCondition, SandboxPhase, SandboxStatus,
    SnapshotJob, SnapshotJobMode, SnapshotJobPhase, SnapshotJobSpec, VctSuppression,
    AWAITING_CAPACITY_CONDITION, INSUFFICIENT_CAPACITY_REASON, RESUME_BLOCKED_CONDITION,
};
```

(b) After `const RESUME_READY_DEADLINE_SECS_ENV: &str = ...;` (line 98), add:

```rust

/// Default for how long a resume Pod the scheduler reports `Unschedulable` waits
/// before the controller tries to free capacity from the sandbox's own warm
/// pool (resume-unschedulable design A3/B). Overridable via
/// [`RESUME_EVICTION_GRACE_SECS_ENV`]; read once through
/// [`resume_eviction_grace`].
const DEFAULT_RESUME_EVICTION_GRACE: Duration = Duration::from_secs(10);

/// Env var overriding [`DEFAULT_RESUME_EVICTION_GRACE`], in whole seconds.
/// Surfaced through Helm as `controller.restore.evictionGraceSeconds`.
const RESUME_EVICTION_GRACE_SECS_ENV: &str = "SANDBAWKS_RESUME_EVICTION_GRACE_SECS";
```

After `fn resume_ready_deadline()` add:

```rust

/// The effective eviction grace: [`RESUME_EVICTION_GRACE_SECS_ENV`] or
/// [`DEFAULT_RESUME_EVICTION_GRACE`]. Cached like [`resume_max_restarts`].
fn resume_eviction_grace() -> Duration {
    static VALUE: OnceLock<Duration> = OnceLock::new();
    *VALUE.get_or_init(|| {
        duration_secs_from_env(
            |k| std::env::var(k).ok(),
            RESUME_EVICTION_GRACE_SECS_ENV,
            DEFAULT_RESUME_EVICTION_GRACE,
        )
    })
}
```

(c) Replace the `None if current_phase == SandboxPhase::Resuming => { ... }` arm (lines 860-871) with:

```rust
            None if current_phase == SandboxPhase::Resuming => {
                let has_snapshot = sandbox
                    .status
                    .as_ref()
                    .and_then(|s| s.snapshot_ref.as_deref())
                    .is_some();
                // The probes take `&mut sandbox`: a condition they patch
                // (`AwaitingCapacity`) must also land in the in-memory copy
                // that the transition below clones. Otherwise the next status
                // patch would write the stale condition back.
                if has_snapshot {
                    resuming_trigger(&ctx, namespace, &mut sandbox, name, now).await?
                } else {
                    filesystem_resuming_trigger(&ctx, namespace, &mut sandbox, name, now)
                        .await?
                }
            }
```

In `derive_trigger` (line 1296), directly after the
`if sandbox.metadata.deletion_timestamp.is_some() { return Some(Trigger::KillRequested); }`
block, insert:

```rust
    // Resume-unschedulable design A4: a re-park whose Pod delete failed still
    // committed `Paused`. Re-drive the idempotent delete while a Pod survives.
    // This runs before every desired-phase arm on purpose: a fresh `/connect`
    // (activity newer than `resumeParkedAt`, design A5) must not start a resume
    // while the old Pod still exists, because once the sandbox leaves `Paused`
    // nothing re-drives the delete. Kill handling above still wins.
    // (Edition 2021 has no `if let` chains, hence the nested `if`.)
    if current == SandboxPhase::Paused {
        if let Some(trigger) = repark_redrive_trigger(sandbox) {
            return Some(trigger);
        }
    }
```

(d) Directly after the `if let Trigger::EvictedRecover { ... } { push_eviction_recovery_condition(...); }` block (ends at line 1015), insert:

```rust

    // Resume-unschedulable design A4: record why the resume was abandoned
    // *before* the invariant-#1 patch, so `ResumeBlocked` and `resumeParkedAt`
    // are durable even if the Pod delete in `dispatch` fails (the `Paused`
    // re-drive then finishes the delete). Only on the `Resuming → Paused` edge:
    // the re-drive must keep the original park instant, or it could outrank a
    // `/connect` that landed in between.
    if let (SandboxPhase::Resuming, Trigger::ResumeUnschedulable { message }) =
        (current_phase, &trigger)
    {
        stamp_repark(&mut new_status, message, now);
    }
```

(e) Replace `filesystem_resuming_trigger` (signature and body, lines 1624-1652, from `#[tracing::instrument(... filesystem_resuming ...)]` through the closing `}`) with:

```rust
#[tracing::instrument(skip_all, name = "probe:controller::filesystem_resuming", fields(sandbox = %name))]
async fn filesystem_resuming_trigger(
    ctx: &ReconcileContext,
    namespace: &str,
    sandbox: &mut Sandbox,
    name: &str,
    now: DateTime<Utc>,
) -> Result<Option<Trigger>, ControllerError> {
    // (1) A gone/terminal restore Pod is lost regardless of any deadline.
    // (`sandbox` is `&mut`, but Rust lets it be passed where `&Sandbox` is
    // expected: a shared reborrow for the length of the call.)
    if let Some(trigger) = creating_liveness_trigger(ctx, sandbox, name).await {
        return Ok(Some(trigger));
    }
    // Owned copy so `sandbox` stays free for the `&mut` helpers below.
    let Some(status) = sandbox.status.clone() else {
        return Ok(None);
    };

    // (2) Resume-unschedulable design A3: an unbound Pod goes through the shared
    // Unschedulable probe (eviction, then re-park past the schedule deadline).
    // A bound Pod clears any `AwaitingCapacity`. No `pod_ref` (a crash between
    // the resume patch and Pod creation) falls through to the deadline below,
    // as before.
    if let Some(pod_ref) = status.pod_ref.as_deref().and_then(parse_pod_ref) {
        match ctx.adapter.pod_scheduled_node(&pod_ref).await {
            Ok(Some(_node)) => clear_awaiting_capacity(ctx, namespace, sandbox, name, now).await?,
            Ok(None) => return unbound_resume_trigger(ctx, namespace, sandbox, name, now).await,
            Err(e) => {
                tracing::debug!(
                    sandbox = %name,
                    error = %e,
                    "pod_scheduled_node probe failed; will retry on requeue"
                );
                return Ok(None);
            }
        }
    }

    // (3) The Pod is bound but not yet promoted. Bound the withhold: a Pod that
    // stays past the readiness deadline without reaching Running is treated as
    // a wedged restore and recovered, never left to hang `Resuming` forever.
    if past_deadline(resume_elapsed(&status, now), resume_ready_deadline()) {
        return Ok(resume_recovery_trigger(
            &status,
            name,
            now,
            "filesystem restore Pod stayed not-Running past the readiness deadline \
             (envd never passed the serve-readiness gate)",
        ));
    }
    Ok(None)
}
```

In its doc comment, replace the numbered list (items `1.` to `3.`) with:

```rust
/// 1. **vanished Pod**: [`creating_liveness_trigger`] folds a gone/terminal
///    restore Pod to `Failed`.
/// 2. **unbound Pod**: [`unbound_resume_trigger`] (design A3) seeks capacity
///    past the eviction grace and re-parks past [`resume_schedule_deadline`].
/// 3. **readiness deadline**: a bound Pod still not promoted past
///    [`resume_ready_deadline`] folds to bounded recovery via
///    [`resume_recovery_trigger`].
/// 4. `None` (idle): the Pod is live and within its deadlines.
///
/// # Errors
///
/// Returns [`ControllerError::Store`] if patching `AwaitingCapacity` fails.
```

(f) Replace `resuming_trigger` (signature and body, lines 1812-1899) with:

```rust
#[tracing::instrument(skip_all, name = "probe:controller::resuming", fields(sandbox = %name))]
async fn resuming_trigger(
    ctx: &ReconcileContext,
    namespace: &str,
    sandbox: &mut Sandbox,
    name: &str,
    now: DateTime<Utc>,
) -> Result<Option<Trigger>, ControllerError> {
    let Some(status) = sandbox.status.clone() else {
        return Ok(None);
    };
    let Some(pod_ref) = status.pod_ref.as_deref().and_then(parse_pod_ref) else {
        return Ok(None);
    };

    // (1a) A terminal/404 restore Pod is lost regardless of any deadline:
    // recover immediately (subject to the backoff/budget in the recovery fn).
    match ctx.adapter.pod_terminated(&pod_ref).await {
        Ok(Some(_cause)) => {
            return Ok(resume_recovery_trigger(
                &status,
                name,
                now,
                "restore Pod went terminal or 404",
            ));
        }
        Ok(None) => {}
        Err(e) => {
            tracing::debug!(
                sandbox = %name,
                error = %e,
                "resume liveness probe (pod_terminated) failed; will retry on requeue"
            );
            return Ok(None);
        }
    }

    // Time the current restore Pod has been waiting. Both the schedule and the
    // readiness deadline measure from it. The anchor is the last (re)creation
    // attempt, or `lastTransitionTime` for a sandbox written before that stamp
    // existed (design A2).
    let elapsed = resume_elapsed(&status, now);

    match ctx.adapter.pod_scheduled_node(&pod_ref).await {
        // Scheduled. Any `AwaitingCapacity` is resolved. Node discovery owns
        // dispatch while no node is recorded. Once one is (staging dispatched or
        // done), a Pod still not Ready past the readiness deadline is a wedged
        // restore and is recovered.
        Ok(Some(node)) => {
            clear_awaiting_capacity(ctx, namespace, sandbox, name, now).await?;
            if status.assigned_node.is_none() {
                tracing::info!(
                    sandbox = %name,
                    node = %node,
                    "restore Pod scheduled; dispatching node-local Stage job"
                );
                return Ok(Some(Trigger::NodeAssigned));
            }
            if past_deadline(elapsed, resume_ready_deadline()) {
                return Ok(resume_recovery_trigger(
                    &status,
                    name,
                    now,
                    "restore Pod stayed scheduled-but-not-Ready past the readiness deadline",
                ));
            }
            Ok(None)
        }
        // Not scheduled yet (design A3). This replaces the old "Pending past the
        // schedule deadline means recreate" branch: recreating an unbound Pod
        // gains nothing, because its placement constraints are unchanged.
        Ok(None) => unbound_resume_trigger(ctx, namespace, sandbox, name, now).await,
        Err(e) => {
            tracing::debug!(
                sandbox = %name,
                error = %e,
                "pod_scheduled_node probe failed; will retry on requeue"
            );
            Ok(None)
        }
    }
}
```

In its doc comment:
- Replace the item `1.` text "sat `Pending` past [`resume_schedule_deadline`] (no node had capacity), or" with "or".
- Insert before item `2.`:

```rust
/// 1b. **unschedulable**: an unbound Pod goes through [`unbound_resume_trigger`]
///     (design A3): capacity eviction past the eviction grace, and
///     [`Trigger::ResumeUnschedulable`] (re-park) past
///     [`resume_schedule_deadline`].
```

- Append after the `now` paragraph:

```rust
///
/// # Errors
///
/// Returns [`ControllerError::Store`] if patching `AwaitingCapacity` fails.
```

(g) Directly after `fn resume_elapsed` (added in Task 2), add the pure helpers and the async glue:

```rust

/// What to do about a resume Pod the scheduler has not bound to a node
/// (resume-unschedulable design A3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UnschedulableVerdict {
    /// Keep waiting: inside the eviction grace, or the scheduler hasn't called
    /// the Pod `Unschedulable`.
    Wait,
    /// The Pod is `Unschedulable` past the eviction grace: mark
    /// `AwaitingCapacity` and try a same-pool eviction (design B).
    SeekCapacity,
    /// Still unbound past the schedule deadline: re-park (design A4).
    Repark,
}

/// Decide what to do about an unbound resume Pod. Pure and clock-free: the
/// caller passes the measured wait.
///
/// # Parameters
///
/// - `waited`: time since [`resume_wait_anchor`]. `None` means unmeasurable.
/// - `unschedulable`: whether the scheduler reported `PodScheduled=False` with
///   reason `Unschedulable` (see [`pod_is_unschedulable`]).
/// - `grace`: the eviction grace ([`resume_eviction_grace`]).
/// - `deadline`: the schedule deadline ([`resume_schedule_deadline`]).
///
/// # Returns
///
/// [`UnschedulableVerdict::Repark`] past the deadline whatever the reason;
/// [`UnschedulableVerdict::SeekCapacity`] when Unschedulable past the grace;
/// otherwise [`UnschedulableVerdict::Wait`].
fn unschedulable_verdict(
    waited: Option<chrono::Duration>,
    unschedulable: bool,
    grace: Duration,
    deadline: Duration,
) -> UnschedulableVerdict {
    if past_deadline(waited, deadline) {
        UnschedulableVerdict::Repark
    } else if unschedulable && past_deadline(waited, grace) {
        UnschedulableVerdict::SeekCapacity
    } else {
        UnschedulableVerdict::Wait
    }
}

/// Whether the controller's Pod projection says the scheduler can't place the
/// Pod. `PodAdapter::summarize_pod_status` projects `PodScheduled=False` as
/// reason `Unschedulable` (with the scheduler's message), and the readiness
/// probe at the top of [`reconcile`] refreshes it every `Resuming` pass.
///
/// # Parameters
///
/// - `status`: the sandbox's observed status.
///
/// # Returns
///
/// `true` when `status.podStatus.reason == "Unschedulable"`.
fn pod_is_unschedulable(status: &SandboxStatus) -> bool {
    status
        .pod_status
        .as_ref()
        .and_then(|p| p.reason.as_deref())
        == Some("Unschedulable")
}

/// Message for the `ResumeBlocked` condition and Event: the scheduler's
/// explanation when one was projected, else a generic one naming the deadline.
///
/// # Parameters
///
/// - `status`: the sandbox's observed status.
/// - `deadline`: the schedule deadline that expired.
///
/// # Returns
///
/// A human-readable sentence.
fn repark_message(status: &SandboxStatus, deadline: Duration) -> String {
    match status.pod_status.as_ref().and_then(|p| p.message.as_deref()) {
        Some(scheduler) => format!(
            "resume Pod could not be scheduled within {}s: {scheduler}",
            deadline.as_secs()
        ),
        None => format!(
            "resume Pod could not be scheduled within {}s",
            deadline.as_secs()
        ),
    }
}

/// Stamp the durable record of a re-park onto `status` (design A4): set
/// `ResumeBlocked=True` (reason `InsufficientCapacity`), flip a true
/// `AwaitingCapacity` to `False`, set `resumeParkedAt = now`, and forget
/// `capacityEvictedMember`. Pure, so it is called before the invariant-#1
/// patch.
///
/// # Parameters
///
/// - `status`: the status about to be patched.
/// - `message`: the re-park explanation, recorded on `ResumeBlocked`.
/// - `now`: the reconcile's single wall-clock read.
fn stamp_repark(status: &mut SandboxStatus, message: &str, now: DateTime<Utc>) {
    upsert_condition(
        status,
        RESUME_BLOCKED_CONDITION,
        "True",
        INSUFFICIENT_CAPACITY_REASON,
        message,
        now,
    );
    if status.condition_is_true(AWAITING_CAPACITY_CONDITION) {
        upsert_condition(
            status,
            AWAITING_CAPACITY_CONDITION,
            "False",
            "Reparked",
            "resume abandoned; sandbox re-parked",
            now,
        );
    }
    status.resume_parked_at = Some(now.to_rfc3339());
    status.capacity_evicted_member = None;
}

/// `Paused`-phase re-drive probe (design A4, error handling). A re-park whose
/// Pod delete failed committed `Paused` with `ResumeBlocked=True` and
/// `resumeParkedAt`, but left `podRef` set. Re-emit
/// [`Trigger::ResumeUnschedulable`] so the `(Paused, ResumeUnschedulable)`
/// self-loop re-runs the idempotent delete. An ordinary paused sandbox (even a
/// snapshot-mode one with a stale `podRef`) has no `resumeParkedAt` and is
/// never re-driven.
///
/// # Parameters
///
/// - `sandbox`: the observed `Paused` sandbox.
///
/// # Returns
///
/// `Some(ResumeUnschedulable)` only for a parked sandbox whose Pod survives.
fn repark_redrive_trigger(sandbox: &Sandbox) -> Option<Trigger> {
    let status = sandbox.status.as_ref()?;
    let parked = status.resume_parked_at.is_some()
        && status.condition_is_true(RESUME_BLOCKED_CONDITION)
        && status.pod_ref.is_some();
    parked.then(|| Trigger::ResumeUnschedulable {
        message: "re-driving deletion of the unschedulable resume Pod".to_owned(),
    })
}

/// Shared probe for a `Resuming` sandbox whose resume Pod is known to be
/// unbound (design A3, both persistence modes).
///
/// # Parameters
///
/// - `ctx`, `namespace`, `name`: the reconcile context and object identity.
/// - `sandbox`: the in-memory sandbox. Updated with any status this probe patches.
/// - `now`: the reconcile's single wall-clock read.
///
/// # Returns
///
/// `Some(ResumeUnschedulable)` past the schedule deadline, else `None`.
///
/// # Errors
///
/// Returns [`ControllerError::Store`] if patching the sandbox's own status fails.
async fn unbound_resume_trigger(
    ctx: &ReconcileContext,
    namespace: &str,
    sandbox: &mut Sandbox,
    name: &str,
    now: DateTime<Utc>,
) -> Result<Option<Trigger>, ControllerError> {
    let Some(status) = sandbox.status.clone() else {
        return Ok(None);
    };
    let deadline = resume_schedule_deadline();
    match unschedulable_verdict(
        resume_elapsed(&status, now),
        pod_is_unschedulable(&status),
        resume_eviction_grace(),
        deadline,
    ) {
        UnschedulableVerdict::Repark => {
            let message = repark_message(&status, deadline);
            tracing::warn!(
                sandbox = %name,
                %message,
                "resume Pod unbound past the schedule deadline; re-parking"
            );
            Ok(Some(Trigger::ResumeUnschedulable { message }))
        }
        UnschedulableVerdict::SeekCapacity => {
            seek_capacity(ctx, namespace, sandbox, name, now).await?;
            Ok(None)
        }
        UnschedulableVerdict::Wait => {
            tracing::debug!(
                sandbox = %name,
                "resume Pod not yet scheduled to a node; idling until next requeue"
            );
            Ok(None)
        }
    }
}

/// Mark a resume as waiting for capacity (design A3). Sets `AwaitingCapacity=True`
/// once, so steady-state passes don't write status.
///
/// # Parameters
///
/// - `ctx`, `namespace`, `name`: the reconcile context and object identity.
/// - `sandbox`: the in-memory sandbox. Its status is replaced with the patched one.
/// - `now`: the reconcile's single wall-clock read.
///
/// # Errors
///
/// Returns [`ControllerError::Store`] if the status patch fails.
async fn seek_capacity(
    ctx: &ReconcileContext,
    namespace: &str,
    sandbox: &mut Sandbox,
    name: &str,
    now: DateTime<Utc>,
) -> Result<(), ControllerError> {
    let mut status = sandbox.status.clone().unwrap_or_default();
    if !status.condition_is_true(AWAITING_CAPACITY_CONDITION) {
        upsert_condition(
            &mut status,
            AWAITING_CAPACITY_CONDITION,
            "True",
            INSUFFICIENT_CAPACITY_REASON,
            "resume Pod is Unschedulable; waiting for capacity",
            now,
        );
        ctx.store
            .patch_status(namespace, name, status.clone())
            .await?;
        tracing::info!(sandbox = %name, "resume Pod Unschedulable; AwaitingCapacity=True");
        sandbox.status = Some(status);
    }
    Ok(())
}

/// Flip a true `AwaitingCapacity` to `False` once the resume Pod is bound
/// (design B4: this is what releases the owning pool's refill hold).
///
/// # Parameters
///
/// - `ctx`, `namespace`, `name`: the reconcile context and object identity.
/// - `sandbox`: the in-memory sandbox. Its status is replaced with the patched one.
/// - `now`: the reconcile's single wall-clock read.
///
/// # Errors
///
/// Returns [`ControllerError::Store`] if the status patch fails.
async fn clear_awaiting_capacity(
    ctx: &ReconcileContext,
    namespace: &str,
    sandbox: &mut Sandbox,
    name: &str,
    now: DateTime<Utc>,
) -> Result<(), ControllerError> {
    let Some(mut status) = sandbox.status.clone() else {
        return Ok(());
    };
    if !status.condition_is_true(AWAITING_CAPACITY_CONDITION) {
        return Ok(());
    }
    upsert_condition(
        &mut status,
        AWAITING_CAPACITY_CONDITION,
        "False",
        "PodScheduled",
        "resume Pod was bound to a node",
        now,
    );
    ctx.store
        .patch_status(namespace, name, status.clone())
        .await?;
    sandbox.status = Some(status);
    Ok(())
}
```

- [ ] **Step 7: Run the tests and watch them pass.**

```bash
cargo test -p sandbawks-controller --lib unschedulable
cargo test -p sandbawks-controller --lib repark
cargo test -p sandbawks-controller --lib filesystem_resume
cargo test -p sandbawks-controller --test resume_capacity
cargo test -p sandbawks-controller --test reconcile restore_pod_pending_past_deadline_reparks
cargo test -p sandbawks-controller --test restore_config
cargo test -p sandbawks-controller
```

Expected: all pass. `failed_repark_delete_is_redriven` passes because the dispatch error on the `Paused` edge has no `(Paused, Failure)` transition, so the reconcile returns `Ok`.

- [ ] **Step 8: Commit.**

```bash
cargo fmt --all
git add crates/sandbawks-controller/src/fake_adapter.rs crates/sandbawks-controller/src/reconcile.rs \
  crates/sandbawks-controller/tests/fake_adapter.rs crates/sandbawks-controller/tests/resume_capacity.rs \
  crates/sandbawks-controller/tests/reconcile.rs crates/sandbawks-controller/tests/restore_config.rs
git commit -m "controller: re-park unschedulable resumes in both modes and mark AwaitingCapacity" \
  -m "Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

## Task 5: A5 derive_trigger gate and clearing on promotion

**Files:**
- Modify: `crates/sandbawks-controller/src/reconcile.rs`:
  - `derive_trigger` Paused arm: lines 1383-1387.
  - Add helpers after `resume_would_immediately_idle_pause` (lines 2381-2383).
  - `Action::ResumeToRunning` arm: lines 3943-3962.
  - Tests near lines 4250-4290.
- Modify: `crates/sandbawks-controller/tests/resume_capacity.rs`.

- [ ] **Step 1: Write the failing tests.** In reconcile.rs `mod tests`, add `clear_resume_capacity_state` and `resume_parked_since_last_activity` to `use super::{...}`. Add after `resume_not_withheld_when_timeout_disabled`:

```rust
    #[test]
    fn resume_withheld_while_parked_after_last_activity() {
        // Design A5: a re-park at/after the last activity withholds the resume,
        // so `desiredPhase=Running` doesn't loop through doomed resumes.
        let last_activity = created_at();
        let mut sb = paused_wants_running(0, false, last_activity);
        sb.status.as_mut().expect("status").resume_parked_at =
            Some((last_activity + chrono::Duration::seconds(5)).to_rfc3339());
        let now = last_activity + chrono::Duration::seconds(10);
        assert!(resume_parked_since_last_activity(&sb));
        assert_eq!(derive_trigger(&sb, SandboxPhase::Paused, now), None);
    }

    #[test]
    fn resume_withheld_when_park_equals_last_activity() {
        let t = created_at();
        let mut sb = paused_wants_running(0, false, t);
        sb.status.as_mut().expect("status").resume_parked_at = Some(t.to_rfc3339());
        assert!(resume_parked_since_last_activity(&sb), ">= withholds on a tie");
    }

    #[test]
    fn resume_allowed_after_activity_newer_than_park() {
        // `/connect` stamps fresher activity: exactly one new attempt is allowed.
        let parked = created_at();
        let mut sb = paused_wants_running(0, false, parked + chrono::Duration::seconds(5));
        sb.status.as_mut().expect("status").resume_parked_at = Some(parked.to_rfc3339());
        let now = parked + chrono::Duration::seconds(10);
        assert!(!resume_parked_since_last_activity(&sb));
        assert_eq!(
            derive_trigger(&sb, SandboxPhase::Paused, now),
            Some(Trigger::ResumeRequested)
        );
    }

    #[test]
    fn clear_resume_capacity_state_flips_conditions_and_forgets_fields() {
        let now = created_at();
        let mut status = SandboxStatus {
            resume_parked_at: Some(now.to_rfc3339()),
            capacity_evicted_member: Some("sbx-p-0".into()),
            ..Default::default()
        };
        stamp_repark(&mut status, "no capacity", now);
        status.capacity_evicted_member = Some("sbx-p-0".into());
        clear_resume_capacity_state(&mut status, now);
        assert!(!status.condition_is_true(RESUME_BLOCKED_CONDITION));
        assert!(!status.condition_is_true(AWAITING_CAPACITY_CONDITION));
        assert_eq!(status.resume_parked_at, None);
        assert_eq!(status.capacity_evicted_member, None);
        assert!(
            status
                .conditions
                .iter()
                .any(|c| c.kind == RESUME_BLOCKED_CONDITION && c.status == "False"),
            "the condition is flipped, not removed"
        );
    }
```

Append to `crates/sandbawks-controller/tests/resume_capacity.rs`:

```rust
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
        store.peek("sbx-1").expect("present").status.expect("status").phase,
        SandboxPhase::Paused
    );

    reconcile("default", "sbx-1", ctx(&store, adapter.clone()))
        .await
        .expect("idle pass");
    let idle = store.peek("sbx-1").expect("present").status.expect("status");
    assert_eq!(idle.phase, SandboxPhase::Paused, "no resume without fresh activity");
    assert!(idle.pod_ref.is_none());

    // Simulate `/connect`: activity stamped after the park.
    let mut s = store.peek("sbx-1").expect("present");
    s.status.as_mut().expect("status").last_activity_timestamp =
        Some((Utc::now() + chrono::Duration::seconds(1)).to_rfc3339());
    store.insert(s);

    reconcile("default", "sbx-1", ctx(&store, adapter))
        .await
        .expect("fresh resume");
    let resumed = store.peek("sbx-1").expect("present").status.expect("status");
    assert_eq!(resumed.phase, SandboxPhase::Resuming);
    assert!(resumed.pod_ref.is_some());
    assert_ne!(resumed.resume_last_attempt.as_deref(), Some(FAR_PAST));
}

/// A successful promotion clears `ResumeBlocked`, `AwaitingCapacity`,
/// `resumeParkedAt` and `capacityEvictedMember`.
#[tokio::test(flavor = "current_thread")]
async fn promotion_to_running_clears_resume_capacity_state() {
    let store = FakeSandboxStore::new();
    let mut s = resuming_filesystem("sbx-1", Utc::now().to_rfc3339());
    {
        let st = s.status.as_mut().expect("status");
        st.resume_parked_at = Some(FAR_PAST.to_owned());
        st.capacity_evicted_member = Some("sbx-p-0".to_owned());
        st.conditions = vec![
            cond(RESUME_BLOCKED_CONDITION, "True"),
            cond(AWAITING_CAPACITY_CONDITION, "True"),
        ];
    }
    store.insert(s);

    // Default fake: the Pod is Ready and envd serves, so `PodReady` promotes.
    reconcile("default", "sbx-1", ctx(&store, Arc::new(FakeRuntimeAdapter::new("fake"))))
        .await
        .expect("promotion");

    let st = store.peek("sbx-1").expect("present").status.expect("status");
    assert_eq!(st.phase, SandboxPhase::Running);
    assert!(!st.condition_is_true(RESUME_BLOCKED_CONDITION));
    assert!(!st.condition_is_true(AWAITING_CAPACITY_CONDITION));
    assert_eq!(st.resume_parked_at, None);
    assert_eq!(st.capacity_evicted_member, None);
}
```

- [ ] **Step 2: Run the tests and watch them fail.**

```bash
cargo test -p sandbawks-controller --lib resume_withheld
cargo test -p sandbawks-controller --test resume_capacity reparked_sandbox_waits
```

Expected:
- The first fails to compile: `cannot find function resume_parked_since_last_activity`.
- The second fails with `no resume without fresh activity` (left `Resuming`).

- [ ] **Step 3: Implement.** After `fn resume_would_immediately_idle_pause` (line 2383), add:

```rust

/// Whether this `Paused` sandbox was re-parked for lack of capacity at or after
/// its last client activity (resume-unschedulable design A5).
///
/// The controller never writes `spec`, so a re-parked sandbox keeps
/// `desiredPhase=Running`. Without this gate the `(Paused, Running)` edge would
/// start another resume straight away. `/connect` stamps
/// `lastActivityTimestamp = now` before it sets `desiredPhase`, so the next real
/// connect passes this gate and gets exactly one fresh attempt. Mirrors the
/// issue #654 gate.
///
/// # Parameters
///
/// - `sandbox`: the observed `Paused` sandbox.
///
/// # Returns
///
/// `true` when `status.resumeParkedAt` is set and is `>=` the
/// [`activity_baseline`] (or no baseline exists). `false` when the sandbox was
/// never re-parked or the stamp is malformed.
fn resume_parked_since_last_activity(sandbox: &Sandbox) -> bool {
    let Some(parked_at) = sandbox
        .status
        .as_ref()
        .and_then(|s| s.resume_parked_at.as_deref())
        .and_then(|ts| DateTime::parse_from_rfc3339(ts).ok())
        .map(|dt| dt.with_timezone(&Utc))
    else {
        return false;
    };
    match activity_baseline(sandbox) {
        Some(baseline) => parked_at >= baseline,
        None => true,
    }
}

/// Forget every trace of a capacity-blocked resume once the sandbox is
/// `Running` (design A5/B3): flip `ResumeBlocked` and `AwaitingCapacity` to
/// `"False"` when they are true, and clear `resumeParkedAt` and
/// `capacityEvictedMember`.
///
/// # Parameters
///
/// - `status`: the status about to be patched.
/// - `now`: the reconcile's single wall-clock read.
fn clear_resume_capacity_state(status: &mut SandboxStatus, now: DateTime<Utc>) {
    for kind in [RESUME_BLOCKED_CONDITION, AWAITING_CAPACITY_CONDITION] {
        if status.condition_is_true(kind) {
            upsert_condition(
                status,
                kind,
                "False",
                "Resumed",
                "sandbox resumed to Running",
                now,
            );
        }
    }
    status.resume_parked_at = None;
    status.capacity_evicted_member = None;
}
```

In `derive_trigger`, change the guard `if !resume_would_immediately_idle_pause(sandbox, now) =>` (line 1384) to:

```rust
            if !resume_would_immediately_idle_pause(sandbox, now)
                && !resume_parked_since_last_activity(sandbox) =>
```

Then add this line to the comment above the arm: `// Design A5: also withheld while a capacity re-park is newer than the last activity.`

In `Action::ResumeToRunning`, directly after `new_status.last_activity_timestamp = Some(now.to_rfc3339());`, add:

```rust
            // Resume-unschedulable design A5/B3: a resume that got through
            // clears every capacity breadcrumb, so a later pause and resume
            // start clean, and the owning pool's refill hold (design B4) is
            // released.
            clear_resume_capacity_state(new_status, now);
```

- [ ] **Step 4: Run the tests and watch them pass.**

```bash
cargo test -p sandbawks-controller --lib resume_
cargo test -p sandbawks-controller --lib clear_resume_capacity_state
cargo test -p sandbawks-controller --test resume_capacity
cargo test -p sandbawks-controller
```

Expected: all pass.

> **Corrected (issue #86, 2026-12-03).** The promotion test uses `FakeRuntimeAdapter::new("fake").with_scheduled_node("node-a")` (scheduled, Ready, serving) rather than the bare default, and a snapshot-mode twin (`snapshot_promotion_to_running_clears_resume_capacity_state`) was added so both persistence modes are tested directly. Both share `assert_promotion_clears_capacity_state` in `tests/resume_capacity.rs`. Extra unit tests cover the gate's never-parked, malformed-stamp and no-baseline branches and the helper's no-condition and `AwaitingCapacity`-only branches. The production code is as written above.

- [ ] **Step 5: Commit.**

```bash
cargo fmt --all
git add crates/sandbawks-controller/src/reconcile.rs crates/sandbawks-controller/tests/resume_capacity.rs
git commit -m "controller: withhold resume after a capacity re-park until fresh activity; clear on promotion" \
  -m "Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

## Task 6: Store support for listing pool members and a precondition delete; claims skip deleting members

**Files:**
- Modify: `crates/sandbawks-controller/src/store.rs`:
  - Imports: lines 7-13.
  - `StoreError`: lines 16-30.
  - `SandboxStore` trait: lines 37-84.
  - `KubeSandboxStore::patch_status`: lines 199-250.
  - `KubeSandboxStore` impl: lines 190-271.
  - `FakeSandboxStore`: lines 279-342.
  - Tests: lines 708-866.
- Modify: `crates/sandbawks-api/src/warm_claim.rs`: `claim_for` candidate loop (lines 233-240) and tests (after `claims_first_running_candidate`, line 762).

- [ ] **Step 1: Write the failing tests.** In `store.rs` `mod tests`, change the import to `use sandbawks_types::{ResourceRequests, SandboxPhase, SandboxSpec};` followed by a new line `use std::collections::BTreeMap;`. Append before the final `}`:

```rust

    #[test]
    fn status_merge_patch_sends_explicit_null_for_clearable_fields() {
        let v = status_merge_patch(&SandboxStatus::default()).expect("serializes");
        let status = v["status"].as_object().expect("status object");
        for field in [
            "podRef",
            "podStatus",
            "resumeParkedAt",
            "capacityEvictedMember",
        ] {
            assert!(
                status.get(field).is_some_and(serde_json::Value::is_null),
                "{field} must be sent as an explicit null so a merge patch clears it"
            );
        }
    }

    fn labelled(name: &str, pool: &str) -> Sandbox {
        let mut s = sandbox(name);
        s.metadata.labels = Some(BTreeMap::from([(
            WARM_POOL_LABEL.to_owned(),
            pool.to_owned(),
        )]));
        s
    }

    #[tokio::test]
    async fn fake_list_pool_members_filters_by_pool_label() {
        let store = FakeSandboxStore::new();
        store.insert(labelled("sbx-a", "p"));
        store.insert(labelled("sbx-b", "other"));
        store.insert(sandbox("sbx-c"));
        let names: Vec<String> = store
            .list_pool_members("ns", "p")
            .await
            .expect("list")
            .into_iter()
            .filter_map(|s| s.metadata.name)
            .collect();
        assert_eq!(names, vec!["sbx-a".to_owned()]);
    }

    #[tokio::test]
    async fn fake_delete_if_unchanged_models_foreground_deletion() {
        let store = FakeSandboxStore::new();
        let mut s = sandbox("sbx-1");
        s.metadata.resource_version = Some("7".into());
        store.insert(s);
        store
            .delete_if_unchanged("ns", "sbx-1", "7")
            .await
            .expect("matching version deletes");
        // Foreground propagation: the object stays, marked for deletion, with
        // a new resourceVersion, until the garbage collector finishes.
        let deleting = store.peek("sbx-1").expect("still present while terminating");
        assert!(deleting.metadata.deletion_timestamp.is_some());
        assert_ne!(deleting.metadata.resource_version.as_deref(), Some("7"));
        assert_eq!(*store.deleted.lock().expect("poisoned"), vec!["sbx-1".to_owned()]);

        store.finish_deletion("sbx-1");
        assert!(store.peek("sbx-1").is_none());
        // An already-absent object is success, like the kube impl's 404.
        store
            .delete_if_unchanged("ns", "sbx-1", "7")
            .await
            .expect("absent is ok");
    }

    #[tokio::test]
    async fn fake_delete_if_unchanged_can_lose_its_response() {
        let store = FakeSandboxStore::new();
        let mut s = sandbox("sbx-1");
        s.metadata.resource_version = Some("7".into());
        store.insert(s);
        store.arm_delete_response_lost("sbx-1");
        assert!(matches!(
            store.delete_if_unchanged("ns", "sbx-1", "7").await,
            Err(StoreError::Kube(_))
        ));
        assert!(
            store
                .peek("sbx-1")
                .expect("present")
                .metadata
                .deletion_timestamp
                .is_some(),
            "the delete took effect even though the caller saw an error"
        );
    }

    #[tokio::test]
    async fn fake_patch_status_fails_once_when_armed() {
        let store = FakeSandboxStore::new();
        store.insert(sandbox("sbx-1"));
        store.arm_patch_status_failure("sbx-1");
        assert!(store
            .patch_status("ns", "sbx-1", SandboxStatus::default())
            .await
            .is_err());
        store
            .patch_status("ns", "sbx-1", SandboxStatus::default())
            .await
            .expect("only the next patch fails");
    }

    #[tokio::test]
    async fn fake_delete_if_unchanged_conflicts_on_stale_version_or_when_armed() {
        let store = FakeSandboxStore::new();
        let mut s = sandbox("sbx-1");
        s.metadata.resource_version = Some("7".into());
        store.insert(s.clone());
        assert!(matches!(
            store.delete_if_unchanged("ns", "sbx-1", "6").await,
            Err(StoreError::Conflict(_))
        ));
        assert!(store.peek("sbx-1").is_some(), "a conflict deletes nothing");

        let armed = FakeSandboxStore::new();
        armed.insert(s);
        armed.arm_delete_conflict("sbx-1");
        assert!(matches!(
            armed.delete_if_unchanged("ns", "sbx-1", "7").await,
            Err(StoreError::Conflict(_))
        ));
        assert!(armed.deleted.lock().expect("poisoned").is_empty());
    }
```

- [ ] **Step 2: Run them and watch them fail.**

```bash
cargo test -p sandbawks-controller --lib store::tests
```

Expected: a compile error with `cannot find function status_merge_patch`, `no method named list_pool_members`, `no variant StoreError::Conflict` and `cannot find value WARM_POOL_LABEL`.

- [ ] **Step 3: Implement.**

Imports (lines 7-13):

```rust
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use kube::api::{DeleteParams, ListParams, Patch, PatchParams, PostParams, Preconditions};
use sandbawks_types::{Sandbox, SandboxStatus, SandboxTemplate, SnapshotJob, WARM_POOL_LABEL};
use thiserror::Error;
```

Add a `StoreError` variant after `Json(...)`:

```rust
    /// A precondition (`resourceVersion`) delete lost a race: the object
    /// changed after it was read. For a warm-pool member this means it was
    /// claimed meanwhile. The name is kept out of `Display` for the same
    /// grouping reason as [`Self::NotFound`].
    #[error("precondition conflict")]
    Conflict(String),
```

Add to the `SandboxStore` trait, after `delete`:

```rust

    /// List the Sandboxes labelled as members of warm pool `pool_name` in
    /// `namespace` (label `sandbawks.dev/warm-pool=<pool_name>`). Claimed
    /// sandboxes have lost the label and are not returned.
    ///
    /// # Errors
    ///
    /// Returns a transport error from the underlying kube client.
    async fn list_pool_members(
        &self,
        namespace: &str,
        pool_name: &str,
    ) -> Result<Vec<Sandbox>, StoreError>;

    /// Delete a Sandbox only if its `resourceVersion` still equals
    /// `resource_version` (a Kubernetes delete precondition), with
    /// **foreground** propagation. A warm-pool claim is a
    /// `resourceVersion`-guarded patch, so a member claimed after it was
    /// listed fails this delete instead of being destroyed.
    ///
    /// Foreground propagation keeps the Sandbox object (with a
    /// `deletionTimestamp` and the `foregroundDeletion` finalizer) until the
    /// garbage collector has removed its Pod, whose owner reference sets
    /// `blockOwnerDeletion: true`. So "the evicted Sandbox no longer exists"
    /// implies "its Pod is gone and its resource requests are released",
    /// which is what the one-eviction-at-a-time check (design B3) relies on.
    /// Sandboxes carry no finalizer of their own, so background propagation
    /// would remove the Sandbox while its Pod was still terminating.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::Conflict`] when the precondition fails (HTTP 409),
    /// or a transport error. An already-absent Sandbox (404) is `Ok(())`.
    async fn delete_if_unchanged(
        &self,
        namespace: &str,
        name: &str,
        resource_version: &str,
    ) -> Result<(), StoreError>;
```

Add the free functions after the `StoreError` enum:

```rust

/// `SandboxStatus` fields the controller may clear mid-lifecycle. A JSON merge
/// patch (RFC 7396) treats an absent key as "leave alone", and `SandboxStatus`
/// skips `None` fields when serializing, so each of these is sent as an
/// explicit `null` when unset.
const CLEARABLE_STATUS_FIELDS: [&str; 9] = [
    "snapshotJobRef",
    "snapshotRef",
    "podRef",
    "envdAddress",
    "assignedNode",
    "podUid",
    "podStatus",
    "resumeParkedAt",
    "capacityEvictedMember",
];

/// Build the JSON merge patch body `{"status": ...}` for `new_status`, with an
/// explicit `null` for every unset [`CLEARABLE_STATUS_FIELDS`] entry.
///
/// # Parameters
///
/// - `new_status`: the full desired status.
///
/// # Returns
///
/// The patch body.
///
/// # Errors
///
/// Returns [`serde_json::Error`] if the status fails to serialize.
fn status_merge_patch(new_status: &SandboxStatus) -> Result<serde_json::Value, serde_json::Error> {
    let mut status_value = serde_json::to_value(new_status)?;
    if let Some(obj) = status_value.as_object_mut() {
        for field in CLEARABLE_STATUS_FIELDS {
            obj.entry(field).or_insert(serde_json::Value::Null);
        }
    }
    Ok(serde_json::json!({ "status": status_value }))
}
```

In `KubeSandboxStore::patch_status`, keep the explanatory comment. Replace the code from `let mut status_value = serde_json::to_value(&new_status)?;` through `let patch = serde_json::json!({ "status": status_value });` with:

```rust
        let patch = status_merge_patch(&new_status)?;
```

Add to `impl SandboxStore for KubeSandboxStore`, after `delete`:

```rust

    #[tracing::instrument(skip_all, name = "store:controller::sandbox_list_pool_members", err, fields(pool = %pool_name, namespace = %namespace))]
    async fn list_pool_members(
        &self,
        namespace: &str,
        pool_name: &str,
    ) -> Result<Vec<Sandbox>, StoreError> {
        let lp = ListParams::default().labels(&format!("{WARM_POOL_LABEL}={pool_name}"));
        Ok(self.api(namespace).list(&lp).await?.items)
    }

    // No `err` here: a 409 is an expected outcome (the claim won), not a fault
    // worth an exception event.
    #[tracing::instrument(skip_all, name = "store:controller::sandbox_delete_if_unchanged", fields(sandbox = %name, namespace = %namespace))]
    async fn delete_if_unchanged(
        &self,
        namespace: &str,
        name: &str,
        resource_version: &str,
    ) -> Result<(), StoreError> {
        // `..DeleteParams::foreground()` is Rust's struct-update syntax: take
        // every other field from the foreground-propagation defaults.
        // Foreground keeps the Sandbox until its Pod is gone (see the trait
        // doc), so the B3 in-flight check can't see "gone" too early.
        let dp = DeleteParams {
            preconditions: Some(Preconditions {
                resource_version: Some(resource_version.to_owned()),
                uid: None,
            }),
            ..DeleteParams::foreground()
        };
        match self.api(namespace).delete(name, &dp).await {
            Ok(_) => Ok(()),
            Err(kube::Error::Api(ae)) if ae.code == 404 => Ok(()),
            Err(kube::Error::Api(ae)) if ae.code == 409 => Err(StoreError::Conflict(name.to_owned())),
            Err(e) => Err(e.into()),
        }
    }
```

Add a `FakeSandboxStore` field after `deleted`:

```rust
    /// Names whose next `delete_if_unchanged` fails with
    /// [`StoreError::Conflict`], modelling a claim landing between the list
    /// and the delete. Armed via [`FakeSandboxStore::arm_delete_conflict`].
    delete_conflicts: Arc<Mutex<HashSet<String>>>,
    /// Names whose next `delete_if_unchanged` takes effect but reports a
    /// transport error, modelling a delete whose response was lost. Armed via
    /// [`FakeSandboxStore::arm_delete_response_lost`].
    lost_delete_responses: Arc<Mutex<HashSet<String>>>,
    /// Names whose next `patch_status` fails. Armed via
    /// [`FakeSandboxStore::arm_patch_status_failure`].
    patch_status_failures: Arc<Mutex<HashSet<String>>>,
```

Add a method after `peek`:

```rust

    /// Make every `delete_if_unchanged` of `name` fail with a 409 conflict.
    pub fn arm_delete_conflict(&self, name: &str) {
        self.delete_conflicts
            .lock()
            .expect("poisoned")
            .insert(name.to_owned());
    }

    /// Make the next `delete_if_unchanged` of `name` take effect but return a
    /// transport error, as when the apiserver applied a delete and the
    /// response never arrived.
    pub fn arm_delete_response_lost(&self, name: &str) {
        self.lost_delete_responses
            .lock()
            .expect("poisoned")
            .insert(name.to_owned());
    }

    /// Make the next `patch_status` of `name` fail with a transport error.
    pub fn arm_patch_status_failure(&self, name: &str) {
        self.patch_status_failures
            .lock()
            .expect("poisoned")
            .insert(name.to_owned());
    }

    /// Finish a foreground deletion started by `delete_if_unchanged`: the
    /// garbage collector has removed the Pod, so the object disappears.
    pub fn finish_deletion(&self, name: &str) {
        self.inner.lock().expect("poisoned").remove(name);
    }
```

Add a free function after the `impl FakeSandboxStore` block:

```rust

/// The transport error the fake returns for an armed failure. An
/// `ErrorResponse` with a 504 code reads as a timeout, not as a 404 or 409,
/// so callers treat it as "unknown outcome".
fn synthetic_transport_error(what: &str) -> StoreError {
    StoreError::Kube(kube::Error::Api(kube::core::ErrorResponse {
        status: "Failure".to_owned(),
        message: format!("synthetic {what} (test)"),
        reason: "Timeout".to_owned(),
        code: 504,
    }))
}
```

At the top of the fake's `patch_status` body, after its `seen_namespaces` push, add:

```rust
        if self
            .patch_status_failures
            .lock()
            .expect("poisoned")
            .remove(name)
        {
            return Err(synthetic_transport_error("patch_status failure"));
        }
```

Add to `impl SandboxStore for FakeSandboxStore`, after `delete`:

```rust

    async fn list_pool_members(
        &self,
        namespace: &str,
        pool_name: &str,
    ) -> Result<Vec<Sandbox>, StoreError> {
        self.seen_namespaces
            .lock()
            .expect("poisoned")
            .push(namespace.to_owned());
        // Mirror the label selector the kube impl applies.
        Ok(self
            .inner
            .lock()
            .expect("poisoned")
            .values()
            .filter(|s| {
                s.metadata
                    .labels
                    .as_ref()
                    .and_then(|l| l.get(WARM_POOL_LABEL))
                    .map(String::as_str)
                    == Some(pool_name)
            })
            .cloned()
            .collect())
    }

    async fn delete_if_unchanged(
        &self,
        namespace: &str,
        name: &str,
        resource_version: &str,
    ) -> Result<(), StoreError> {
        self.seen_namespaces
            .lock()
            .expect("poisoned")
            .push(namespace.to_owned());
        if self.delete_conflicts.lock().expect("poisoned").contains(name) {
            return Err(StoreError::Conflict(name.to_owned()));
        }
        {
            // A block scopes the lock guard: it is released at the closing
            // brace, before the `deleted` lock below is taken.
            let mut guard = self.inner.lock().expect("poisoned");
            // Already gone: success, like the kube impl's 404.
            let Some(member) = guard.get_mut(name) else {
                return Ok(());
            };
            if member.metadata.resource_version.as_deref() != Some(resource_version) {
                return Err(StoreError::Conflict(name.to_owned()));
            }
            // Model foreground propagation: the object stays, marked for
            // deletion, until the garbage collector removes its Pod
            // (`finish_deletion`). Marking it is a write, so the
            // resourceVersion moves on and a stale claim CAS fails.
            member.metadata.deletion_timestamp = Some(
                k8s_openapi::apimachinery::pkg::apis::meta::v1::Time(chrono::Utc::now()),
            );
            member.metadata.resource_version = Some(format!("{resource_version}-deleting"));
        }
        self.deleted.lock().expect("poisoned").push(name.to_owned());
        if self
            .lost_delete_responses
            .lock()
            .expect("poisoned")
            .remove(name)
        {
            return Err(synthetic_transport_error("lost delete response"));
        }
        Ok(())
    }
```

- [ ] **Step 4: Run the tests and watch them pass.**

```bash
cargo test -p sandbawks-controller --lib store::tests
cargo test -p sandbawks-controller
```

Expected: all pass.

- [ ] **Step 5: Commit.**

```bash
cargo fmt --all
git add crates/sandbawks-controller/src/store.rs
git commit -m "controller: add pool-member listing and resourceVersion-guarded delete to SandboxStore" \
  -m "Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

- [ ] **Step 6: Write the failing warm-claim test.** Foreground deletion keeps an evicted member labelled and `Running` until its Pod is gone, so a claim listed after the delete started could select it and win the CAS on its new `resourceVersion`. (A delete that starts after the list already fails the claim's CAS, because marking the object changes its `resourceVersion`.) In `crates/sandbawks-api/src/warm_claim.rs` `mod tests`, add after `claims_first_running_candidate`:

```rust

    /// Resume-unschedulable design B2: a member whose deletion has started
    /// (it stays listed under foreground propagation) is never handed out.
    #[tokio::test(flavor = "current_thread")]
    async fn claim_skips_a_member_being_deleted() {
        let mut deleting = candidate("sbx-warm-1");
        deleting.metadata.deletion_timestamp = Some(
            k8s_openapi::apimachinery::pkg::apis::meta::v1::Time(chrono::Utc::now()),
        );
        let backend =
            FakeWarmClaim::with_pool("py", "py-pool", vec![deleting, candidate("sbx-warm-2")]);
        let got = claim_for(&backend, "ns", &requested(), "now", None)
            .await
            .unwrap()
            .expect("claim succeeds");
        assert_eq!(got.name_any(), "sbx-warm-2");
        assert_eq!(backend.applied(), vec!["sbx-warm-2"]);
    }
```

- [ ] **Step 7: Run it and watch it fail.**

```bash
cargo test -p sandbawks-api --lib warm_claim::tests::claim_skips_a_member_being_deleted
```

Expected: FAIL, `left: "sbx-warm-1"`.

- [ ] **Step 8: Implement.** In `claim_for`, change `for candidate in candidates {` to:

```rust
    // Resume-unschedulable design B2: skip members whose deletion has
    // started. Under foreground propagation (capacity eviction) they stay
    // listed and `Running` until their Pod is gone. The filter sits here,
    // not in one backend's `running_candidates`, so every backend gets it.
    for candidate in candidates
        .into_iter()
        .filter(|c| c.metadata.deletion_timestamp.is_none())
    {
```

- [ ] **Step 9: Run the tests, then commit.**

```bash
cargo test -p sandbawks-api --lib warm_claim
cargo fmt --all
git add crates/sandbawks-api/src/warm_claim.rs
git commit -m "api: never claim a warm-pool member whose deletion has started" \
  -m "Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

Expected: all pass.

---

## Task 7: Eviction candidate selection (pure) and dispatch

**Files:**
- Create: `crates/sandbawks-controller/src/capacity_eviction.rs`.
- Modify: `crates/sandbawks-controller/src/lib.rs`: module list at lines 19-41.
- Modify: `crates/sandbawks-controller/src/sandbox_recovery_metrics.rs`: enum, `label()` and test.
- Modify: `crates/sandbawks-controller/src/reconcile.rs`: replace the `seek_capacity` added in Task 4. Also change the `crate::store` import (line 47).
- Modify: `crates/sandbawks-controller/tests/resume_capacity.rs`.

- [ ] **Step 1: Write the failing tests.** Create `crates/sandbawks-controller/src/capacity_eviction.rs` with only its test module and the signatures it needs. Write the whole file now; Step 3 explains why it is final.

```rust
//! Same-pool capacity eviction for resumes the scheduler can't place
//! (resume-unschedulable design B1).
//!
//! Pure selection logic, kept out of the reconcile loop so it is testable
//! without a cluster. `reconcile::seek_capacity` reads the pool's members
//! and deletes the chosen one with a `resourceVersion` precondition.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use kube::ResourceExt;
use sandbawks_types::{Sandbox, CLAIMED_AT_ANNOTATION, WARM_POOL_LABEL};

/// `kind` of the owner a warm-pool member (claimed or not) carries.
pub const WARM_POOL_OWNER_KIND: &str = "SandboxWarmPool";

/// Name of the `SandboxWarmPool` that controls `sandbox`, if any.
///
/// A claim keeps the pool's controller `ownerReference`, so this is how a
/// claimed, resuming sandbox finds its pool.
///
/// # Parameters
///
/// - `sandbox`: the resuming sandbox.
///
/// # Returns
///
/// The pool name from the controller owner reference of kind
/// [`WARM_POOL_OWNER_KIND`], or `None` when there is none.
pub fn warm_pool_owner(sandbox: &Sandbox) -> Option<String> {
    sandbox
        .owner_references()
        .iter()
        .find(|o| o.controller == Some(true) && o.kind == WARM_POOL_OWNER_KIND)
        .map(|o| o.name.clone())
}

/// Whether `candidate` may be evicted to make room for `resuming` (design B1):
/// an **unclaimed** member of pool `pool_name` (carries the pool label, no
/// claimed-at annotation, not being deleted) with the same `spec.templateRef`,
/// and not the resuming sandbox itself.
///
/// # Parameters
///
/// - `resuming`: the sandbox whose resume Pod can't be scheduled.
/// - `pool_name`: the pool from [`warm_pool_owner`].
/// - `candidate`: a listed pool member.
///
/// # Returns
///
/// `true` when deleting `candidate` would destroy no user's sandbox.
pub fn is_eviction_candidate(resuming: &Sandbox, pool_name: &str, candidate: &Sandbox) -> bool {
    candidate.labels().get(WARM_POOL_LABEL).map(String::as_str) == Some(pool_name)
        && !candidate.annotations().contains_key(CLAIMED_AT_ANNOTATION)
        && candidate.metadata.deletion_timestamp.is_none()
        && candidate.spec.template_ref == resuming.spec.template_ref
        && candidate.metadata.name.is_some()
        && candidate.metadata.name != resuming.metadata.name
}

/// Whether `candidate`'s Pod is bound and its placement plausibly satisfies the
/// resume Pod's `nodeSelector` (design B1).
///
/// The controller doesn't read Node labels, so this approximates "bound to a
/// node that satisfies the resume Pod's `nodeSelector`" as: the candidate has
/// `status.assignedNode`, and every `resuming.spec.nodeSelector` entry appears
/// in `candidate.spec.nodeSelector`. A candidate whose scheduler honoured a
/// superset of the selector landed on a node that also satisfies the subset.
///
/// # Parameters
///
/// - `resuming`: the sandbox whose resume Pod can't be scheduled.
/// - `candidate`: an eligible pool member.
///
/// # Returns
///
/// `true` when both conditions hold.
pub fn node_selector_satisfied(resuming: &Sandbox, candidate: &Sandbox) -> bool {
    let bound = candidate
        .status
        .as_ref()
        .and_then(|s| s.assigned_node.as_deref())
        .is_some();
    if !bound {
        return false;
    }
    let empty: BTreeMap<String, String> = BTreeMap::new();
    let wanted = resuming.spec.node_selector.as_ref().unwrap_or(&empty);
    let has = candidate.spec.node_selector.as_ref().unwrap_or(&empty);
    wanted.iter().all(|(k, v)| has.get(k) == Some(v))
}

/// Pick the pool member to evict for `resuming` (design B1). A member is
/// eligible only when it is an [`is_eviction_candidate`] **and** its Pod is
/// bound to a node the resume Pod can use ([`node_selector_satisfied`]).
/// Deleting an unbound (`Pending`) member frees no occupied capacity and
/// would interfere with autoscaler scale-up, so unbound members are never
/// chosen. Among eligible members the youngest (`creationTimestamp`, so the
/// least warm-up time is lost) wins, then the lexically smallest name, so the
/// choice doesn't depend on list order.
///
/// # Parameters
///
/// - `resuming`: the sandbox whose resume Pod can't be scheduled.
/// - `pool_name`: the pool from [`warm_pool_owner`].
/// - `members`: the pool's listed members.
///
/// # Returns
///
/// A reference into `members` (the `'a` lifetime ties the result to that
/// slice, not to `resuming`), or `None` when nothing is eligible.
pub fn select_eviction_candidate<'a>(
    resuming: &Sandbox,
    pool_name: &str,
    members: &'a [Sandbox],
) -> Option<&'a Sandbox> {
    members
        .iter()
        .filter(|m| is_eviction_candidate(resuming, pool_name, m))
        .filter(|m| node_selector_satisfied(resuming, m))
        .max_by(|a, b| {
            rank(a)
                .cmp(&rank(b))
                // Reversed so that on a full tie the smaller name ranks higher.
                .then_with(|| b.metadata.name.cmp(&a.metadata.name))
        })
}

/// Ordering key: `creationTimestamp`. `Option` orders `None` below `Some`, so
/// a member with no timestamp counts as oldest.
fn rank(candidate: &Sandbox) -> Option<DateTime<Utc>> {
    candidate.metadata.creation_timestamp.as_ref().map(|t| t.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use k8s_openapi::apimachinery::pkg::apis::meta::v1::{OwnerReference, Time};
    use sandbawks_types::{ResourceRequests, SandboxSpec, SandboxStatus};

    fn at(secs: i64) -> Time {
        Time(
            Utc.timestamp_opt(1_700_000_000 + secs, 0)
                .single()
                .expect("valid fixed timestamp"),
        )
    }

    fn sb(name: &str) -> Sandbox {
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
                timeout_seconds: 0,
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

    /// An unclaimed member of pool `p`, created at offset `created`, optionally
    /// bound to `node`.
    fn member(name: &str, created: i64, node: Option<&str>) -> Sandbox {
        let mut s = sb(name);
        s.metadata.labels = Some(BTreeMap::from([(WARM_POOL_LABEL.to_owned(), "p".to_owned())]));
        s.metadata.creation_timestamp = Some(at(created));
        s.status = Some(SandboxStatus {
            assigned_node: node.map(str::to_owned),
            ..SandboxStatus::default()
        });
        s
    }

    fn owned_by(mut s: Sandbox, kind: &str, controller: bool) -> Sandbox {
        s.metadata.owner_references = Some(vec![OwnerReference {
            api_version: "sandbawks.dev/v1alpha1".into(),
            kind: kind.into(),
            name: "p".into(),
            uid: "pool-uid".into(),
            controller: Some(controller),
            block_owner_deletion: Some(true),
        }]);
        s
    }

    #[test]
    fn warm_pool_owner_needs_a_controller_pool_reference() {
        assert_eq!(warm_pool_owner(&sb("x")), None);
        assert_eq!(
            warm_pool_owner(&owned_by(sb("x"), WARM_POOL_OWNER_KIND, true)),
            Some("p".to_owned())
        );
        assert_eq!(warm_pool_owner(&owned_by(sb("x"), WARM_POOL_OWNER_KIND, false)), None);
        assert_eq!(warm_pool_owner(&owned_by(sb("x"), "ReplicaSet", true)), None);
    }

    #[test]
    fn excludes_claimed_foreign_pool_other_template_deleting_and_self() {
        let resuming = sb("sbx-resuming");
        let mut claimed = member("claimed", 1, Some("node-a"));
        claimed.metadata.annotations = Some(BTreeMap::from([(
            CLAIMED_AT_ANNOTATION.to_owned(),
            "2026-12-03T00:00:00Z".to_owned(),
        )]));
        let mut foreign = member("foreign", 2, Some("node-a"));
        foreign.metadata.labels = Some(BTreeMap::from([(
            WARM_POOL_LABEL.to_owned(),
            "other".to_owned(),
        )]));
        let mut other_tpl = member("other-tpl", 3, Some("node-a"));
        other_tpl.spec.template_ref = "different".into();
        let mut deleting = member("deleting", 4, Some("node-a"));
        deleting.metadata.deletion_timestamp = Some(at(5));
        let mut itself = member("sbx-resuming", 6, Some("node-a"));
        itself.spec.template_ref = "tpl".into();
        let members = vec![claimed, foreign, other_tpl, deleting, itself];
        assert!(select_eviction_candidate(&resuming, "p", &members).is_none());
    }

    #[test]
    fn picks_youngest_bound_member_and_never_an_unbound_one() {
        let resuming = sb("sbx-resuming");
        let members = vec![
            member("old-bound", 10, Some("node-a")),
            member("young-bound", 20, Some("node-a")),
            member("youngest-unbound", 30, None),
        ];
        let picked = select_eviction_candidate(&resuming, "p", &members).expect("candidate");
        assert_eq!(picked.metadata.name.as_deref(), Some("young-bound"));
    }

    #[test]
    fn all_unbound_members_produce_no_eviction() {
        let resuming = sb("sbx-resuming");
        let members = vec![member("b", 10, None), member("a", 10, None)];
        assert!(
            select_eviction_candidate(&resuming, "p", &members).is_none(),
            "deleting a Pending member frees no capacity and blocks autoscaler scale-up"
        );
    }

    #[test]
    fn breaks_ties_between_bound_members_by_name() {
        let resuming = sb("sbx-resuming");
        let members = vec![member("b", 10, Some("node-a")), member("a", 10, Some("node-a"))];
        let picked = select_eviction_candidate(&resuming, "p", &members).expect("candidate");
        assert_eq!(picked.metadata.name.as_deref(), Some("a"));
    }

    #[test]
    fn node_selector_must_be_a_subset_of_the_candidates() {
        let mut resuming = sb("sbx-resuming");
        resuming.spec.node_selector =
            Some(BTreeMap::from([("pool".to_owned(), "gpu".to_owned())]));
        let mut matching = member("matching", 10, Some("node-a"));
        matching.spec.node_selector =
            Some(BTreeMap::from([("pool".to_owned(), "gpu".to_owned())]));
        let other = member("other", 20, Some("node-b"));
        assert!(node_selector_satisfied(&resuming, &matching));
        assert!(!node_selector_satisfied(&resuming, &other));
        let members = vec![matching, other];
        let picked = select_eviction_candidate(&resuming, "p", &members).expect("candidate");
        assert_eq!(picked.metadata.name.as_deref(), Some("matching"));
    }
}
```

In `crates/sandbawks-controller/src/lib.rs`, add `pub mod capacity_eviction;` before `pub mod dispatch_metrics;` (line 20).

In `sandbox_recovery_metrics.rs` `outcome_label_covers_every_variant`, add:

```rust
        assert_eq!(
            RecoveryOutcome::CapacityEviction.label(),
            "capacity_eviction"
        );
```

In `tests/resume_capacity.rs`, replace the import block with:

```rust
use std::collections::BTreeMap;
use std::sync::Arc;

use chrono::Utc;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::{OwnerReference, Time};
use sandbawks_controller::{
    reconcile, FakeRuntimeAdapter, FakeSandboxStore, FakeSandboxTemplateStore,
    FakeSnapshotJobStore, PvcRetentionConfig, ReconcileContext,
};
use sandbawks_types::{
    PersistenceMode, PodStatusSummary, ResourceRequests, Sandbox, SandboxCondition, SandboxPhase,
    SandboxSpec, SandboxStatus, AWAITING_CAPACITY_CONDITION, INSUFFICIENT_CAPACITY_REASON,
    RESUME_BLOCKED_CONDITION, WARM_POOL_LABEL,
};
```

Append:

```rust
/// An unclaimed Running member of warm pool `p` with the given resource
/// version, age and bound node.
fn pool_member(name: &str, resource_version: &str, age_secs: i64, node: Option<&str>) -> Sandbox {
    let mut s = base_sandbox(name);
    s.metadata.labels = Some(BTreeMap::from([(WARM_POOL_LABEL.to_owned(), "p".to_owned())]));
    s.metadata.resource_version = Some(resource_version.to_owned());
    s.metadata.creation_timestamp = Some(Time(Utc::now() - chrono::Duration::seconds(age_secs)));
    s.status = Some(SandboxStatus {
        phase: SandboxPhase::Running,
        assigned_node: node.map(str::to_owned),
        ..SandboxStatus::default()
    });
    s
}

/// A claimed sandbox of pool `p` (the claim keeps the controller owner
/// reference), resuming with an Unschedulable Pod 30s in: past the eviction
/// grace, inside the schedule deadline.
fn claimed_resuming(name: &str) -> Sandbox {
    let mut s = resuming_filesystem(name, seconds_ago(30));
    s.metadata.owner_references = Some(vec![OwnerReference {
        api_version: "sandbawks.dev/v1alpha1".into(),
        kind: "SandboxWarmPool".into(),
        name: "p".into(),
        uid: "pool-uid".into(),
        controller: Some(true),
        block_owner_deletion: Some(true),
    }]);
    s
}

/// Design B1-B3: the youngest bound, unclaimed same-pool member is deleted,
/// and the eviction is recorded.
#[tokio::test(flavor = "current_thread")]
async fn unschedulable_claimed_resume_evicts_youngest_bound_pool_member() {
    let store = FakeSandboxStore::new();
    store.insert(claimed_resuming("sbx-claimed"));
    store.insert(pool_member("sbx-p-old", "5", 600, Some("node-a")));
    store.insert(pool_member("sbx-p-young", "7", 60, Some("node-a")));
    store.insert(pool_member("sbx-p-pending", "9", 5, None));

    reconcile("default", "sbx-claimed", ctx(&store, Arc::new(unschedulable_adapter())))
        .await
        .expect("reconcile succeeds");

    let st = store.peek("sbx-claimed").expect("present").status.expect("status");
    assert_eq!(st.phase, SandboxPhase::Resuming);
    assert!(st.condition_is_true(AWAITING_CAPACITY_CONDITION));
    assert_eq!(st.capacity_evicted_member.as_deref(), Some("sbx-p-young"));
    assert_eq!(
        *store.deleted.lock().expect("poisoned"),
        vec!["sbx-p-young".to_owned()]
    );
    let evicted = store.peek("sbx-p-young").expect("present until its Pod is gone");
    assert!(evicted.metadata.deletion_timestamp.is_some());
    assert!(store
        .peek("sbx-p-old")
        .expect("present")
        .metadata
        .deletion_timestamp
        .is_none());
}

/// Design B3: while the evicted member is still terminating, no further
/// eviction runs. Once the garbage collector removes it, the next pass may
/// evict again.
#[tokio::test(flavor = "current_thread")]
async fn one_eviction_at_a_time_until_the_evicted_member_is_gone() {
    let store = FakeSandboxStore::new();
    store.insert(claimed_resuming("sbx-claimed"));
    store.insert(pool_member("sbx-p-old", "5", 600, Some("node-a")));
    store.insert(pool_member("sbx-p-young", "7", 60, Some("node-a")));
    let adapter = Arc::new(unschedulable_adapter());

    reconcile("default", "sbx-claimed", ctx(&store, adapter.clone()))
        .await
        .expect("first eviction");
    reconcile("default", "sbx-claimed", ctx(&store, adapter.clone()))
        .await
        .expect("waits");
    assert_eq!(
        *store.deleted.lock().expect("poisoned"),
        vec!["sbx-p-young".to_owned()],
        "a still-terminating eviction must not trigger another"
    );

    store.finish_deletion("sbx-p-young");
    reconcile("default", "sbx-claimed", ctx(&store, adapter))
        .await
        .expect("second eviction");
    assert_eq!(
        *store.deleted.lock().expect("poisoned"),
        vec!["sbx-p-young".to_owned(), "sbx-p-old".to_owned()]
    );
}

/// Design B3 without bookkeeping: a terminating member blocks eviction even
/// when this sandbox never recorded `capacityEvictedMember` (another resume's
/// eviction, or a crash before the record was written).
#[tokio::test(flavor = "current_thread")]
async fn terminating_pool_member_blocks_eviction_without_bookkeeping() {
    let store = FakeSandboxStore::new();
    store.insert(claimed_resuming("sbx-claimed"));
    let mut terminating = pool_member("sbx-p-old", "5", 600, Some("node-a"));
    terminating.metadata.deletion_timestamp = Some(
        k8s_openapi::apimachinery::pkg::apis::meta::v1::Time(chrono::Utc::now()),
    );
    store.insert(terminating);
    store.insert(pool_member("sbx-p-young", "7", 60, Some("node-a")));

    reconcile("default", "sbx-claimed", ctx(&store, Arc::new(unschedulable_adapter())))
        .await
        .expect("reconcile succeeds");

    assert!(store.deleted.lock().expect("poisoned").is_empty());
}

/// Design B3 failure injection: the delete succeeds but the bookkeeping
/// patch fails. The next pass still sees the member terminating and evicts
/// nothing more.
#[tokio::test(flavor = "current_thread")]
async fn failed_bookkeeping_patch_after_eviction_does_not_evict_again() {
    let store = FakeSandboxStore::new();
    store.insert(claimed_resuming("sbx-claimed"));
    store.insert(pool_member("sbx-p-pending", "3", 5, None));
    let adapter = Arc::new(unschedulable_adapter());
    // First pass: nothing bound to evict, so only `AwaitingCapacity` is
    // patched. That leaves the eviction's record as the next status patch.
    reconcile("default", "sbx-claimed", ctx(&store, adapter.clone()))
        .await
        .expect("marks AwaitingCapacity");

    store.insert(pool_member("sbx-p-old", "5", 600, Some("node-a")));
    store.insert(pool_member("sbx-p-young", "7", 60, Some("node-a")));
    store.arm_patch_status_failure("sbx-claimed");
    assert!(
        reconcile("default", "sbx-claimed", ctx(&store, adapter.clone()))
            .await
            .is_err(),
        "the failed record surfaces as a reconcile error and a requeue"
    );
    assert_eq!(
        store.peek("sbx-claimed").expect("present").status.expect("status")
            .capacity_evicted_member,
        None
    );

    reconcile("default", "sbx-claimed", ctx(&store, adapter))
        .await
        .expect("retry pass");
    assert_eq!(
        *store.deleted.lock().expect("poisoned"),
        vec!["sbx-p-young".to_owned()]
    );
}

/// Design B3 failure injection: the delete takes effect but its response is
/// lost. Nothing is recorded, and the next pass still evicts nothing more.
#[tokio::test(flavor = "current_thread")]
async fn lost_delete_response_does_not_evict_again() {
    let store = FakeSandboxStore::new();
    store.insert(claimed_resuming("sbx-claimed"));
    store.insert(pool_member("sbx-p-old", "5", 600, Some("node-a")));
    store.insert(pool_member("sbx-p-young", "7", 60, Some("node-a")));
    store.arm_delete_response_lost("sbx-p-young");
    let adapter = Arc::new(unschedulable_adapter());

    reconcile("default", "sbx-claimed", ctx(&store, adapter.clone()))
        .await
        .expect("an unknown delete outcome is retried, not a reconcile error");
    reconcile("default", "sbx-claimed", ctx(&store, adapter))
        .await
        .expect("retry pass");

    assert_eq!(
        *store.deleted.lock().expect("poisoned"),
        vec!["sbx-p-young".to_owned()]
    );
}

/// Design B2: a member claimed between the list and the delete makes the
/// delete fail with 409. Nothing is deleted or recorded.
#[tokio::test(flavor = "current_thread")]
async fn eviction_skips_a_member_claimed_meanwhile() {
    let store = FakeSandboxStore::new();
    store.insert(claimed_resuming("sbx-claimed"));
    store.insert(pool_member("sbx-p-young", "7", 60, Some("node-a")));
    store.arm_delete_conflict("sbx-p-young");

    reconcile("default", "sbx-claimed", ctx(&store, Arc::new(unschedulable_adapter())))
        .await
        .expect("a lost race is not a reconcile error");

    let st = store.peek("sbx-claimed").expect("present").status.expect("status");
    assert!(st.condition_is_true(AWAITING_CAPACITY_CONDITION));
    assert_eq!(st.capacity_evicted_member, None);
    assert!(store.peek("sbx-p-young").is_some());
}
```

- [ ] **Step 2: Run the tests and watch them fail.**

```bash
cargo test -p sandbawks-controller --lib capacity_eviction
cargo test -p sandbawks-controller --test resume_capacity eviction
```

Expected:
- The first command passes, because the module is complete and pure (this is the pure half of B1).
- The second fails: `unschedulable_claimed_resume_evicts_youngest_bound_pool_member` panics with left `None`, right `Some("sbx-p-young")`, because the Task 4 `seek_capacity` only marks the condition.
- `outcome_label_covers_every_variant` fails to compile: `no variant CapacityEviction`.

- [ ] **Step 3: Implement the dispatch.**

In `sandbox_recovery_metrics.rs`, add the variant after `ResumeReparked`:

```rust
    /// An unclaimed warm-pool member was deleted to free capacity for a claimed
    /// sandbox's Unschedulable resume Pod (resume-unschedulable design B).
    CapacityEviction,
```

And add to `label()`: `Self::CapacityEviction => "capacity_eviction",`.

In `reconcile.rs`, extend line 47 to `use crate::store::{SandboxStore, SandboxTemplateStore, SnapshotJobStore, StoreError};` (already imported; nothing changes). Then replace the whole Task 4 `seek_capacity` function (doc comment and body) with:

```rust
/// Try to free capacity for a resume Pod the scheduler reports `Unschedulable`
/// past the eviction grace (resume-unschedulable design A3 and B1-B3).
///
/// In order:
///
/// 1. Set `AwaitingCapacity=True` once, before any delete. The owning pool
///    watches its labelled members, so the delete below wakes it, and it must
///    already see the hold (design B4) or it would refill the freed slot.
/// 2. Run only for a sandbox controlled by a `SandboxWarmPool`.
/// 3. List the pool's members. At most one eviction in flight per resuming
///    sandbox (design B3; kube-runtime never reconciles one Sandbox
///    concurrently, and two different resumes each needing a slot may each
///    evict one, by design). While any
///    of them carries a `deletionTimestamp`, do nothing. That is the
///    apiserver's own durable record of an eviction (or any other delete)
///    whose Pod still holds capacity, so it survives a controller crash, a
///    failed bookkeeping patch and a lost delete response alike.
/// 4. Pick a member with
///    [`crate::capacity_eviction::select_eviction_candidate`], and delete it
///    with its listed `resourceVersion` as a precondition. A claim that landed
///    meanwhile wins (409) and nothing happens this pass.
/// 5. On success, record `capacityEvictedMember` (informational: operators
///    see which member made room; step 3 never reads it), emit a Normal
///    `CapacityEviction` Event and count the eviction.
///
/// Read and delete failures on pool members are logged at debug and retried on
/// the next requeue: never evict on an unreadable state. The schedule deadline
/// in [`unbound_resume_trigger`] still bounds the whole wait.
///
/// # Parameters
///
/// - `ctx`, `namespace`, `name`: the reconcile context and object identity.
/// - `sandbox`: the in-memory sandbox. Its status is replaced with each patched one.
/// - `now`: the reconcile's single wall-clock read.
///
/// # Errors
///
/// Returns [`ControllerError::Store`] if patching this sandbox's own status fails.
async fn seek_capacity(
    ctx: &ReconcileContext,
    namespace: &str,
    sandbox: &mut Sandbox,
    name: &str,
    now: DateTime<Utc>,
) -> Result<(), ControllerError> {
    let mut status = sandbox.status.clone().unwrap_or_default();
    if !status.condition_is_true(AWAITING_CAPACITY_CONDITION) {
        upsert_condition(
            &mut status,
            AWAITING_CAPACITY_CONDITION,
            "True",
            INSUFFICIENT_CAPACITY_REASON,
            "resume Pod is Unschedulable; waiting for capacity",
            now,
        );
        ctx.store
            .patch_status(namespace, name, status.clone())
            .await?;
        tracing::info!(sandbox = %name, "resume Pod Unschedulable; AwaitingCapacity=True");
        sandbox.status = Some(status.clone());
    }

    let Some(pool_name) = crate::capacity_eviction::warm_pool_owner(sandbox) else {
        tracing::debug!(sandbox = %name, "no warm-pool owner; nothing to evict");
        return Ok(());
    };

    let members = match ctx.store.list_pool_members(namespace, &pool_name).await {
        Ok(members) => members,
        Err(e) => {
            tracing::debug!(sandbox = %name, error = %e, "pool member list failed; retry on requeue");
            return Ok(());
        }
    };
    // Design B3: one eviction at a time, judged from durable apiserver state.
    // A foreground-deleted member keeps its pool label and a
    // `deletionTimestamp` until its Pod is gone, so its capacity is still
    // occupied. Waiting on it (rather than on this sandbox's
    // `capacityEvictedMember`) also covers a crash or failed patch after the
    // delete, a lost delete response, and another resume's eviction in the
    // same pool.
    if let Some(terminating) = members
        .iter()
        .find(|m| m.metadata.deletion_timestamp.is_some())
    {
        tracing::debug!(
            sandbox = %name,
            member = ?terminating.metadata.name,
            "a pool member is still terminating; waiting for its capacity"
        );
        return Ok(());
    }
    let Some(candidate) =
        crate::capacity_eviction::select_eviction_candidate(sandbox, &pool_name, &members)
    else {
        tracing::debug!(sandbox = %name, pool = %pool_name, "no evictable pool member");
        return Ok(());
    };
    let (Some(candidate_name), Some(resource_version)) = (
        candidate.metadata.name.clone(),
        candidate.metadata.resource_version.clone(),
    ) else {
        tracing::debug!(sandbox = %name, "candidate lacks name or resourceVersion; skipping");
        return Ok(());
    };

    match ctx
        .store
        .delete_if_unchanged(namespace, &candidate_name, &resource_version)
        .await
    {
        Ok(()) => {
            status.capacity_evicted_member = Some(candidate_name.clone());
            ctx.store
                .patch_status(namespace, name, status.clone())
                .await?;
            sandbox.status = Some(status);
            tracing::info!(
                sandbox = %name,
                evicted = %candidate_name,
                pool = %pool_name,
                "deleted unclaimed warm-pool member to free capacity for resume"
            );
            crate::sandbox_recovery_metrics::record_recovery(
                crate::sandbox_recovery_metrics::RecoveryOutcome::CapacityEviction,
            );
            if let Some(client) = &ctx.client {
                emit_event(
                    client.clone(),
                    sandbox,
                    EventType::Normal,
                    "CapacityEviction",
                    format!(
                        "Deleted unclaimed warm-pool member {candidate_name} to free capacity \
                         for this resume"
                    ),
                )
                .await;
            }
        }
        Err(StoreError::Conflict(_)) => {
            tracing::debug!(
                sandbox = %name,
                member = %candidate_name,
                "pool member changed (claimed) before eviction; skipping this pass"
            );
        }
        Err(e) => {
            tracing::debug!(sandbox = %name, error = %e, "eviction delete failed; retry on requeue");
        }
    }
    Ok(())
}
```

- [ ] **Step 4: Run the tests and watch them pass.**

```bash
cargo test -p sandbawks-controller --lib capacity_eviction
cargo test -p sandbawks-controller --lib outcome_label_covers_every_variant
cargo test -p sandbawks-controller --test resume_capacity
cargo test -p sandbawks-controller
```

Expected: all pass.

- [ ] **Step 5: Commit.**

```bash
cargo fmt --all
git add crates/sandbawks-controller/src/capacity_eviction.rs crates/sandbawks-controller/src/lib.rs \
  crates/sandbawks-controller/src/sandbox_recovery_metrics.rs crates/sandbawks-controller/src/reconcile.rs \
  crates/sandbawks-controller/tests/resume_capacity.rs
git commit -m "controller: evict one unclaimed same-pool member for an Unschedulable resume" \
  -m "Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

> **Corrected (issue #88, 2026-12-03).** (1) Step 2's expectation that `cargo test --lib capacity_eviction` passes before Step 3 is wrong: `outcome_label_covers_every_variant` is in the same lib test binary and does not compile without `RecoveryOutcome::CapacityEviction`, so the first run fails to compile. Add the enum variant and its `label()` arm first, then the pure module's tests pass. (2) The production code is as written above. Direct tests were added for every branch the plan's tests left to code reading, in `tests/resume_capacity.rs`: `unschedulable_resume_without_pool_owner_evicts_nothing`, `failed_pool_list_evicts_nothing_then_retries`, `only_unbound_members_means_no_eviction`, `candidate_without_resource_version_is_skipped`, `other_template_member_is_not_evicted`; and in `reconcile.rs` `mod tests`, `seek_capacity_counts_only_effective_evictions` (observes the `capacity_eviction` counter via `test_counts`), and `successful_eviction_emits_a_normal_capacity_eviction_event` / `conflict_and_no_candidate_passes_emit_no_capacity_eviction_event` (a `tower_test` mock `kube::Client` in the reconcile context captures the Event POST). The list-failure test needs a new `FakeSandboxStore::arm_list_pool_members_failure(pool_name)` in `store.rs`. Later tasks need no change.

> **Corrected (issue #88, review of PR #100, 2026-12-03).** Two fixes to the code above. (1) Selection compares **effective** Pod selectors, not stored Sandbox overrides: `resolve_pod_inputs` fills an absent `nodeSelector` from the template, and warm-pool members are minted with none, so comparing stored values rejected every member for a resume that explicitly named the template's selector and treated an inheriting resume as unconstrained. `capacity_eviction.rs` gained `inherits_template_node_selector` (also used by `resolve_pod_inputs` for `fill_node_selector`) and `effective_node_selector`; `node_selector_satisfied(candidate, wanted, has)` and `select_eviction_candidate(resuming, pool, members, template_selector)` take the resolved selectors, and `seek_capacity` reads the sandbox's template (a missing or unreadable template evicts nothing) between the terminating-member gate and selection. The subset rule is unchanged. Tests: `explicit_resume_selector_matching_the_template_evicts_inheriting_member`, `inheriting_resume_is_constrained_by_the_template_selector`, `differing_effective_selectors_do_not_evict`, `both_inheriting_the_template_selector_evicts`, `missing_template_evicts_nothing`, and the `capacity_eviction` unit tests `effective_selector_inherits_only_when_absent` and `selection_compares_effective_selectors`. (2) In the dispatch's `Ok(())` arm, `record_recovery` and `emit_event` now run right after the successful delete and **before** the `capacityEvictedMember` patch. With the patch first, a failing patch (`?`) returned before the counter and Event, and later passes saw the terminating member and never reached them. Tests: `failed_bookkeeping_patch_after_eviction_does_not_evict_again` now also asserts exactly one `CapacityEviction` Event, and `seek_capacity_counts_eviction_when_bookkeeping_patch_fails` (in `reconcile.rs` `mod tests`) asserts exactly one counter increment. Also, `reconcile.rs` unit tests that call `seek_capacity` directly now need a lenient `FakeSandboxTemplateStore` on the context.

> **Corrected (issue #88, review of PR #100, round 2, 2026-12-03).** Supersedes part (1) of the note above. (1) Selectors come from the **actual Pods**, not today's template: both Pods may predate a template edit, so a template-derived "effective" selector can describe neither. `RuntimeAdapter` gained `pod_node_selector(&PodRef) -> Result<Option<BTreeMap>, RuntimeError>` (default `Ok(None)`; `PodAdapter` reads `spec.nodeSelector`; `FakeRuntimeAdapter` gained `with_pod_node_selector`, `with_missing_pod`, `with_pod_read_error`). `seek_capacity` reads the resume Pod's selector from `status.podRef` (unreadable: evict nothing) and walks `eviction_candidates_best_first`, reading each candidate's bound Pod (no podRef, 404 or error: skipped); the subset rule is unchanged. The template read, `inherits_template_node_selector`, `effective_node_selector` and `select_eviction_candidate` are gone, and `resolve_pod_inputs` is back to its original `fill_node_selector`. Tests: `template_change_after_resume_pod_creation_does_not_evict_a_cpu_member`, `member_pod_selector_superset_of_the_resume_pods_evicts`, `unconstrained_resume_pod_evicts_any_bound_member`, `unreadable_resume_pod_evicts_nothing`, `candidate_with_unreadable_pod_is_skipped_for_the_next`, adapter tests `pod_node_selector_*`. (2) Accounting is defined as **acknowledged evictions**. `SandboxStore::delete_if_unchanged` returns `DeleteOutcome::{Deleted, AlreadyGone}` (404 is `AlreadyGone`; 409 stays `StoreError::Conflict`); the counter and Event fire only on `Deleted`. A 404 between list and delete, and a lost response (unknown outcome), are not counted, nor is the retry that finds the member terminating. Tests: `member_gone_between_list_and_delete_is_not_counted_or_announced`, `lost_delete_response_does_not_evict_again` (now also asserts no Event on either pass), `seek_capacity_does_not_count_already_gone_or_unacknowledged_deletes`, and `delete_if_unchanged_maps_apiserver_statuses` in `tests/sandbox_store_kube.rs` (404 is `AlreadyGone`). `FakeSandboxStore::arm_vanish_before_delete` models the 404.

> **Corrected (issue #103, 2026-12-03).** The test `node_selector_must_be_a_subset_of_the_candidates` named in Step 1 does not exist under that name. It shipped as two tests in `capacity_eviction.rs`: `selector_subset_rule` (the subset rule) and `candidates_are_ordered_youngest_first_then_by_name_and_skip_unbound` (ordering, name tie-break and skipping unbound members). Look for those names, not the plan's.

---

## Task 8: Pool refill hold

**Files:**
- Modify: `crates/sandbawks-controller/src/warm_pool.rs`:
  - Imports: lines 34-38.
  - `WarmPoolStore` trait: lines 817-860.
  - `reconcile_pool`: uid check at lines 913-915, `plan` at line 925, `create` at line 1070.
  - `KubeWarmPoolStore` impl: after `list_members` (about line 1258).
  - `FakeWarmPoolStore` impl: after `list_members` (about line 1437).
  - Tests: lines 1471 onward.

- [ ] **Step 1: Write the failing tests.** In the warm_pool.rs `mod tests`, change the import to:

```rust
    use sandbawks_types::{
        SandboxCondition, SandboxStatus, SandboxTemplateSpec, SandboxWarmPoolSpec,
        INSUFFICIENT_CAPACITY_REASON,
    };
```

Add after `resolved_defaults()`:

```rust
    /// A claimed sandbox of pool `p`: the pool label is gone (claims strip it),
    /// but the controller owner reference to `pool("p", ..)` remains.
    /// `awaiting` sets `AwaitingCapacity=True`.
    fn claimed(name: &str, awaiting: bool) -> Sandbox {
        let mut s = member(name, "p", SandboxPhase::Resuming);
        s.metadata.labels = None;
        s.metadata.owner_references = Some(vec![OwnerReference {
            api_version: SandboxWarmPool::api_version(&()).into_owned(),
            kind: SandboxWarmPool::kind(&()).into_owned(),
            name: "p".into(),
            uid: "pool-uid-591".into(),
            controller: Some(true),
            block_owner_deletion: Some(true),
        }]);
        if awaiting {
            s.status
                .as_mut()
                .expect("member has status")
                .conditions
                .push(SandboxCondition {
                    kind: AWAITING_CAPACITY_CONDITION.into(),
                    status: "True".into(),
                    reason: Some(INSUFFICIENT_CAPACITY_REASON.into()),
                    message: None,
                    last_transition_time: None,
                });
        }
        s
    }

    #[test]
    fn refill_held_only_for_a_true_awaiting_capacity_condition() {
        assert!(!refill_held(&[]));
        assert!(!refill_held(&[claimed("a", false)]));
        assert!(refill_held(&[claimed("a", false), claimed("b", true)]));
    }

    /// A stale `AwaitingCapacity=True` left on a sandbox that is no longer
    /// actively resuming (it went `Failed`, was re-parked, or is being deleted)
    /// must not hold refills: no resume is waiting for the capacity.
    #[test]
    fn refill_not_held_by_a_stale_condition_outside_resuming() {
        for phase in [SandboxPhase::Failed, SandboxPhase::Paused, SandboxPhase::Running] {
            let mut stale = claimed("a", true);
            stale.status.as_mut().expect("claimed has status").phase = phase;
            assert!(!refill_held(&[stale]), "phase {phase:?} must not hold refills");
        }
        let mut deleting = claimed("b", true);
        deleting.metadata.deletion_timestamp = Some(
            k8s_openapi::apimachinery::pkg::apis::meta::v1::Time(chrono::Utc::now()),
        );
        assert!(!refill_held(&[deleting]), "a deleting sandbox must not hold refills");
    }

    #[test]
    fn is_controlled_by_matches_the_controller_owner_uid() {
        assert!(is_controlled_by(&claimed("a", false), "pool-uid-591"));
        assert!(!is_controlled_by(&claimed("a", false), "other-uid"));
        assert!(!is_controlled_by(&member("m", "p", SandboxPhase::Running), "pool-uid-591"));
    }

    /// Design B4: no new members while an owned sandbox waits for capacity.
    #[tokio::test]
    async fn refill_held_while_owned_sandbox_awaits_capacity() {
        let store = FakeWarmPoolStore::new().with_defaults(resolved_defaults());
        store.insert_member(member("sbx-p-0", "p", SandboxPhase::Running));
        store.insert_member(claimed("sbx-claimed", true));

        reconcile_pool(&pool("p", 2, 4), &store)
            .await
            .expect("reconcile ok");

        assert!(store.created.lock().expect("poisoned").is_empty());
        assert!(store
            .events
            .lock()
            .expect("poisoned")
            .iter()
            .any(|e| e.reason == "RefillHeld" && !e.warning));
    }

    /// Design B4: the pool refills once the condition clears.
    #[tokio::test]
    async fn refill_resumes_once_awaiting_capacity_clears() {
        let store = FakeWarmPoolStore::new().with_defaults(resolved_defaults());
        store.insert_member(member("sbx-p-0", "p", SandboxPhase::Running));
        store.insert_member(claimed("sbx-claimed", false));

        reconcile_pool(&pool("p", 2, 4), &store)
            .await
            .expect("reconcile ok");

        assert_eq!(store.created.lock().expect("poisoned").len(), 1);
    }

    /// Design B4: a resume that was marked awaiting capacity and then failed
    /// (e.g. its Pod vanished and the liveness probe folded it to `Failed`)
    /// keeps the stale condition, but the pool refills anyway.
    #[tokio::test]
    async fn refill_released_when_awaiting_resume_fails() {
        let store = FakeWarmPoolStore::new().with_defaults(resolved_defaults());
        store.insert_member(member("sbx-p-0", "p", SandboxPhase::Running));
        let mut failed = claimed("sbx-claimed", true);
        failed.status.as_mut().expect("claimed has status").phase = SandboxPhase::Failed;
        store.insert_member(failed);

        reconcile_pool(&pool("p", 2, 4), &store)
            .await
            .expect("reconcile ok");

        assert_eq!(store.created.lock().expect("poisoned").len(), 1);
    }
```

- [ ] **Step 2: Run them and watch them fail.**

```bash
cargo test -p sandbawks-controller --lib warm_pool::tests::refill
```

Expected: a compile error with `cannot find function refill_held`, `is_controlled_by` and `cannot find value AWAITING_CAPACITY_CONDITION`.

- [ ] **Step 3: Implement.**

Imports (lines 35-38):

```rust
use sandbawks_types::{
    NetworkPolicy, ResourceRequests, Sandbox, SandboxPhase, SandboxSpec, SandboxTemplate,
    SandboxWarmPool, SandboxWarmPoolStatus, AWAITING_CAPACITY_CONDITION,
};
```

Add the pure helpers directly before `pub trait WarmPoolStore` (before its doc comment at line 817):

```rust
/// Whether `sandbox` names `owner_uid` as its controller owner.
///
/// # Parameters
///
/// - `sandbox`: any sandbox.
/// - `owner_uid`: the pool's `metadata.uid`.
///
/// # Returns
///
/// `true` for a controller `ownerReference` with that uid. Claimed members
/// keep it, which is how a pool finds the sandboxes it no longer labels.
pub fn is_controlled_by(sandbox: &Sandbox, owner_uid: &str) -> bool {
    sandbox
        .owner_references()
        .iter()
        .any(|o| o.controller == Some(true) && o.uid == owner_uid)
}

/// Whether the pool must hold refills this pass (resume-unschedulable design
/// B4): some sandbox it owns is actively `Resuming`, is not being deleted, and
/// carries `AwaitingCapacity=True`, meaning a claimed sandbox is waiting for
/// the very capacity a refill would take.
///
/// The phase and deletion checks matter: the condition is cleared on bind,
/// promotion and re-park, but a resume can also leave `Resuming` another way
/// (for example its Pod vanishes and it folds to `Failed`). A stale condition
/// on such a sandbox must not hold the pool's refills forever.
///
/// # Parameters
///
/// - `owned`: every sandbox the pool controls, claimed or not.
///
/// # Returns
///
/// `true` while any of them is a live resume awaiting capacity.
pub fn refill_held(owned: &[Sandbox]) -> bool {
    owned.iter().any(|s| {
        s.metadata.deletion_timestamp.is_none()
            && s.status.as_ref().is_some_and(|st| {
                st.phase == SandboxPhase::Resuming
                    && st.condition_is_true(AWAITING_CAPACITY_CONDITION)
            })
    })
}

```

In `trait WarmPoolStore`, after `list_members`, add:

```rust

    /// List every `Sandbox` in `namespace` whose controller `ownerReference` is
    /// the pool with uid `pool_uid`, including claimed ones (which no longer
    /// carry the pool label).
    ///
    /// # Errors
    ///
    /// Returns [`StoreError`] on a backing `kube` failure.
    async fn list_owned(&self, namespace: &str, pool_uid: &str)
        -> Result<Vec<Sandbox>, StoreError>;
```

In `reconcile_pool`, replace:

```rust
    if pool.uid().is_none() {
        return Err(ControllerError::Invariant("warm pool missing uid"));
    }
```

with:

```rust
    let Some(pool_uid) = pool.uid() else {
        return Err(ControllerError::Invariant("warm pool missing uid"));
    };
```

After `let plan = plan_pool(pool.spec.min_ready, pool.spec.max_ready, &members);` add:

```rust

    // Resume-unschedulable design B4: while a sandbox this pool owns (claimed
    // ones included) waits with `AwaitingCapacity=True`, a refill would take the
    // capacity its resume needs. Hold the top-up until the condition clears
    // (the resume Pod got bound, the sandbox re-parked, or it reached Running).
    // Listed only on passes that would mint, so a steady-state pool pays nothing.
    // `&&` short-circuits, so the list (and its `?`) runs only when
    // `plan.create > 0`.
    let refill_hold =
        plan.create > 0 && refill_held(&store.list_owned(&namespace, &pool_uid).await?);
```

Replace `let create = breaker.allowed_create;` with:

```rust
    let create = if refill_hold {
        0
    } else {
        breaker.allowed_create
    };
    if refill_hold {
        store
            .record_event(
                pool,
                PoolEvent::normal(
                    "RefillHeld",
                    format!(
                        "Holding {} refill(s): a sandbox owned by this pool is waiting for \
                         capacity to resume",
                        plan.create
                    ),
                ),
            )
            .await;
    }
```

Add to `impl WarmPoolStore for KubeWarmPoolStore`, after `list_members`:

```rust

    #[tracing::instrument(
        skip_all,
        name = "pool:controller::list_owned",
        fields(namespace = %namespace)
    )]
    async fn list_owned(
        &self,
        namespace: &str,
        pool_uid: &str,
    ) -> Result<Vec<Sandbox>, StoreError> {
        // Claimed sandboxes have lost the pool label, so a label selector can't
        // find them. List the namespace and keep the ones this pool controls.
        let all = self
            .sandboxes(namespace)
            .list(&ListParams::default())
            .await?
            .items;
        Ok(all
            .into_iter()
            .filter(|s| is_controlled_by(s, pool_uid))
            .collect())
    }
```

Add to `impl WarmPoolStore for FakeWarmPoolStore`, after `list_members`:

```rust

    async fn list_owned(
        &self,
        _namespace: &str,
        pool_uid: &str,
    ) -> Result<Vec<Sandbox>, StoreError> {
        Ok(self
            .members
            .lock()
            .expect("poisoned")
            .iter()
            .filter(|s| is_controlled_by(s, pool_uid))
            .cloned()
            .collect())
    }
```

- [ ] **Step 4: Run the tests and watch them pass.**

```bash
cargo test -p sandbawks-controller --lib warm_pool::tests
cargo test -p sandbawks-controller --test warm_pool
cargo test -p sandbawks-controller --test warm_pool_metrics
```

Expected: all pass. Existing pools have no owned sandbox with the condition, so their behaviour is unchanged.

- [ ] **Step 5: Commit.**

```bash
cargo fmt --all
git add crates/sandbawks-controller/src/warm_pool.rs
git commit -m "controller: hold warm-pool refills while an owned sandbox awaits capacity" \
  -m "Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

## Task 9: envd proxy "no capacity" message

**Files:**
- Modify: `crates/sandbawks-api/src/envd_cache.rs`:
  - Import: line 41.
  - `CachedSandbox`: lines 103-129.
  - `from_sandbox`: lines 133-144.
  - `not_ready`: lines 164-171.
  - `NotReady`: lines 186-202.
  - `can_serve_within_silent_window`: lines 205-230.
  - Literal at line 480.
  - Test helper literal at line 872.
  - Tests at lines 586-1050.
- Modify: `crates/sandbawks-api/src/routes/envd_proxy.rs`:
  - Literal at line 452.
  - `not_ready_message`: lines 688-711.
  - Test literals at lines 3204, 3218, 3241, 3253, 3267, 3288, 3299, 3407, 3445, 3586, 3627, 3675, 3683, 3719, 3747, 3769, 3792 and 3814.

- [ ] **Step 1: Write the failing tests.** In the `envd_cache.rs` tests, change line 591 to:

```rust
    use sandbawks_types::{
        ResourceQuantity, ResourceRequests, SandboxCondition, SandboxSpec, SandboxStatus,
        INSUFFICIENT_CAPACITY_REASON,
    };
```

Add after `readiness_failed_phase_is_terminal`:

```rust
    #[test]
    fn readiness_paused_resume_blocked_is_flagged_and_not_parked() {
        // A sandbox re-parked for lack of capacity, with `/connect` having
        // flipped `desiredPhase=Running` again.
        let cache = EnvdCache::new();
        cache.apply(&sandbox_with_status(
            "sbx-1",
            Some(SandboxPhase::Running),
            SandboxStatus {
                phase: SandboxPhase::Paused,
                conditions: vec![SandboxCondition {
                    kind: RESUME_BLOCKED_CONDITION.into(),
                    status: "True".into(),
                    reason: Some(INSUFFICIENT_CAPACITY_REASON.into()),
                    message: None,
                    last_transition_time: None,
                }],
                ..Default::default()
            },
        ));
        let Readiness::NotReady(nr) = cache.lookup(NS, "sbx-1").unwrap().readiness() else {
            panic!("expected NotReady");
        };
        assert!(nr.resume_blocked);
        assert!(!nr.terminal, "a re-parked sandbox can resume later");
        assert!(
            !nr.can_serve_within_silent_window(),
            "no capacity: tell the caller now instead of parking silently"
        );
    }
```

In the `envd_proxy.rs` tests, after `not_ready_message_transient_names_phase_and_pod`, add:

```rust
    #[test]
    fn not_ready_message_resume_blocked_says_no_capacity() {
        let detail = NotReady {
            sandbox_phase: SandboxPhase::Paused,
            pod: None,
            failure_reason: None,
            terminal: false,
            resume_blocked: true,
        };
        assert_eq!(
            not_ready_message(&detail),
            "no capacity to resume this sandbox; call connect again later"
        );
    }

    #[test]
    fn not_ready_message_resume_blocked_only_applies_while_paused() {
        // Once a fresh resume is under way the generic restoring notice applies.
        let detail = NotReady {
            sandbox_phase: SandboxPhase::Resuming,
            pod: None,
            failure_reason: None,
            terminal: false,
            resume_blocked: true,
        };
        assert!(not_ready_message(&detail).contains("restoring its state"));
    }
```

- [ ] **Step 2: Run them and watch them fail.**

```bash
cargo test -p sandbawks-api resume_blocked
```

Expected: a compile error with `struct NotReady has no field named resume_blocked` and `cannot find value RESUME_BLOCKED_CONDITION`.

- [ ] **Step 3: Implement.**

In `envd_cache.rs`, change line 41 to:

```rust
use sandbawks_types::{PodStatusSummary, Sandbox, SandboxPhase, RESUME_BLOCKED_CONDITION};
```

Add a `CachedSandbox` field after `failure_reason`:

```rust

    /// Whether `status.conditions` carries `ResumeBlocked=True`: the controller
    /// re-parked this sandbox because no node had capacity for its resume Pod
    /// (resume-unschedulable design A6).
    pub resume_blocked: bool,
```

In `from_sandbox`, after `failure_reason: ...,` add:

```rust
            resume_blocked: status.is_some_and(|s| s.condition_is_true(RESUME_BLOCKED_CONDITION)),
```

In `not_ready`, after `terminal: self.is_terminal(),` add `resume_blocked: self.resume_blocked,`.

Add a `NotReady` field after `terminal`:

```rust

    /// `true` when the controller re-parked the sandbox for lack of capacity
    /// (`ResumeBlocked=True`). While the phase is `Paused` the gateway tells the
    /// caller to connect again later instead of "restoring its state".
    pub resume_blocked: bool,
```

At the top of the body of `can_serve_within_silent_window`, before the mid-restore `if`, add:

```rust
        // A capacity re-park (design A6) will not start serving inside the short
        // park: no resume is running until the caller connects again.
        if self.resume_blocked && self.sandbox_phase == SandboxPhase::Paused {
            return false;
        }
```

Add `resume_blocked: false,` after `terminal: false,` in the `wait_until_ready` literal (line 480) and in the `transient_not_ready` test helper (line 872).

In `envd_proxy.rs`, add a constant before `fn not_ready_message`:

```rust
/// Notice for a sandbox the controller re-parked because no node had capacity
/// for its resume Pod (resume-unschedulable design A6). The status code is
/// unchanged; only the wording tells the caller to reconnect later.
const RESUME_BLOCKED_NOTICE: &str = "no capacity to resume this sandbox; call connect again later";
```

At the top of `not_ready_message`'s body add:

```rust
    if !detail.terminal && detail.resume_blocked && detail.sandbox_phase == SandboxPhase::Paused {
        return RESUME_BLOCKED_NOTICE.to_owned();
    }
```

Add `resume_blocked: false,` after `terminal: ...,` in the `classify_sandbox` literal (line 452) and in every `NotReady { ... }` test literal at lines 3204, 3218, 3241, 3253, 3267, 3288, 3299, 3407, 3445, 3586, 3627, 3675, 3683, 3719, 3747, 3769, 3792 and 3814. The compiler lists any you miss as `missing field resume_blocked`.

- [ ] **Step 4: Run the tests and watch them pass.**

```bash
cargo test -p sandbawks-api resume_blocked
cargo test -p sandbawks-api
```

Expected: all pass.

- [ ] **Step 5: Commit.**

```bash
cargo fmt --all
git add crates/sandbawks-api/src/envd_cache.rs crates/sandbawks-api/src/routes/envd_proxy.rs
git commit -m "api: tell callers a re-parked sandbox has no capacity to resume" \
  -m "Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

## Task 10: Helm, docs, changelog and full verification

**Files:**
- Modify: `deploy/helm/sandbawks/values.yaml`: `controller.restore` at lines 170-185.
- Modify: `deploy/helm/sandbawks/templates/controller-deployment.yaml`: env at lines 151-156.
- Modify: `site/src/content/docs/reference/helm-chart.md`: table at lines 109-113.
- Modify: `site/src/content/docs/reference/custom-resources/sandbox.md`: status table at lines 425-451, condition types at lines 494-501.
- Create: `changelog/20261203T120000Z-resume-unschedulable-capacity.md`.
- Verify: `deploy/crds/sandboxes.sandbawks.dev.yaml`.

> **Corrected (issue #91, 2026-12-03).** (1) CI's `chart-version-bump` check fails any PR that touches `deploy/helm/sandbawks` without changing `Chart.yaml` `version`, so this task also bumps `version` from 0.1.31 to 0.1.32 (`appVersion` stays: it names the image tag and moves only in release commits). (2) The `resumeParkedAt` doc says the controller withholds a resume while the stamp is "at or after" `lastActivityTimestamp`, matching `sandbox.rs`, not "newer than". (3) The `resumeLastAttempt` row in `sandbox.md` is reworded, because filesystem resumes now stamp it too (Task 2). (4) The changelog's Helm bullet also names the chart version.

- [ ] **Step 1: Helm values.** In `values.yaml`:
- Replace the `scheduleDeadlineSeconds` comment (the 3 lines starting `# \`SANDBAWKS_RESUME_SCHEDULE_DEADLINE_SECS\``) with:

```yaml
    # `SANDBAWKS_RESUME_SCHEDULE_DEADLINE_SECS` — how long a resume Pod may stay
    # unbound (no node had capacity) before the controller gives up on the
    # resume and re-parks the sandbox in `Paused` (condition `ResumeBlocked`).
    # Applies to both persistence modes. The next client connect retries.
```

- After `scheduleDeadlineSeconds: 120` add:

```yaml
    # `SANDBAWKS_RESUME_EVICTION_GRACE_SECS` — how long a resume Pod the scheduler
    # reports `Unschedulable` waits before the controller deletes one unclaimed
    # member of the sandbox's own warm pool to make room (and holds that pool's
    # refills while the resume waits).
    evictionGraceSeconds: 10
```

- [ ] **Step 2: Deployment env.** In `controller-deployment.yaml`, after the `SANDBAWKS_RESUME_SCHEDULE_DEADLINE_SECS` entry (two lines), add:

```yaml
            - name: SANDBAWKS_RESUME_EVICTION_GRACE_SECS
              value: {{ .Values.controller.restore.evictionGraceSeconds | quote }}
```

- [ ] **Step 3: Docs.**
- In `helm-chart.md`, replace the `scheduleDeadlineSeconds` row and add a row under it:

```markdown
| `controller.restore.scheduleDeadlineSeconds` | `120` | How long a resume Pod can stay unscheduled before the controller abandons the resume and returns the sandbox to `Paused` with condition `ResumeBlocked` (`SANDBAWKS_RESUME_SCHEDULE_DEADLINE_SECS`). The sandbox's data is kept; the next connect retries. |
| `controller.restore.evictionGraceSeconds` | `10` | How long a resume Pod the scheduler reports `Unschedulable` waits before the controller deletes one unclaimed member of the sandbox's own warm pool to free room (`SANDBAWKS_RESUME_EVICTION_GRACE_SECS`). |
```

- In `custom-resources/sandbox.md`, add after the `podStatus` row of the status table:

```markdown
| `resumeParkedAt` | string (RFC 3339) | When the controller last returned the sandbox to `Paused` because its resume Pod couldn't be scheduled. While this is newer than `lastActivityTimestamp`, the controller doesn't start another resume; the next connect does. Cleared when a resume reaches `Running`. |
| `capacityEvictedMember` | string | Name of the warm-pool member the controller deleted to make room for this sandbox's resume. Cleared when the resume reaches `Running` or the sandbox is re-parked. |
```

- In the same file, add to the condition-types table:

```markdown
| `ResumeBlocked` | A resume was abandoned because no node had capacity for the resume Pod, and the sandbox returned to `Paused` (status `True`, reason `InsufficientCapacity`). Set to `False` when a later resume reaches `Running`. |
| `AwaitingCapacity` | The resume Pod is `Unschedulable` and the controller is trying to free capacity (status `True`, reason `InsufficientCapacity`). Set to `False` once the Pod is scheduled, on re-park, or on promotion. While it is `True`, the owning warm pool doesn't create new members. |
```

- [ ] **Step 4: Changelog.** Create `changelog/20261203T120000Z-resume-unschedulable-capacity.md`:

```markdown
# Resumes that can't be scheduled re-park instead of hanging

Date: 2026-12-03T12:00:00Z

## Problem

A claimed sandbox could wait in `Resuming` forever when its resume Pod was
`Unschedulable`. Filesystem resumes never stamped `resumeLastAttempt`, so their
readiness deadline could not be measured, and they had no schedule deadline at
all. Snapshot resumes recreated an unschedulable Pod until the restart budget
ran out and then failed terminally, although the sandbox had only lacked
capacity. A warm-pool member could also take the slot a resuming claimed
sandbox needed.

## Change

- Filesystem resumes now stamp `resumeLastAttempt` and reset
  `resumeRestartCount` on `Paused → Resuming`. A `Resuming` sandbox without the
  stamp measures from `lastTransitionTime`, so sandboxes stuck before the
  upgrade recover on the first reconcile.
- One Unschedulable probe for both persistence modes:
  - Past `SANDBAWKS_RESUME_EVICTION_GRACE_SECS` (default 10 s), the controller
    sets `AwaitingCapacity=True`.
  - Past the schedule deadline it re-parks the sandbox. The new
    `(Resuming, ResumeUnschedulable) → (Paused, ReparkUnschedulable)` edge
    deletes the resume Pod, keeps PVCs and `snapshotRef`, sets
    `ResumeBlocked=True` and `resumeParkedAt`, and emits a Warning Event.
  - Snapshot resumes no longer recreate an unbound Pod.
- `desiredPhase=Running` doesn't resume a re-parked sandbox again until fresher
  client activity arrives (a `/connect`). Promotion to `Running` clears every
  capacity breadcrumb.
- For a claimed sandbox, the controller deletes one unclaimed same-pool,
  same-template member whose Pod is bound to a matching node (youngest first; unbound members are never chosen). It uses a
  `resourceVersion` delete precondition so a concurrent claim wins, and runs one
  eviction at a time.
- `reconcile_pool` creates no members while a sandbox it owns has
  `AwaitingCapacity=True` (Normal Event `RefillHeld`).
- The envd proxy answers "no capacity to resume this sandbox; call connect again
  later" for a re-parked sandbox, without the silent park.
- New status fields `resumeParkedAt` and `capacityEvictedMember` (CRD
  regenerated). New Helm value `controller.restore.evictionGraceSeconds`. New
  recovery metric outcomes `resume_reparked` and `capacity_eviction`.
- Status merge patches now send an explicit `null` for `podStatus`,
  `resumeParkedAt` and `capacityEvictedMember`, so clearing them reaches the
  apiserver.

## Deviations from the design

- A failed re-park Pod delete doesn't roll back the phase. Status is patched
  before side effects (invariant #1), so a parked sandbox whose Pod survived
  re-drives the delete through a `(Paused, ResumeUnschedulable)` self-loop.
- "Bound to a node that satisfies the resume Pod's nodeSelector" is
  approximated without reading Nodes. The member must have an assigned node,
  and the resuming sandbox's `nodeSelector` must be a subset of the member's.
```

- [ ] **Step 5: Run the full verification.**

```bash
cargo run -p sandbawks-types --bin crdgen -- deploy/crds
git status --porcelain deploy/crds
just check
```

Expected:
- `git status --porcelain deploy/crds` prints nothing, because Task 1 already committed the regenerated CRD.
- `just check` passes: fmt-check is clean, clippy reports no warnings with `-D warnings`, and every workspace test passes.

If `helm` is installed, also run `helm lint deploy/helm/sandbawks`. Expected: `1 chart(s) linted, 0 chart(s) failed`.

- [ ] **Step 6: Commit.**

```bash
git add deploy/helm/sandbawks/values.yaml deploy/helm/sandbawks/templates/controller-deployment.yaml \
  site/src/content/docs/reference/helm-chart.md site/src/content/docs/reference/custom-resources/sandbox.md \
  changelog/20261203T120000Z-resume-unschedulable-capacity.md
git commit -m "docs, helm: eviction grace knob, re-park status fields and changelog" \
  -m "Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

## Risks and notes for the implementer

- **Borrowing in `reconcile`.** The Resuming probes take `&mut sandbox` inside `let trigger = match &job_obs { ... }`. That compiles because `derive_trigger(&sandbox, ..)` returns an owned `Option<Trigger>`, so its shared borrow ends before the arm runs. If the borrow checker complains, compute the probe result into a local before the outer `match`.
- **Clippy constraints.**
  - `rust-version` is 1.80. Avoid `Option::is_none_or`, and avoid `map_or(true, ..)` / `map_or(false, ..)` (`clippy::unnecessary_map_or`).
  - The code above uses `match`, `is_some_and` and let-else.
  - Test-only helpers in `tests/resume_capacity.rs` are added in the task that first uses them, so `-D warnings` never sees an unused helper or import.
- **Pool requeue.** The pool controller watches only labelled members. A claimed sandbox's `AwaitingCapacity` clearing reaches the pool on its 10 s `WARM_POOL_REQUEUE` heartbeat. The eviction delete of a labelled member requeues the pool immediately, which is why `AwaitingCapacity=True` is patched first.
- **Env tunables.** `restore_config.rs` remains the only test binary that sets restore env vars. Every other test relies on the 10 s grace and 120 s deadline defaults.

### Critical Files for Implementation
- crates/sandbawks-controller/src/reconcile.rs
- crates/sandbawks-controller/src/state_machine.rs
- crates/sandbawks-controller/src/store.rs
- crates/sandbawks-controller/src/warm_pool.rs
- crates/sandbawks-controller/src/capacity_eviction.rs (new)
