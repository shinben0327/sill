//! `sill-windows`: serves the Sill iPhone and iPad app from a Windows PC.
//!
//! ```text
//! sill-windows [run] [--pair]     run the host (the default)
//! sill-windows devices            list paired devices
//! sill-windows remove <name|key>  unpair a device
//! sill-windows info               this host's name, Mac ID, key and files
//! sill-windows login on|off       start the host when you log in, or not
//! sill-windows windows [--thumbnails DIR]   the windows and monitors the host would offer
//! sill-windows apps [--icons DIR] the installed apps devices see, and their icons
//! sill-windows check-video        capture and encode for a few seconds, and report
//! sill-windows check-sound        capture and encode the computer's sound, and report
//! ```
//!
//! `Sill.exe` (`app_main.rs`) is the same program as an app: no terminal, the log in
//! `%LOCALAPPDATA%\Sill\Sill.log`, `run` unless told otherwise.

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
pub(crate) mod windows_main {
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
        /// The windows and monitors the host would offer a device.
        Windows {
            /// Write each window's thumbnail, as devices get it, to this folder.
            #[arg(long, value_name = "DIR")]
            thumbnails: Option<std::path::PathBuf>,
        },
        /// The installed apps devices see in "All apps", and how many have icons.
        Apps {
            /// Write the icons (PNG) to this folder.
            #[arg(long, value_name = "DIR")]
            icons: Option<std::path::PathBuf>,
        },
        /// Check Send Audio: capture what the speakers play and encode it for a few seconds.
        #[cfg(feature = "sound")]
        CheckSound {
            /// Seconds to run.
            #[arg(long, default_value_t = 3)]
            seconds: u64,
        },
        /// Check that this PC can be streamed: capture and encode for a few seconds. Nothing on
        /// the screen changes.
        #[cfg(feature = "capture")]
        CheckVideo {
            /// Stream this monitor (`\\.\DISPLAY2`, as `windows` lists them) instead of the primary.
            #[arg(long, value_name = "DEVICE")]
            monitor: Option<String>,
            /// Stream one window by its key (`windows` lists them).
            #[arg(long, value_name = "KEY", conflicts_with = "monitor")]
            window: Option<u64>,
            /// Stream the placeholder a locked PC shows instead.
            #[arg(long, conflicts_with_all = ["monitor", "window"])]
            placeholder: bool,
            /// Seconds to run.
            #[arg(long, default_value_t = 3)]
            seconds: u64,
            /// Write the stream as a device would rebuild it (HEVC Annex B) to this file.
            #[arg(long, value_name = "FILE")]
            dump: Option<std::path::PathBuf>,
            /// Standard sharpness (half the pixels on a scaled monitor) instead of Sharp.
            #[arg(long)]
            standard: bool,
            /// Prioritize speed (the encoder's fastest preset).
            #[arg(long)]
            speed: bool,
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

    /// `sill-windows` in a terminal.
    pub fn main() -> Result<()> {
        let cli = Cli::parse();
        tracing_subscriber::fmt()
            .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
            .with_target(false)
            .init();
        start(cli)
    }

    /// `Sill.exe`, the app (`app_main.rs`): no terminal, so the log goes to a file and what
    /// would end the program with an error says so in a message.
    #[allow(dead_code)] // in `sill-windows`, which is the terminal's
    pub fn app() {
        let said = |text: &str, error| sill_windows::app::say(text, error);
        let cli = match Cli::try_parse() {
            Ok(cli) => cli,
            Err(e) => return said(&e.to_string(), true),
        };
        match sill_windows::app::log_file() {
            Ok(file) => tracing_subscriber::fmt()
                .with_env_filter(
                    tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
                )
                .with_target(false)
                .with_ansi(false)
                .with_writer(std::sync::Mutex::new(file))
                .init(),
            Err(e) => eprintln!("no log file: {e:#}"),
        }
        if let Err(e) = start(cli) {
            tracing::error!("{e:#}");
            if e.is::<AlreadyRunning>() {
                said(sill_windows::app::ALREADY_RUNNING, false);
            } else {
                said(&format!("Sill stopped: {e:#}"), true);
            }
        }
    }

    /// Another host runs in this session ([`sill_windows::app::OneHost`]).
    #[derive(Debug)]
    struct AlreadyRunning;

    impl std::fmt::Display for AlreadyRunning {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str(sill_windows::app::ALREADY_RUNNING)
        }
    }

    impl std::error::Error for AlreadyRunning {}

    fn start(cli: Cli) -> Result<()> {
        sill_windows::desktop::be_dpi_aware();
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
                Command::Windows { thumbnails } => list_windows(thumbnails.as_deref()).await,
                Command::Apps { icons } => list_apps(icons.as_deref()).await,
                #[cfg(feature = "sound")]
                Command::CheckSound { seconds } => check_sound(seconds).await,
                #[cfg(feature = "capture")]
                Command::CheckVideo { monitor, window, placeholder, seconds, dump, standard, speed } => {
                    let target = match window {
                        _ if placeholder => sill_core::screen::Target::Placeholder(
                            sill_core::lock::Reading::ScreenLocked
                                .placeholder_words(&sill_core::os::host_name().unwrap_or_default())
                                .unwrap_or_default(),
                        ),
                        Some(key) => {
                            let w = tokio::task::spawn_blocking(sill_windows::desktop::list)
                                .await?
                                .into_iter()
                                .find(|w| w.key == key)
                                .context("no such window (`sill-windows windows` lists them)")?;
                            let frame = sill_core::video::Frame { offset: w.frame_offset, size: (w.width, w.height) };
                            sill_core::screen::Target::Window { key, frame: Some(frame), scale: w.scale }
                        }
                        None => sill_core::screen::Target::Monitor(monitor.unwrap_or_default()),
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
            }
        })
    }

    /// Prints the monitors and the listed windows, front to back; with `thumbnails`, writes each
    /// window's thumbnail there.
    async fn list_windows(thumbnails: Option<&std::path::Path>) -> Result<()> {
        #[cfg(feature = "capture")]
        for m in &sill_windows::screen::monitors() {
            let d = m.display();
            let area = d.monitor.area.map(|a| format!(" {}×{} at ({}, {})", a.width, a.height, a.x, a.y));
            println!(
                "monitor {}{}  {}×{} px, {} dpi, {} Hz{}",
                d.connector,
                if d.primary { " (primary)" } else { "" },
                m.rect.width,
                m.rect.height,
                m.dpi,
                m.refresh_hz,
                area.map(|a| format!(", logical{a}")).unwrap_or_default()
            );
        }
        let windows = tokio::task::spawn_blocking(sill_windows::desktop::list).await?;
        if windows.is_empty() {
            println!("No windows.");
        }
        if let Some(dir) = thumbnails {
            use sill_core::desktop::Desktop as _;
            std::fs::create_dir_all(dir)?;
            let desktop = WindowsDesktop::new();
            let (mut made, started) = (0, std::time::Instant::now());
            for w in &windows {
                let (tw, th) = sill_core::thumbnails::fit(w.width, w.height);
                if let Some(jpeg) = desktop.thumbnail(w.key, tw, th).await? {
                    std::fs::write(dir.join(format!("{}.jpg", w.key)), jpeg)?;
                    made += 1;
                }
            }
            println!(
                "{made} of {} thumbnails in {}, in {} ms.",
                windows.len(),
                dir.display(),
                started.elapsed().as_millis()
            );
        }
        for w in windows {
            let state = [(w.maximized, " maximized"), (w.fullscreen, " full screen"), (!w.on_screen, " hidden")]
                .iter()
                .filter(|(on, _)| *on)
                .map(|(_, s)| *s)
                .collect::<String>();
            println!(
                "{:>10}  {}×{} at ({}, {}) scale {}, offset {:?}{state}  [{}] {}  \"{}\"",
                w.key, w.width, w.height, w.x, w.y, w.scale, w.frame_offset, w.app_name, w.app_id, w.title
            );
        }
        Ok(())
    }

    /// What a device's "All apps" shows (`sill-linux apps`' counterpart).
    async fn list_apps(icons: Option<&std::path::Path>) -> Result<()> {
        use sill_core::desktop::Desktop as _;
        let started = std::time::Instant::now();
        let apps = WindowsDesktop::new().apps().await?;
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
            for (n, (id, png)) in apps.icons.iter().enumerate() {
                // An ID can be a path or hold `!`; the file is numbered, the ID said beside it.
                std::fs::write(dir.join(format!("{n:03}.png")), png)?;
                println!("{n:03}.png  {id}");
            }
            println!("Icons in {}.", dir.display());
        }
        Ok(())
    }

    /// Captures the computer's sound and encodes it for `seconds`, and reports what came out.
    #[cfg(feature = "sound")]
    async fn check_sound(seconds: u64) -> Result<()> {
        use sill_core::sound::{Cookie, SoundOut, SoundSource as _};
        let source = sill_media::sound::GstSound { source: sill_media::sound::AudioSource::WindowsLoopback };
        let (tx, mut rx) = mpsc::channel(256);
        let running = source.start(1, Cookie::default(), tx)?;
        println!("Capturing what the speakers play for {seconds} s (play something to hear it on a device).");
        let (mut format, mut packets, mut bytes) = (false, 0u32, 0usize);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(seconds);
        loop {
            match tokio::time::timeout_at(deadline, rx.recv()).await {
                Ok(Some(SoundOut::Format { .. })) => format = true,
                Ok(Some(SoundOut::Packet { message, .. })) => {
                    packets += 1;
                    bytes += message.payload.len();
                }
                Ok(Some(SoundOut::Ended(why))) => anyhow::bail!("the sound ended: {why}"),
                Ok(None) | Err(_) => break,
            }
        }
        drop(running);
        anyhow::ensure!(format, "no format message");
        anyhow::ensure!(packets > 0, "no sound packets in {seconds} s");
        println!("{packets} packets ({} KB) in {seconds} s. Sound works.", bytes / 1000);
        Ok(())
    }

    /// Streams a source for `seconds` and reports what came out (`sill-linux check-video`'s
    /// counterpart).
    #[cfg(feature = "capture")]
    async fn check_video(
        target: sill_core::screen::Target,
        wanted: sill_core::quality::Wanted,
        seconds: u64,
        dump: Option<&std::path::Path>,
    ) -> Result<()> {
        use sill_core::screen::{Request, Screen as _};
        use sill_core::video::CaptureEvent;
        let screen = sill_windows::screen::WindowsScreen::new()?;
        let (tx, mut rx) = mpsc::channel(64);
        let started = std::time::Instant::now();
        let running = screen.start(Request { target: target.clone(), wanted, pointer_apart: false }, tx).await?;
        let ran = running.running();
        println!("Streaming {target:?} (started in {} ms).", started.elapsed().as_millis());
        println!(
            "At {} fps, {} Mbps, sharpness {}{}.",
            ran.fps,
            sill_core::quality::bitrate_at(ran.bitrate, ran.fps) / 1_000_000,
            ran.capture_scale,
            if ran.prioritize_speed { ", speed first" } else { "" }
        );
        let (mut frames, mut keyframes, mut bytes, mut first) = (0u32, 0u32, 0usize, None);
        let (mut asked_keyframe, mut answered) = (false, false);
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
                    answered |= asked_keyframe && unit.is_keyframe;
                    if frames == 5 {
                        // A device's keyframe request must be answered, or its picture stays broken.
                        asked_keyframe = true;
                        running.request_keyframe();
                    }
                }
                Ok(Some(CaptureEvent::Ended(why))) => anyhow::bail!("the stream ended: {why}"),
                Ok(None) | Err(_) => break,
            }
        }
        let size = running.size();
        drop(running);
        tokio::time::sleep(Duration::from_millis(200)).await;
        let Some(first) = first else { anyhow::bail!("no frame in {seconds} s") };
        if let Some(path) = dump {
            std::fs::write(path, &annex_b).with_context(|| format!("writing {}", path.display()))?;
            println!("Wrote {} ({} KB of HEVC Annex B).", path.display(), annex_b.len() / 1000);
        }
        if asked_keyframe && !answered {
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
        let Some(_one) = sill_windows::app::OneHost::claim()? else {
            return Err(AlreadyRunning.into());
        };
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

        let home = sill_core::os::listen(std::net::Ipv6Addr::UNSPECIFIED.into(), args.port)
            .context("binding the home door")?;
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
