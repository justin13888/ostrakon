//! Durable progress of interruptible jobs. State tables: they survive a
//! reindex, so an interrupted job resumes instead of redoing finished work.

use std::collections::HashSet;

use rusqlite::OptionalExtension;
use rusqlite::params;

use crate::Index;
use crate::Result;

/// An unfinished job.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobRow {
    /// Job key (kind plus parameters).
    pub job: String,
    /// When it first started (RFC 3339).
    pub started_at: String,
    /// Items finished so far.
    pub items_done: u64,
}

impl Index {
    /// Start `job`, or find it already started. Returns when it first
    /// started and whether it was already there (a resume).
    pub fn job_start(&self, job: &str, now: &str) -> Result<(String, bool)> {
        let old: Option<String> = self
            .conn
            .query_row("SELECT started_at FROM jobs WHERE job = ?1", [job], |r| {
                r.get(0)
            })
            .optional()?;
        match old {
            Some(at) => Ok((at, true)),
            None => {
                self.conn.execute(
                    "INSERT INTO jobs (job, started_at) VALUES (?1, ?2)",
                    params![job, now],
                )?;
                Ok((now.to_string(), false))
            },
        }
    }

    /// The job's saved state (`{}` when none).
    pub fn job_state(&self, job: &str) -> Result<serde_json::Value> {
        let s: Option<String> = self
            .conn
            .query_row("SELECT state FROM jobs WHERE job = ?1", [job], |r| r.get(0))
            .optional()?;
        Ok(match s {
            Some(s) => serde_json::from_str(&s)?,
            None => serde_json::json!({}),
        })
    }

    /// Save the job's state.
    pub fn set_job_state(&self, job: &str, state: &serde_json::Value) -> Result<()> {
        self.conn.execute(
            "UPDATE jobs SET state = ?2 WHERE job = ?1",
            params![job, serde_json::to_string(state)?],
        )?;
        Ok(())
    }

    /// Record items of the job as finished.
    pub fn job_mark_done<'a>(
        &self,
        job: &str,
        items: impl IntoIterator<Item = &'a str>,
    ) -> Result<()> {
        self.conn.execute_batch("SAVEPOINT job_mark")?;
        let r = (|| -> Result<()> {
            let mut stmt = self
                .conn
                .prepare_cached("INSERT OR IGNORE INTO job_items (job, item) VALUES (?1, ?2)")?;
            for i in items {
                stmt.execute(params![job, i])?;
            }
            Ok(())
        })();
        match r {
            Ok(()) => {
                self.conn.execute_batch("RELEASE job_mark")?;
                Ok(())
            },
            Err(e) => {
                let _ = self
                    .conn
                    .execute_batch("ROLLBACK TO job_mark; RELEASE job_mark");
                Err(e)
            },
        }
    }

    /// Items of the job finished so far.
    pub fn job_items(&self, job: &str) -> Result<HashSet<String>> {
        let mut stmt = self
            .conn
            .prepare_cached("SELECT item FROM job_items WHERE job = ?1")?;
        let rows = stmt.query_map([job], |r| r.get::<_, String>(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The job is complete: forget its progress.
    pub fn job_finish(&self, job: &str) -> Result<()> {
        self.conn
            .execute("DELETE FROM job_items WHERE job = ?1", [job])?;
        self.conn
            .execute("DELETE FROM jobs WHERE job = ?1", [job])?;
        Ok(())
    }

    /// Forget every unfinished job (start over).
    pub fn jobs_discard_all(&self) -> Result<u64> {
        self.conn.execute("DELETE FROM job_items", [])?;
        Ok(self.conn.execute("DELETE FROM jobs", [])? as u64)
    }

    /// Unfinished (interrupted or running) jobs.
    pub fn unfinished_jobs(&self) -> Result<Vec<JobRow>> {
        // An index opened read-only may predate job tracking.
        let has: bool = self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'jobs')",
            [],
            |r| r.get(0),
        )?;
        if !has {
            return Ok(Vec::new());
        }
        let mut stmt = self.conn.prepare_cached(
            "SELECT j.job, j.started_at, (SELECT COUNT(*) FROM job_items i WHERE i.job = j.job)
             FROM jobs j ORDER BY j.started_at",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(JobRow {
                job: r.get(0)?,
                started_at: r.get(1)?,
                items_done: u64::try_from(r.get::<_, i64>(2)?).unwrap_or(0),
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jobs_resume_and_finish() -> Result<()> {
        let idx = Index::in_memory()?;
        assert_eq!(idx.job_start("j", "t1")?, ("t1".into(), false));
        idx.job_mark_done("j", ["a", "b"])?;
        idx.set_job_state("j", &serde_json::json!({"cursor": 5}))?;
        assert_eq!(idx.job_start("j", "t2")?, ("t1".into(), true));
        assert_eq!(idx.job_items("j")?.len(), 2);
        assert_eq!(idx.job_state("j")?["cursor"], 5);
        assert_eq!(idx.unfinished_jobs()?[0].items_done, 2);
        idx.job_finish("j")?;
        assert!(idx.unfinished_jobs()?.is_empty());
        assert_eq!(idx.job_start("j", "t3")?, ("t3".into(), false));
        Ok(())
    }
}
