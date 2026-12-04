use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use std::collections::BTreeMap;

use super::HistoryStore;

pub(crate) const MAX_TEXT_UTF16: usize = 20_000;

#[derive(Serialize)]
pub(crate) struct TranscriptRevision {
    pub text: String,
    pub segment: Option<String>,
    pub status: String,
}

#[derive(Serialize)]
pub(crate) struct RecurringRevision {
    pub before: String,
    pub after: String,
    pub count: u32,
}

pub(super) fn initialize(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS transcript_revision (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            text TEXT NOT NULL,
            status TEXT NOT NULL CHECK(status IN ('pending', 'submitted', 'manual'))
        );
        CREATE TABLE IF NOT EXISTS transcript_revision_link (
            history_id INTEGER PRIMARY KEY REFERENCES history(id) ON DELETE CASCADE,
            revision_id INTEGER NOT NULL REFERENCES transcript_revision(id) ON DELETE CASCADE,
            segment TEXT,
            correction_before TEXT,
            correction_after TEXT
        );
        CREATE INDEX IF NOT EXISTS transcript_revision_link_by_revision
            ON transcript_revision_link(revision_id);
        CREATE TRIGGER IF NOT EXISTS prune_unlinked_transcript_revision
        AFTER DELETE ON transcript_revision_link
        WHEN NOT EXISTS (SELECT 1 FROM transcript_revision_link WHERE revision_id = OLD.revision_id)
        BEGIN
            DELETE FROM transcript_revision WHERE id = OLD.revision_id;
        END;
        CREATE TRIGGER IF NOT EXISTS invalidate_transcript_revision_link
        AFTER UPDATE OF raw_text, polished_text, mode ON history
        WHEN NEW.raw_text IS NOT OLD.raw_text OR NEW.polished_text IS NOT OLD.polished_text
            OR NEW.mode IS NOT OLD.mode
        BEGIN
            DELETE FROM transcript_revision WHERE id =
                (SELECT revision_id FROM transcript_revision_link WHERE history_id = NEW.id);
        END;
        CREATE TRIGGER IF NOT EXISTS delete_dependent_transcript_revision
        BEFORE DELETE ON history
        BEGIN
            DELETE FROM transcript_revision WHERE id =
                (SELECT revision_id FROM transcript_revision_link WHERE history_id = OLD.id);
        END;",
    )?;
    Ok(())
}

impl HistoryStore {
    pub(crate) fn transcript_revisions(
        &self,
        ids: &[i64],
    ) -> Result<BTreeMap<i64, TranscriptRevision>> {
        anyhow::ensure!(ids.len() <= 50, "Too many History entries");
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("History unavailable"))?;
        let mut query = conn.prepare_cached(
            "SELECT r.text, l.segment, r.status FROM transcript_revision_link l
             JOIN transcript_revision r ON r.id = l.revision_id
             WHERE l.history_id = ?1",
        )?;
        let mut revisions = BTreeMap::new();
        for &id in ids {
            let revision = query
                .query_row([id], |row| {
                    Ok(TranscriptRevision {
                        text: row.get(0)?,
                        segment: row.get(1)?,
                        status: row.get(2)?,
                    })
                })
                .optional()?;
            if let Some(revision) = revision {
                revisions.insert(id, revision);
            }
        }
        Ok(revisions)
    }

    pub(crate) fn read_transcript_revision(&self, id: i64) -> Result<Option<TranscriptRevision>> {
        Ok(self.transcript_revisions(&[id])?.remove(&id))
    }

    pub(crate) fn save_transcript_revision<'a>(
        &self,
        text: &str,
        status: &str,
        clips: impl IntoIterator<Item = (i64, Option<&'a str>)>,
        replace: bool,
    ) -> Result<bool> {
        anyhow::ensure!(
            !text.trim().is_empty() && text.encode_utf16().count() <= MAX_TEXT_UTF16,
            "Revision text is empty or too long"
        );
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("History unavailable"))?;
        let tx = conn.transaction()?;
        tx.execute(
            "INSERT INTO transcript_revision(text, status) VALUES (?1, ?2)",
            params![text, status],
        )?;
        let revision_id = tx.last_insert_rowid();
        let mut saved = false;
        for (history_id, segment) in clips {
            let Some(inserted) = tx.query_row(
                "SELECT polished_text FROM history WHERE id = ?1 AND mode = 'dictate' AND polished_text <> ''",
                [history_id], |row| row.get::<_, String>(0),
            ).optional()? else { continue };
            if replace {
                tx.execute(
                    "DELETE FROM transcript_revision_link WHERE history_id = ?1",
                    [history_id],
                )?;
            }
            let correction = segment
                .and_then(|segment| crate::transcript_revisions::term_change(&inserted, segment));
            saved |= tx.execute(
                "INSERT INTO transcript_revision_link(history_id, revision_id, segment, correction_before, correction_after)
                 VALUES (?1, ?2, ?3, ?4, ?5) ON CONFLICT(history_id) DO NOTHING",
                params![history_id, revision_id, segment, correction.map(|pair| pair.0), correction.map(|pair| pair.1)],
            )? > 0;
        }
        if !saved {
            tx.execute(
                "DELETE FROM transcript_revision WHERE id = ?1",
                [revision_id],
            )?;
        }
        tx.commit()?;
        Ok(saved)
    }

    pub(crate) fn confirm_transcript_revision(&self, id: i64) -> Result<bool> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("History unavailable"))?;
        Ok(conn.execute(
            "UPDATE transcript_revision SET status = 'submitted' WHERE status = 'pending'
             AND id = (SELECT revision_id FROM transcript_revision_link WHERE history_id = ?1)",
            [id],
        )? > 0)
    }

    pub(crate) fn delete_transcript_revision(&self, id: i64) -> Result<bool> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("History unavailable"))?;
        // A submitted draft can contain every clip in the group, including this one.
        Ok(conn.execute(
            "DELETE FROM transcript_revision WHERE id =
             (SELECT revision_id FROM transcript_revision_link WHERE history_id = ?1)",
            [id],
        )? > 0)
    }

    pub(crate) fn recurring_transcript_revisions(&self) -> Result<Vec<RecurringRevision>> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("History unavailable"))?;
        let mut query = conn.prepare(
            "SELECT correction_before, correction_after, count(DISTINCT l.revision_id) AS occurrences
             FROM transcript_revision_link l JOIN transcript_revision r ON r.id = l.revision_id
             WHERE r.status <> 'pending' AND correction_before IS NOT NULL
             GROUP BY correction_before, correction_after HAVING occurrences >= 2
             ORDER BY occurrences DESC, correction_before, correction_after LIMIT 50",
        )?;
        let rows = query.query_map([], |row| {
            Ok(RecurringRevision {
                before: row.get(0)?,
                after: row.get(1)?,
                count: row.get(2)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn history() -> HistoryStore {
        let store = HistoryStore::new(":memory:".into()).unwrap();
        {
            let conn = store.conn.lock().unwrap();
            for id in 1..=3 {
                conn.execute(
                    "INSERT INTO history(id, created_at, raw_text, polished_text) VALUES (?1, '2026-01-01T12:00:00', '开Code S', '打开Code S即可')",
                    [id],
                ).unwrap();
            }
        }
        store
    }

    #[test]
    fn transcript_revisions_link_one_submitted_draft_and_count_only_independent_confirmed_replacements(
    ) {
        let store = history();
        let segment = Some("打开Codex即可");
        store
            .save_transcript_revision("草稿一", "pending", [(1, segment), (2, segment)], false)
            .unwrap();
        store
            .save_transcript_revision("草稿二", "manual", [(3, segment)], false)
            .unwrap();
        assert!(store.recurring_transcript_revisions().unwrap().is_empty());
        assert!(store.confirm_transcript_revision(1).unwrap());
        let second = store.read_transcript_revision(2).unwrap().unwrap();
        assert_eq!(second.text, "草稿一");
        assert_eq!(second.status, "submitted");
        assert_eq!(store.recurring_transcript_revisions().unwrap()[0].count, 2);
        assert_eq!(store.transcript_revisions(&[1, 2, 3, 4]).unwrap().len(), 3);

        store
            .conn
            .lock()
            .unwrap()
            .execute("DELETE FROM history WHERE id = 2", [])
            .unwrap();
        assert!(store.read_transcript_revision(1).unwrap().is_none());
        assert!(store.read_transcript_revision(3).unwrap().is_some());
        assert!(store.recurring_transcript_revisions().unwrap().is_empty());
    }

    #[test]
    fn transcript_revisions_do_not_attach_to_removed_or_replaced_history() {
        let store = history();
        assert!(!store
            .save_transcript_revision("已修订", "manual", [(999, Some("已修订"))], false)
            .unwrap());
        assert!(store
            .save_transcript_revision("已修订", "manual", [(1, Some("已修订"))], false)
            .unwrap());
        store
            .conn
            .lock()
            .unwrap()
            .execute(
                "UPDATE history SET polished_text = 'replacement' WHERE id = 1",
                [],
            )
            .unwrap();
        assert!(store.read_transcript_revision(1).unwrap().is_none());
        let remaining: i64 = store
            .conn
            .lock()
            .unwrap()
            .query_row("SELECT count(*) FROM transcript_revision", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(remaining, 0);
    }
}
