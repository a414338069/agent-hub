use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::json;

use super::{
    Hub, SESSION_COLUMNS, ensure_initiative_active, load_handoff, load_initiative, load_session,
    load_work_package, map_session_row, now_millis, record_event, require_non_empty, token_to_i64,
};
use crate::error::HubError;
use crate::model::*;

pub(crate) use timeline_page::TimelineEventJson;

mod timeline_page {
    use serde::Serialize;
    use serde_json::value::RawValue;

    use crate::model::{Actor, TimelineEventType};

    /// API-facing timeline event whose payload is kept as raw JSON. Reading the
    /// payload never parses it into `serde_json::Value`, and serializing the
    /// response embeds the raw JSON directly (no parse -> re-serialize round).
    #[derive(Debug, Serialize)]
    pub(crate) struct TimelineEventJson {
        pub id: i64,
        pub initiative_id: i64,
        pub work_package_id: Option<i64>,
        pub event_type: TimelineEventType,
        pub actor: Actor,
        pub session_id: Option<String>,
        pub payload: Box<RawValue>,
        pub created_at: i64,
    }
}

impl Hub {
    /// Append the next session-chain entry for a work package. `seq` is
    /// allocated monotonically across both seats; only one ACTIVE session per
    /// (work package, seat) is permitted.
    pub fn register_session(
        &mut self,
        work_package_id: i64,
        harness: &str,
        session_id: &str,
        seat: Seat,
        token_used: u64,
    ) -> Result<SessionRecord, HubError> {
        require_non_empty("harness", harness)?;
        require_non_empty("session_id", session_id)?;
        let token_used_db = token_to_i64(token_used)?;
        let mut events = Vec::new();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let package = load_work_package(&tx, work_package_id)?;
        let initiative = load_initiative(&tx, package.initiative_id)?;
        ensure_initiative_active(&initiative)?;
        if package.status == WorkPackageStatus::Paused {
            return Err(HubError::WorkPackagePaused { work_package_id });
        }
        if matches!(
            package.status,
            WorkPackageStatus::Done | WorkPackageStatus::Cancelled
        ) {
            return Err(HubError::SessionRegistrationNotAllowed {
                work_package_id,
                status: package.status,
            });
        }
        let active_count: i64 = tx.query_row(
            "SELECT COUNT(*) FROM session_chain
             WHERE work_package_id = ?1 AND seat = ?2 AND status = 'ACTIVE'",
            params![work_package_id, seat.as_str()],
            |row| row.get(0),
        )?;
        if active_count > 0 {
            return Err(HubError::ActiveSessionExists {
                work_package_id,
                seat: seat.as_str(),
            });
        }
        let duplicate_count: i64 = tx.query_row(
            "SELECT COUNT(*) FROM session_chain
             WHERE work_package_id = ?1 AND session_id = ?2",
            params![work_package_id, session_id],
            |row| row.get(0),
        )?;
        if duplicate_count > 0 {
            return Err(HubError::Validation(format!(
                "session {session_id} is already registered for work package {work_package_id}"
            )));
        }
        let next_seq: i64 = tx.query_row(
            "SELECT COALESCE(MAX(seq), 0) + 1 FROM session_chain WHERE work_package_id = ?1",
            params![work_package_id],
            |row| row.get(0),
        )?;
        let now = now_millis();
        tx.execute(
            "INSERT INTO session_chain
                (work_package_id, seq, harness, session_id, seat, status, token_used,
                 rounds_in_session, started_at, ended_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0, ?8, NULL)",
            params![
                work_package_id,
                next_seq,
                harness.trim(),
                session_id,
                seat.as_str(),
                SessionStatus::Active.as_str(),
                token_used_db,
                now
            ],
        )?;
        let session = load_session(&tx, work_package_id, session_id)?;
        events.push(record_event(
            &tx,
            initiative.id,
            Some(work_package_id),
            TimelineEventType::SessionRegistered,
            Actor::from(seat),
            Some(session_id),
            json!({
                "seq": session.seq,
                "harness": session.harness,
                "seat": seat.as_str(),
                "token_used": token_used,
            }),
        )?);
        tx.commit()?;
        self.dispatch(&events);
        Ok(session)
    }

    /// Mark the currently ACTIVE lead session of a work package as FAILED and
    /// stamp its `ended_at` in the caller's transaction. Returns the failed
    /// session id when one existed. Only execution anomalies of kind Error
    /// prove the delivery turn died; Blocked/Timeout wait and keep the slot.
    pub(crate) fn fail_active_lead_session_tx(
        tx: &Connection,
        work_package_id: i64,
        now: i64,
    ) -> Result<Option<String>, HubError> {
        let active: Option<String> = tx
            .query_row(
                "SELECT session_id FROM session_chain
                 WHERE work_package_id = ?1 AND seat = 'lead' AND status = 'ACTIVE'
                 LIMIT 1",
                params![work_package_id],
                |row| row.get(0),
            )
            .optional()?;
        let Some(session_id) = active else {
            return Ok(None);
        };
        tx.execute(
            "UPDATE session_chain SET status = 'FAILED', ended_at = ?1
             WHERE work_package_id = ?2 AND session_id = ?3 AND status = 'ACTIVE'",
            params![now, work_package_id, session_id],
        )?;
        Ok(Some(session_id))
    }

    /// Update the latest reported token waterline for an ACTIVE session.
    pub fn update_session_usage(
        &mut self,
        work_package_id: i64,
        session_id: &str,
        token_used: u64,
    ) -> Result<SessionRecord, HubError> {
        let token_used_db = token_to_i64(token_used)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let package = load_work_package(&tx, work_package_id)?;
        let initiative = load_initiative(&tx, package.initiative_id)?;
        ensure_initiative_active(&initiative)?;
        if package.status == WorkPackageStatus::Paused {
            return Err(HubError::WorkPackagePaused { work_package_id });
        }
        let session = load_session(&tx, work_package_id, session_id)?;
        if session.status != SessionStatus::Active {
            return Err(HubError::SessionNotActive {
                work_package_id,
                session_id: session_id.to_owned(),
                status: session.status,
            });
        }
        tx.execute(
            "UPDATE session_chain SET token_used = ?1
             WHERE work_package_id = ?2 AND session_id = ?3",
            params![token_used_db, work_package_id, session_id],
        )?;
        let updated = load_session(&tx, work_package_id, session_id)?;
        tx.commit()?;
        Ok(updated)
    }

    /// Archive an ACTIVE session without creating a handoff. Saving a handoff
    /// performs the same archive atomically.
    pub fn rotate_session(
        &mut self,
        work_package_id: i64,
        session_id: &str,
    ) -> Result<SessionRecord, HubError> {
        let mut events = Vec::new();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let package = load_work_package(&tx, work_package_id)?;
        let initiative = load_initiative(&tx, package.initiative_id)?;
        ensure_initiative_active(&initiative)?;
        if package.status == WorkPackageStatus::Paused {
            return Err(HubError::WorkPackagePaused { work_package_id });
        }
        let session = load_session(&tx, work_package_id, session_id)?;
        if session.status != SessionStatus::Active {
            return Err(HubError::SessionNotActive {
                work_package_id,
                session_id: session_id.to_owned(),
                status: session.status,
            });
        }
        let now = now_millis();
        tx.execute(
            "UPDATE session_chain SET status = 'ROTATED', ended_at = ?1
             WHERE work_package_id = ?2 AND session_id = ?3",
            params![now, work_package_id, session_id],
        )?;
        events.push(record_event(
            &tx,
            initiative.id,
            Some(work_package_id),
            TimelineEventType::SessionRotated,
            Actor::from(session.seat),
            Some(session_id),
            json!({
                "seq": session.seq,
                "reason": "explicit_rotation",
            }),
        )?);
        let updated = load_session(&tx, work_package_id, session_id)?;
        tx.commit()?;
        self.dispatch(&events);
        Ok(updated)
    }

    /// True when the active Lead session has reached either rotation
    /// threshold: `handoff_token_threshold` tokens or
    /// `handoff_round_threshold` rounds in that session.
    pub fn should_rotate_session(&self, work_package_id: i64) -> Result<bool, HubError> {
        load_work_package(&self.conn, work_package_id)?;
        let active_session_id: Option<String> = self
            .conn
            .query_row(
                "SELECT session_id FROM session_chain
                 WHERE work_package_id = ?1 AND seat = ?2 AND status = 'ACTIVE'
                 ORDER BY seq DESC LIMIT 1",
                params![work_package_id, Seat::Lead.as_str()],
                |row| row.get(0),
            )
            .optional()?;
        let Some(session_id) = active_session_id else {
            return Ok(false);
        };
        let session = load_session(&self.conn, work_package_id, &session_id)?;
        Ok(session.token_used >= self.config.handoff_token_threshold
            || session.rounds_in_session >= self.config.handoff_round_threshold)
    }

    pub fn list_sessions(&self, work_package_id: i64) -> Result<Vec<SessionRecord>, HubError> {
        load_work_package(&self.conn, work_package_id)?;
        let sql = format!(
            "SELECT {SESSION_COLUMNS} FROM session_chain
             WHERE work_package_id = ?1 ORDER BY seq"
        );
        let mut statement = self.conn.prepare_cached(&sql)?;
        let rows = statement.query_map(params![work_package_id], map_session_row)?;
        let mut sessions = Vec::new();
        for row in rows {
            sessions.push(row?);
        }
        Ok(sessions)
    }

    /// Persist a versioned handoff and archive its ACTIVE source session in
    /// the same transaction.
    pub fn save_handoff(
        &mut self,
        work_package_id: i64,
        input: NewHandoff,
    ) -> Result<Handoff, HubError> {
        require_non_empty("source_session_id", &input.source_session_id)?;
        require_non_empty("progress_summary", &input.progress_summary)?;
        require_non_empty("next_actions", &input.next_actions)?;
        let mut events = Vec::new();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let package = load_work_package(&tx, work_package_id)?;
        let initiative = load_initiative(&tx, package.initiative_id)?;
        ensure_initiative_active(&initiative)?;
        if package.status == WorkPackageStatus::Paused {
            return Err(HubError::WorkPackagePaused { work_package_id });
        }
        let session = load_session(&tx, work_package_id, &input.source_session_id)?;
        if session.status != SessionStatus::Active {
            return Err(HubError::SessionNotActive {
                work_package_id,
                session_id: input.source_session_id.clone(),
                status: session.status,
            });
        }
        let version: i64 = tx.query_row(
            "SELECT COALESCE(MAX(version), 0) + 1 FROM handoffs WHERE work_package_id = ?1",
            params![work_package_id],
            |row| row.get(0),
        )?;
        let changed_files = serde_json::to_string(&input.changed_files)
            .map_err(|error| HubError::Serialization(error.to_string()))?;
        let now = now_millis();
        tx.execute(
            "INSERT INTO handoffs
                (work_package_id, source_session_id, version, progress_summary, changed_files,
                 key_decisions, remaining_risks, next_actions, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                work_package_id,
                &input.source_session_id,
                version,
                &input.progress_summary,
                changed_files,
                &input.key_decisions,
                &input.remaining_risks,
                &input.next_actions,
                now
            ],
        )?;
        let handoff_id = tx.last_insert_rowid();
        tx.execute(
            "UPDATE session_chain SET status = 'ROTATED', ended_at = ?1
             WHERE work_package_id = ?2 AND session_id = ?3 AND status = 'ACTIVE'",
            params![now, work_package_id, &input.source_session_id],
        )?;
        let handoff = load_handoff(&tx, handoff_id)?;
        events.push(record_event(
            &tx,
            initiative.id,
            Some(work_package_id),
            TimelineEventType::HandoffSaved,
            Actor::from(session.seat),
            Some(&input.source_session_id),
            json!({
                "handoff_id": handoff.id,
                "version": handoff.version,
                "source_session_id": handoff.source_session_id,
            }),
        )?);
        events.push(record_event(
            &tx,
            initiative.id,
            Some(work_package_id),
            TimelineEventType::SessionRotated,
            Actor::from(session.seat),
            Some(&input.source_session_id),
            json!({
                "seq": session.seq,
                "reason": "handoff_saved",
                "handoff_version": handoff.version,
            }),
        )?);
        tx.commit()?;
        self.dispatch(&events);
        Ok(handoff)
    }

    pub fn latest_handoff(&self, work_package_id: i64) -> Result<Option<Handoff>, HubError> {
        load_work_package(&self.conn, work_package_id)?;
        let handoff_id: Option<i64> = self
            .conn
            .query_row(
                "SELECT id FROM handoffs
                 WHERE work_package_id = ?1 ORDER BY version DESC LIMIT 1",
                params![work_package_id],
                |row| row.get(0),
            )
            .optional()?;
        match handoff_id {
            Some(id) => load_handoff(&self.conn, id).map(Some),
            None => Ok(None),
        }
    }

    pub fn list_handoffs(&self, work_package_id: i64) -> Result<Vec<Handoff>, HubError> {
        load_work_package(&self.conn, work_package_id)?;
        let ids: Vec<i64> = {
            let mut statement = self
                .conn
                .prepare("SELECT id FROM handoffs WHERE work_package_id = ?1 ORDER BY version")?;
            let rows = statement.query_map(params![work_package_id], |row| row.get::<_, i64>(0))?;
            let mut ids = Vec::new();
            for row in rows {
                ids.push(row?);
            }
            ids
        };
        let mut handoffs = Vec::with_capacity(ids.len());
        for id in ids {
            handoffs.push(load_handoff(&self.conn, id)?);
        }
        Ok(handoffs)
    }

    pub fn list_timeline_events(&self, initiative_id: i64) -> Result<Vec<TimelineEvent>, HubError> {
        load_initiative(&self.conn, initiative_id)?;
        self.query_timeline(
            "SELECT id, initiative_id, work_package_id, event_type, actor, session_id, payload, created_at
             FROM timeline_events WHERE initiative_id = ?1 ORDER BY id",
            params![initiative_id],
        )
    }

    pub fn timeline_for_work_package(
        &self,
        work_package_id: i64,
    ) -> Result<Vec<TimelineEvent>, HubError> {
        load_work_package(&self.conn, work_package_id)?;
        self.query_timeline(
            "SELECT id, initiative_id, work_package_id, event_type, actor, session_id, payload, created_at
             FROM timeline_events WHERE work_package_id = ?1 ORDER BY id",
            params![work_package_id],
        )
    }

    /// Paginated initiative timeline. `limit` selects the newest N records
    /// (optionally older than `before_id`) while the returned array stays in
    /// ascending id order, so a client can prepend an older page directly.
    pub(crate) fn list_timeline_events_page(
        &self,
        initiative_id: i64,
        limit: Option<u32>,
        before_id: Option<i64>,
    ) -> Result<Vec<TimelineEventJson>, HubError> {
        let exists: i64 = self
            .conn
            .prepare_cached("SELECT EXISTS(SELECT 1 FROM initiatives WHERE id = ?1)")?
            .query_row(params![initiative_id], |row| row.get(0))?;
        if exists == 0 {
            return Err(HubError::NotFound {
                entity: "initiative",
                id: initiative_id.to_string(),
            });
        }
        self.query_timeline_json("initiative_id", initiative_id, limit, before_id)
    }

    /// Work-package timeline with the same newest-N / before_id pagination
    /// contract as [`Self::list_timeline_events_page`].
    pub(crate) fn timeline_for_work_package_page(
        &self,
        work_package_id: i64,
        limit: Option<u32>,
        before_id: Option<i64>,
    ) -> Result<Vec<TimelineEventJson>, HubError> {
        let exists: i64 = self
            .conn
            .prepare_cached("SELECT EXISTS(SELECT 1 FROM work_packages WHERE id = ?1)")?
            .query_row(params![work_package_id], |row| row.get(0))?;
        if exists == 0 {
            return Err(HubError::NotFound {
                entity: "work package",
                id: work_package_id.to_string(),
            });
        }
        self.query_timeline_json("work_package_id", work_package_id, limit, before_id)
    }

    /// Return committed timeline events with an id strictly greater than
    /// `after_id`, in ascending id order. This is the SQLite catch-up source
    /// for SSE reconnects and gaps in the live broadcast channel.
    pub fn list_timeline_events_after(
        &self,
        after_id: i64,
    ) -> Result<Vec<TimelineEvent>, HubError> {
        if after_id < 0 {
            return Err(HubError::Validation("after_id must be non-negative".into()));
        }
        self.query_timeline(
            "SELECT id, initiative_id, work_package_id, event_type, actor, session_id, payload, created_at
             FROM timeline_events WHERE id > ?1 ORDER BY id",
            params![after_id],
        )
    }

    fn query_timeline(
        &self,
        sql: &str,
        parameters: impl rusqlite::Params,
    ) -> Result<Vec<TimelineEvent>, HubError> {
        let mut statement = self.conn.prepare_cached(sql)?;
        let rows = statement.query_map(parameters, |row| {
            let payload_raw: String = row.get(6)?;
            let payload = serde_json::from_str(&payload_raw).map_err(|error| {
                rusqlite::Error::FromSqlConversionFailure(
                    6,
                    rusqlite::types::Type::Text,
                    Box::new(error),
                )
            })?;
            Ok(TimelineEvent {
                id: row.get(0)?,
                initiative_id: row.get(1)?,
                work_package_id: row.get(2)?,
                event_type: row.get(3)?,
                actor: row.get(4)?,
                session_id: row.get(5)?,
                payload,
                created_at: row.get(7)?,
            })
        })?;
        let mut events = Vec::new();
        for row in rows {
            events.push(row?);
        }
        Ok(events)
    }

    fn query_timeline_json(
        &self,
        scope_column: &str,
        scope_id: i64,
        limit: Option<u32>,
        before_id: Option<i64>,
    ) -> Result<Vec<TimelineEventJson>, HubError> {
        if limit == Some(0) {
            return Err(HubError::Validation(
                "limit must be greater than zero".into(),
            ));
        }
        if before_id.is_some_and(|id| id < 0) {
            return Err(HubError::Validation(
                "before_id must be non-negative".into(),
            ));
        }
        let sql = format!(
            "SELECT id, initiative_id, work_package_id, event_type, actor, session_id, payload, created_at
               FROM timeline_events
              WHERE {scope_column} = ?1
                AND id < COALESCE(?2, 9223372036854775807)
              ORDER BY id DESC
              LIMIT ?3"
        );
        let mut statement = self.conn.prepare_cached(&sql)?;
        let rows = statement.query_map(
            params![scope_id, before_id, limit.map(i64::from).unwrap_or(-1_i64)],
            |row| {
                let payload_raw: String = row.get(6)?;
                let payload: Box<serde_json::value::RawValue> = serde_json::from_str(&payload_raw)
                    .map_err(|error| {
                        rusqlite::Error::FromSqlConversionFailure(
                            6,
                            rusqlite::types::Type::Text,
                            Box::new(error),
                        )
                    })?;
                Ok(TimelineEventJson {
                    id: row.get(0)?,
                    initiative_id: row.get(1)?,
                    work_package_id: row.get(2)?,
                    event_type: row.get(3)?,
                    actor: row.get(4)?,
                    session_id: row.get(5)?,
                    payload,
                    created_at: row.get(7)?,
                })
            },
        )?;
        let mut events = Vec::new();
        for row in rows {
            events.push(row?);
        }
        events.reverse();
        Ok(events)
    }
}
