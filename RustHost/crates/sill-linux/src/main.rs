//! `sill-linux`: serves the Sill iPhone and iPad app from a GNOME desktop.
//!
//! ```text
//! sill-linux [run] [--pair]     run the host (the default)
//! sill-linux pair               open a pairing window on the running host
//! sill-linux cancel             close it
//! sill-linux devices            list paired devices
//! sill-linux remove <name|key>  unpair a device
//! sill-linux info               this host's name, Mac ID, key and files
//! sill-linux remote [on|off|…]   Remote Access: reach this machine through Tailscale or a VPN
//! sill-linux check-video         stream for a few seconds and report
//! sill-linux extension install   install the GNOME Shell extension windows need
//! sill-linux apps [--icons DIR]  the installed apps devices see, and their icons
//! ```

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result};
use clap::{Parser, Subcommand};
use sill_core::coordinator::Coordinator;
use sill_core::desktop::Desktop;
use sill_core::host::{Door, Host};
use sill_core::screen::{NoScreen, Screen};
use sill_core::store::Store;
use sill_core::{advertise, door};
use sill_linux::discovery::Advertisement;
use sill_linux::gnome_desktop::{GnomeDesktop, PlainDesktop};
use sill_linux::gnome_screen::GnomeScreen;
use sill_linux::{control, notify, shell};
use sill_media::sound::{AudioSource, GstSound};
use sill_protocol::identity::base64url;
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
    /// Remote Access: devices away from home reach this machine through Tailscale (or another
    /// VPN), and with the internet switch through the router. Without an action, how it stands.
    Remote {
        #[command(subcommand)]
        action: Option<RemoteAction>,
    },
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
        /// Standard sharpness (one pixel per logical pixel) instead of the screen's own.
        #[arg(long)]
        standard: bool,
        /// The encoder's fastest preset ("Prioritize speed").
        #[arg(long)]
        speed: bool,
    },
    /// List the installed apps devices see in "All apps", and how many have icons.
    Apps {
        /// Also write each icon, as sent, to DIR/\<app id\>.png.
        #[arg(long, value_name = "DIR")]
        icons: Option<std::path::PathBuf>,
    },
    /// The GNOME Shell extension that lists and arranges windows.
    Extension {
        #[command(subcommand)]
        action: ExtensionAction,
    },
    /// Set this host up as an app: the GNOME Shell extension (windows, and the top-bar icon), a
    /// systemd user unit that runs the host, and "Sill Linux host" in the app grid.
    Install,
    /// Undo `install`'s unit and app grid entry (the extension stays; `gnome-extensions
    /// uninstall` removes it).
    Uninstall,
    /// Start the host in the background (the app grid's entry), or show that it runs.
    Open,
}

#[derive(Subcommand)]
enum RemoteAction {
    /// Turn Remote Access on: paired devices can connect from away, through the remote port.
    On {
        /// The remote port (default 7455). Devices save it, so change it only when another app
        /// needs this one.
        #[arg(long)]
        port: Option<u16>,
    },
    /// Turn Remote Access off; devices connected from away are disconnected.
    Off,
    /// Also take connections from the internet (a router forwarding the remote port), or not.
    Internet {
        /// `on` or `off`.
        switch: Switch,
    },
    /// A name that reaches this machine from the internet, maybe with a port (a dynamic DNS name);
    /// "" clears it.
    AddressName {
        /// `home.example.net` or `home.example.net:17455`.
        name: String,
    },
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum Switch {
    On,
    Off,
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
            Command::CheckVideo { virtual_size, window, seconds, dump, standard, speed } => {
                let target = match (virtual_size, window) {
                    (Some(s), _) => {
                        let (w, h) = s.split_once('x').context("--virtual-size is WIDTHxHEIGHT")?;
                        sill_core::screen::Target::Virtual { width: w.parse()?, height: h.parse()? }
                    }
                    (None, Some(key)) => {
                        // At the window's own size, as the host streams it.
                        let shell = shell::Shell::connect().await?;
                        let w = shell.windows().await?.into_iter().find(|w| w.id == key).context("no such window")?;
                        let offset = (w.frame.x - w.buffer.x, w.frame.y - w.buffer.y);
                        let frame = sill_core::video::Frame { offset, size: (w.frame.width, w.frame.height) };
                        sill_core::screen::Target::Window { key, frame: Some(frame), scale: w.scale }
                    }
                    (None, None) => sill_core::screen::Target::Monitor(String::new()),
                };
                let stream = sill_core::config::Stream {
                    capture_scale: if standard { 1.0 } else { 2.0 },
                    prioritize_speed: speed,
                    max_fps: 120,
                    ..sill_core::config::Stream::default()
                };
                let wanted = sill_core::quality::Wanted::from_settings(&stream, [Some(120)]);
                check_video(target, wanted, seconds, dump.as_deref()).await
            }
            Command::Extension { action } => extension(action).await,
            Command::Install => install().await,
            Command::Uninstall => sill_linux::service::uninstall().await,
            Command::Open => open(store).await,
            Command::Apps { icons } => list_apps(icons.as_deref()).await,
            Command::Remote { action } => remote(store, action).await,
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
    // TEST ONLY, and only in debug builds: it loosens a pairing rule (asks from this machine).
    let ask_as_device = cfg!(debug_assertions) && std::env::var_os("SILL_TEST_ASK_AS_DEVICE").is_some();
    if ask_as_device {
        tracing::warn!("SILL_TEST_ASK_AS_DEVICE: pairing asks from this machine are judged as a device's (TEST ONLY)");
    }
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
            tracing::warn!("no windows, only the Desktop and the apps: {e:#}");
            if let Some(why) = sill_linux::shell::why_not_running().await {
                tracing::warn!("{why}");
            }
            Arc::new(PlainDesktop)
        }
    };
    let board = Arc::new(sill_linux::gnome_clipboard::GnomeBoard);
    // Whether the screen is locked, read before any door opens: until then it reads off console.
    tokio::spawn(sill_linux::console::run(Arc::clone(&host), events_tx.clone()));
    let coordinator = tokio::spawn(
        Coordinator::new(Arc::clone(&host), desktop, screen)
            .with_clipboard(board)
            .with_sound(Arc::new(GstSound { source: AudioSource::DefaultOutputMonitor }))
            .run(events_rx),
    );
    tokio::spawn(notify::run(Arc::clone(&host), !args.no_notify));

    let home =
        sill_core::os::listen(std::net::Ipv6Addr::UNSPECIFIED.into(), args.port).context("binding the home door")?;
    let home_port = home.local_addr()?.port();
    tracing::info!(
        "home door on port {home_port}{}",
        if config.require_pairing { ", paired devices only" } else { ", open to any device" }
    );
    tokio::spawn(door::serve(Arc::clone(&host), home, Door::Home, events_tx.clone()));

    // The remote door runs while Remote Access is on or a pairing window opened here is up.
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

    let _control = match control::serve(Arc::clone(&host), events_tx.clone()).await {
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

    tokio::select! {
        () = shutdown_signal() => {}
        () = host.quit_requested() => tracing::info!("quit from the status menu"),
    }
    tracing::info!("stopping");
    // The coordinator puts back the windows it sized before the host goes.
    if events_tx.send(sill_core::session::Event::Shutdown).await.is_ok() {
        let _ = tokio::time::timeout(Duration::from_secs(5), coordinator).await;
    }
    if let Some(a) = advertisement {
        a.withdraw().await;
    }
    Ok(())
}

/// `sill-linux remote [on|off|internet|address-name]`: through the running host, or in
/// `config.toml` when none runs; then how Remote Access stands.
async fn remote(store: Store, action: Option<RemoteAction>) -> Result<()> {
    use sill_core::remote::Change;
    if let Some(action) = action {
        let change = match action {
            RemoteAction::On { port } => Change::Access(true, port),
            RemoteAction::Off => Change::Access(false, None),
            RemoteAction::Internet { switch } => Change::Internet(matches!(switch, Switch::On)),
            RemoteAction::AddressName { name } => Change::AddressName(name),
        };
        if !control::ask_remote_change(&change).await? {
            let mut config = sill_core::config::Config::load(&store)?;
            change.apply(&mut config).map_err(anyhow::Error::msg)?;
            config.save(&store)?;
            println!("Saved. No host is running; it applies when one starts.");
        }
    }
    let (status, running) = match control::ask_remote_status().await? {
        Some(status) => (status, true),
        None => (offline_remote_status(&store).await?, false),
    };
    let (on, port, listening, internet, address_name, addresses) = status;
    if !on {
        println!("Remote Access is off. `sill-linux remote on` lets paired devices connect from away.");
        return Ok(());
    }
    let state = match (running, listening) {
        (false, _) => "the host is not running".to_owned(),
        (true, 0) => "not listening: see the host's log".to_owned(),
        (true, p) if p == port => "listening".to_owned(),
        (true, p) => format!("listening on {p}"),
    };
    println!("Remote Access is on: port {port} ({state}), paired devices only.");
    println!(
        "Internet: {}{}",
        if internet { "on" } else { "off" },
        if address_name.is_empty() { String::new() } else { format!(", address name {address_name}") }
    );
    if addresses.is_empty() {
        println!("No address a device away from home can dial: is Tailscale (or your VPN) connected?");
    } else {
        println!("Devices away from home dial, in order:");
        for (host, port, kind, via) in addresses {
            let host = if port == 0 { host } else { format!("{host}:{port}") };
            println!("  {host:<40} {via} ({kind})");
        }
    }
    Ok(())
}

/// What `sill-linux remote` shows when no host runs: the saved settings and the addresses a
/// host would list.
async fn offline_remote_status(store: &Store) -> Result<sill_core::menu::RemoteStatus> {
    use sill_core::reach;
    let config = sill_core::config::Config::load(store)?;
    let snapshot = reach::Snapshot::read();
    let addresses = if config.remote_access {
        let router = match snapshot.gateway {
            Some(gateway) if config.internet_access() => reach::router_address(gateway).await.address(),
            _ => None,
        };
        let input = reach::Input {
            magic_dns: reach::magic_dns(&snapshot).await,
            snapshot,
            internet: config.internet_access(),
            address_name: config.parsed_address_name(),
            router,
        };
        reach::build(&input).into_iter().map(|a| (a.host, a.port.unwrap_or(0), a.kind, a.via)).collect()
    } else {
        Vec::new()
    };
    Ok((config.remote_access, config.remote_port, 0, config.internet, config.address_name, addresses))
}

/// `sill-linux install`: the extension, the systemd user unit and the app grid's entry.
async fn install() -> Result<()> {
    extension(ExtensionAction::Install).await?;
    sill_linux::service::install().await?;
    println!(
        "\nInstalled. Start the host from the app grid (\"Sill Linux host\") or with `sill-linux open`; its icon in \
         the top bar has its menu (with Launch at Login)."
    );
    Ok(())
}

/// `sill-linux open`: starts the host in the background, or says it runs (and opens a pairing
/// window while no device is paired).
async fn open(store: Store) -> Result<()> {
    if control::host_running().await {
        println!("The host is running: its menu is the icon in the top bar.");
        if Host::load(store)?.devices().is_empty() {
            control::ask_open_pairing().await?;
        }
    } else {
        sill_linux::service::start().await?;
        println!("The host starts in the background (`journalctl --user -u sill-linux -f` shows its log).");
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
                shell::Installed::UserExtensionsOff => println!(
                    "The extension is installed and enabled, but GNOME has every extension you installed switched off \
                     (the Extensions app's main switch). Turn it on there, or run:\n\n    {}\n\nthen log out and in once.",
                    shell::USER_EXTENSIONS_ON
                ),
            }
            Ok(())
        }
        ExtensionAction::Status => {
            let shell = match shell::Shell::connect().await {
                Ok(shell) => shell,
                Err(e) => match shell::why_not_running().await {
                    Some(why) => anyhow::bail!("{why}"),
                    None => return Err(e),
                },
            };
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
    let apps = tokio::task::spawn_blocking(|| sill_linux::apps::Places::from_env().apps()).await?;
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
async fn check_video(
    target: sill_core::screen::Target,
    wanted: sill_core::quality::Wanted,
    seconds: u64,
    dump: Option<&std::path::Path>,
) -> Result<()> {
    use sill_core::screen::Request;
    use sill_core::video::CaptureEvent;
    let screen = GnomeScreen::new()?;
    let (tx, mut rx) = mpsc::channel(64);
    let started = std::time::Instant::now();
    let running = screen.start(Request { target: target.clone(), wanted, pointer_apart: false }, tx).await?;
    let ran = running.running();
    println!("Streaming {target:?} (started in {} ms; move a window to make frames).", started.elapsed().as_millis());
    println!(
        "At {} fps, {} Mbps, sharpness {}{}.",
        ran.fps,
        sill_core::quality::bitrate_at(ran.bitrate, ran.fps) / 1_000_000,
        ran.capture_scale,
        if ran.prioritize_speed { ", speed first" } else { "" }
    );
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
