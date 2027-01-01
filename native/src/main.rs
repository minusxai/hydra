// Use the same executable for services. Credentials stay in local files.
use anyhow::{bail, Context, Result};
use hydra::{accelerator, network, worker};
use std::{env, fs};

fn main() -> Result<()> {
    let mut args = env::args().skip(1);
    let command = args.next().unwrap_or_default();
    match command.as_str() {
        "" | "--help" | "-h" => {
            println!(
                "hydra {} — run work across trusted machines\n\n{HELP}",
                env!("CARGO_PKG_VERSION")
            );
            return Ok(());
        }
        "--version" => {
            println!("hydra {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        "integrate" => return hydra::integrations::run(&args.collect::<Vec<_>>()),
        "service" => return hydra::application::run(&args.collect::<Vec<_>>()),
        "client" => return hydra::client::run(&args.collect::<Vec<_>>()),
        "setup" => return hydra::setup::run(&args.collect::<Vec<_>>()),
        "tart-setup" => return hydra::tart_setup::run(&args.collect::<Vec<_>>()),
        "evaluate" => return hydra::evaluate::run(&args.collect::<Vec<_>>()),
        _ => {}
    }
    if command == "__service_relay" {
        return accelerator::sidecar();
    }
    #[cfg(windows)]
    if command == "__profile_monitor" {
        let marker = args.next().context("Missing profile marker")?;
        return worker::profile_monitor(std::path::Path::new(&marker));
    }
    if command == "__llama_monitor" {
        return accelerator::llama_monitor();
    }
    let mut config = || -> Result<serde_json::Value> {
        let path = args
            .next()
            .unwrap_or_else(|| format!("config-{command}.json"));
        let data = fs::read(&path).with_context(|| format!("Read {path}"))?;
        Ok(serde_json::from_slice(&data)?)
    };
    match command.as_str() {
        "worker" => worker::run(config()?),
        "hub" => network::hub(config()?),
        "alias" => network::alias(config()?),
        "relay" => network::relay(
            config()?,
            &fs::read_to_string(args.next().context("Expected relay route file")?)?,
        ),
        _ => bail!("Unknown command. Run hydra --help for available commands."),
    }
}

const HELP: &str = "Start in a private directory. Use a signed-in VPN and a Linux Docker engine.

  hydra setup hub              Create a hub configuration
  hydra hub                    Start the hub and dashboard
  hydra setup join HUB_IP      Configure a worker in another terminal
  hydra worker                 Offer capacity to the hub

Use hydra setup --help for NetBird, WireGuard, device approval and GitHub options.

  hydra client install HUB_IP | status | uninstall
  hydra service start|inspect|stop MANIFEST VOLUME_UUID
  hydra integrate github|gitlab PROJECT NUMBER [--run WORKFLOW]
  hydra tart-setup             Prepare a macOS guest on Apple Silicon
  hydra evaluate [CONFIG]      Summarize completed jobs
  hydra alias [CONFIG]         Start the private dashboard proxy
  hydra relay CONFIG ROUTE     Start the signed webhook relay";
