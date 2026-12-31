// Read a single archive snapshot. Report only aggregates, never identifiers or logs.
use crate::{
    history::{unpack, Observation},
    job::Kind,
    util::{num, truthy as truth},
};
use anyhow::{ensure, Context, Result};
use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    fs,
    time::Duration,
};

#[cfg(test)]
mod tests;

pub fn run(args: &[String]) -> Result<()> {
    ensure!(
        args.len() <= 1,
        "Expected at most one hub configuration path"
    );
    let file = args.first().map_or("config-hub.json", String::as_str);
    let cfg: Value = serde_json::from_slice(&fs::read(file).context("Read hub configuration")?)?;
    let path = cfg["db"].as_str().context("Missing database path")?;
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    db.busy_timeout(Duration::from_secs(3))?;
    println!("{}", serde_json::to_string_pretty(&evaluate(&db)?)?);
    Ok(())
}

fn evaluate(db: &Connection) -> Result<Value> {
    let snapshot = db.unchecked_transaction()?;
    let mut ci = Cohort::default();
    let mut other = Cohort::default();
    let mut stmt =
        snapshot.prepare("SELECT body FROM history WHERE kind='jobs' AND ended IS NOT NULL")?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let job = unpack(row.get_ref(0)?.as_blob()?)?;
        let kind = Kind::of(&job);
        match scheduler::telemetry::eval_bucket(
            truth(&job["device"]),
            job["provider"].is_string()
                || crate::integrations::is_hosted(job["device"].as_str().unwrap_or_default()),
            matches!(kind, Kind::Runner | Kind::Profile) || truth(&job["volume"]),
            kind == Kind::Lane || truth(&job["sourceId"]),
        ) {
            scheduler::telemetry::EvalBucket::Skip => continue,
            scheduler::telemetry::EvalBucket::LocalCi => ci.add(&job),
            scheduler::telemetry::EvalBucket::OtherLocal => other.add(&job),
        }
    }
    Ok(json!({
        "localCI": ci.result(),
        "otherLocal": other.result(),
        "sameProfileBacktest": backtest(&snapshot)?,
        "interpretation":"Predicted deltas compare scores only. The backtest compares duration forecasts on the same worker. Neither measures time saved by switching workers."
    }))
}

#[derive(Default)]
struct Errors {
    count: u64,
    total: f64,
    absolute: f64,
    signed: f64,
}

impl Errors {
    fn add(&mut self, predicted: f64, actual: i64) {
        let error = predicted - actual as f64;
        self.count += 1;
        self.total += actual as f64;
        self.absolute += error.abs();
        self.signed += error;
    }
    fn result(&self) -> Value {
        // Math.round ties toward positive infinity, including negative forecast errors.
        let mean = |x: f64| (self.count > 0).then(|| num((x / self.count as f64 + 0.5).floor()));
        let pct =
            (self.total > 0.).then(|| num((1000. * self.absolute / self.total).round() / 10.));
        json!({
            "count": self.count,
            "meanAbsoluteErrorMs": mean(self.absolute),
            "meanForecastMinusActualMs": mean(self.signed),
            "weightedAbsoluteErrorPct": pct,
        })
    }
}

#[derive(Default)]
struct Cohort {
    completed: u64,
    recorded: u64,
    choices: u64,
    adaptive: u64,
    explorations: u64,
    changed: u64,
    interrupted: u64,
    succeeded: u64,
    projected_delta: f64,
    all: Errors,
    multi: Errors,
}

impl Cohort {
    fn add(&mut self, job: &Value) {
        self.completed += 1;
        let allocation = &job["allocation"];
        let Some(options) = allocation["options"].as_array() else {
            return;
        };
        let Some(index) = options.iter().position(|o| o["device"] == job["device"]) else {
            return;
        };
        let mut seen = HashSet::new();
        if !options.iter().all(|o| seen.insert(&o["device"])) {
            return;
        }
        self.recorded += 1;
        let chosen = &options[index];
        let mode = allocation["mode"].as_str().unwrap_or_default();
        let adaptive = matches!(mode, "estimate" | "explore");
        let choice = options.len() > 1;
        let success = job["status"] == "succeeded";
        let cost = chosen["cost"].as_f64().unwrap_or(f64::NAN);
        if choice {
            self.choices += 1;
            if job["status"] == "interrupted" {
                self.interrupted += 1;
            }
            self.succeeded += u64::from(success);
            if adaptive {
                self.adaptive += 1;
                self.explorations += u64::from(mode == "explore");
                self.changed += u64::from(index != 0);
                // The first eligible device's *forecast* is known, not its counterfactual duration.
                self.projected_delta += cost - options[0]["cost"].as_f64().unwrap_or(f64::NAN);
            }
        }
        // A cold start stores an ordinal, not a forecast, in the cost field.
        let alloc_mode = match mode {
            "estimate" => scheduler::telemetry::AllocMode::Estimate,
            "explore" => scheduler::telemetry::AllocMode::Explore,
            "only" => scheduler::telemetry::AllocMode::Only,
            _ => scheduler::telemetry::AllocMode::Policy,
        };
        if let (Some(start), Some(end)) = (job["started"].as_i64(), job["ended"].as_i64()) {
            let (ok, actual) = scheduler::telemetry::forecast_eligible(
                success,
                alloc_mode,
                truth(&chosen["samples"]),
                start,
                end,
            );
            if ok {
                let actual = actual as i64;
                self.all.add(cost, actual);
                if choice {
                    self.multi.add(cost, actual);
                }
            }
        }
    }

    fn result(&self) -> Value {
        let delta = (self.adaptive > 0).then(|| num(self.projected_delta / self.adaptive as f64));
        json!({
            "completed": self.completed,
            "recorded": self.recorded,
            "oneEligible": self.recorded - self.choices,
            "choices": self.choices,
            "adaptiveChoices": self.adaptive,
            "explorations": self.explorations,
            "changedFromFirst": self.changed,
            "interruptionsOnChoices": self.interrupted,
            "successfulChoices": self.succeeded,
            "allForecasts": self.all.result(),
            "choiceForecasts": self.multi.result(),
            "meanPredictedDeltaVsFirstMs": delta,
        })
    }
}

// Stream starts and completions independently. A job can only learn from results
// returned strictly before it started, even if several jobs finished out of order.
fn backtest(db: &Connection) -> Result<Value> {
    let mut smooth = Errors::default();
    let mut last = Errors::default();
    let mut profiles = HashMap::<String, (Value, i64)>::new();
    let select = "SELECT profile,at,duration,wait,failed FROM scheduler_observations WHERE failed=0 ORDER BY";
    let mut finishes = db.prepare(&format!("{select} at,job"))?;
    let mut starts = db.prepare(&format!("{select} at-duration,job"))?;
    let mut finishes = finishes.query([])?;
    let mut starts = starts.query([])?;
    let mut next = finishes.next()?;
    while let Some(row) = starts.next()? {
        let duration: i64 = row.get("duration")?;
        let start = row.get::<_, i64>("at")? - duration;
        while let Some(done) = next {
            if !scheduler::telemetry::backtest_ingest(done.get::<_, i64>("at")?, start) {
                break;
            }
            let (stats, previous) = profiles.entry(done.get("profile")?).or_default();
            *stats = Observation::row(done)?.update(stats);
            *previous = done.get("duration")?;
            next = finishes.next()?;
        }
        if let Some((stats, previous)) = profiles.get(row.get_ref("profile")?.as_str()?) {
            let runtime = stats["runtime"].as_f64().context("Missing runtime")?;
            let wait = stats["wait"].as_f64().context("Missing wait")?;
            smooth.add(runtime + wait, duration);
            last.add(*previous as f64, duration);
        }
    }
    Ok(json!({"smoothedDuration":smooth.result(),"previousDuration":last.result()}))
}
