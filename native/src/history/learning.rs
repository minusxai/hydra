// One ledger entry per completed assignment. The profile table is derived from
// them in the order they ended, however late one of them is recorded.
use super::*;
use crate::job::{Kind, Status};
use rusqlite::{params, Row};

pub(crate) struct Observation {
    at: i64,
    duration: i64,
    wait: Option<i64>,
    failed: bool,
}

impl Observation {
    fn read(j: &Job) -> Option<Self> {
        let excluded_kind = j.kind() == Kind::Runner || j.volume_id().is_some();
        let is_hosted = j.placement.provider.is_some();
        let interrupted = j.state.status == Status::Interrupted;
        let succeeded = j.state.status == Status::Succeeded;
        let start = j.state.placed_at?;
        let at = j.state.ended?;
        if !scheduler::persistence::observation_eligible(scheduler::persistence::ObservationInput {
            excluded_kind,
            is_hosted,
            interrupted,
            succeeded,
            start,
            end: at,
        }) {
            return None;
        }
        let duration = at - start;
        let wait = j
            .state
            .offered_at
            .filter(|v| (-MAX_SAFE..=MAX_SAFE).contains(v))
            .map(|t| scheduler::persistence::clamp_obs_wait(start, at, true, t) as i64);
        Some(Self {
            at,
            duration,
            wait,
            failed: interrupted,
        })
    }
    pub(crate) fn row(r: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            at: r.get("at")?,
            duration: r.get("duration")?,
            wait: r.get("wait")?,
            failed: r.get("failed")?,
        })
    }
    pub(crate) fn update(&self, prev: &Value) -> Value {
        let prev_rt = prev["runtime"].as_u64();
        let prev_w = prev["wait"].as_u64();
        let row =
            scheduler::persistence::update_profile(scheduler::persistence::ProfileUpdateInput {
                has_rt: prev_rt.is_some(),
                rt: prev_rt.unwrap_or_default() as u32,
                has_w: prev_w.is_some(),
                w: prev_w.unwrap_or_default() as u32,
                fail: prev["failures"].as_u64().unwrap_or_default() as u32,
                samples: prev["samples"].as_u64().unwrap_or_default(),
                dur: self.duration.max(0) as u64,
                wait: self.wait.unwrap_or_default().max(0) as u64,
                failed: self.failed,
            });
        let runtime = if !self.failed || prev_rt.is_some() {
            Some(row.runtime as u64)
        } else {
            None
        };
        let wait = if !self.failed || prev_w.is_some() {
            Some(row.wait as u64)
        } else {
            None
        };
        json!({"at":self.at,"samples":row.samples,"runtime":runtime,"wait":wait,"failures":row.failures})
    }
}

fn read_profile(row: &Row<'_>) -> rusqlite::Result<(String, Value)> {
    let key = row.get::<_, String>("profile")?;
    let value = json!({"profile":key,"at":row.get::<_,i64>("at")?,"samples":row.get::<_,i64>("samples")?,
        "runtime":row.get::<_,Option<i64>>("runtime")?,"wait":row.get::<_,Option<i64>>("wait")?,"failures":row.get::<_,i64>("failures")?});
    Ok((key, value))
}

struct Ledger<'a> {
    db: &'a Connection,
    updates: Index,
}
impl Ledger<'_> {
    fn save(&mut self, id: &str, mut row: Value) -> Result<()> {
        self.db
            .prepare_cached("INSERT OR REPLACE INTO scheduler_profiles VALUES (?,?,?,?,?,?)")?
            .execute(params![
                id,
                row["at"].as_i64(),
                row["samples"].as_i64(),
                row["runtime"].as_i64(),
                row["wait"].as_i64(),
                row["failures"].as_i64()
            ])?;
        row["profile"] = id.into();
        self.updates.insert(id.to_owned(), row);
        Ok(())
    }

    fn record(&mut self, job: &str, id: &str, m: &Observation) -> Result<()> {
        let count = self
            .db
            .prepare_cached(
                "INSERT OR IGNORE INTO scheduler_observations VALUES (?,?,?,?,?,?,'live')",
            )?
            .execute(params![job, id, m.at, m.duration, m.wait, m.failed])?;
        let inserted = count > 0;
        if matches!(
            scheduler::persistence::ledger_mode(inserted, false, 0, m.at),
            scheduler::persistence::LedgerMode::Skip
        ) {
            return Ok(());
        }
        let prior = self
            .db
            .prepare_cached("SELECT * FROM scheduler_profiles WHERE profile=?")?
            .query_row([id], read_profile)
            .optional()?
            .map(|(_, row)| row)
            .unwrap_or_default();
        let prior_at = prior["at"].as_i64();
        match scheduler::persistence::ledger_mode(
            inserted,
            prior_at.is_some(),
            prior_at.unwrap_or_default(),
            m.at,
        ) {
            scheduler::persistence::LedgerMode::Skip => Ok(()),
            scheduler::persistence::LedgerMode::Incremental => self.save(id, m.update(&prior)),
            scheduler::persistence::LedgerMode::Replay => {
                let mut stmt = self.db.prepare_cached(
                    "SELECT * FROM scheduler_observations WHERE profile=? ORDER BY at,job",
                )?;
                let mut row = Value::Null;
                for entry in stmt.query_map([id], Observation::row)? {
                    row = entry?.update(&row)
                }
                // Previous aggregate samples may no longer exist as individual rows.
                let prior_samples = prior["samples"]
                    .as_u64()
                    .context("Missing profile sample count")?;
                let replayed_samples = row["samples"].as_u64().unwrap_or_default();
                if !scheduler::persistence::accept_replay(replayed_samples, prior_samples) {
                    row = prior;
                    row["samples"] = (prior_samples + 1).into();
                }
                self.save(id, row)
            }
        }
    }
}

pub(super) fn persist(db: &Connection, jobs: &[Job], initial: bool) -> Result<Index> {
    let mut ledger = Ledger {
        db,
        updates: Index::new(),
    };
    if initial {
        let mut stmt = db.prepare("SELECT * FROM scheduler_profiles")?;
        for row in stmt.query_map([], read_profile)? {
            let (id, value) = row?;
            ledger.updates.insert(id, value);
        }
    }
    for j in jobs {
        if !scheduler::persistence::record_obs(
            j.state.ended.is_some(),
            j.placement.allocation.is_some(),
            j.output.learned,
        ) {
            continue;
        }
        if let Some(m) = Observation::read(j) {
            ledger.record(
                &j.id,
                j.placement
                    .allocation
                    .as_ref()
                    .and_then(|a| a.profile.as_deref())
                    .context("Missing allocation profile")?,
                &m,
            )?;
        }
    }
    Ok(ledger.updates)
}
