// SQLite remains compatible with the original hub. Archived jobs use raw
// DEFLATE, and the live checkpoint holds references only for completed jobs.
use crate::{
    fleet::{trim, Fleet},
    job::Job,
    util::{as_slice as items, now_ms, truthy as truth},
};
use anyhow::{ensure, Context, Result};
use flate2::{read::DeflateDecoder, write::DeflateEncoder, Compression};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    io::{Read, Write},
};

mod archive;
mod learning;
#[cfg(test)]
mod tests;
pub use archive::measured;
pub(crate) use learning::Observation;

pub(crate) const MAX_SAFE: i64 = scheduler::persistence::MAX_SAFE_I64;
type Index = HashMap<String, Value>;
pub struct Store {
    pub db: Connection,
    last: Option<String>,
    signatures: Index,
    initial: bool,
}

fn packed(value: &Value) -> Result<Vec<u8>> {
    let mut encoder = DeflateEncoder::new(Vec::new(), Compression::new(3));
    encoder.write_all(&serde_json::to_vec(value)?)?;
    Ok(encoder.finish()?)
}

pub(crate) fn unpack(bytes: &[u8]) -> Result<Value> {
    let mut raw = Vec::new();
    DeflateDecoder::new(bytes).read_to_end(&mut raw)?;
    Ok(serde_json::from_slice(&raw)?)
}

fn by_id<'a>(data: &'a Value, kind: &str, id: &str) -> Option<&'a Value> {
    items(&data[kind]).iter().find(|j| j["id"] == id)
}

// Only copy mutable jobs while computing the checkpoint. Do not prune the
// fleet, publish measurements or mark observations until COMMIT succeeds.
fn checkpoint(mut compact: Value, jobs: &[Job]) -> Result<String> {
    let mut kept: Vec<&Job> = jobs.iter().collect();
    trim(&mut compact, &mut kept);
    compact["jobs"] = kept
        .iter()
        .map(|j| match j.state.ended {
            Some(_) => json!({"archived":true,"id":j.id}),
            None => j.to_json(),
        })
        .collect();
    Ok(serde_json::to_string(&compact)?)
}

impl Store {
    pub fn open(path: &str) -> Result<Self> {
        let mut db = Connection::open(path)?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch(include_str!("history/schema.sql"))?;
        tx.commit()?;
        Ok(Self {
            db,
            last: None,
            signatures: Index::new(),
            initial: true,
        })
    }

    pub fn restore(&mut self) -> Result<Value> {
        let text: Option<String> = self
            .db
            .query_row("SELECT body FROM fleet WHERE id=1", [], |r| r.get(0))
            .optional()?;
        let mut data: Value = match &text {
            Some(body) => serde_json::from_str(body)?,
            None => json!({"nodes":{},"jobs":[],"volumes":[],"workflows":[]}),
        };
        let jobs = data["jobs"]
            .as_array_mut()
            .context("Invalid jobs checkpoint")?;
        jobs.retain_mut(|j| {
            if j["archived"] != true {
                return true;
            }
            let id = j["id"].take();
            let found =
                archive::lookup(&self.db, "jobs", id.as_str().unwrap_or("")).unwrap_or(None);
            let valid = scheduler::persistence::valid_hydrated_job(
                found.is_some(),
                found.as_ref().is_some_and(|job| truth(&job["ended"])),
                found.as_ref().is_some_and(|job| job["id"] == id),
            );
            if valid {
                *j = found.unwrap()
            } else {
                eprintln!("Invalid job {id}: missing or unreadable in history")
            }
            valid
        });
        self.last = text;
        self.signatures.clear();
        self.initial = true;
        Ok(data)
    }

    pub fn persist(&mut self, fleet: &mut Fleet, report: Option<(&str, &Value)>) -> Result<()> {
        self.persist_with(fleet, report, |_| Ok(()))
    }

    pub(crate) fn persist_with(
        &mut self,
        fleet: &mut Fleet,
        report: Option<(&str, &Value)>,
        record: impl FnOnce(&Connection) -> Result<()>,
    ) -> Result<()> {
        let device = report.map(|(id, _)| fleet.device(id)).transpose()?;
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let durable = fleet.durable_data();
        let (data, jobs, learning) = fleet.checkpoint_mut();
        let updates = learning::persist(&tx, jobs, self.initial)?;
        let now = now_ms();
        let (signatures, cleaned) = archive::record(
            &tx,
            data,
            jobs,
            &self.signatures,
            device.as_ref().zip(report.map(|r| r.1)),
            now,
        )?;
        let next = checkpoint(durable, jobs)?;
        if self.last.as_ref() != Some(&next) {
            tx.execute("INSERT OR REPLACE INTO fleet VALUES(1,?)", [&next])?;
        }
        record(&tx)?;
        tx.commit()?;
        self.last = Some(next);
        self.signatures = signatures;
        if self.initial {
            learning.clear();
            self.initial = false;
        }
        learning.extend(updates);
        for j in jobs.iter_mut() {
            if j.state.ended.is_some() && j.placement.allocation.is_some() {
                j.output.learned = true
            }
            if let Some(ms) = cleaned.get(&j.id) {
                j.output.telemetry["cleanupMs"] = ms.clone();
            }
        }
        trim(data, jobs);
        Ok(())
    }

    pub fn query(&self, body: &Value) -> Result<Value> {
        let kind = body["kind"].as_str().context("Missing history category")?;
        let id = body
            .get("id")
            .map(|v| {
                v.as_str()
                    .filter(|s| !s.is_empty() && s.encode_utf16().count() <= 256)
                    .context("Invalid history id")
            })
            .transpose()?;
        let q = body
            .get("q")
            .map(|v| {
                v.as_str()
                    .filter(|s| s.encode_utf16().count() <= 256)
                    .context("Invalid history query")
            })
            .transpose()?
            .unwrap_or("");
        let (ok, cursor) = if body["before"].is_null() {
            scheduler::persistence::validate_cursor(true, 0)
        } else if let Some(v) = body["before"].as_i64() {
            scheduler::persistence::validate_cursor(false, v)
        } else {
            (false, 0)
        };
        ensure!(ok, "Invalid history cursor");
        let before = cursor as i64;
        match (kind, id) {
            ("devices" | "samples", Some(id)) => archive::series(&self.db, kind, id, before),
            ("devices" | "samples", None) => anyhow::bail!("Missing sample id"),
            ("jobs" | "workflows", Some(id)) => {
                let current = self
                    .last
                    .as_deref()
                    .map(serde_json::from_str)
                    .transpose()?
                    .unwrap_or(Value::Null);
                archive::detail(&self.db, kind, id, &current)
            }
            ("jobs" | "workflows", None) => {
                archive::list(&self.db, kind, before, &q.trim().to_lowercase())
            }
            _ => anyhow::bail!("Invalid history category"),
        }
    }
}
