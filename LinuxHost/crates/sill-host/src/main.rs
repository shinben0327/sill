//! `sill-linux`: serves the Sill iPhone and iPad app from a GNOME desktop.
//!
//! ```text
//! sill-linux [run] [--pair]     run the host (the default)
//! sill-linux pair               open a pairing window on the running host
//! sill-linux cancel             close it
//! sill-linux devices            list paired devices
//! sill-linux remove <name|key>  unpair a device
//! sill-linux info               this host's name, Mac ID, key and files
//! ```

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result};
use clap::{Parser, Subcommand};
use sill_host::coordinator::{Coordinator, NoDesktop};
use sill_host::discovery::{self, Advertisement};
use sill_host::host::{Door, Host};
use sill_host::store::Store;
use sill_host::{control, door, ui};
use sill_protocol::identity::base64url;
use tokio::net::TcpListener;
use tokio::sync::mpsc;

#[derive(Parser)]
#[command(
    name = "sill-linux",
    version,
    about = "Serves the Sill iPhone and iPad app from this GNOME desktop"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
    /// The state directory (default: $XDG_CONFIG_HOME/sill-linux).
    #[arg(long, global = true, value_name = "DIR")]
    state: Option<std::path::PathBuf>,
}

#[derive(Subcommand)]
enum Command {
    /// Run the host.
    Run(RunArgs),
    /// Open a pairing window on the running host.
    Pair,
    /// Close the running host's pairing window.
    Cancel,
    /// List paired devices.
    Devices,
    /// Unpair a device, by name or key.
    Remove {
        /// The device's name or key (as `devices` lists it).
        device: String,
    },
    /// Show this host's name, Mac ID, key and files.
    Info,
}

#[derive(clap::Args, Default)]
struct RunArgs {
    /// Open a pairing window at start.
    #[arg(long)]
    pair: bool,
    /// The home door's port (default: any free one, found through Bonjour).
    #[arg(long, default_value_t = 0)]
    port: u16,
    /// Do not advertise on Bonjour.
    #[arg(long)]
    no_advertise: bool,
    /// Do not show desktop notifications.
    #[arg(long)]
    no_notify: bool,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .with_target(false)
        .init();
    let store = Store::open(match cli.state {
        Some(dir) => dir,
        None => Store::default_dir()?,
    })?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async move {
        match cli.command.unwrap_or(Command::Run(RunArgs::default())) {
            Command::Run(args) => run(store, args).await,
            Command::Pair => {
                let code = control::ask_open_pairing().await?;
                if code.is_empty() {
                    println!("A pairing window is already open; the host shows its code again.");
                } else {
                    println!("Pairing window open; the host shows the code and QR code ({code}).");
                }
                Ok(())
            }
            Command::Cancel => control::ask_cancel_pairing().await,
            Command::Devices => {
                let host = Host::load(store)?;
                let devices = host.devices();
                if devices.is_empty() {
                    println!("No paired devices.");
                }
                for d in devices {
                    let model = d.model.as_deref().map(|m| format!(" ({m})")).unwrap_or_default();
                    println!("{}{model}  key {}  paired with {}", d.display_name(), d.fingerprint, d.method);
                }
                Ok(())
            }
            Command::Remove { device } => {
                let host = Host::load(store)?;
                let gone = host.remove_devices(&device)?;
                if gone.is_empty() {
                    anyhow::bail!("no paired device is named or keyed \"{device}\"");
                }
                for d in gone {
                    println!("Removed {}. (A running host serves it until its session ends; restart it to cut it off now.)", d.display_name());
                }
                Ok(())
            }
            Command::Info => {
                let host = Host::load(store.clone())?;
                println!("Name     {}", host.name());
                println!("Mac ID   {}", host.identity().mac_id());
                println!("Key      {}", base64url::encode(host.identity().fingerprint()));
                println!("Files    {}", store.dir().display());
                Ok(())
            }
        }
    })
}

async fn run(store: Store, args: RunArgs) -> Result<()> {
    let ask_as_device = std::env::var_os("SILL_TEST_ASK_AS_DEVICE").is_some();
    let host = Host::load_with(store, ask_as_device)?;
    let config = host.config();
    tracing::info!(
        "sill-linux {} as \"{}\", Mac ID {}",
        env!("CARGO_PKG_VERSION"),
        host.name(),
        host.identity().mac_id()
    );

    let (events_tx, events_rx) = mpsc::channel(1024);
    tokio::spawn(Coordinator::new(Arc::clone(&host), Box::new(NoDesktop)).run(events_rx));
    tokio::spawn(ui::run(Arc::clone(&host), !args.no_notify));

    let home = TcpListener::bind(("::", args.port))
        .await
        .context("binding the home door")?;
    let home_port = home.local_addr()?.port();
    tracing::info!(
        "home door on port {home_port}{}",
        if config.require_pairing {
            ", paired devices only"
        } else {
            ", open to any device"
        }
    );
    tokio::spawn(door::serve(
        Arc::clone(&host),
        home,
        Door::Home,
        events_tx.clone(),
    ));

    if config.remote_access {
        match TcpListener::bind(("::", config.remote_port)).await {
            Ok(remote) => {
                host.set_remote_port_listening(Some(config.remote_port));
                tracing::info!("remote door on port {}", config.remote_port);
                tokio::spawn(door::serve(
                    Arc::clone(&host),
                    remote,
                    Door::Remote,
                    events_tx.clone(),
                ));
            }
            Err(e) => tracing::warn!("remote door: port {} is not free: {e}", config.remote_port),
        }
    }

    let advertisement = if args.no_advertise {
        None
    } else {
        let txt = discovery::txt_record(host.recognition_key(), config.require_pairing);
        match Advertisement::register(&host.name(), home_port, txt).await {
            Ok(a) => Some(a),
            Err(e) => {
                tracing::warn!("not advertised on Bonjour: {e:#}");
                None
            }
        }
    };

    let _control = match control::serve(Arc::clone(&host)).await {
        Ok(c) => Some(c),
        Err(e) => {
            tracing::warn!("control interface: {e:#}");
            None
        }
    };

    let expiry_host = Arc::clone(&host);
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        loop {
            tick.tick().await;
            expiry_host.expire_pairing();
        }
    });

    if args.pair {
        host.open_pairing(None);
    } else if host.devices().is_empty() {
        println!("No device is paired yet. In Sill on the iPhone or iPad, pick \"{}\", or run `sill-linux pair`.", host.name());
    }

    shutdown_signal().await;
    tracing::info!("stopping");
    if let Some(a) = advertisement {
        a.withdraw().await;
    }
    Ok(())
}

async fn shutdown_signal() {
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        () = async { match term.as_mut() { Some(t) => { t.recv().await; } None => std::future::pending().await } } => {}
    }
}
