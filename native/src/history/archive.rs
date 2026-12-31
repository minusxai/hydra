// Indexed summaries are separate from the compressed job body. Page cursors
// use immutable insertion order even as earlier jobs finish and are updated.
use super::*;
use crate::util::num;
use rusqlite::params;

fn valid(v: &Value) -> bool {
    if let Some(i) = v.as_i64() {
        (0..=MAX_SAFE).contains(&i)
    } else {
        v.as_f64()
            .is_some_and(|n| n.is_finite() && (0..=MAX_SAFE).contains(&(n.floor() as i64)))
    }
}
fn select(to: &mut Value, src: &Value, keys: &str) {
    for k in keys.split_ascii_whitespace() {
        if valid(&src[k]) {
            to[k] = src[k].clone()
        }
    }
}
pub fn measured(raw: &Value) -> Value {
    let mut point = json!({});
    select(&mut point,raw,"sampledAt samples imageMs preflightMs downloadMs stagingMs servicesMs cacheRestoreMs createMs executionMs cacheSaveMs cleanupMs cpuPct peakCpuPct memoryBytes peakMemoryBytes readBytes writeBytes rxBytes txBytes");
    point
}
fn device_point(d: &Value, raw: &Value) -> Value {
    let mut p = json!({});
    select(
        &mut p,
        d,
        "used reserved free borrowed ramFree diskFree gpuReserved serviceCpu lendable cpu ram disk",
    );
    for (k, v) in [
        ("cpuPct", &d["hardware"]["load"]),
        ("freeGiB", &d["hardware"]["free"]),
        ("cores", &d["hardware"]["cores"]),
        ("cacheHits", &d["cache"]["hits"]),
        ("cacheMisses", &d["cache"]["misses"]),
        ("cacheEvictions", &d["cache"]["evictions"]),
        (
            "freeGpuGiB",
            &d["capabilities"]["accelerator"]["freeGpuMemory"],
        ),
        ("storageSampledAt", &d["storage"]["sampledAt"]),
    ] {
        if valid(v) {
            p[k] = v.clone()
        }
    }
    if let Some(bytes) = d["cache"]["entries"].as_array().and_then(|entries| {
        entries.iter().try_fold(0_u64, |sum, e| {
            let (ok, next) = scheduler::persistence::sum_cache_bytes(sum, e["bytes"].as_i64()?);
            ok.then_some(next)
        })
    }) {
        p["cacheBytes"] = bytes.into()
    }
    select(
        &mut p,
        &d["storage"],
        "imagesBytes buildCacheBytes buildReclaimableBytes",
    );
    select(&mut p,raw,"sampledAt cpuPct memoryBytes memoryTotalBytes diskFreeBytes diskTotalBytes gpuPct gpuMemoryBytes gpuTotalBytes gpuSampledAt");
    p
}

pub(super) fn lookup(db: &Connection, kind: &str, id: &str) -> Result<Option<Value>> {
    let row: Option<Vec<u8>> = db
        .prepare_cached("SELECT body FROM history WHERE kind=? AND id=?")?
        .query_row([kind, id], |r| r.get(0))
        .optional()?;
    row.map(|bytes| {
        let mut value = unpack(&bytes)?;
        if kind == "jobs" {
            crate::fleet::upgrade::job(&mut value);
        }
        Ok(value)
    })
    .transpose()
}

fn save(db: &Connection, kind: &str, j: &Value) -> Result<()> {
    let mut stmt=db.prepare_cached("INSERT INTO history(kind,id,name,status,device,key,repo,workflow,created,started,ended,executionArch,body)
      VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?) ON CONFLICT(kind,id) DO UPDATE SET
      name=excluded.name,status=excluded.status,device=excluded.device,key=excluded.key,repo=excluded.repo,workflow=excluded.workflow,
      created=excluded.created,started=excluded.started,ended=excluded.ended,executionArch=excluded.executionArch,body=excluded.body")?;
    stmt.execute(params![
        kind,
        j["id"].as_str(),
        j["name"].as_str(),
        j["status"].as_str(),
        j["device"].as_str(),
        j["key"].as_str(),
        j["repo"].as_str(),
        j["workflow"].as_str(),
        j["created"].as_i64(),
        j["started"].as_i64(),
        j["ended"].as_i64(),
        j["executionArch"].as_str(),
        packed(j)?
    ])?;
    Ok(())
}

fn transition(db: &Connection, j: &Job, row: &Value, now: i64) -> Result<()> {
    let mut entry = json!({});
    for k in ["status", "device", "rejected", "offeredAt", "allocation"] {
        if let Some(v) = row.get(k) {
            entry[k] = v.clone()
        }
    }
    if let Some(reason) = j.output.error.as_ref().or(j.placement.waiting.as_ref()) {
        entry["reason"] = json!(reason)
    }
    let prior: Option<Vec<u8>> = db
        .prepare_cached("SELECT body FROM transitions WHERE job=? ORDER BY seq DESC LIMIT 1")?
        .query_row([&j.id], |r| r.get(0))
        .optional()?;
    let same = match prior {
        Some(ref bytes) => unpack(bytes)? == entry,
        None => false,
    };
    if !scheduler::persistence::append_transition(prior.is_some(), same) {
        return Ok(());
    }
    let first = j
        .state
        .placed_at
        .or(j.state.created)
        .filter(|_| prior.is_none());
    let at = j.state.ended.or(first).unwrap_or(now);
    db.prepare_cached("INSERT INTO transitions(job,at,body) VALUES(?,?,?)")?
        .execute(params![j.id, at, packed(&entry)?])?;
    Ok(())
}

/// Blocks of up to 120 readings kept across all devices and jobs.
pub(super) const MEASUREMENT_BLOCKS: i64 = 200_000;

// Recompress at most 120 samples at once. A repeated worker heartbeat is
// distinct only when its sample time or CPU allocation changed.
fn sample(db: &Connection, kind: &str, id: &str, at: i64, mut point: Value) -> Result<()> {
    let last: Option<(i64, Vec<u8>)> = db
        .prepare_cached(
            "SELECT seq,body FROM measurements WHERE kind=? AND id=? ORDER BY seq DESC LIMIT 1",
        )?
        .query_row([kind, id], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    point["at"] = at.into();
    let mut block = match last {
        Some((seq, bytes)) => Some((seq, unpack(&bytes)?)),
        None => None,
    };
    let (has_block, block_len, last_sampled, same_fields) = match block.as_ref() {
        Some((_, batch)) => {
            let rows = batch.as_array().context("Invalid sample block")?;
            let last_row = rows.last();
            let last_sampled = last_row.is_some_and(|p| truth(&p["sampledAt"]));
            let same_fields = last_row.is_some_and(|p| {
                ["sampledAt", "device", "limit", "borrowed"]
                    .iter()
                    .all(|k| p[k] == point[k])
            });
            (
                true,
                rows.len().min(u32::MAX as usize) as u32,
                last_sampled,
                same_fields,
            )
        }
        None => (false, 0, false, false),
    };
    match scheduler::persistence::sample_block_action(
        kind == "samples",
        has_block,
        block_len,
        last_sampled,
        same_fields,
    ) {
        scheduler::persistence::BlockAction::Skip => return Ok(()),
        scheduler::persistence::BlockAction::Append => {
            let (seq, mut batch) = block.take().unwrap();
            batch
                .as_array_mut()
                .context("Invalid sample block")?
                .push(point);
            db.prepare_cached("UPDATE measurements SET body=? WHERE seq=?")?
                .execute(params![packed(&batch)?, seq])?;
        }
        scheduler::persistence::BlockAction::NewBlock => {
            db.prepare_cached("INSERT INTO measurements(kind,id,body) VALUES(?,?,?)")?
                .execute(params![kind, id, packed(&json!([point]))?])?;
            // Readings are the one table that grows with time instead of with
            // work. Take a few old blocks for each new one, so it never stalls.
            db.prepare_cached(
                "DELETE FROM measurements WHERE seq IN (SELECT seq FROM measurements
                 WHERE seq <= last_insert_rowid() - ? ORDER BY seq LIMIT 20)",
            )?
            .execute([MEASUREMENT_BLOCKS])?;
        }
    }
    Ok(())
}

pub(super) fn record(
    db: &Connection,
    data: &Value,
    jobs: &[Job],
    prior: &Index,
    report: Option<(&Value, &Value)>,
    now: i64,
) -> Result<(Index, Index)> {
    let mut next = Index::new();
    let mut changed = |kind: &str, id: &str, signature: Value| {
        let key = format!("{kind}{id}");
        let differs = prior.get(&key) != Some(&signature);
        next.insert(key, signature);
        differs
    };
    let mut runs = Vec::new();
    for w in items(&data["workflows"]) {
        let id = w["id"].as_str().context("History record without id")?;
        let size = items(&w["jobs"]).len();
        if changed("workflows", id, json!([w["status"], w["ended"], size])) {
            runs.push(w)
        }
    }
    runs.sort_by_key(|w| w["created"].as_i64());
    for w in runs {
        save(db, "workflows", w)?
    }
    let mut rows: Vec<_> = jobs
        .iter()
        .filter(|j| {
            let signature = json!([
                j.state.status,
                j.placement.device,
                j.state.ended,
                j.state.placed_at,
                j.state.offered_at,
                // Finished jobs hydrate from this archive on restart. A late
                // stop changes execution state without changing the verdict.
                j.state.execution.as_ref().map(|e| e.finished),
                j.placement.waiting,
                j.output.error,
                j.placement.rejected,
                j.placement
                    .allocation
                    .as_ref()
                    .and_then(|a| a.profile.as_deref())
            ]);
            changed("jobs", &j.id, signature)
        })
        .collect();
    rows.sort_by_key(|j| j.state.created);
    for j in rows {
        let mut row = j.to_json();
        if scheduler::persistence::record_obs(
            j.state.ended.is_some(),
            j.placement.allocation.is_some(),
            j.output.learned,
        ) {
            row["observed"] = true.into()
        }
        save(db, "jobs", &row)?;
        transition(db, j, &row, now)?
    }
    let mut cleaned = Index::new();
    if let Some((device, raw)) = report {
        let id = device["id"].as_str().context("Missing report device")?;
        sample(
            db,
            "devices",
            id,
            now,
            device_point(device, &raw["telemetry"]),
        )?;
        for j in jobs.iter().filter(|j| j.placement.device == id) {
            let job = &j.id;
            let mut point = measured(&raw["runs"][job]["telemetry"]);
            if point.as_object().is_none_or(|p| p.is_empty()) {
                continue;
            }
            point["device"] = id.into();
            let [limit, borrowed, cpu, ram] = [
                j.placement.limit,
                j.placement.borrowed,
                j.spec.budget.cpu,
                j.spec.budget.ram,
            ]
            .map(|v| v.map(num));
            let share = json!({"limit":limit,"borrowed":borrowed,"cpu":cpu,"ram":ram});
            select(&mut point, &share, "limit borrowed cpu ram");
            sample(db, "samples", job, now, point)?;
        }
        // A cleanup receipt can arrive after a terminal job leaves the working set.
        if let Some(receipts) = raw["cleaned"].as_object() {
            for (idx, (job, ms)) in receipts.iter().enumerate().take(256) {
                let found = lookup(db, "jobs", job)?;
                let ended = found.as_ref().is_some_and(|j| truth(&j["ended"]));
                let same_dev = found.as_ref().is_some_and(|j| j["device"] == id);
                let already_set = found
                    .as_ref()
                    .is_some_and(|j| !j["telemetry"]["cleanupMs"].is_null());
                if !scheduler::persistence::admit_cleanup_receipt(
                    scheduler::persistence::CleanupReceiptInput {
                        idx: idx as u32,
                        ms_valid: valid(ms),
                        found: found.is_some(),
                        ended,
                        same_dev,
                        already_set,
                    },
                ) {
                    continue;
                }
                let mut j = found.unwrap();
                j["telemetry"]["cleanupMs"] = ms.clone();
                save(db, "jobs", &j)?;
                cleaned.insert(job.clone(), ms.clone());
            }
        }
    }
    Ok((next, cleaned))
}

pub(super) fn series(db: &Connection, kind: &str, id: &str, before: i64) -> Result<Value> {
    let mut stmt=db.prepare_cached("SELECT seq,body FROM measurements WHERE kind=? AND id=? AND seq<? ORDER BY seq DESC LIMIT 3")?;
    let mut rows = stmt.query(params![kind, id, before])?;
    let mut points = Vec::new();
    let mut next = None;
    let mut cursor = 0;
    while let Some(row) = rows.next()? {
        if points.len() >= 120 {
            next = Some(cursor);
            break;
        }
        cursor = row.get::<_, i64>(0)?;
        let block = unpack(row.get_ref(1)?.as_blob()?)?;
        points.extend(items(&block).iter().rev().cloned());
    }
    Ok(json!({"items":points,"next":next}))
}

pub(super) fn detail(db: &Connection, kind: &str, id: &str, current: &Value) -> Result<Value> {
    let get = |kind: &str, key: &str| match by_id(current, kind, key)
        .filter(|v| !truth(&v["archived"]))
    {
        Some(live) => Ok(Some(live.clone())),
        None => lookup(db, kind, key),
    };
    let mut item = get(kind, id)?.context("History record not found")?;
    if kind == "workflows" {
        let mut jobs = Vec::new();
        for key in items(&item["jobs"]).iter().filter_map(Value::as_str) {
            if let Some(j) = get("jobs", key)? {
                jobs.push(j)
            }
        }
        return Ok(json!({"item":item,"jobs":jobs}));
    }
    let mut stmt = db.prepare_cached("SELECT at,body FROM transitions WHERE job=? ORDER BY seq")?;
    let mut rows = stmt.query([id])?;
    let mut events = Vec::new();
    while let Some(row) = rows.next()? {
        let mut event = unpack(row.get_ref(1)?.as_blob()?)?;
        event["at"] = row.get::<_, i64>(0)?.into();
        events.push(event)
    }
    item["events"] = Value::Array(events);
    item["samples"] = series(db, "samples", id, MAX_SAFE)?["items"].take();
    Ok(json!({"item":item}))
}

pub(super) fn list(db: &Connection, kind: &str, before: i64, q: &str) -> Result<Value> {
    let mut stmt=db.prepare_cached("SELECT seq,id,name,status,device,key,repo,workflow,created,started,ended,executionArch FROM history WHERE kind=? AND seq<?
      AND (?='' OR instr(lower(id||' '||coalesce(name,'')||' '||coalesce(key,'')||' '||
      coalesce(repo,'')||' '||coalesce(device,'')||' '||coalesce(status,'')||' '||coalesce(workflow,'')),?)>0)
      ORDER BY seq DESC LIMIT 41")?;
    let mut rows = stmt.query(params![kind, before, q, q])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        let mut summary = json!({});
        for k in [
            "id",
            "name",
            "status",
            "device",
            "key",
            "repo",
            "workflow",
            "executionArch",
        ] {
            summary[k] = row.get::<_, Option<String>>(k)?.into();
        }
        for k in ["seq", "created", "started", "ended"] {
            summary[k] = row.get::<_, Option<i64>>(k)?.into()
        }
        out.push(summary)
    }
    let (keep, has_more) = scheduler::persistence::list_page_has_more(out.len() as u32);
    out.truncate(keep as usize);
    let next = if has_more {
        out.last()
            .map(|r: &Value| r["seq"].clone())
            .unwrap_or_default()
    } else {
        Value::Null
    };
    Ok(json!({"items":out,"next":next}))
}
