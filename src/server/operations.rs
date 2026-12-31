//! Async phase-based Git orchestration for HTTP handlers.
//!
//! SQLite and synchronous Git subprocess phases run on Tokio's blocking pool.
//! A per-canonical-repository `tokio::sync::Mutex` serializes Git mutations
//! within one repository only. The mechanical gate's `verify_cmd` is awaited
//! with `tokio::process::Command` after releasing that repository lock.

use std::path::PathBuf;

use super::{ApiError, AppState};
use crate::{
    Actor, CleanupReport, Decision, GateOutcome, GitOpsError, Hub, HubError, Initiative,
    LocalGitEngine, MergeCompletion, PreparedWorktree, TimelineEventType, WorkPackage,
    WorkPackageStatus,
};

pub(crate) struct ApprovedReview {
    pub(crate) work_package: WorkPackage,
    pub(crate) merge: Option<MergeCompletion>,
    pub(crate) decision: Option<Decision>,
    pub(crate) cleanup_warning: Option<String>,
}

fn ensure_active(initiative: &Initiative) -> Result<(), HubError> {
    match initiative.status {
        crate::InitiativeStatus::Active => Ok(()),
        crate::InitiativeStatus::Paused => Err(HubError::InitiativePaused {
            initiative_id: initiative.id,
        }),
        _ => Err(HubError::InitiativeNotActive {
            initiative_id: initiative.id,
        }),
    }
}

fn missing_binding(work_package_id: i64) -> GitOpsError {
    GitOpsError::MissingWorktreeBinding { work_package_id }
}

fn snapshot_binding(package: &WorkPackage) -> Result<PreparedWorktree, GitOpsError> {
    let worktree_path = package
        .worktree_path
        .as_deref()
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .ok_or_else(|| missing_binding(package.id))?;
    let branch_name = package
        .branch_name
        .as_deref()
        .map(str::trim)
        .filter(|branch| !branch.is_empty())
        .ok_or_else(|| missing_binding(package.id))?;
    Ok(PreparedWorktree {
        worktree_path: PathBuf::from(worktree_path),
        branch_name: branch_name.to_owned(),
    })
}

async fn repo_path_for_package(state: &AppState, work_package_id: i64) -> Result<String, ApiError> {
    state
        .blocking(move |state| {
            let hub = state.hub()?;
            let package = hub.get_work_package(work_package_id)?;
            let initiative = hub.get_initiative(package.initiative_id)?;
            Ok(initiative.repo_path)
        })
        .await
}

async fn repo_path_for_initiative(
    state: &AppState,
    initiative_id: i64,
) -> Result<String, ApiError> {
    state
        .blocking(move |state| {
            let hub = state.hub()?;
            Ok(hub.get_initiative(initiative_id)?.repo_path)
        })
        .await
}

pub(crate) async fn claim(
    state: &AppState,
    work_package_id: i64,
    harness: Option<&str>,
) -> Result<WorkPackage, ApiError> {
    let repo_path = repo_path_for_package(state, work_package_id).await?;
    let _repo_guard = state.acquire_repo_lock(&repo_path).await;
    let harness = harness.map(str::to_owned);
    state
        .blocking(move |state| claim_locked(&state, work_package_id, harness.as_deref()))
        .await
}

fn claim_locked(
    state: &AppState,
    work_package_id: i64,
    harness: Option<&str>,
) -> Result<WorkPackage, ApiError> {
    let (initiative, package) = {
        let hub = state.hub()?;
        let package = hub.get_work_package(work_package_id)?;
        let initiative = hub.get_initiative(package.initiative_id)?;
        ensure_active(&initiative)?;
        if package.status == WorkPackageStatus::Paused {
            return Err(HubError::WorkPackagePaused { work_package_id }.into());
        }
        if package.status != WorkPackageStatus::ReadyForDev {
            return Err(HubError::InvalidTransition {
                work_package_id,
                from: package.status,
                to: WorkPackageStatus::InDev,
            }
            .into());
        }
        let occupied = crate::hub::count_delivery_slots(&hub.conn, initiative.id)?;
        if occupied >= initiative.max_concurrency {
            return Err(HubError::ConcurrencyLimitReached {
                initiative_id: initiative.id,
                limit: initiative.max_concurrency,
            }
            .into());
        }
        (initiative, package)
    };

    let prepared = state.git().prepare_claim(&initiative, &package)?;
    let outcome = (|| {
        let mut hub = state.hub()?;
        let current = hub.get_work_package(work_package_id)?;
        let current_initiative = hub.get_initiative(current.initiative_id)?;
        ensure_active(&current_initiative)?;
        if current.status == WorkPackageStatus::Paused {
            return Err(ApiError::from(HubError::WorkPackagePaused {
                work_package_id,
            }));
        }
        if current.status != WorkPackageStatus::ReadyForDev {
            return Err(ApiError::from(HubError::InvalidTransition {
                work_package_id,
                from: current.status,
                to: WorkPackageStatus::InDev,
            }));
        }
        let worktree_path = prepared.worktree_path.to_string_lossy();
        hub.bind_worktree(
            work_package_id,
            worktree_path.as_ref(),
            &prepared.branch_name,
        )?;
        match hub.claim_work_package_with_harness(work_package_id, harness) {
            Ok(claimed) => Ok(claimed),
            Err(error) => {
                let _ = hub.clear_worktree(work_package_id);
                Err(ApiError::from(error))
            }
        }
    })();
    if outcome.is_err() {
        let _ = state.git().cleanup_prepared(&initiative, &prepared);
    }
    outcome
}

pub(crate) async fn submit(
    state: &AppState,
    work_package_id: i64,
    summary: &str,
) -> Result<GateOutcome, ApiError> {
    let summary = summary.to_owned();
    let repo_path = repo_path_for_package(state, work_package_id).await?;
    let repo_guard = state.acquire_repo_lock(&repo_path).await;

    // Revalidate after acquiring the repository bucket; this is the same short
    // precheck as before, but without a global permit and without `Mutex<Hub>`
    // held during Git work.
    let (initiative, package, prepared) = state
        .blocking(move |state| {
            let hub = state.hub()?;
            let package = hub.get_work_package(work_package_id)?;
            let initiative = hub.get_initiative(package.initiative_id)?;
            ensure_active(&initiative)?;
            if package.status == WorkPackageStatus::Paused {
                return Err(HubError::WorkPackagePaused { work_package_id }.into());
            }
            if package.status != WorkPackageStatus::InDev {
                return Err(HubError::InvalidTransition {
                    work_package_id,
                    from: package.status,
                    to: WorkPackageStatus::GateChecking,
                }
                .into());
            }
            let prepared = snapshot_binding(&package)?;
            Ok((initiative, package, prepared))
        })
        .await?;

    let evidence = if let Some(engine) = state
        .git()
        .as_any()
        .downcast_ref::<LocalGitEngine>()
        .cloned()
    {
        // Hold the repo bucket only while collecting status/diff evidence.
        let gate_initiative = initiative.clone();
        let gate_package = package.clone();
        let gate_prepared = prepared.clone();
        let blocking_engine = engine.clone();
        let prepared_gate = state
            .blocking(move |_| {
                blocking_engine
                    .prepare_async_gate(&gate_initiative, &gate_package, &gate_prepared)
                    .map_err(ApiError::from)
            })
            .await?;
        drop(repo_guard);
        engine
            .complete_async_gate(prepared_gate)
            .await
            .map_err(ApiError::from)?
    } else {
        // Backwards-compatible path for injected test/fake GitPhaseEngine
        // implementations that only implement the original synchronous trait.
        // Release the bucket before entering the potentially slow gate so even
        // a wrapped/fake engine cannot recreate the old global serialization.
        drop(repo_guard);
        let gate_initiative = initiative.clone();
        let gate_package = package.clone();
        let gate_prepared = prepared.clone();
        let evidence = state
            .blocking(move |state| {
                state
                    .git()
                    .run_gate_phase(&gate_initiative, &gate_package, &gate_prepared)
                    .map_err(ApiError::from)
            })
            .await?;
        evidence
    };
    let evidence_value = serde_json::to_value(&evidence)
        .map_err(|error| ApiError::from(HubError::Serialization(error.to_string())))?;

    state
        .blocking(move |state| {
            let mut hub = state.hub()?;
            let current = hub.get_work_package(work_package_id)?;
            let current_initiative = hub.get_initiative(current.initiative_id)?;
            ensure_active(&current_initiative)?;
            if current.status == WorkPackageStatus::Paused {
                return Err(HubError::WorkPackagePaused { work_package_id }.into());
            }
            if current.status != WorkPackageStatus::InDev {
                return Err(HubError::InvalidTransition {
                    work_package_id,
                    from: current.status,
                    to: WorkPackageStatus::GateChecking,
                }
                .into());
            }
            let expected_worktree = prepared.worktree_path.to_string_lossy();
            if current.worktree_path.as_deref() != Some(expected_worktree.as_ref())
                || current.branch_name.as_deref() != Some(prepared.branch_name.as_str())
            {
                return Err(HubError::Validation(
                    "work package worktree binding changed while the mechanical gate was running"
                        .into(),
                )
                .into());
            }

            hub.submit_work_package_with_evidence(work_package_id, &summary, &evidence_value)?;
            if evidence.passed {
                let updated = hub.record_gate_passed(work_package_id, "Mechanical gate passed")?;
                Ok(GateOutcome::Passed {
                    work_package: updated,
                    evidence,
                })
            } else {
                let failure_summary = evidence.failure_summary();
                let updated = hub.record_gate_failure(work_package_id, &failure_summary)?;
                let decision = if updated.status == WorkPackageStatus::BlockedOnHuman {
                    hub.open_decision_for_work_package(work_package_id)?
                } else {
                    None
                };
                Ok(GateOutcome::Failed {
                    work_package: updated,
                    evidence,
                    decision,
                })
            }
        })
        .await
}

pub(crate) async fn approve_review(
    state: &AppState,
    work_package_id: i64,
    comment: &str,
) -> Result<ApprovedReview, ApiError> {
    let repo_path = repo_path_for_package(state, work_package_id).await?;
    let _repo_guard = state.acquire_repo_lock(&repo_path).await;
    let comment = comment.to_owned();
    state
        .blocking(move |state| approve_review_locked(&state, work_package_id, &comment))
        .await
}

fn approve_review_locked(
    state: &AppState,
    work_package_id: i64,
    comment: &str,
) -> Result<ApprovedReview, ApiError> {
    let mut hub = state.hub()?;
    let current = hub.get_work_package(work_package_id)?;
    let initiative = hub.get_initiative(current.initiative_id)?;
    ensure_active(&initiative)?;
    // An external merge may have completed just before a pause/cancel changed
    // state (or a Git error may have interrupted the merge). In that case the
    // package is still MERGING: a retried approve resumes the merge without
    // emitting a second ReviewApproved event.
    let package = if current.status == WorkPackageStatus::Merging {
        current
    } else {
        let package = hub.approve_review(work_package_id, comment)?;
        if package.status != WorkPackageStatus::Merging {
            let decision = if package.status == WorkPackageStatus::BlockedOnHuman {
                hub.open_decision_for_work_package(work_package_id)?
            } else {
                None
            };
            return Ok(ApprovedReview {
                work_package: package,
                merge: None,
                decision,
                cleanup_warning: None,
            });
        }
        package
    };
    let prepared = snapshot_binding(&package)?;
    drop(hub);

    // `git merge` happens here with neither the Hub mutex nor a Tokio worker.
    let merge = state.git().merge_into_integration(&initiative, &package)?;
    match merge {
        MergeCompletion::Merged => {
            let mut hub = state.hub()?;
            let merged = hub.complete_merge(work_package_id)?;
            drop(hub);

            match state.git().cleanup_binding(
                &initiative,
                prepared.worktree_path.to_string_lossy().as_ref(),
                &prepared.branch_name,
            ) {
                Ok(_) => {
                    let mut hub = state.hub()?;
                    let work_package = hub.clear_worktree(work_package_id)?;
                    Ok(ApprovedReview {
                        work_package,
                        merge: Some(MergeCompletion::Merged),
                        decision: None,
                        cleanup_warning: None,
                    })
                }
                Err(error) => {
                    // `complete_merge` already committed DONE. A cleanup failure
                    // (typically Windows os error 32 on a held handle) must not
                    // become HTTP 500: keep the worktree/branch binding so the
                    // fallback cleanup can retry, record a warning timeline
                    // event and return the merged package with the warning.
                    let warning = cleanup_warning(&error);
                    let worktree_path = prepared.worktree_path.to_string_lossy();
                    let hub = state.hub()?;
                    record_cleanup_deferred(
                        &hub,
                        &merged,
                        worktree_path.as_ref(),
                        &prepared.branch_name,
                        &warning,
                        &error,
                    )?;
                    let work_package = hub.get_work_package(work_package_id)?;
                    Ok(ApprovedReview {
                        work_package,
                        merge: Some(MergeCompletion::Merged),
                        decision: None,
                        cleanup_warning: Some(warning),
                    })
                }
            }
        }
        MergeCompletion::Conflict { detail } => {
            let mut hub = state.hub()?;
            let work_package = hub.report_merge_conflict(work_package_id, &detail)?;
            let decision = if work_package.status == WorkPackageStatus::BlockedOnHuman {
                hub.open_decision_for_work_package(work_package_id)?
            } else {
                None
            };
            Ok(ApprovedReview {
                work_package,
                merge: Some(MergeCompletion::Conflict { detail }),
                decision,
                cleanup_warning: None,
            })
        }
    }
}

fn cleanup_warning(error: &GitOpsError) -> String {
    format!(
        "work package merged and marked DONE, but worktree cleanup failed and was deferred; \
         the worktree/branch binding is retained for fallback cleanup: {error}"
    )
}

fn record_cleanup_deferred(
    hub: &Hub,
    package: &WorkPackage,
    worktree_path: &str,
    branch_name: &str,
    warning: &str,
    error: &GitOpsError,
) -> Result<(), ApiError> {
    let event = crate::hub::record_event(
        &hub.conn,
        package.initiative_id,
        Some(package.id),
        TimelineEventType::CleanupDeferred,
        Actor::System,
        None,
        serde_json::json!({
            "warning": warning,
            "error": error.to_string(),
            "worktree_path": worktree_path,
            "branch_name": branch_name,
            "merge_outcome": "merged",
            "binding_retained": true,
            "retry": ["cleanup", "complete_initiative"],
        }),
    )
    .map_err(ApiError::from)?;
    hub.dispatch(&[event]);
    Ok(())
}

pub(crate) async fn complete_initiative(
    state: &AppState,
    initiative_id: i64,
) -> Result<Initiative, ApiError> {
    let repo_path = repo_path_for_initiative(state, initiative_id).await?;
    let _repo_guard = state.acquire_repo_lock(&repo_path).await;
    state
        .blocking(move |state| complete_initiative_locked(&state, initiative_id))
        .await
}

fn complete_initiative_locked(
    state: &AppState,
    initiative_id: i64,
) -> Result<Initiative, ApiError> {
    let (completed, packages) = {
        let mut hub = state.hub()?;
        let initiative = hub.complete_initiative(initiative_id)?;
        let packages = hub.list_work_packages(initiative_id)?;
        (initiative, packages)
    };
    state.git().cleanup_all(&completed)?;
    let mut hub = state.hub()?;
    for package in &packages {
        if package.worktree_path.is_some() || package.branch_name.is_some() {
            let _ = hub.clear_worktree(package.id)?;
        }
    }
    let sync_result = match state.antigravity_brain_dir() {
        Some(dir) => hub.sync_architect_usage_at(initiative_id, None, dir),
        None => hub.sync_architect_usage(initiative_id, None),
    };
    if let Err(error) = sync_result {
        eprintln!(
            "agent-hub: best-effort architect usage sync failed for initiative {initiative_id}: {error}"
        );
    }
    Ok(hub.get_initiative(initiative_id)?)
}

pub(crate) async fn cancel_initiative(
    state: &AppState,
    initiative_id: i64,
) -> Result<Initiative, ApiError> {
    let repo_path = repo_path_for_initiative(state, initiative_id).await?;
    let _repo_guard = state.acquire_repo_lock(&repo_path).await;
    state
        .blocking(move |state| cancel_initiative_locked(&state, initiative_id))
        .await
}

fn cancel_initiative_locked(state: &AppState, initiative_id: i64) -> Result<Initiative, ApiError> {
    let (cancelled, packages) = {
        let mut hub = state.hub()?;
        let initiative = hub.cancel_initiative(initiative_id)?;
        let packages = hub.list_work_packages(initiative_id)?;
        (initiative, packages)
    };
    state.git().cleanup_all(&cancelled)?;
    let mut hub = state.hub()?;
    for package in &packages {
        if package.worktree_path.is_some() || package.branch_name.is_some() {
            let _ = hub.clear_worktree(package.id)?;
        }
    }
    Ok(hub.get_initiative(initiative_id)?)
}

pub(crate) async fn cleanup_initiative(
    state: &AppState,
    initiative_id: i64,
) -> Result<CleanupReport, ApiError> {
    let repo_path = repo_path_for_initiative(state, initiative_id).await?;
    let _repo_guard = state.acquire_repo_lock(&repo_path).await;
    state
        .blocking(move |state| cleanup_initiative_locked(&state, initiative_id))
        .await
}

fn cleanup_initiative_locked(
    state: &AppState,
    initiative_id: i64,
) -> Result<CleanupReport, ApiError> {
    let (initiative, packages) = {
        let hub = state.hub()?;
        let initiative = hub.get_initiative(initiative_id)?;
        let packages = hub.list_work_packages(initiative_id)?;
        (initiative, packages)
    };
    let mut report = state.git().cleanup_all(&initiative)?;
    let mut cleared = 0_usize;
    let mut hub = state.hub()?;
    for package in &packages {
        if package.worktree_path.is_some() || package.branch_name.is_some() {
            let _ = hub.clear_worktree(package.id)?;
            cleared += 1;
        }
    }
    report.cleared_bindings = cleared;
    Ok(report)
}
