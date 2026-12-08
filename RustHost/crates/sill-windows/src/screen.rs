//! Windows' screen for [`sill_core::screen`] (ScreenCaptureKit on the Mac, Mutter's ScreenCast on
//! GNOME): a monitor or a window captured through Direct3D 11 and encoded by
//! [`sill_media::video`], input through `SendInput` ([`crate::input`]) placed on what the stream
//! shows.
//!
//! A monitor streams in its pixels, at Standard sharpness scaled on the GPU; input positions are
//! its pixels. A window streams through Windows.Graphics.Capture at its frame's size on its
//! monitor (or Standard), and input positions are its frame's logical pixels, placed on where the
//! frame is now (looked at four times a second, so a window moved while streamed still takes
//! clicks where it is). The Virtual Desktop waits for the virtual display driver (phase W5).

#![allow(unsafe_code)] // Windows' API is C: each unsafe block says why it holds

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use sill_core::displays::Display;
use sill_core::input::InputSink;
use sill_core::quality::{self, Wanted};
use sill_core::screen::{window_pixels, Request, Running, Screen, Starting, Target};
use sill_core::video::CaptureEvent;
use sill_media::video::{Encoder, Pipeline, Settings, Source};
use tokio::sync::mpsc;
use windows::core::{BOOL, PCWSTR};
use windows::Win32::Foundation::{LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, EnumDisplaySettingsW, GetMonitorInfoW, DEVMODEW, ENUM_CURRENT_SETTINGS, HDC, HMONITOR,
    MONITORINFO, MONITORINFOEXW,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::MONITORINFOF_PRIMARY;

use crate::input::WindowsInput;
use crate::keys::PixelRect;
use crate::monitors::{self, MonitorFacts};
use crate::win::{self, rect};

/// How often a streamed window's place is looked at, for input.
const FOLLOW: Duration = Duration::from_millis(250);

/// The Windows screen.
#[derive(Debug, Clone, Copy)]
pub struct WindowsScreen {
    encoder: Encoder,
}

impl WindowsScreen {
    /// The screen with the best encoder this machine has.
    pub fn new() -> Result<WindowsScreen> {
        let encoder = Encoder::best_d3d11()?;
        tracing::info!("video encoder: {encoder:?}");
        Ok(WindowsScreen { encoder })
    }
}

/// The monitors now.
pub fn monitors() -> Vec<MonitorFacts> {
    let mut handles: Vec<HMONITOR> = Vec::new();
    // SAFETY: the callback only pushes into the Vec whose address is passed, which outlives the
    // synchronous enumeration.
    let _ = unsafe { EnumDisplayMonitors(None, None, Some(push), LPARAM(std::ptr::from_mut(&mut handles) as isize)) };
    handles.into_iter().filter_map(facts).collect()
}

unsafe extern "system" fn push(monitor: HMONITOR, _: HDC, _: *mut RECT, list: LPARAM) -> BOOL {
    // SAFETY: `list` is the address of the Vec `monitors` passed, alive for the enumeration.
    let list = unsafe { &mut *(list.0 as *mut Vec<HMONITOR>) };
    list.push(monitor);
    BOOL(1)
}

fn facts(monitor: HMONITOR) -> Option<MonitorFacts> {
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = u32::try_from(std::mem::size_of::<MONITORINFOEXW>()).ok()?;
    let (mut dpi, mut unused) = (96u32, 96u32);
    let mut mode = DEVMODEW { dmSize: u16::try_from(std::mem::size_of::<DEVMODEW>()).ok()?, ..Default::default() };
    // SAFETY: MONITORINFOEXW starts with the MONITORINFO it extends, and its size says it is the
    // larger one; the DPI and mode are locals of the right size; the device name is NUL-terminated.
    unsafe {
        if !GetMonitorInfoW(monitor, (&raw mut info).cast::<MONITORINFO>()).as_bool() {
            return None;
        }
        let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &raw mut dpi, &raw mut unused);
        let device = info.szDevice;
        let refresh = if EnumDisplaySettingsW(PCWSTR(device.as_ptr()), ENUM_CURRENT_SETTINGS, &raw mut mode).as_bool() {
            mode.dmDisplayFrequency
        } else {
            0
        };
        Some(MonitorFacts {
            handle: monitor.0.expose_provenance() as u64,
            device: win::until_nul(&device),
            rect: rect(info.monitorInfo.rcMonitor),
            primary: info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
            dpi,
            refresh_hz: refresh,
        })
    }
}

struct WindowsRunning {
    pipeline: Pipeline,
    input: Arc<WindowsInput>,
    ran: Wanted,
    /// Input positions' pixels per logical pixel.
    scale: f64,
    /// The size input positions span.
    input_size: (u32, u32),
    area: Option<sill_core::pointer::Area>,
    /// For a window, the task that keeps input on where it is.
    follow: Option<tokio::task::JoinHandle<()>>,
}

impl Running for WindowsRunning {
    fn request_keyframe(&self) {
        self.pipeline.request_keyframe();
    }
    fn set_bitrate(&self, knob: u32) {
        self.pipeline.set_bitrate(quality::bitrate_at(knob, self.ran.fps));
    }
    fn running(&self) -> Wanted {
        self.ran
    }
    fn software_encoder(&self) -> bool {
        self.pipeline.encoder().is_software()
    }
    fn size(&self) -> Option<(u32, u32)> {
        self.pipeline.size()
    }
    fn input(&self) -> Option<Arc<dyn InputSink>> {
        Some(Arc::clone(&self.input) as Arc<dyn InputSink>)
    }
    fn scale(&self) -> f64 {
        self.scale
    }
    fn input_size(&self) -> Option<(u32, u32)> {
        Some(self.input_size)
    }
    fn area(&self) -> Option<sill_core::pointer::Area> {
        self.area
    }
}

impl Drop for WindowsRunning {
    fn drop(&mut self) {
        if let Some(follow) = self.follow.take() {
            follow.abort();
        }
    }
}

/// The placeholder, running.
struct StillRunning {
    pipeline: Pipeline,
    ran: Wanted,
}

impl Running for StillRunning {
    fn request_keyframe(&self) {
        self.pipeline.request_keyframe();
    }
    fn set_bitrate(&self, _knob: u32) {} // a dark still needs no more
    fn running(&self) -> Wanted {
        self.ran
    }
    fn software_encoder(&self) -> bool {
        self.pipeline.encoder().is_software()
    }
    fn size(&self) -> Option<(u32, u32)> {
        self.pipeline.size()
    }
    fn input(&self) -> Option<Arc<dyn InputSink>> {
        None
    }
    fn scale(&self) -> f64 {
        1.0
    }
}

impl Screen for WindowsScreen {
    fn virtual_desktop_unavailable(&self) -> Option<String> {
        Some("Not available on Windows yet.".into())
    }

    fn displays(&self) -> Pin<Box<dyn Future<Output = Vec<Display>> + Send>> {
        Box::pin(async { monitors().iter().map(MonitorFacts::display).collect() })
    }

    fn start(&self, request: Request, events: mpsc::Sender<CaptureEvent>) -> Starting {
        let encoder = self.encoder;
        Box::pin(async move {
            let all = monitors();
            let settings = |ran: Wanted, scale_to| Settings {
                bitrate: quality::bitrate_at(ran.bitrate, ran.fps),
                fps: ran.fps,
                size: None,
                window: None,
                scale_to,
                prioritize_speed: ran.prioritize_speed,
            };
            let running: Box<dyn Running> = match request.target {
                Target::Placeholder(words) => {
                    let size = monitors::pick(&all, "").map(|m| {
                        let d = m.display();
                        d.monitor.area.map_or((1280.0, 800.0), |a| (a.width, a.height))
                    });
                    let (width, height) = sill_core::lock::placeholder_size(size);
                    let pipeline = Pipeline::still(width, height, &words, encoder, events)?;
                    Box::new(StillRunning { pipeline, ran: request.wanted })
                }
                Target::Virtual { .. } => {
                    bail!("the Virtual Desktop needs the virtual display driver, which this host does not use yet")
                }
                Target::Monitor(connector) => {
                    let m = monitors::pick(&all, &connector).ok_or_else(|| anyhow!("no monitor {connector}"))?;
                    let ran = quality::held(request.wanted, m.refresh(), encoder.is_software());
                    let pixels = m.pixels();
                    let scale_to = quality::scaled(pixels, m.scale(), ran.capture_scale);
                    let pipeline =
                        Pipeline::start(Source::D3d11Monitor(m.handle), encoder, settings(ran, scale_to), events)?;
                    Box::new(WindowsRunning {
                        pipeline,
                        input: Arc::new(WindowsInput::new(m.rect, pixels)),
                        ran,
                        scale: m.scale(),
                        input_size: pixels,
                        area: m.display().monitor.area,
                        follow: None,
                    })
                }
                Target::Window { key, frame, scale } => {
                    let (seen, _) = crate::desktop::frame_of(key).ok_or_else(|| anyhow!("the window is gone"))?;
                    let monitor = monitors::holding(&all, seen);
                    let ran =
                        quality::held(request.wanted, monitor.and_then(MonitorFacts::refresh), encoder.is_software());
                    #[allow(clippy::cast_possible_truncation)] // a window's size
                    let logical = frame.map_or_else(
                        || ((f64::from(seen.width) / scale) as i32, (f64::from(seen.height) / scale) as i32),
                        |f| f.size,
                    );
                    let pixels = window_pixels(logical.0, logical.1, scale);
                    let scale_to = quality::scaled(pixels, scale, ran.capture_scale).or(Some(pixels));
                    let pipeline = Pipeline::start(Source::D3d11Window(key), encoder, settings(ran, scale_to), events)?;
                    let input_size =
                        (u32::try_from(logical.0.max(1)).unwrap_or(1), u32::try_from(logical.1.max(1)).unwrap_or(1));
                    let input = Arc::new(WindowsInput::new(seen, input_size));
                    let follow = tokio::spawn(follow(key, Arc::clone(&input), input_size, seen));
                    Box::new(WindowsRunning {
                        pipeline,
                        input,
                        ran,
                        scale: 1.0,
                        input_size,
                        area: None,
                        follow: Some(follow),
                    })
                }
            };
            Ok(running)
        })
    }
}

/// Keeps a streamed window's input on where its frame is, until aborted or the window goes.
async fn follow(key: u64, input: Arc<WindowsInput>, size: (u32, u32), mut was: PixelRect) {
    let mut tick = tokio::time::interval(FOLLOW);
    loop {
        tick.tick().await;
        let Some((now, _)) = crate::desktop::frame_of(key) else { return };
        if now != was {
            input.place(now, size);
            was = now;
        }
    }
}
