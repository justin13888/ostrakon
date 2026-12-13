//! Resumable jobs: every long operation records its progress durably, so an
//! interruption (Ctrl-C, network loss, crash, budget) costs at most the item
//! in flight. Progress is only recorded after the records it covers were
//! checkpointed to staging.

use std::collections::HashSet;

use super::Reporter;
use super::Workspace;

/// A resumable job's progress handle.
pub struct Job<'a> {
    ws: &'a Workspace,
    key: String,
    done: HashSet<String>,
    /// True if this continues an interrupted run.
    pub resumed: bool,
}

impl<'a> Job<'a> {
    /// Start or resume the job `kind` for `params` (jobs with different
    /// parameters are separate).
    pub fn open(
        ws: &'a Workspace,
        kind: &str,
        params: &serde_json::Value,
        rep: &dyn Reporter,
    ) -> anyhow::Result<Self> {
        let p = serde_json::to_string(params)?;
        let key = if params.is_null() {
            kind.to_string()
        } else {
            format!(
                "{kind}:{}",
                &ostrakon_format::sha::sha256_hex(p.as_bytes())[..16]
            )
        };
        let (started, resumed) = ws
            .index
            .job_start(&key, &jiff::Timestamp::now().to_string())?;
        let done = ws.index.job_items(&key)?;
        if resumed {
            rep.log(format!(
                "resuming {kind} started {started} ({} steps already done)",
                done.len()
            ));
        }
        Ok(Self {
            ws,
            key,
            done,
            resumed,
        })
    }

    /// Whether `item` was finished.
    pub fn is_done(&self, item: &str) -> bool {
        self.done.contains(item)
    }

    /// Number of finished items.
    pub fn done_count(&self) -> usize {
        self.done.len()
    }

    /// Finished items starting with `prefix` (prefix removed).
    pub fn done_with_prefix<'s>(&'s self, prefix: &'s str) -> impl Iterator<Item = &'s str> + 's {
        self.done.iter().filter_map(move |i| i.strip_prefix(prefix))
    }

    /// Record `items` as finished. Checkpoint the sink first.
    pub fn mark<I: IntoIterator<Item = String>>(&mut self, items: I) -> anyhow::Result<()> {
        let new: Vec<String> = items
            .into_iter()
            .filter(|i| !self.done.contains(i))
            .collect();
        self.ws
            .index
            .job_mark_done(&self.key, new.iter().map(String::as_str))?;
        self.done.extend(new);
        Ok(())
    }

    /// Saved state.
    pub fn state(&self) -> anyhow::Result<serde_json::Value> {
        Ok(self.ws.index.job_state(&self.key)?)
    }

    /// Save state. Checkpoint the sink first.
    pub fn save(&self, state: &serde_json::Value) -> anyhow::Result<()> {
        Ok(self.ws.index.set_job_state(&self.key, state)?)
    }

    /// The job completed: forget its progress.
    pub fn finish(self) -> anyhow::Result<()> {
        Ok(self.ws.index.job_finish(&self.key)?)
    }
}
