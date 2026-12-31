// Use the real SQLite archive and scheduler ledger, including their compression and filtering.
use super::*;
use crate::{
    fleet::Fleet,
    history::Store,
    job::{Job, Status},
    util::as_str as s,
};

fn fixture(jobs: Vec<Value>) -> Result<Connection> {
    let mut store = Store::open(":memory:")?;
    let mut fleet = Fleet::new(json!({}), json!({})).unwrap();
    store.persist(&mut fleet, None)?;
    for (i, fields) in jobs.into_iter().enumerate() {
        let mut job = json!({"id":i.to_string(),"device":"a","sourceId":7,"created":1,
            "started":10,"ended":110,"status":"succeeded","log":"private"});
        job.as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        fleet.jobs_mut().push(Job::from_json(&job)?);
    }
    store.persist(&mut fleet, None)?;
    store.db.execute_batch("PRAGMA query_only=ON")?;
    Ok(store.db)
}

fn allocation(mode: &str, costs: &[i64]) -> Value {
    let options: Vec<_> = costs
        .iter()
        .zip(["a", "b"])
        .map(|(cost, device)| json!({"device":device,"samples":1,"cost":cost}))
        .collect();
    json!({"mode":mode,"profile":"p","options":options})
}

#[test]
fn separates_choices_from_forced_assignments_and_probes() -> Result<()> {
    let db = fixture(vec![
        json!({}),
        json!({"allocation":allocation("only",&[130])}),
        json!({"allocation":allocation("policy",&[0,1])}),
        json!({"device":"b","allocation":allocation("estimate",&[140,90])}),
        json!({"device":"b","allocation":allocation("explore",&[100,105]),"status":"interrupted"}),
        json!({"sourceId":null,"allocation":allocation("estimate",&[91,130])}),
        json!({"runner":"other","allocation":allocation("estimate",&[92,101])}),
        json!({"status":"running","ended":null}),
    ])?;
    let report = evaluate(&db)?;
    assert_eq!(report, evaluate(&db)?);
    assert_eq!(
        report["localCI"],
        json!({
            "completed":5,"recorded":4,"oneEligible":1,"choices":3,"adaptiveChoices":2,"explorations":1,
            "changedFromFirst":2,"interruptionsOnChoices":1,"successfulChoices":2,
            "allForecasts":{"count":2,"meanAbsoluteErrorMs":20,"meanForecastMinusActualMs":10,"weightedAbsoluteErrorPct":20},
            "choiceForecasts":{"count":1,"meanAbsoluteErrorMs":10,"meanForecastMinusActualMs":-10,"weightedAbsoluteErrorPct":10},
            "meanPredictedDeltaVsFirstMs":-22.5
        })
    );
    assert_eq!(report["otherLocal"]["completed"], 1);
    assert_eq!(
        report["otherLocal"]["choiceForecasts"]["meanAbsoluteErrorMs"],
        9
    );
    assert!(!report.to_string().contains("private"));
    Ok(())
}

#[test]
fn backtest_excludes_future_overlapping_and_failed_results() -> Result<()> {
    let job = |started: i64, ended: i64, profile: &str, status: &str| {
        json!({
            "started":started,"ended":ended,"status":status,"allocation":{"profile":profile}
        })
    };
    let db = fixture(vec![
        job(1, 101, "p", "succeeded"),
        job(2, 302, "p", "succeeded"),
        job(102, 202, "p", "succeeded"),
        job(202, 220, "other", "succeeded"),
        job(301, 305, "p", "interrupted"),
        job(310, 510, "p", "succeeded"),
    ])?;
    let result = &evaluate(&db)?["sameProfileBacktest"];
    assert_eq!(result["smoothedDuration"]["count"], 2);
    assert_eq!(result["smoothedDuration"]["meanAbsoluteErrorMs"], 25);
    assert_eq!(result["previousDuration"]["meanAbsoluteErrorMs"], 50);
    Ok(())
}

#[test]
fn missing_forecasts_and_cold_starts_stay_unknown() -> Result<()> {
    let db = fixture(vec![
        json!({"allocation":{"mode":"only","profile":"p","options":[{"device":"a","samples":0,"cost":0}]}}),
        json!({"allocation":{"mode":"estimate","profile":"q","options":[{"device":"a"},{"device":"a"}]}}),
    ])?;
    let report = evaluate(&db)?;
    assert_eq!(report["localCI"]["recorded"], 1);
    assert!(report["localCI"]["allForecasts"]["meanAbsoluteErrorMs"].is_null());
    assert!(report["localCI"]["meanPredictedDeltaVsFirstMs"].is_null());
    assert!(
        report["sameProfileBacktest"]["previousDuration"]["weightedAbsoluteErrorPct"].is_null()
    );
    Ok(())
}

// Here both potential outcomes are known, so elapsed time can be compared directly.
fn trial(a: i64, b: i64) -> Result<i64> {
    let mut store = Store::open(":memory:")?;
    let mut fleet = Fleet::new(
        json!({
            "a":{"cpu":4,"ram":4,"disk":4},"b":{"cpu":4,"ram":4,"disk":4}
        }),
        json!({}),
    )
    .unwrap();
    store.persist(&mut fleet, None)?;
    let job = Job {
        spec: crate::job::JobSpec {
            budget: crate::job::Budget {
                cpu: Some(1.),
                ram: Some(1.),
                ..Default::default()
            },
            ..Default::default()
        },
        ..Job::new()
    };
    let mut total = 0;
    for i in 0..200 {
        let seen = crate::util::now_ms();
        fleet.set_seen("a", seen);
        fleet.set_seen("b", seen);
        let (device, allocation) = fleet.decide(&job, &json!(i)).unwrap();
        let started = total + 1;
        total += if device == "a" { a } else { b };
        *fleet.jobs_mut() = vec![Job {
            placement: crate::job::Placement {
                device: s(&device).into(),
                allocation: Some(allocation),
                ..Default::default()
            },
            state: crate::job::Lifecycle {
                placed_at: Some(started),
                ended: Some(total + 1),
                status: Status::Succeeded,
                ..Default::default()
            },
            ..Job::new()
        }];
        store.persist(&mut fleet, None)?;
    }
    Ok(total)
}

#[test]
fn controlled_devices_show_both_benefit_and_exploration_cost() -> Result<()> {
    assert!(trial(1400, 1000)? < 200 * 1400);
    assert!(trial(1000, 1200)? > 200 * 1000);
    Ok(())
}

#[test]
fn same_tick_finish_is_not_known_at_start_and_signed_ties_round_up() -> Result<()> {
    let db = fixture(vec![
        json!({"started":10,"ended":110,"allocation":allocation("only",&[99])}),
        json!({"started":110,"ended":210,"allocation":allocation("only",&[98])}),
    ])?;
    let result = evaluate(&db)?;
    assert_eq!(
        result["sameProfileBacktest"]["smoothedDuration"]["count"],
        0
    );
    assert_eq!(
        result["localCI"]["allForecasts"]["meanForecastMinusActualMs"],
        -1
    );
    assert_eq!(
        result["localCI"]["allForecasts"]["weightedAbsoluteErrorPct"],
        1.5
    );
    Ok(())
}
