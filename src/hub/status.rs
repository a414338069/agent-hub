use std::collections::BTreeMap;

use super::{Hub, is_globally_paused};
use crate::error::HubError;
use crate::model::*;

fn count_u32(count: i64) -> u32 {
    u32::try_from(count).unwrap_or(u32::MAX)
}

impl Hub {
    /// Aggregate persisted state without changing it. `latest_event_id` is the
    /// snapshot cursor consumed by the CLI before it opens the SSE stream.
    pub fn status_summary(&self) -> Result<StatusSummary, HubError> {
        let globally_paused = is_globally_paused(&self.conn)?;

        let mut initiatives = InitiativeCounts::default();
        {
            let mut statement = self
                .conn
                .prepare("SELECT status, COUNT(*) FROM initiatives GROUP BY status")?;
            let rows = statement.query_map([], |row| {
                Ok((row.get::<_, InitiativeStatus>(0)?, row.get::<_, i64>(1)?))
            })?;
            for row in rows {
                let (status, count) = row?;
                let count = count_u32(count);
                initiatives.total = initiatives.total.saturating_add(count);
                match status {
                    InitiativeStatus::Active => initiatives.active = count,
                    InitiativeStatus::Paused => initiatives.paused = count,
                    InitiativeStatus::Completed => initiatives.completed = count,
                    InitiativeStatus::Cancelled => initiatives.cancelled = count,
                }
            }
        }

        let mut work_packages = WorkPackageCounts::default();
        let mut by_status = BTreeMap::new();
        {
            let mut statement = self
                .conn
                .prepare("SELECT status, COUNT(*) FROM work_packages GROUP BY status")?;
            let rows = statement.query_map([], |row| {
                Ok((row.get::<_, WorkPackageStatus>(0)?, row.get::<_, i64>(1)?))
            })?;
            for row in rows {
                let (status, count) = row?;
                let count = count_u32(count);
                work_packages.total = work_packages.total.saturating_add(count);
                by_status.insert(status.as_str().to_owned(), count);
            }
        }
        work_packages.by_status = by_status;

        let mut decisions = DecisionCounts::default();
        {
            let mut statement = self.conn.prepare(
                "SELECT status, owner_tier, COUNT(*) FROM decisions GROUP BY status, owner_tier",
            )?;
            let rows = statement.query_map([], |row| {
                Ok((
                    row.get::<_, DecisionStatus>(0)?,
                    row.get::<_, OwnerTier>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            })?;
            for row in rows {
                let (status, tier, count) = row?;
                let count = count_u32(count);
                match status {
                    DecisionStatus::Open => {
                        decisions.open = decisions.open.saturating_add(count);
                        match tier {
                            OwnerTier::Human => {
                                decisions.open_human = decisions.open_human.saturating_add(count)
                            }
                            OwnerTier::Architect => {
                                decisions.open_architect =
                                    decisions.open_architect.saturating_add(count)
                            }
                        }
                    }
                    DecisionStatus::Resolved => decisions.resolved = count,
                }
            }
        }

        let latest_event_id: Option<i64> =
            self.conn
                .query_row("SELECT MAX(id) FROM timeline_events", [], |row| row.get(0))?;

        Ok(StatusSummary {
            globally_paused,
            initiatives,
            work_packages,
            decisions,
            latest_event_id,
            storage: self.storage_info()?,
        })
    }
}
