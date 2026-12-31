// Production hub and worker share one decision kernel. Host adapters handle IO.
use anyhow::{ensure, Result};
use serde_json::{json, Value};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

pub mod accelerator;
pub mod application;
pub(crate) mod cache_scope;
pub mod client;
pub mod evaluate;
mod execution;
pub mod fleet;
pub mod github;
pub mod history;
pub mod integrations;
pub(crate) mod job;
pub mod network;
pub(crate) mod proc;
pub mod services;
pub mod setup;
pub mod tart_setup;
#[cfg(all(test, unix))]
#[path = "../tests/common/script.rs"]
pub(crate) mod test_script;
pub(crate) mod util;
pub mod worker;
pub mod workflow;

pub struct Hub {
    pub config: Value,
    pub store: history::Store,
    pub fleet: fleet::Fleet,
}
pub type Shared = Arc<Mutex<Hub>>;
impl Hub {
    pub fn open(config: Value) -> Result<Self> {
        let mut store = history::Store::open(
            config["db"]
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("Missing database path"))?,
        )?;
        let mut fleet = fleet::Fleet::new(config["devices"].clone(), store.restore()?)?;
        integrations::restore_providers(&mut fleet);
        fleet.overflow = github::capacity(&config["hosted"]);
        store.persist(&mut fleet, None)?;
        Ok(Self {
            config,
            store,
            fleet,
        })
    }
    pub fn persist(&mut self) -> Result<()> {
        self.store.persist(&mut self.fleet, None)
    }
    // A provider must checkpoint its dispatch intent before doing external IO.
    pub(crate) fn edit_fleet<T>(
        &mut self,
        change: impl FnOnce(&mut fleet::Fleet) -> Result<T>,
    ) -> Result<T> {
        self.edit_fleet_with(change, |_| Ok(()))
    }

    // Commit a provider's receipt and the corresponding reservations together.
    // Failed writes must leave neither visible to the next worker heartbeat.
    pub(crate) fn edit_fleet_with<T>(
        &mut self,
        change: impl FnOnce(&mut fleet::Fleet) -> Result<T>,
        record: impl FnOnce(&rusqlite::Connection) -> Result<()>,
    ) -> Result<T> {
        let snapshot = self.fleet.rollback_snapshot();
        let result = change(&mut self.fleet).and_then(|value| {
            self.store.persist_with(&mut self.fleet, None, record)?;
            Ok(value)
        });
        if result.is_err() {
            self.fleet.restore_rollback(snapshot);
        }
        result
    }

    // One mutex spans placement and checkpoint. A rejected request must not
    // leave a reservation behind, including endpoint credentials held in RAM.
    pub fn apply(&mut self, action: &str, mut input: Value) -> Result<Value> {
        let snapshot = self.fleet.rollback_snapshot();
        let result = (|| {
            let result = if action == "report" {
                let mut body = input["body"].take();
                let id = input["id"]
                    .as_str()
                    .ok_or_else(|| anyhow::anyhow!("Missing device"))?;
                let reply =
                    self.fleet
                        .ingest_report(id, &mut body, util::as_str(&input["address"]))?;
                self.store.persist(&mut self.fleet, Some((id, &body)))?;
                reply
            } else {
                let result = self.fleet.call(action, input)?;
                if action != "expire" || result != false {
                    self.persist()?;
                }
                result
            };
            Ok(if result.is_null() {
                json!({"ok":true})
            } else {
                result
            })
        })();
        if result.is_err() {
            self.fleet.restore_rollback(snapshot);
        }
        result
    }
}
pub fn post(url: &str, body: &Value) -> Result<Value> {
    use reqwest::{blocking::Client, redirect::Policy};
    static CLIENT: std::sync::OnceLock<Client> = std::sync::OnceLock::new();
    let client = CLIENT.get_or_init(|| {
        Client::builder()
            .no_proxy()
            .redirect(Policy::none())
            .timeout(Duration::from_secs(10))
            .build()
            .expect("HTTP transport")
    });
    let response = client.post(url).header("X-Hydra", "1").json(body).send()?;
    ensure!(
        response.status().is_success(),
        "Hub rejected worker {}",
        response.status()
    );
    Ok(response.json()?)
}
