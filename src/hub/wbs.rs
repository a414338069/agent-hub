use std::collections::{BTreeSet, HashMap, VecDeque};

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::json;

use super::{
    Hub, ensure_initiative_active, is_code_taken, load_initiative, load_work_package,
    load_work_packages_for_initiative, next_code_number, now_millis, record_event,
    require_non_empty, validate_code,
};
use crate::error::HubError;
use crate::model::*;

fn find_cycle_nodes(
    nodes: &[(i64, String)],
    deps_by_package: &HashMap<i64, Vec<i64>>,
) -> Vec<String> {
    let mut indegree: HashMap<i64, usize> = nodes
        .iter()
        .map(|(id, _)| (*id, deps_by_package.get(id).map_or(0, Vec::len)))
        .collect();
    let mut dependents: HashMap<i64, Vec<i64>> = HashMap::new();
    for (package_id, deps) in deps_by_package {
        for dep_id in deps {
            dependents.entry(*dep_id).or_default().push(*package_id);
        }
    }
    let mut queue: VecDeque<i64> = indegree
        .iter()
        .filter_map(|(id, degree)| (*degree == 0).then_some(*id))
        .collect();
    let mut visited = 0_usize;
    while let Some(id) = queue.pop_front() {
        visited += 1;
        if let Some(next_ids) = dependents.get(&id) {
            for next_id in next_ids {
                if let Some(degree) = indegree.get_mut(next_id) {
                    *degree = degree.saturating_sub(1);
                    if *degree == 0 {
                        queue.push_back(*next_id);
                    }
                }
            }
        }
    }
    if visited == nodes.len() {
        return Vec::new();
    }
    nodes
        .iter()
        .filter(|(id, _)| indegree.get(id).copied().unwrap_or(0) > 0)
        .map(|(_, code)| code.clone())
        .collect()
}

pub(super) fn all_dependencies_done(
    conn: &Connection,
    work_package_id: i64,
) -> Result<bool, HubError> {
    let pending: i64 = conn.query_row(
        "SELECT COUNT(*)
         FROM work_package_deps edge
         JOIN work_packages dep ON dep.id = edge.depends_on_id
         WHERE edge.work_package_id = ?1 AND dep.status <> ?2",
        params![work_package_id, WorkPackageStatus::Done.as_str()],
        |row| row.get(0),
    )?;
    Ok(pending == 0)
}

/// Promote every BLOCKED_BY_DEP package whose prerequisites are all DONE.
/// Must only be called while the initiative is active.
pub(super) fn unlock_eligible_dependents(
    conn: &Connection,
    initiative_id: i64,
    actor: Actor,
    events: &mut Vec<TimelineEvent>,
) -> Result<u32, HubError> {
    let mut unlocked = 0_u32;
    loop {
        let blocked_ids: Vec<i64> = {
            let mut statement = conn.prepare(
                "SELECT id FROM work_packages
                 WHERE initiative_id = ?1 AND status = 'BLOCKED_BY_DEP'
                 ORDER BY id",
            )?;
            let rows = statement.query_map(params![initiative_id], |row| row.get::<_, i64>(0))?;
            let mut ids = Vec::new();
            for row in rows {
                ids.push(row?);
            }
            ids
        };
        let mut changed = false;
        for package_id in blocked_ids {
            if all_dependencies_done(conn, package_id)? {
                let now = now_millis();
                conn.execute(
                    "UPDATE work_packages SET status = ?1, updated_at = ?2 WHERE id = ?3",
                    params![WorkPackageStatus::ReadyForDev.as_str(), now, package_id],
                )?;
                events.push(record_event(
                    conn,
                    initiative_id,
                    Some(package_id),
                    TimelineEventType::WorkPackageStateChanged,
                    actor,
                    None,
                    json!({
                        "from": WorkPackageStatus::BlockedByDep.as_str(),
                        "to": WorkPackageStatus::ReadyForDev.as_str(),
                        "reason": "all_dependencies_done",
                    }),
                )?);
                unlocked += 1;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    Ok(unlocked)
}

impl Hub {
    /// Create a WBS batch atomically. Any invalid dependency or cycle rolls
    /// back every package, edge and code allocation in this call.
    pub fn create_work_packages(
        &mut self,
        initiative_id: i64,
        inputs: Vec<NewWorkPackage>,
    ) -> Result<Vec<WorkPackage>, HubError> {
        let mut events = Vec::new();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let initiative = load_initiative(&tx, initiative_id)?;
        ensure_initiative_active(&initiative)?;
        if inputs.is_empty() {
            tx.commit()?;
            return Ok(Vec::new());
        }

        // Reserve every explicit code before allocating any automatic code.
        // Otherwise an earlier auto-coded package could steal a later
        // explicit code and make an otherwise valid batch order-dependent.
        let mut seen_codes: BTreeSet<String> = BTreeSet::new();
        for input in &inputs {
            require_non_empty("work_package title", &input.title)?;
            if let Some(code) = &input.code {
                validate_code("work package", code)?;
                if !seen_codes.insert(code.clone()) || is_code_taken(&tx, "work_packages", code)? {
                    return Err(HubError::DuplicateCode(code.clone()));
                }
            }
        }
        let mut next_number = next_code_number(&tx, "work_packages", "WP")?;
        let mut codes = Vec::with_capacity(inputs.len());
        for input in &inputs {
            if let Some(code) = &input.code {
                codes.push(code.clone());
            } else {
                let code = loop {
                    let candidate = format!("WP-{next_number:03}");
                    next_number = next_number
                        .checked_add(1)
                        .ok_or_else(|| HubError::Validation("code sequence overflow".into()))?;
                    if !seen_codes.contains(&candidate)
                        && !is_code_taken(&tx, "work_packages", &candidate)?
                    {
                        break candidate;
                    }
                };
                seen_codes.insert(code.clone());
                codes.push(code);
            }
        }

        let now = now_millis();
        let mut batch_ids = Vec::with_capacity(inputs.len());
        for (input, code) in inputs.iter().zip(codes.iter()) {
            tx.execute(
                "INSERT INTO work_packages
                    (code, initiative_id, title, description, scope, non_goals, verify_cmd,
                     is_high_risk, high_risk_released, status, review_round, gate_failures,
                     conflict_retries, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 0, ?9, 0, 0, 0, ?10, ?10)",
                params![
                    code,
                    initiative_id,
                    input.title,
                    input.description,
                    input.scope,
                    input.non_goals,
                    input.verify_cmd,
                    input.is_high_risk,
                    WorkPackageStatus::Draft.as_str(),
                    now
                ],
            )?;
            batch_ids.push(tx.last_insert_rowid());
        }

        let batch_by_code: HashMap<String, i64> = codes
            .iter()
            .cloned()
            .zip(batch_ids.iter().copied())
            .collect();

        for ((input, package_id), package_code) in
            inputs.iter().zip(batch_ids.iter()).zip(codes.iter())
        {
            let mut dep_ids = BTreeSet::new();
            for dependency_code in &input.depends_on {
                validate_code("dependency", dependency_code)?;
                let dependency_id = if let Some(id) = batch_by_code.get(dependency_code) {
                    *id
                } else {
                    let found: Option<(i64, i64)> = tx
                        .query_row(
                            "SELECT id, initiative_id FROM work_packages WHERE code = ?1",
                            params![dependency_code],
                            |row| Ok((row.get(0)?, row.get(1)?)),
                        )
                        .optional()?;
                    match found {
                        Some((id, owner_initiative_id)) if owner_initiative_id == initiative_id => {
                            id
                        }
                        Some(_) => {
                            return Err(HubError::CrossInitiativeDependency {
                                package_code: package_code.clone(),
                                dependency_code: dependency_code.clone(),
                            });
                        }
                        None => {
                            return Err(HubError::UnknownDependency {
                                package_code: package_code.clone(),
                                dependency_code: dependency_code.clone(),
                            });
                        }
                    }
                };
                dep_ids.insert(dependency_id);
            }
            for dep_id in dep_ids {
                tx.execute(
                    "INSERT INTO work_package_deps (work_package_id, depends_on_id)
                     VALUES (?1, ?2)",
                    params![package_id, dep_id],
                )?;
            }
        }

        let initiative_packages: Vec<(i64, String)> = {
            let mut statement =
                tx.prepare("SELECT id, code FROM work_packages WHERE initiative_id = ?1")?;
            let rows = statement.query_map(params![initiative_id], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
            })?;
            let mut packages = Vec::new();
            for row in rows {
                packages.push(row?);
            }
            packages
        };
        let mut deps_by_package: HashMap<i64, Vec<i64>> = initiative_packages
            .iter()
            .map(|(id, _)| (*id, Vec::new()))
            .collect();
        {
            let mut statement = tx.prepare(
                "SELECT edge.work_package_id, edge.depends_on_id
                 FROM work_package_deps edge
                 JOIN work_packages package ON package.id = edge.work_package_id
                 WHERE package.initiative_id = ?1",
            )?;
            let rows = statement.query_map(params![initiative_id], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?))
            })?;
            for row in rows {
                let (package_id, dep_id) = row?;
                deps_by_package.entry(package_id).or_default().push(dep_id);
            }
        }
        let cycle_codes = find_cycle_nodes(&initiative_packages, &deps_by_package);
        if !cycle_codes.is_empty() {
            return Err(HubError::DagCycle { codes: cycle_codes });
        }

        for ((input, package_id), code) in inputs.iter().zip(batch_ids.iter()).zip(codes.iter()) {
            events.push(record_event(
                &tx,
                initiative_id,
                Some(*package_id),
                TimelineEventType::WorkPackageCreated,
                Actor::Architect,
                None,
                json!({
                    "code": code,
                    "title": input.title,
                    "is_high_risk": input.is_high_risk,
                    "depends_on": input.depends_on,
                }),
            )?);
        }

        if initiative.blueprint_locked {
            for package_id in &batch_ids {
                let target = if all_dependencies_done(&tx, *package_id)? {
                    WorkPackageStatus::ReadyForDev
                } else {
                    WorkPackageStatus::BlockedByDep
                };
                tx.execute(
                    "UPDATE work_packages SET status = ?1, updated_at = ?2 WHERE id = ?3",
                    params![target.as_str(), now, package_id],
                )?;
                events.push(record_event(
                    &tx,
                    initiative_id,
                    Some(*package_id),
                    TimelineEventType::WorkPackageStateChanged,
                    Actor::System,
                    None,
                    json!({
                        "from": WorkPackageStatus::Draft.as_str(),
                        "to": target.as_str(),
                        "reason": "scheduled_after_creation",
                    }),
                )?);
            }
        }

        let mut packages = Vec::with_capacity(batch_ids.len());
        for package_id in &batch_ids {
            packages.push(load_work_package(&tx, *package_id)?);
        }
        tx.commit()?;
        self.dispatch(&events);
        Ok(packages)
    }

    pub fn get_work_package(&self, work_package_id: i64) -> Result<WorkPackage, HubError> {
        load_work_package(&self.conn, work_package_id)
    }

    pub fn list_work_packages(&self, initiative_id: i64) -> Result<Vec<WorkPackage>, HubError> {
        load_work_packages_for_initiative(&self.conn, initiative_id)
    }

    pub fn list_all_work_packages(&self) -> Result<Vec<WorkPackage>, HubError> {
        super::load_all_work_packages(&self.conn)
    }
}
