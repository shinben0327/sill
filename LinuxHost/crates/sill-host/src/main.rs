//! `sill-linux`: serves the Sill iPhone and iPad app from a GNOME desktop.
//!
//! ```text
//! sill-linux [run] [--pair]     run the host (the default)
//! sill-linux pair               open a pairing window on the running host
//! sill-linux cancel             close it
//! sill-linux devices            list paired devices
//! sill-linux remove <name|key>  unpair a device
//! sill-linux info               this host's name, Mac ID, key and files
//! sill-linux check-video         stream for a few seconds and report
//! sill-linux extension install   install the GNOME Shell extension windows need
//! sill-linux apps [--icons DIR]  the installed apps devices see, and their icons
//! ```

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result};
use clap::{Parser, Subcommand};
use sill_host::coordinator::Coordinator;
use sill_host::desktop::{Desktop, GnomeDesktop, NoDesktop};
use sill_host::discovery::{self, Advertisement};
use sill_host::host::{Door, Host};
use sill_host::screen::{GnomeScreen, NoScreen, Screen};
use sill_host::store::Store;
use sill_host::{control, door, shell, ui};
use sill_protocol::identity::base64url;
use tokio::net::TcpListener;
use tokio::sync::mpsc;

#[derive(Parser)]
#[command(name = "sill-linux", version, about = "Serves the Sill iPhone and iPad app from this GNOME desktop")]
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
    /// Check that this desktop can be streamed: capture and encode for a few seconds.
    CheckVideo {
        /// Stream a virtual monitor of this size (`1180x820`) instead of the primary monitor.
        #[arg(long, value_name = "WxH")]
        virtual_size: Option<String>,
        /// Stream one window by Mutter's window ID (`sill-linux extension status` lists them).
        #[arg(long, value_name = "ID", conflicts_with = "virtual_size")]
        window: Option<u64>,
        /// Seconds to run.
        #[arg(long, default_value_t = 3)]
        seconds: u64,
        /// Write the stream as a device would rebuild it (kind 0 and kind 1 back to Annex B) to
        /// this file, to play or check with any HEVC decoder.
        #[arg(long, value_name = "FILE")]
        dump: Option<std::path::PathBuf>,
    },
    /// List the installed apps devices see in "All apps", and how many have icons.
    Apps {
        /// Also write each icon, as sent, to DIR/<app id>.png.
        #[arg(long, value_name = "DIR")]
        icons: Option<std::path::PathBuf>,
    },
    /// The GNOME Shell extension that lists and arranges windows.
    Extension {
        #[command(subcommand)]
        action: ExtensionAction,
    },
}

#[derive(Subcommand)]
enum ExtensionAction {
    /// Install this version's extension for this user and enable it.
    Install,
    /// Say whether it runs.
    Status,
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
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .with_target(false)
        .init();
    let store = Store::open(match cli.state {
        Some(dir) => dir,
        None => Store::default_dir()?,
    })?;
    let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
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
                    println!(
                        "Removed {}. (A running host serves it until its session ends; restart it to cut it off now.)",
                        d.display_name()
                    );
                }
                Ok(())
            }
            Command::CheckVideo { virtual_size, window, seconds, dump } => {
                let target = match (virtual_size, window) {
                    (Some(s), _) => {
                        let (w, h) = s.split_once('x').context("--virtual-size is WIDTHxHEIGHT")?;
                        sill_host::screen::Target::Virtual { width: w.parse()?, height: h.parse()? }
                    }
                    (None, Some(key)) => {
                        // At the window's own size, as the host streams it.
                        let shell = shell::Shell::connect().await?;
                        let w = shell.windows().await?.into_iter().find(|w| w.id == key).context("no such window")?;
                        let offset = (w.frame.x - w.buffer.x, w.frame.y - w.buffer.y);
                        let crop = sill_host::screen::window_crop(offset, (w.frame.width, w.frame.height), w.scale);
                        sill_host::screen::Target::Window { key, crop: Some(crop), scale: w.scale }
                    }
                    (None, None) => sill_host::screen::Target::Monitor,
                };
                check_video(target, seconds, dump.as_deref()).await
            }
            Command::Extension { action } => extension(action).await,
            Command::Apps { icons } => list_apps(icons.as_deref()).await,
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
    let screen: Arc<dyn Screen> = match GnomeScreen::new() {
        Ok(s) => Arc::new(s),
        Err(e) => {
            tracing::warn!("no video: {e:#}");
            Arc::new(NoScreen)
        }
    };
    let desktop: Arc<dyn Desktop> = match GnomeDesktop::connect().await {
        Ok(d) => Arc::new(d),
        Err(e) => {
            tracing::warn!("no windows, only the Desktop: {e:#}");
            Arc::new(NoDesktop)
        }
    };
    let coordinator = tokio::spawn(Coordinator::new(Arc::clone(&host), desktop, screen).run(events_rx));
    tokio::spawn(ui::run(Arc::clone(&host), !args.no_notify));

    let home = TcpListener::bind(("::", args.port)).await.context("binding the home door")?;
    let home_port = home.local_addr()?.port();
    tracing::info!(
        "home door on port {home_port}{}",
        if config.require_pairing { ", paired devices only" } else { ", open to any device" }
    );
    tokio::spawn(door::serve(Arc::clone(&host), home, Door::Home, events_tx.clone()));

    if config.remote_access {
        match TcpListener::bind(("::", config.remote_port)).await {
            Ok(remote) => {
                host.set_remote_port_listening(Some(config.remote_port));
                tracing::info!("remote door on port {}", config.remote_port);
                tokio::spawn(door::serve(Arc::clone(&host), remote, Door::Remote, events_tx.clone()));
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
        println!(
            "No device is paired yet. In Sill on the iPhone or iPad, pick \"{}\", or run `sill-linux pair`.",
            host.name()
        );
    }

    shutdown_signal().await;
    tracing::info!("stopping");
    // The coordinator puts back the windows it sized before the host goes.
    if events_tx.send(sill_host::session::Event::Shutdown).await.is_ok() {
        let _ = tokio::time::timeout(Duration::from_secs(5), coordinator).await;
    }
    if let Some(a) = advertisement {
        a.withdraw().await;
    }
    Ok(())
}

/// `sill-linux extension install|status`.
async fn extension(action: ExtensionAction) -> Result<()> {
    match action {
        ExtensionAction::Install => {
            match shell::install().await? {
                shell::Installed::Running => println!("The extension is installed and running."),
                shell::Installed::AfterLogin => println!(
                    "The extension is installed and enabled. GNOME loads a new extension at the next login: log out and in once."
                ),
            }
            Ok(())
        }
        ExtensionAction::Status => {
            let shell = shell::Shell::connect().await?;
            let windows = shell.windows().await?;
            println!("The extension runs. Windows, front to back:");
            for w in windows {
                let f = w.frame;
                println!("  {:>10}  {}×{} at {},{}  {}  ({})", w.id, f.width, f.height, f.x, f.y, w.title, w.app_id);
            }
            Ok(())
        }
    }
}

/// `sill-linux apps`: what a device's "All apps" shows.
async fn list_apps(icons: Option<&std::path::Path>) -> Result<()> {
    let started = std::time::Instant::now();
    let apps = tokio::task::spawn_blocking(|| sill_host::apps::Places::from_env().apps()).await?;
    for app in &apps.list {
        let icon = if apps.icons.contains_key(&app.bundle_id) { " " } else { "-" };
        println!("{icon} {}  ({})", app.name, app.bundle_id);
    }
    println!(
        "{} apps, {} with icons (- has none), in {} ms.",
        apps.list.len(),
        apps.icons.len(),
        started.elapsed().as_millis()
    );
    if let Some(dir) = icons {
        std::fs::create_dir_all(dir)?;
        for (id, png) in &apps.icons {
            std::fs::write(dir.join(format!("{id}.png")), png)?;
        }
        println!("Icons in {}.", dir.display());
    }
    Ok(())
}

/// Streams a source for `seconds` and reports what came out.
async fn check_video(target: sill_host::screen::Target, seconds: u64, dump: Option<&std::path::Path>) -> Result<()> {
    use sill_host::capture::CaptureEvent;
    use sill_host::screen::Request;
    let screen = GnomeScreen::new()?;
    let (tx, mut rx) = mpsc::channel(64);
    let started = std::time::Instant::now();
    let running = screen.start(Request { target: target.clone(), bitrate: 15_000_000, fps: 60 }, tx).await?;
    println!("Streaming {target:?} (started in {} ms; move a window to make frames).", started.elapsed().as_millis());
    let (mut frames, mut keyframes, mut bytes, mut first) = (0u32, 0u32, 0usize, None);
    let mut asked_keyframe = None; // frame count at the request, then whether one came
    let mut answered = false;
    let mut annex_b = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(seconds);
    loop {
        match tokio::time::timeout_at(deadline, rx.recv()).await {
            Ok(Some(CaptureEvent::Frame(unit))) => {
                if first.is_none() {
                    first = Some(started.elapsed());
                    if unit.parameter_sets.is_none() {
                        println!("warning: the first frame came without parameter sets");
                    }
                }
                if dump.is_some() {
                    annex_b.extend(sill_protocol::video::to_annex_b(&unit));
                }
                frames += 1;
                keyframes += u32::from(unit.is_keyframe);
                bytes += unit.frame.len();
                answered |= asked_keyframe.is_some() && unit.is_keyframe;
                if frames == 5 {
                    // A device's keyframe request must be answered, or its picture stays broken.
                    asked_keyframe = Some(frames);
                    running.request_keyframe();
                }
            }
            Ok(Some(CaptureEvent::Ended(why))) => anyhow::bail!("the stream ended: {why}"),
            Ok(None) | Err(_) => break,
        }
    }
    let size = running.size();
    drop(running);
    tokio::time::sleep(Duration::from_millis(200)).await; // let the session stop
    let Some(first) = first else { anyhow::bail!("no frame in {seconds} s") };
    if let Some(path) = dump {
        std::fs::write(path, &annex_b).with_context(|| format!("writing {}", path.display()))?;
        println!("Wrote {} ({} KB of HEVC Annex B).", path.display(), annex_b.len() / 1000);
    }
    if asked_keyframe.is_some() && !answered {
        anyhow::bail!("the encoder did not answer a keyframe request");
    }
    println!(
        "{frames} frames ({keyframes} keyframes, {} KB) of {} in {seconds} s; first after {} ms. Video works.",
        bytes / 1000,
        size.map_or_else(|| "an unknown size".to_owned(), |(w, h)| format!("{w}×{h}")),
        first.as_millis()
    );
    Ok(())
}

async fn shutdown_signal() {
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        () = async { match term.as_mut() { Some(t) => { t.recv().await; } None => std::future::pending().await } } => {}
    }
}
