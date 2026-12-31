use super::*;
use copywraith_core::sync_protocol::*;

const INITIAL_INCARNATION: i64 = 1;
const SYNC_BATCH_SIZE: u32 = 50;

pub(crate) struct SyncCandidate {
    pub entry: ClipboardEntry,
    pub revision: i64,
    pub incarnation: i64,
    pub remote_id: Option<String>,
}

pub(crate) struct PendingMutation {
    pub request: SyncMutation,
    pub local_id: String,
    pub revision: i64,
}

fn project_remote_state(
    db: &Connection,
    server: &str,
    local_id: &str,
) -> anyhow::Result<(bool, Option<String>)> {
    let state: Option<(bool, bool, Option<String>)> = db.query_row(
        "SELECT l.deleted, l.starred, l.updated_at FROM sync_links l JOIN entries e ON e.id = l.local_id AND e.sync_incarnation = l.local_incarnation WHERE l.server_id = ?1 AND l.local_id = ?2 ORDER BY l.sequence DESC LIMIT 1",
        params![server, local_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))
    ).optional()?;
    let Some((deleted, starred, updated_at)) = state else {
        return Ok((false, None));
    };
    if !deleted {
        let changed = db.execute("UPDATE entries SET starred = ?1, updated_at = COALESCE(?2, updated_at) WHERE id = ?3 AND star_changed = 0 AND local_only = 0 AND deleted_at IS NULL AND starred != ?1", params![starred, updated_at, local_id])?;
        return Ok((changed > 0, None));
    }

    let blob = db
        .query_row(
            "SELECT blob_hash FROM entries WHERE id = ?1",
            [local_id],
            |r| r.get::<_, Option<String>>(0),
        )
        .optional()?
        .flatten();
    let changed = db.execute(
        "DELETE FROM entries WHERE id = ?1 AND local_only = 0 AND deleted_at IS NULL",
        [local_id],
    )?;
    db.execute(
        "DELETE FROM sync_blocked WHERE server_id = ?1 AND local_id = ?2",
        params![server, local_id],
    )?;
    db.execute(
        "DELETE FROM sync_outbox WHERE server_id = ?1 AND local_id = ?2 AND kind = 'star'",
        params![server, local_id],
    )?;
    Ok((changed > 0, blob))
}

// A conflict settles delivery; the canonical feed supplies its star state.
fn reconcile_create_conflict(
    db: &Connection,
    server: &str,
    local_id: &str,
) -> anyhow::Result<(bool, Option<String>)> {
    let target: Option<(i64, String)> = db.query_row(
        "SELECT c.incarnation, c.remote_id FROM sync_create_conflicts c JOIN entries e ON e.id = c.local_id AND e.sync_incarnation = c.incarnation WHERE c.server_id = ?1 AND c.local_id = ?2",
        params![server, local_id], |r| Ok((r.get(0)?, r.get(1)?)),
    ).optional()?;
    let Some((incarnation, remote_id)) = target else {
        return Ok((false, None));
    };
    // Explicit edits survive even when they return to the capture default.
    db.execute("UPDATE entries SET synced = 1 WHERE id = ?1 AND NOT EXISTS(SELECT 1 FROM sync_star_intents WHERE local_id = ?1 AND incarnation = ?2)", params![local_id, incarnation])?;
    let bound: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM sync_links WHERE server_id = ?1 AND local_id = ?2 AND local_incarnation = ?3)", params![server, local_id, incarnation], |r| r.get(0))?;
    if !bound {
        // Resolve a consumed tombstone without retargeting the receipt by hash.
        db.execute("UPDATE sync_links SET local_id = ?2, local_incarnation = ?3 WHERE server_id = ?1 AND remote_id = ?4 AND content_hash = (SELECT content_hash FROM sync_create_conflicts WHERE server_id = ?1 AND local_id = ?2)", params![server, local_id, incarnation, remote_id])?;
    }
    let known: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM sync_links WHERE server_id = ?1 AND local_id = ?2 AND local_incarnation = ?3)", params![server, local_id, incarnation], |r| r.get(0))?;
    if !known {
        db.execute(
            "UPDATE sync_peers SET reset_requested = 1 WHERE server_id = ?1",
            [server],
        )?;
        return Ok((false, None));
    }
    db.execute(
        "DELETE FROM sync_create_conflicts WHERE server_id = ?1 AND local_id = ?2",
        params![server, local_id],
    )?;
    db.execute(
        "DELETE FROM sync_blocked WHERE server_id = ?1 AND local_id = ?2",
        params![server, local_id],
    )?;
    project_remote_state(db, server, local_id)
}

pub(super) fn initialize(conn: &mut Connection) -> anyhow::Result<()> {
    let tx = conn.transaction()?;
    ensure_entries_column(&tx, "sync_revision", "INTEGER NOT NULL DEFAULT 1")?;
    ensure_entries_column(&tx, "sync_origin", "TEXT NOT NULL DEFAULT 'legacy'")?;
    ensure_entries_column(&tx, "sync_incarnation", "INTEGER NOT NULL DEFAULT 1")?;
    tx.execute_batch(include_str!("sync_schema.sql"))?;
    // Before intent tracking, an unrecovered first incarnation's extra revisions were star edits.
    tx.execute("INSERT OR IGNORE INTO sync_star_intents SELECT id, sync_incarnation, sync_revision FROM entries WHERE sync_incarnation = 1 AND sync_revision > 1 AND synced = 0", [])?;
    let has_incarnation = tx
        .prepare("SELECT local_incarnation FROM sync_links LIMIT 0")
        .is_ok();
    if !has_incarnation {
        tx.execute_batch(
            "ALTER TABLE sync_links ADD COLUMN local_incarnation INTEGER NOT NULL DEFAULT 1;",
        )?;
    }
    // Existing frozen creates can supply provenance, but never capture-time authority.
    let pending = tx.prepare("SELECT request, local_id FROM sync_outbox WHERE operation_id NOT IN (SELECT operation_id FROM sync_operation_provenance)")?
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
        .collect::<Result<Vec<_>, _>>()?;
    for (json, local_id) in pending {
        record_operation(&tx, &local_id, &serde_json::from_str(&json)?)?;
    }
    tx.commit()?;
    Ok(())
}

fn record_operation(db: &Connection, local_id: &str, request: &SyncMutation) -> anyhow::Result<()> {
    let local: Option<(String, i64)> = db
        .query_row(
            "SELECT content_hash, sync_incarnation FROM entries WHERE id = ?1",
            [local_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let (kind, remote_id, fallback) = match &request.action {
        SyncAction::Create { payload, .. } => (
            "create",
            None,
            Some((payload.content_hash.clone(), INITIAL_INCARNATION)),
        ),
        SyncAction::Star { generation_id, .. } => ("star", Some(generation_id.as_str()), None),
        SyncAction::Delete { target } => match target {
            DeleteTarget::Generation { id } => {
                let prior = db.query_row("SELECT content_hash, local_incarnation FROM sync_links WHERE server_id = ?1 AND remote_id = ?2", params![request.server_id, id], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
                ("delete", Some(id.as_str()), prior)
            }
            DeleteTarget::Create { operation_id } => {
                let prior = db.query_row("SELECT content_hash, incarnation FROM sync_operation_provenance WHERE operation_id = ?1", [operation_id], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
                ("delete", None, prior)
            }
        },
    };
    let Some((hash, incarnation)) = local.or(fallback) else {
        // An older build may already have discarded an unacknowledged create's hash.
        return Ok(());
    };
    db.execute("INSERT OR IGNORE INTO sync_operation_provenance (operation_id, server_id, local_id, incarnation, content_hash, kind, remote_id) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)", params![request.operation_id, request.server_id, local_id, incarnation, hash, kind, remote_id])?;
    Ok(())
}

pub(super) fn record_capture(db: &Connection, id: &str, hash: &str) -> anyhow::Result<()> {
    let incarnation: i64 = db.query_row(
        "SELECT sync_incarnation FROM entries WHERE id = ?1",
        [id],
        |r| r.get(0),
    )?;
    db.execute("INSERT INTO sync_capture_heads SELECT ?1, ?2, server_id, remote_id, deleted FROM
        (SELECT server_id, remote_id, deleted, ROW_NUMBER() OVER (PARTITION BY server_id ORDER BY sequence DESC) AS rank FROM sync_links WHERE content_hash = ?3) WHERE rank = 1",
        params![id, incarnation, hash])?;
    db.execute("INSERT INTO sync_capture_predecessors SELECT ?1, ?2, operation_id FROM sync_operation_provenance WHERE content_hash = ?3 AND kind = 'delete' AND resolved = 0", params![id, incarnation, hash])?;
    Ok(())
}

pub(super) fn recover_blocked_capture(db: &Connection, id: &str) -> anyhow::Result<bool> {
    let blocked: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM sync_blocked WHERE local_id = ?1) AND NOT EXISTS(SELECT 1 FROM sync_outbox WHERE local_id = ?1)", [id], |r| r.get(0))?;
    if !blocked {
        return Ok(false);
    }
    // An explicit re-copy changes intent without changing the user's primary key.
    db.execute("UPDATE entries SET sync_incarnation = sync_incarnation + 1, sync_revision = sync_revision + 1, sync_origin = 'capture', synced = 0 WHERE id = ?1", [id])?;
    db.execute("DELETE FROM sync_blocked WHERE local_id = ?1", [id])?;
    Ok(true)
}

fn unknown_predecessor_pending(db: &Connection, server: &str) -> anyhow::Result<bool> {
    // Older builds discarded cancelled creates' hashes. Resolve them before binding any payload.
    Ok(db.query_row("SELECT EXISTS(SELECT 1 FROM sync_outbox o WHERE o.server_id = ?1 AND o.kind = 'delete' AND NOT EXISTS(SELECT 1 FROM sync_operation_provenance p WHERE p.operation_id = o.operation_id))", [server], |r| r.get(0))?)
}

fn enqueue(
    db: &Connection,
    server_id: &str,
    local_id: &str,
    revision: i64,
    action: SyncAction,
) -> anyhow::Result<()> {
    let kind = match action {
        SyncAction::Create { .. } => "create",
        SyncAction::Star { .. } => "star",
        SyncAction::Delete { .. } => "delete",
    };
    let request = SyncMutation {
        server_id: server_id.into(),
        operation_id: Ulid::generate().to_string(),
        action,
    };
    db.execute(
        "INSERT INTO sync_outbox VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            request.operation_id,
            server_id,
            local_id,
            revision,
            kind,
            serde_json::to_string(&request)?
        ],
    )?;
    record_operation(db, local_id, &request)?;
    Ok(())
}

pub(super) fn queue_deletion(db: &Connection, id: &str) -> anyhow::Result<()> {
    let row: Option<(String, String)> = db
        .query_row(
            "SELECT content_hash, sync_origin FROM entries WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((hash, origin)) = row else {
        return Ok(());
    };
    let links = db
        .prepare("SELECT l.server_id, l.remote_id FROM sync_links l JOIN entries e ON e.id = l.local_id AND e.sync_incarnation = l.local_incarnation WHERE l.local_id = ?1 AND l.deleted = 0")?
        .query_map([id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let creates = db.prepare("SELECT server_id, operation_id FROM sync_outbox WHERE local_id = ?1 AND kind = 'create'")?
        .query_map([id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?.collect::<Result<Vec<_>, _>>()?;

    // Never guess a historical generation from today's matching content hash.
    let configured: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM settings WHERE key IN ('server_url', 'server_url_primary', 'server_url_fallback') AND TRIM(value) != '')", [], |r| r.get(0))?;
    if origin != "capture" && links.is_empty() && creates.is_empty() && configured {
        db.execute(
            "INSERT OR IGNORE INTO sync_unresolved_deletes VALUES (?1, ?2)",
            params![id, hash],
        )?;
    }

    // Retire frozen payloads, but retain cancellation barriers for ambiguous POSTs.
    db.execute(
        "DELETE FROM sync_outbox WHERE local_id = ?1 AND kind != 'delete'",
        [id],
    )?;
    db.execute("DELETE FROM sync_blocked WHERE local_id = ?1", [id])?;
    for (server, remote) in links {
        enqueue(
            db,
            &server,
            id,
            0,
            SyncAction::Delete {
                target: DeleteTarget::Generation { id: remote },
            },
        )?;
    }
    for (server, operation_id) in creates {
        enqueue(
            db,
            &server,
            id,
            0,
            SyncAction::Delete {
                target: DeleteTarget::Create { operation_id },
            },
        )?;
    }
    Ok(())
}

impl LocalStorage {
    pub(crate) fn record_mutation_failure(
        &self,
        operation_id: &str,
        policy: SyncRetryPolicy,
        reason: &str,
    ) -> anyhow::Result<()> {
        self.db.lock().unwrap().execute("INSERT INTO sync_operation_failures (operation_id, retry_policy, reason)
            SELECT operation_id, ?2, ?3 FROM sync_outbox WHERE operation_id = ?1
            ON CONFLICT(operation_id) DO UPDATE SET retry_policy = excluded.retry_policy, reason = excluded.reason, attempts = attempts + 1",
            params![operation_id, policy.as_str(), reason])?;
        Ok(())
    }

    pub(crate) fn record_sync_session_error(
        &self,
        server: Option<&str>,
        reason: Option<&str>,
    ) -> anyhow::Result<()> {
        const DISCOVERY_SCOPE: &str = "";
        let db = self.db.lock().unwrap();
        let scope = server.unwrap_or(DISCOVERY_SCOPE);
        if let Some(reason) = reason {
            db.execute(
                "INSERT OR REPLACE INTO sync_session_errors VALUES (?1, ?2)",
                params![scope, reason],
            )?;
            return Ok(());
        }
        db.execute("DELETE FROM sync_session_errors WHERE scope = ?1", [scope])?;
        Ok(())
    }

    pub(crate) fn record_candidate_failure(
        &self,
        server: &str,
        candidate: &SyncCandidate,
        reason: &str,
    ) -> anyhow::Result<()> {
        let mut db = self.db.lock().unwrap();
        let tx = db.transaction()?;
        let current: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM entries WHERE id = ?1 AND sync_revision = ?2 AND sync_incarnation = ?3
                AND local_only = 0 AND deleted_at IS NULL AND push_error IS NULL)", params![candidate.entry.id, candidate.revision, candidate.incarnation], |r| r.get(0))?;
        if !current {
            return Ok(());
        }
        tx.execute(
            "INSERT OR REPLACE INTO sync_candidate_failures VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                server,
                candidate.entry.id,
                candidate.revision,
                candidate.incarnation,
                reason
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Retry after repairing the cause; operation bodies and cancellation fences are unchanged.
    pub fn retry_sync_failures(&self, server: &str) -> anyhow::Result<()> {
        let mut db = self.db.lock().unwrap();
        let tx = db.transaction()?;
        tx.execute("UPDATE sync_operation_failures SET retry_policy = 'automatic' WHERE operation_id IN (SELECT operation_id FROM sync_outbox WHERE server_id = ?1)", [server])?;
        tx.execute(
            "DELETE FROM sync_candidate_failures WHERE server_id = ?1",
            [server],
        )?;
        tx.commit()?;
        Ok(())
    }

    // A queued create may have become private while another request was in flight.
    pub(crate) fn may_send_mutation(&self, operation_id: &str) -> anyhow::Result<bool> {
        Ok(self.db.lock().unwrap().query_row(
            "SELECT EXISTS(SELECT 1 FROM sync_outbox o WHERE o.operation_id = ?1
              AND (o.kind = 'delete' OR EXISTS(SELECT 1 FROM entries e
                 WHERE e.id = o.local_id AND e.local_only = 0 AND e.deleted_at IS NULL)))",
            [operation_id],
            |row| row.get(0),
        )?)
    }

    pub(crate) fn scheduled_mutations(&self, server: &str) -> anyhow::Result<Vec<PendingMutation>> {
        let db = self.db.lock().unwrap();
        // Failed automatic retries rotate behind unattempted work, including beyond one batch.
        let rows = db.prepare("SELECT o.request, o.local_id, o.revision FROM sync_outbox o
            LEFT JOIN sync_operation_failures f ON f.operation_id = o.operation_id
            WHERE o.server_id = ?1 AND COALESCE(f.retry_policy, 'automatic') = 'automatic'
            AND (o.kind = 'delete' OR EXISTS(SELECT 1 FROM entries e
                 WHERE e.id = o.local_id AND e.local_only = 0 AND e.deleted_at IS NULL))
            ORDER BY COALESCE(f.attempts, 0), CASE o.kind WHEN 'delete' THEN 0 ELSE 1 END, o.operation_id LIMIT ?2")?
            .query_map(params![server, SYNC_BATCH_SIZE], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?)))?.collect::<Result<Vec<_>, _>>()?;
        rows.into_iter()
            .map(|(request, local_id, revision)| {
                Ok(PendingMutation {
                    request: serde_json::from_str(&request)?,
                    local_id,
                    revision,
                })
            })
            .collect()
    }
    pub(crate) fn has_generation_sync_state(&self) -> anyhow::Result<bool> {
        Ok(self.db.lock().unwrap().query_row(
            "SELECT EXISTS(SELECT 1 FROM sync_peers)",
            [],
            |row| row.get(0),
        )?)
    }

    pub(crate) fn bind_sync_server(&self, profile: &str, server_id: &str) -> anyhow::Result<()> {
        let mut db = self.db.lock().unwrap();
        let tx = db.transaction()?;
        let bound: Option<String> = tx
            .query_row(
                "SELECT server_id FROM sync_profiles WHERE profile = ?1",
                [profile],
                |r| r.get(0),
            )
            .optional()?;
        anyhow::ensure!(
            bound.as_deref().is_none_or(|id| id == server_id),
            "Configured endpoints identify different servers; synchronization stopped"
        );
        tx.execute(
            "INSERT OR IGNORE INTO sync_profiles VALUES (?1, ?2)",
            params![profile, server_id],
        )?;
        tx.execute(
            "INSERT OR IGNORE INTO sync_peers (server_id) VALUES (?1)",
            [server_id],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn sync_server_for_profile(&self, profile: &str) -> anyhow::Result<Option<String>> {
        Ok(self
            .db
            .lock()
            .unwrap()
            .query_row(
                "SELECT server_id FROM sync_profiles WHERE profile = ?1",
                [profile],
                |r| r.get(0),
            )
            .optional()?)
    }

    pub(crate) fn sync_cursor(&self, server: &str) -> anyhow::Result<u64> {
        let mut db = self.db.lock().unwrap();
        let tx = db.transaction()?;
        // A reset requested during an older pull survives that pull and a restart.
        tx.execute("UPDATE sync_peers SET cursor = 0, reset_requested = 0 WHERE server_id = ?1 AND reset_requested = 1", [server])?;
        let cursor: i64 = tx.query_row(
            "SELECT cursor FROM sync_peers WHERE server_id = ?1",
            [server],
            |r| r.get(0),
        )?;
        tx.commit()?;
        Ok(u64::try_from(cursor)?)
    }

    pub(crate) fn clear_protocol_cursors(&self) -> anyhow::Result<()> {
        self.db
            .lock()
            .unwrap()
            .execute("UPDATE sync_peers SET cursor = 0, reset_requested = 1", [])?;
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn pending_mutations(&self, server: &str) -> anyhow::Result<Vec<PendingMutation>> {
        let db = self.db.lock().unwrap();
        let rows = db.prepare("SELECT request, local_id, revision FROM sync_outbox WHERE server_id = ?1 ORDER BY CASE kind WHEN 'delete' THEN 0 ELSE 1 END, operation_id LIMIT ?2")?
            .query_map(params![server, SYNC_BATCH_SIZE], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?)))?.collect::<Result<Vec<_>, _>>()?;
        rows.into_iter()
            .map(|(json, local_id, revision)| {
                Ok(PendingMutation {
                    request: serde_json::from_str(&json)?,
                    local_id,
                    revision,
                })
            })
            .collect()
    }

    pub(crate) fn sync_candidates(&self, server: &str) -> anyhow::Result<Vec<SyncCandidate>> {
        let db = self.db.lock().unwrap();
        if unknown_predecessor_pending(&db, server)? {
            return Ok(Vec::new());
        }
        let entries = db.prepare(&format!("SELECT {ENTRY_SELECT_COLUMNS} FROM entries e WHERE
            e.synced = 0 AND e.local_only = 0 AND e.deleted_at IS NULL AND e.push_error IS NULL
            AND NOT EXISTS(SELECT 1 FROM sync_outbox o WHERE o.local_id = e.id AND o.server_id = ?1)
            AND NOT EXISTS(SELECT 1 FROM sync_operation_provenance p WHERE p.server_id = ?1 AND p.content_hash = e.content_hash AND p.kind = 'delete' AND p.resolved = 0)
            AND NOT EXISTS(SELECT 1 FROM sync_blocked b WHERE b.local_id = e.id AND b.server_id = ?1)
            AND NOT EXISTS(SELECT 1 FROM sync_create_conflicts c WHERE c.local_id = e.id AND c.server_id = ?1 AND c.incarnation = e.sync_incarnation)
            AND NOT EXISTS(SELECT 1 FROM sync_candidate_failures f WHERE f.local_id = e.id AND f.server_id = ?1 AND f.incarnation = e.sync_incarnation)
            ORDER BY created_at LIMIT ?2"))?.query_map(params![server, SYNC_BATCH_SIZE], row_to_entry)?.collect::<Result<Vec<_>, _>>()?;
        entries.into_iter().map(|entry| {
            let (revision, incarnation) = db.query_row("SELECT sync_revision, sync_incarnation FROM entries WHERE id = ?1", [&entry.id], |r| Ok((r.get(0)?, r.get(1)?)))?;
            let remote_id = db.query_row("SELECT remote_id FROM sync_links WHERE server_id = ?1 AND local_id = ?2 AND local_incarnation = ?3 AND deleted = 0 ORDER BY sequence DESC LIMIT 1", params![server, entry.id, incarnation], |r| r.get(0)).optional()?;
            Ok(SyncCandidate { entry, revision, incarnation, remote_id })
        }).collect()
    }

    pub(crate) fn capture_can_restore(
        &self,
        server: &str,
        candidate: &SyncCandidate,
        generation_id: &str,
    ) -> anyhow::Result<bool> {
        let db = self.db.lock().unwrap();
        if let Some(allowed) = ingress::can_restore(
            &db,
            server,
            &candidate.entry.id,
            candidate.incarnation,
            generation_id,
        )? {
            return Ok(allowed);
        }
        // Authority is either an observed tombstone or this capture's own predecessor.
        Ok(db.query_row("SELECT
            EXISTS(SELECT 1 FROM sync_capture_heads WHERE local_id = ?1 AND incarnation = ?2 AND server_id = ?3 AND remote_id = ?4 AND deleted = 1)
            OR EXISTS(SELECT 1 FROM sync_capture_predecessors c JOIN sync_operation_provenance p ON p.operation_id = c.operation_id WHERE c.local_id = ?1 AND c.incarnation = ?2 AND p.server_id = ?3 AND p.remote_id = ?4 AND p.resolved = 1)",
            params![candidate.entry.id, candidate.incarnation, server, generation_id], |r| r.get(0))?)
    }

    pub(crate) fn enqueue_sync_candidate(
        &self,
        server: &str,
        candidate: &SyncCandidate,
        action: SyncAction,
    ) -> anyhow::Result<()> {
        let mut db = self.db.lock().unwrap();
        let tx = db.transaction()?;
        let current: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM entries WHERE id = ?1 AND sync_revision = ?2 AND sync_incarnation = ?3)",
            params![candidate.entry.id, candidate.revision, candidate.incarnation],
            |r| r.get(0),
        )?;
        if !current {
            return Ok(());
        }
        let pending: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM sync_outbox WHERE local_id = ?1 AND server_id = ?2)",
            params![candidate.entry.id, server],
            |r| r.get(0),
        )?;
        if pending {
            return Ok(());
        }
        enqueue(&tx, server, &candidate.entry.id, candidate.revision, action)?;
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn block_sync_candidate(
        &self,
        server: &str,
        candidate: &SyncCandidate,
        reason: &str,
    ) -> anyhow::Result<()> {
        self.db.lock().unwrap().execute(
            "INSERT OR REPLACE INTO sync_blocked SELECT ?1, id, ?3 FROM entries WHERE id = ?2 AND sync_revision = ?4 AND sync_incarnation = ?5",
            params![server, candidate.entry.id, reason, candidate.revision, candidate.incarnation],
        )?;
        Ok(())
    }

    pub(crate) fn sync_warning(&self, server: &str) -> anyhow::Result<Option<String>> {
        let db = self.db.lock().unwrap();
        let mut warnings = Vec::new();
        let unresolved: i64 =
            db.query_row("SELECT COUNT(*) FROM sync_unresolved_deletes", [], |r| {
                r.get(0)
            })?;
        if unresolved > 0 {
            warnings.push(format!(
                "{unresolved} legacy deletions have no known server identity; they were not sent."
            ));
        }
        let blocked: Option<String> = db
            .query_row(
                "SELECT reason FROM sync_blocked WHERE server_id = ?1 LIMIT 1",
                [server],
                |r| r.get(0),
            )
            .optional()?;
        warnings.extend(blocked);
        let candidate: Option<String> = db.query_row("SELECT f.reason FROM sync_candidate_failures f JOIN entries e ON e.id = f.local_id AND e.sync_incarnation = f.incarnation WHERE f.server_id = ?1 LIMIT 1", [server], |r| r.get(0)).optional()?;
        warnings.extend(candidate);
        let awaiting: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM sync_create_conflicts c JOIN entries e ON e.id = c.local_id AND e.sync_incarnation = c.incarnation WHERE c.server_id = ?1)", [server], |r| r.get(0))?;
        if awaiting {
            warnings.push("A conflicting capture awaits canonical synchronization.".into());
        }
        let failure: (i64, Option<String>) = db.query_row("SELECT COUNT(*), MIN(f.reason) FROM sync_operation_failures f JOIN sync_outbox o ON o.operation_id = f.operation_id WHERE o.server_id = ?1", [server], |r| Ok((r.get(0)?, r.get(1)?)))?;
        if let (count, Some(reason)) = failure {
            warnings.push(format!(
                "{count} changes have unresolved delivery: {reason}"
            ));
        }
        let sessions = db
            .prepare("SELECT reason FROM sync_session_errors WHERE scope IN ('', ?1)")?
            .query_map([server], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        warnings.extend(sessions);
        Ok((!warnings.is_empty()).then(|| warnings.join(" ")))
    }

    pub(crate) fn acknowledge_mutation(
        &self,
        sent: &PendingMutation,
        receipt: &SyncReceipt,
    ) -> anyhow::Result<bool> {
        anyhow::ensure!(
            receipt.server_id == sent.request.server_id
                && receipt.operation_id == sent.request.operation_id,
            "Sync receipt identity mismatch"
        );
        let mut db = self.db.lock().unwrap();
        let tx = db.transaction()?;
        let removed = tx.execute(
            "DELETE FROM sync_outbox WHERE operation_id = ?1",
            [&receipt.operation_id],
        )?;
        if removed == 0 {
            return Ok(false);
        }
        tx.execute(
            "DELETE FROM sync_operation_failures WHERE operation_id = ?1",
            [&receipt.operation_id],
        )?;
        if matches!(sent.request.action, SyncAction::Delete { .. }) {
            // An absent generation completes deletion; cancelling a create still
            // requires confirmation that the server installed its replay fence.
            let already_absent = receipt.outcome == SyncOutcome::Missing
                && matches!(
                    sent.request.action,
                    SyncAction::Delete {
                        target: DeleteTarget::Generation { .. }
                    }
                );
            anyhow::ensure!(
                receipt.outcome == SyncOutcome::Applied || already_absent,
                "Server did not acknowledge the requested deletion"
            );
            // Resolve the old incarnation even when its create receipt never arrived.
            tx.execute("UPDATE sync_operation_provenance SET resolved = 1, remote_id = ?2 WHERE operation_id = ?1", params![receipt.operation_id, receipt.generation.as_ref().map(|g| &g.id)])?;
            if let SyncAction::Delete {
                target: DeleteTarget::Create { operation_id },
            } = &sent.request.action
            {
                tx.execute("UPDATE sync_operation_provenance SET resolved = 1, remote_id = ?2 WHERE operation_id = ?1", params![operation_id, receipt.generation.as_ref().map(|g| &g.id)])?;
            }
            if let Some(g) = &receipt.generation {
                tx.execute("INSERT INTO sync_links (server_id, remote_id, local_id, local_incarnation, content_hash, deleted, sequence)
                    SELECT server_id, ?2, local_id, incarnation, content_hash, 1, ?3 FROM sync_operation_provenance WHERE operation_id = ?1
                    ON CONFLICT(server_id, remote_id) DO UPDATE SET local_id = excluded.local_id, local_incarnation = excluded.local_incarnation, deleted = 1,
                    sequence = CASE WHEN sync_links.deleted = 1 THEN sequence ELSE MAX(sequence, excluded.sequence) END", params![receipt.operation_id, g.id, i64::try_from(receipt.sequence)?])?;
            }
            // Revisit live payloads deferred behind this predecessor, including newer generations.
            tx.execute(
                "UPDATE sync_peers SET reset_requested = 1 WHERE server_id = ?1",
                [&receipt.server_id],
            )?;
            tx.commit()?;
            return Ok(false);
        }
        tx.execute("UPDATE sync_operation_provenance SET resolved = 1, remote_id = ?2 WHERE operation_id = ?1", params![receipt.operation_id, receipt.generation.as_ref().map(|g| &g.id)])?;
        if receipt.outcome == SyncOutcome::Conflict
            && matches!(sent.request.action, SyncAction::Create { .. })
            && receipt
                .generation
                .as_ref()
                .is_some_and(|g| g.state == GenerationState::Live)
        {
            let generation = receipt.generation.as_ref().unwrap();
            // Older builds lacked the journal; a newer same-incarnation revision proves a star edit.
            tx.execute("INSERT INTO sync_star_intents SELECT e.id, e.sync_incarnation, e.sync_revision FROM entries e JOIN sync_operation_provenance p ON p.local_id = e.id AND p.incarnation = e.sync_incarnation WHERE p.operation_id = ?1 AND e.sync_revision > ?2 ON CONFLICT(local_id) DO UPDATE SET incarnation = excluded.incarnation, revision = excluded.revision", params![receipt.operation_id, sent.revision])?;
            tx.execute("INSERT OR REPLACE INTO sync_create_conflicts SELECT p.server_id, p.local_id, p.incarnation, ?2, p.content_hash FROM sync_operation_provenance p JOIN entries e ON e.id = p.local_id AND e.sync_incarnation = p.incarnation WHERE p.operation_id = ?1", params![receipt.operation_id, generation.id])?;
            let (changed, blob) =
                reconcile_create_conflict(&tx, &receipt.server_id, &sent.local_id)?;
            tx.commit()?;
            if let Some(hash) = blob {
                self.remove_blob_if_unreferenced(&db, &hash);
            }
            return Ok(changed);
        }
        if receipt.outcome != SyncOutcome::Applied {
            tx.execute("INSERT OR REPLACE INTO sync_blocked VALUES (?1, ?2, ?3)", params![receipt.server_id, sent.local_id, "An older capture or star update targets a retired generation; copy again after synchronization."])?;
            tx.commit()?;
            return Ok(false);
        }
        let incarnation: Option<i64> = tx
            .query_row(
                "SELECT incarnation FROM sync_operation_provenance WHERE operation_id = ?1",
                [&receipt.operation_id],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(g) = &receipt.generation {
            let hash: Option<String> = tx
                .query_row(
                    "SELECT content_hash FROM entries WHERE id = ?1 AND sync_incarnation = ?2",
                    params![sent.local_id, incarnation],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(hash) = hash {
                let starred = match &sent.request.action {
                    SyncAction::Create { payload, .. } => payload.starred.unwrap_or(false),
                    SyncAction::Star { starred, .. } => *starred,
                    SyncAction::Delete { .. } => unreachable!(),
                };
                tx.execute("INSERT INTO sync_links (server_id, remote_id, local_id, content_hash, sequence, starred, local_incarnation) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                    ON CONFLICT(server_id, remote_id) DO UPDATE SET local_id = excluded.local_id, local_incarnation = excluded.local_incarnation,
                    starred = CASE WHEN excluded.sequence > sequence THEN excluded.starred ELSE starred END,
                    sequence = MAX(sequence, excluded.sequence)", params![receipt.server_id, g.id, sent.local_id, hash, i64::try_from(receipt.sequence)?, starred, incarnation])?;
            }
        }
        tx.execute("DELETE FROM sync_star_intents WHERE local_id = ?1 AND incarnation = ?2 AND revision <= ?3", params![sent.local_id, incarnation, sent.revision])?;
        // Only the sent revision is clean. A newer star/delete remains pending.
        tx.execute(
            "UPDATE entries SET synced = 1, star_changed = 0 WHERE id = ?1 AND sync_revision = ?2 AND sync_incarnation = ?3",
            params![sent.local_id, sent.revision, incarnation],
        )?;
        let (changed, blob) = project_remote_state(&tx, &receipt.server_id, &sent.local_id)?;
        tx.commit()?;
        if let Some(hash) = blob {
            self.remove_blob_if_unreferenced(&db, &hash);
        }
        Ok(changed)
    }

    pub(crate) fn apply_sync_deletion(
        &self,
        server: &str,
        change: &SyncChange,
    ) -> anyhow::Result<bool> {
        let mut db = self.db.lock().unwrap();
        let tx = db.transaction()?;
        let local: Option<String> = tx
            .query_row(
                "SELECT l.local_id FROM sync_links l JOIN entries e ON e.id = l.local_id AND e.sync_incarnation = l.local_incarnation WHERE l.server_id = ?1 AND l.remote_id = ?2",
                params![server, change.generation.id],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten();
        let mut changed = false;
        let mut blob = None;
        if let Some(id) = local {
            // Other generations with the same payload are not this deletion's target.
            let another: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM sync_links l JOIN entries e ON e.id = l.local_id AND e.sync_incarnation = l.local_incarnation WHERE l.server_id = ?1 AND l.local_id = ?2 AND l.remote_id != ?3 AND l.deleted = 0)", params![server, id, change.generation.id], |r| r.get(0))?;
            if !another {
                blob = tx
                    .query_row("SELECT blob_hash FROM entries WHERE id = ?1", [&id], |r| {
                        r.get::<_, Option<String>>(0)
                    })
                    .optional()?
                    .flatten();
                changed = tx.execute(
                    "DELETE FROM entries WHERE id = ?1 AND local_only = 0 AND deleted_at IS NULL",
                    [&id],
                )? > 0;
                tx.execute(
                    "DELETE FROM sync_blocked WHERE server_id = ?1 AND local_id = ?2",
                    params![server, id],
                )?;
                tx.execute("DELETE FROM sync_outbox WHERE server_id = ?1 AND local_id = ?2 AND kind = 'star'", params![server, id])?;
            }
        }
        // The feed supplies the generation's deletion sequence; a no-op receipt may carry a later clock.
        tx.execute("INSERT INTO sync_links (server_id, remote_id, content_hash, deleted, sequence) VALUES (?1, ?2, ?3, 1, ?4)
            ON CONFLICT(server_id, remote_id) DO UPDATE SET deleted = 1, sequence = excluded.sequence", params![server, change.generation.id, change.content_hash, i64::try_from(change.sequence)?])?;
        let conflict_id: Option<String> = tx.query_row("SELECT c.local_id FROM sync_create_conflicts c JOIN entries e ON e.id = c.local_id AND e.sync_incarnation = c.incarnation WHERE c.server_id = ?1 AND c.remote_id = ?2", params![server, change.generation.id], |r| r.get(0)).optional()?;
        if let Some(id) = conflict_id {
            let (projected, removed_blob) = reconcile_create_conflict(&tx, server, &id)?;
            changed |= projected;
            blob = removed_blob.or(blob);
        }
        tx.execute(
            "UPDATE sync_peers SET cursor = MAX(cursor, ?1) WHERE server_id = ?2",
            params![i64::try_from(change.sequence)?, server],
        )?;
        tx.commit()?;
        if let Some(hash) = blob {
            self.remove_blob_if_unreferenced(&db, &hash);
        }
        Ok(changed)
    }

    pub(crate) fn apply_sync_live(
        &self,
        server: &str,
        change: &SyncChange,
        blob: Option<&[u8]>,
    ) -> anyhow::Result<bool> {
        let remote = change
            .entry
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("Live generation has no payload"))?;
        anyhow::ensure!(
            remote.entry.id == change.generation.id,
            "Generation ID differs from its payload"
        );
        let mut db = self.db.lock().unwrap();
        let tx = db.transaction()?;
        let predecessor_pending: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM sync_operation_provenance WHERE server_id = ?1 AND content_hash = ?2 AND kind = 'delete' AND resolved = 0)", params![server, change.content_hash], |r| r.get(0))?;
        if predecessor_pending || unknown_predecessor_pending(&tx, server)? {
            // Cache identity without binding an ambiguous generation to a later re-copy.
            tx.execute("INSERT INTO sync_links (server_id, remote_id, content_hash, sequence, starred, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                ON CONFLICT(server_id, remote_id) DO UPDATE SET sequence = excluded.sequence, starred = excluded.starred, updated_at = excluded.updated_at WHERE deleted = 0 AND sequence < excluded.sequence",
                params![server, change.generation.id, change.content_hash, i64::try_from(change.sequence)?, remote.entry.starred, remote.entry.updated_at.to_rfc3339()])?;
            tx.execute(
                "UPDATE sync_peers SET cursor = MAX(cursor, ?1) WHERE server_id = ?2",
                params![i64::try_from(change.sequence)?, server],
            )?;
            tx.commit()?;
            return Ok(false);
        }
        let retired_here: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM sync_links l WHERE l.server_id = ?1 AND l.remote_id = ?2 AND (l.deleted = 1 OR EXISTS(SELECT 1 FROM sync_outbox o WHERE o.server_id = l.server_id AND o.local_id = l.local_id AND o.kind = 'delete')))", params![server, change.generation.id], |r| r.get(0))?;
        if retired_here {
            tx.execute(
                "UPDATE sync_peers SET cursor = MAX(cursor, ?1) WHERE server_id = ?2",
                params![i64::try_from(change.sequence)?, server],
            )?;
            tx.commit()?;
            return Ok(false);
        }
        let entry = &remote.entry;
        let flavors = entry.resolved_flavors();
        let inserted = self.insert_remote_entry_in(
            &tx,
            RemoteEntryIdentity {
                id: &entry.id,
                created_at: entry.created_at,
                updated_at: entry.updated_at,
            },
            entry.content_type,
            &flavors,
            blob,
            &change.content_hash,
            entry.source_app.as_deref(),
            entry.starred,
        )?;
        let updated = tx.execute("UPDATE entries SET starred = ?1, updated_at = ?2 WHERE content_hash = ?3 AND star_changed = 0 AND local_only = 0 AND deleted_at IS NULL AND starred != ?1", params![entry.starred, entry.updated_at.to_rfc3339(), change.content_hash])?;
        let (id, incarnation): (String, i64) = tx.query_row(
            "SELECT id, sync_incarnation FROM entries WHERE content_hash = ?1",
            [&change.content_hash],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        // Keep confirmed stars even while pending local edits hide their projection.
        tx.execute("INSERT INTO sync_links (server_id, remote_id, local_id, content_hash, sequence, starred, updated_at, local_incarnation) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
            ON CONFLICT(server_id, remote_id) DO UPDATE SET local_id = excluded.local_id, local_incarnation = excluded.local_incarnation, sequence = excluded.sequence, deleted = 0, starred = excluded.starred, updated_at = excluded.updated_at", params![server, change.generation.id, id, change.content_hash, i64::try_from(change.sequence)?, entry.starred, entry.updated_at.to_rfc3339(), incarnation])?;
        tx.execute(
            "DELETE FROM sync_blocked WHERE server_id = ?1 AND local_id = ?2",
            params![server, id],
        )?;
        tx.execute(
            "UPDATE sync_peers SET cursor = MAX(cursor, ?1) WHERE server_id = ?2",
            params![i64::try_from(change.sequence)?, server],
        )?;
        let (projected, removed_blob) = reconcile_create_conflict(&tx, server, &id)?;
        tx.commit()?;
        if let Some(hash) = removed_blob {
            self.remove_blob_if_unreferenced(&db, &hash);
        }
        Ok(inserted || updated > 0 || projected)
    }
}
