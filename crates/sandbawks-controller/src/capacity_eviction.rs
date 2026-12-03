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
        s.metadata.labels = Some(BTreeMap::from([(
            WARM_POOL_LABEL.to_owned(),
            "p".to_owned(),
        )]));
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
        assert_eq!(
            warm_pool_owner(&owned_by(sb("x"), WARM_POOL_OWNER_KIND, false)),
            None
        );
        assert_eq!(
            warm_pool_owner(&owned_by(sb("x"), "ReplicaSet", true)),
            None
        );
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
        let members = vec![
            member("b", 10, Some("node-a")),
            member("a", 10, Some("node-a")),
        ];
        let picked = select_eviction_candidate(&resuming, "p", &members).expect("candidate");
        assert_eq!(picked.metadata.name.as_deref(), Some("a"));
    }

    #[test]
    fn node_selector_must_be_a_subset_of_the_candidates() {
        let mut resuming = sb("sbx-resuming");
        resuming.spec.node_selector = Some(BTreeMap::from([("pool".to_owned(), "gpu".to_owned())]));
        let mut matching = member("matching", 10, Some("node-a"));
        matching.spec.node_selector = Some(BTreeMap::from([("pool".to_owned(), "gpu".to_owned())]));
        let other = member("other", 20, Some("node-b"));
        assert!(node_selector_satisfied(&resuming, &matching));
        assert!(!node_selector_satisfied(&resuming, &other));
        let members = vec![matching, other];
        let picked = select_eviction_candidate(&resuming, "p", &members).expect("candidate");
        assert_eq!(picked.metadata.name.as_deref(), Some("matching"));
    }
}
