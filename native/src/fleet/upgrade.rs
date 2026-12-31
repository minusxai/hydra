// One-way import of checkpoints written before storage and compute split.
// No old fields enter the active model or the next checkpoint.
use super::persistent::Request;
use super::*;

pub(crate) fn job(row: &mut Value) {
    if let Some(id) = row
        .as_object_mut()
        .and_then(|o| o.shift_remove("workspace"))
    {
        if !s(&id).is_empty() && row.get("volume").is_none_or(Value::is_null) {
            row["volume"] = id;
        }
    }
}

fn positive_u32(v: &Value) -> Result<u32> {
    let value = match v {
        Value::Number(n) if n.is_u64() => u32::try_from(n.as_u64().unwrap()).ok(),
        Value::Number(n) => n
            .as_f64()
            .filter(|x| x.is_finite() && x.fract() == 0.0 && *x >= 1.0 && *x <= u32::MAX as f64)
            .map(|x| x as u32),
        _ => None,
    };
    value
        .filter(|&n| n > 0)
        .context("Invalid persistent service reservations")
}

pub(super) fn checkpoint(data: &mut Value) -> Result<()> {
    if let Some(rows) = data["jobs"].as_array_mut() {
        rows.iter_mut().for_each(job);
    }
    if let Some(devices) = data.get_mut("pendingStops").and_then(Value::as_object_mut) {
        for stops in devices.values_mut().filter_map(Value::as_object_mut) {
            stops.values_mut().for_each(job);
        }
    }
    let Some(obj) = data.as_object_mut() else {
        return Ok(());
    };
    let Some(old) = obj.shift_remove("workspaces") else {
        return Ok(());
    };
    ensure!(
        data.get("volumes").is_none() && data.get("persistent").is_none(),
        "Mixed storage checkpoint formats"
    );
    // The workspace-era hub wrote null when no workflow had leased a
    // service. Only that format permits null in place of a lease list.
    if data["serviceLeases"].is_null() {
        remove(data, "serviceLeases");
    }
    let volumes = old.as_array().context("Invalid volume reservations")?;
    let mut migrated = Vec::with_capacity(volumes.len());
    let mut held = Vec::new();
    for v in volumes {
        let volume: Volume =
            serde_json::from_value(v.clone()).context("Invalid volume reservations")?;
        let service = &v["service"];
        if !service.is_null() && *service != Value::Bool(false) {
            ensure!(
                service.is_object(),
                "Invalid persistent service reservations"
            );
            let name = service["name"]
                .as_str()
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .unwrap_or(&volume.name)
                .to_owned();
            let request = Request {
                // This placeholder can never authorize a Docker start. The
                // first complete scan replaces it with the real container ID.
                id: volume.id.as_str().to_owned(),
                volume: volume.id.clone(),
                name,
                cpu: positive_u32(&service["cpu"])?,
                ram: positive_u32(&service["ram"])?,
            };
            held.push(Reservation::restored(volume.device.clone(), request));
        }
        migrated.push(volume);
    }
    data["volumes"] = json!(migrated);
    if !held.is_empty() {
        data["persistent"] = json!(held);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrates_legacy_workspaces_strips_old_fields_and_handles_missing_service_name() -> Result<()>
    {
        let vol_a = "99b37dfc-59d2-4a1b-84a2-460cf2821862";
        let vol_b = "11b37dfc-59d2-4a1b-84a2-460cf2821862";
        let mut data = json!({
            "workspaces": [
                {
                    "id": vol_a, "name": "dev", "device": "pc", "status": "ready",
                    "cpu": 4, "ram": 8, "disk": 12, "used": 0.5, "commandUse": 0,
                    "service": {"cpu": 2.0, "ram": 4, "online": true, "usage": 0.5}
                },
                {
                    "id": vol_b, "name": "scratch", "device": "pc", "status": "error",
                    "disk": 5, "error": "disk full", "cpu": 1, "ram": 2, "service": false
                }
            ],
            "jobs": [
                {"id": "j1", "workspace": vol_a, "volume": null},
                {"id": "j2", "workspace": vol_b, "volume": vol_a},
                {"id": "j3", "workspace": ""}
            ],
            "pendingStops": {
                "pc": {
                    "j4": {"id": "j4", "workspace": vol_a}
                }
            }
        });
        checkpoint(&mut data)?;
        assert!(data.get("workspaces").is_none());
        assert_eq!(
            data["volumes"],
            json!([
                {"id": vol_a, "device": "pc", "name": "dev", "status": "ready", "disk": 12},
                {"id": vol_b, "device": "pc", "name": "scratch", "status": "error", "disk": 5, "error": "disk full"}
            ])
        );
        assert_eq!(data["persistent"].as_array().unwrap().len(), 1);
        assert_eq!(data["persistent"][0]["id"], vol_a);
        assert_eq!(data["persistent"][0]["volume"], vol_a);
        assert_eq!(data["persistent"][0]["name"], "dev");
        assert_eq!(data["persistent"][0]["cpu"], 2);
        assert_eq!(data["persistent"][0]["ram"], 4);
        assert_eq!(data["persistent"][0]["granted"], true);
        assert_eq!(data["jobs"][0], json!({"id": "j1", "volume": vol_a}));
        assert_eq!(data["jobs"][1], json!({"id": "j2", "volume": vol_a}));
        assert_eq!(data["jobs"][2], json!({"id": "j3"}));
        assert_eq!(
            data["pendingStops"]["pc"]["j4"],
            json!({"id": "j4", "volume": vol_a})
        );
        let once = data.clone();
        checkpoint(&mut data)?;
        assert_eq!(data, once);
        Ok(())
    }

    #[test]
    fn null_lease_list_requires_a_workspace_checkpoint() {
        assert!(Fleet::new(json!({}), json!({"volumes":[],"serviceLeases":null})).is_err());
        assert!(Fleet::new(json!({}), json!({"workspaces":[],"serviceLeases":{}})).is_err());
    }

    #[test]
    fn rejects_mixed_formats_and_malformed_legacy_service_budgets() {
        let base = json!({
            "id": "99b37dfc-59d2-4a1b-84a2-460cf2821862",
            "name": "dev", "device": "pc", "status": "ready", "disk": 5
        });
        for mixed in [
            json!({"workspaces": [], "volumes": []}),
            json!({"workspaces": [], "persistent": []}),
        ] {
            let mut data = mixed;
            assert!(checkpoint(&mut data).is_err());
        }
        for bad_service in [
            json!(true),
            json!("app"),
            json!({"cpu": 0, "ram": 1}),
            json!({"cpu": 1, "ram": 0}),
            json!({"cpu": 1.5, "ram": 1}),
            json!({"cpu": -1, "ram": 1}),
            json!({"cpu": 1}),
        ] {
            let mut row = base.clone();
            row["service"] = bad_service;
            let mut data = json!({"workspaces": [row]});
            assert!(checkpoint(&mut data).is_err(), "{data}");
        }
        let mut empty = json!({"workspaces": [base]});
        checkpoint(&mut empty).unwrap();
        assert!(empty.get("persistent").is_none());
    }
}
