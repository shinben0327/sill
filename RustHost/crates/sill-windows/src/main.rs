//! `sill-windows`: serves the Sill iPhone and iPad app from a Windows PC.
//!
//! ```text
//! sill-windows [run] [--pair]     run the host (the default)
//! sill-windows devices            list paired devices
//! sill-windows remove <name|key>  unpair a device
//! sill-windows info               this host's name, Mac ID, key and files
//! sill-windows login on|off       start the host when you log in, or not
//! ```

#[cfg(not(windows))]
fn main() {
    eprintln!("sill-windows runs on Windows; on Linux, run sill-linux.");
    std::process::exit(1);
}

#[cfg(windows)]
fn main() -> anyhow::Result<()> {
    windows_main::main()
}

#[cfg(windows)]
mod windows_main {
    use std::sync::Arc;
    use std::time::Duration;

    use anyhow::{Context as _, Result};
    use clap::{Parser, Subcommand};
    use sill_core::coordinator::Coordinator;
    use sill_core::host::{Door, Host};
    use sill_core::screen::NoScreen;
    use sill_core::store::Store;
    use sill_core::{advertise, door};
    use sill_protocol::identity::base64url;
    use sill_windows::clipboard::WindowsBoard;
    use sill_windows::desktop::WindowsDesktop;
    use sill_windows::discovery::Advertisement;
    use tokio::net::TcpListener;
    use tokio::sync::mpsc;

    #[derive(Parser)]
    #[command(name = "sill-windows", version, about = "Serves the Sill iPhone and iPad app from this Windows PC")]
    struct Cli {
        #[command(subcommand)]
        command: Option<Command>,
        /// The state directory (default: %APPDATA%\Sill).
        #[arg(long, global = true, value_name = "DIR")]
        state: Option<std::path::PathBuf>,
    }

    #[derive(Subcommand)]
    enum Command {
        /// Run the host (the default).
        Run(RunArgs),
        /// List paired devices.
        Devices,
        /// Unpair a device by its name or key.
        Remove {
            /// The device's name or key.
            which: String,
        },
        /// This host's name, Mac ID, key and files.
        Info,
        /// Start the host when you log in, or not.
        Login {
            /// on or off.
            #[arg(value_parser = ["on", "off"])]
            switch: String,
        },
    }

    #[derive(clap::Args, Default)]
    struct RunArgs {
        /// Open a pairing window at start.
        #[arg(long)]
        pair: bool,
        /// The home door's port (0: any free port).
        #[arg(long, default_value_t = 0)]
        port: u16,
        /// Do not advertise on Bonjour.
        #[arg(long)]
        no_advertise: bool,
        /// No icon in the notification area (the terminal alone).
        #[arg(long)]
        no_tray: bool,
    }

    pub fn main() -> Result<()> {
        sill_windows::desktop::be_dpi_aware();
        let cli = Cli::parse();
        tracing_subscriber::fmt()
            .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
            .with_target(false)
            .init();
        let dir = match cli.state {
            Some(dir) => dir,
            None => sill_windows::default_dir()?,
        };
        let store = Store::open(dir)?.with_sealer(Arc::new(sill_windows::dpapi::Dpapi));
        let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
        runtime.block_on(async move {
            match cli.command.unwrap_or(Command::Run(RunArgs::default())) {
                Command::Run(args) => run(store, args).await,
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
                Command::Remove { which } => {
                    let host = Host::load(store)?;
                    let gone = host.remove_devices(&which)?;
                    if gone.is_empty() {
                        anyhow::bail!("no paired device is named or keyed \"{which}\"");
                    }
                    for d in gone {
                        println!("Unpaired {}.", d.display_name());
                    }
                    Ok(())
                }
                Command::Info => {
                    let host = Host::load(store.clone())?;
                    println!("Name:    {}", host.name());
                    println!("Mac ID:  {}", host.identity().mac_id());
                    println!("Key:     {}", base64url::encode(host.identity().fingerprint()));
                    println!("Files:   {}", store.dir().display());
                    println!("Login:   {}", if sill_windows::autostart::enabled() { "starts at login" } else { "off" });
                    Ok(())
                }
                Command::Login { switch } => {
                    sill_windows::autostart::set_enabled(switch == "on")?;
                    println!("{}", if switch == "on" { "Starts at login." } else { "No longer starts at login." });
                    Ok(())
                }
            }
        })
    }

    /// The screen: Direct3D 11 capture through GStreamer, or none (a build without `capture`, or
    /// GStreamer without an encoder), when the host still lists windows and pairs.
    fn screen() -> Arc<dyn sill_core::screen::Screen> {
        #[cfg(feature = "capture")]
        match sill_windows::screen::WindowsScreen::new() {
            Ok(screen) => return Arc::new(screen),
            Err(e) => tracing::warn!("no picture: {e:#}"),
        }
        #[cfg(not(feature = "capture"))]
        tracing::warn!("no picture: this build has no capture (built without the `capture` feature)");
        Arc::new(NoScreen)
    }

    async fn run(store: Store, args: RunArgs) -> Result<()> {
        let host = Host::load(store)?;
        let config = host.config();
        tracing::info!(
            "sill-windows {} as \"{}\", Mac ID {}",
            env!("CARGO_PKG_VERSION"),
            host.name(),
            host.identity().mac_id()
        );

        let (events_tx, events_rx) = mpsc::channel(1024);
        tokio::spawn(sill_windows::lock::run(Arc::clone(&host), events_tx.clone()));
        let coordinator = Coordinator::new(Arc::clone(&host), Arc::new(WindowsDesktop::new()), screen())
            .with_clipboard(Arc::new(WindowsBoard));
        #[cfg(feature = "sound")]
        let coordinator = coordinator.with_sound(Arc::new(sill_media::sound::GstSound {
            source: sill_media::sound::AudioSource::WindowsLoopback,
        }));
        let coordinator = tokio::spawn(coordinator.run(events_rx));
        let tray = if args.no_tray {
            None
        } else {
            match sill_windows::tray::Tray::start(Arc::clone(&host), events_tx.clone()).await {
                Ok(tray) => Some(tray),
                Err(e) => {
                    tracing::warn!("no icon in the notification area: {e:#}");
                    None
                }
            }
        };
        let printer = Arc::clone(&host);
        tokio::spawn(async move {
            let mut events = printer.subscribe();
            while let Ok(event) = events.recv().await {
                if let Some(said) = sill_core::ui::announce(&event) {
                    println!("{}", said.text);
                }
            }
        });

        let home = TcpListener::bind(("::", args.port)).await.context("binding the home door")?;
        let home_port = home.local_addr()?.port();
        tracing::info!(
            "home door on port {home_port}{}",
            if config.require_pairing { ", paired devices only" } else { ", open to any device" }
        );
        tokio::spawn(door::serve(Arc::clone(&host), home, Door::Home, events_tx.clone()));
        tokio::spawn(sill_core::remote::run(Arc::clone(&host), events_tx.clone(), sill_core::remote::Bind::default()));

        let advertisement = if args.no_advertise {
            None
        } else {
            let txt = advertise::txt_record(host.recognition_key(), config.require_pairing);
            match Advertisement::register(&host.name(), home_port, txt).await {
                Ok(a) => Some(a),
                Err(e) => {
                    tracing::warn!("not advertised on Bonjour: {e:#}");
                    None
                }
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
            println!(
                "No device is paired yet. In Sill on the iPhone or iPad, pick \"{}\", or run `sill-windows run --pair`.",
                host.name()
            );
        }

        tokio::select! {
            r = tokio::signal::ctrl_c() => r?,
            () = host.quit_requested() => {}
        }
        tracing::info!("stopping");
        if events_tx.send(sill_core::session::Event::Shutdown).await.is_ok() {
            let _ = tokio::time::timeout(Duration::from_secs(5), coordinator).await;
        }
        if let Some(a) = advertisement {
            a.withdraw().await;
        }
        drop(tray);
        Ok(())
    }
}
