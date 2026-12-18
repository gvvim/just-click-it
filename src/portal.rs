//! Window capture and input through xdg-desktop-portal (RemoteDesktop + ScreenCast).
//! The target application is never touched: frames come from the compositor's
//! screen cast of the chosen window and input is injected by the compositor.

use std::os::fd::{AsRawFd, OwnedFd};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, anyhow};
use ashpd::desktop::Session;
use ashpd::desktop::remote_desktop::{Axis, DeviceType, KeyState, RemoteDesktop, SelectDevicesOptions};
use ashpd::desktop::screencast::{CursorMode, Screencast, SelectSourcesOptions, SourceType};
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app::AppSink;

pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

pub struct Target {
    remote: RemoteDesktop,
    session: Session<RemoteDesktop>,
    /// The remote desktop session's own stream, covering the whole workspace.
    input_stream: u32,
    input_origin: (f64, f64),
    /// Window position on screen; input coordinates are relative to it.
    pub offset: Mutex<(f64, f64)>,
    capture: Session<Screencast>,
    /// Logical size of the window: the coordinate space for input.
    pub size: (u32, u32),
    window: Capture,
    /// The whole workspace, from the remote desktop session; popups are cut out of it.
    pub screen: Capture,
    /// Logical size of the workspace stream, when the portal says.
    pub screen_size: Option<(u32, u32)>,
    pub screen_origin: (f64, f64),
}

/// A PipeWire stream whose newest frame is copied out only when asked for.
pub struct Capture {
    pipeline: gst::Pipeline,
    sink: AppSink,
    last: Mutex<Option<Arc<Frame>>>,
    _fd: OwnedFd,
}

pub const BTN_LEFT: i32 = 0x110;
pub const BTN_RIGHT: i32 = 0x111;
pub const BTN_MIDDLE: i32 = 0x112;

impl Target {
    /// Shows the system window picker for the capture, then asks for input permission.
    /// KDE shares the whole workspace when both are asked in one session, so they are separate.
    pub async fn pick() -> Result<Self> {
        let screencast = Screencast::new().await?;
        let capture = screencast.create_session(Default::default()).await?;
        screencast
            .select_sources(
                &capture,
                SelectSourcesOptions::default()
                    .set_sources(SourceType::WINDOW)
                    .set_multiple(false)
                    .set_cursor_mode(CursorMode::EMBEDDED),
            )
            .await?;
        let response = screencast.start(&capture, None, Default::default()).await?.response()?;
        let stream = response.streams().first().cloned().context("no window was shared")?;
        let (w, h) = stream.size().unwrap_or((0, 0));
        let fd = screencast.open_pipe_wire_remote(&capture, Default::default()).await?;

        let remote = RemoteDesktop::new().await?;
        let session = remote.create_session(Default::default()).await?;
        remote
            .select_devices(
                &session,
                SelectDevicesOptions::default().set_devices(DeviceType::KEYBOARD | DeviceType::POINTER | DeviceType::TOUCHSCREEN),
            )
            .await?;
        screencast
            .select_sources(&session, SelectSourcesOptions::default().set_sources(SourceType::MONITOR))
            .await?;
        let response = remote.start(&session, None, Default::default()).await?.response()?;
        let input = response.streams().first().cloned().context("no input stream")?;
        let (ix, iy) = input.position().unwrap_or((0, 0));
        let screen_fd = screencast.open_pipe_wire_remote(&session, Default::default()).await?;

        Ok(Self {
            window: Capture::start(fd, stream.pipe_wire_node_id())?,
            screen: Capture::start(screen_fd, input.pipe_wire_node_id())?,
            screen_size: input.size().map(|(w, h)| (w.max(0) as u32, h.max(0) as u32)),
            screen_origin: (ix as f64, iy as f64),
            remote,
            session,
            input_stream: input.pipe_wire_node_id(),
            input_origin: (ix as f64, iy as f64),
            offset: Mutex::new((0.0, 0.0)),
            capture,
            size: (w.max(0) as u32, h.max(0) as u32),
        })
    }

    pub fn with_frame<T>(&self, f: impl FnOnce(&Frame) -> T) -> Option<T> {
        self.window.latest().as_deref().map(f)
    }

    /// Window coordinates to coordinates in the input stream.
    fn to_stream(&self, x: f64, y: f64) -> (f64, f64) {
        let (ox, oy) = *self.offset.lock().unwrap();
        (x + ox - self.input_origin.0, y + oy - self.input_origin.1)
    }

    pub async fn move_to(&self, x: f64, y: f64) -> Result<()> {
        let (x, y) = self.to_stream(x, y);
        Ok(self
            .remote
            .notify_pointer_motion_absolute(&self.session, self.input_stream, x, y, Default::default())
            .await?)
    }

    /// Moves the pointer to a point on screen, in screen coordinates.
    pub async fn move_to_screen(&self, x: f64, y: f64) -> Result<()> {
        let (x, y) = (x - self.input_origin.0, y - self.input_origin.1);
        Ok(self
            .remote
            .notify_pointer_motion_absolute(&self.session, self.input_stream, x, y, Default::default())
            .await?)
    }

    pub async fn touch_down(&self, x: f64, y: f64) -> Result<()> {
        let (x, y) = self.to_stream(x, y);
        Ok(self
            .remote
            .notify_touch_down(&self.session, self.input_stream, 0, x, y, Default::default())
            .await?)
    }

    pub async fn touch_move(&self, x: f64, y: f64) -> Result<()> {
        let (x, y) = self.to_stream(x, y);
        Ok(self
            .remote
            .notify_touch_motion(&self.session, self.input_stream, 0, x, y, Default::default())
            .await?)
    }

    pub async fn touch_up(&self) -> Result<()> {
        Ok(self.remote.notify_touch_up(&self.session, 0, Default::default()).await?)
    }

    pub async fn button(&self, button: i32, pressed: bool) -> Result<()> {
        Ok(self
            .remote
            .notify_pointer_button(&self.session, button, state(pressed), Default::default())
            .await?)
    }

    pub async fn scroll(&self, steps: i32, horizontal: bool) -> Result<()> {
        let axis = if horizontal { Axis::Horizontal } else { Axis::Vertical };
        Ok(self
            .remote
            .notify_pointer_axis_discrete(&self.session, axis, steps, Default::default())
            .await?)
    }

    pub async fn key(&self, keysym: i32, pressed: bool) -> Result<()> {
        Ok(self
            .remote
            .notify_keyboard_keysym(&self.session, keysym, state(pressed), Default::default())
            .await?)
    }

    pub async fn close(self) {
        let _ = self.window.pipeline.set_state(gst::State::Null);
        let _ = self.screen.pipeline.set_state(gst::State::Null);
        let _ = self.session.close().await;
        let _ = self.capture.close().await;
    }
}

fn state(pressed: bool) -> KeyState {
    if pressed { KeyState::Pressed } else { KeyState::Released }
}

impl Capture {
    fn start(fd: OwnedFd, node: u32) -> Result<Self> {
        gst::init()?;
        let desc = format!(
            "pipewiresrc fd={} path={} always-copy=true ! videoconvert ! \
             video/x-raw,format=RGBA ! appsink name=sink max-buffers=1 drop=true sync=false",
            fd.as_raw_fd(),
            node
        );
        let pipeline = gst::parse::launch(&desc)?
            .downcast::<gst::Pipeline>()
            .map_err(|_| anyhow!("not a pipeline"))?;
        let sink = pipeline
            .by_name("sink")
            .context("no appsink")?
            .downcast::<AppSink>()
            .map_err(|_| anyhow!("not an appsink"))?;
        pipeline.set_state(gst::State::Playing)?;
        Ok(Self { pipeline, sink, last: Mutex::new(None), _fd: fd })
    }

    /// The newest frame, or the last one seen if nothing changed since.
    pub fn latest(&self) -> Option<Arc<Frame>> {
        let mut last = self.last.lock().unwrap();
        if let Some(sample) = self.sink.try_pull_sample(gst::ClockTime::ZERO) {
            if let Some(f) = to_frame(&sample) {
                *last = Some(Arc::new(f));
            }
        }
        last.clone()
    }
}

fn to_frame(sample: &gst::Sample) -> Option<Frame> {
    let s = sample.caps()?.structure(0)?.to_owned();
    let w = s.get::<i32>("width").ok()? as u32;
    let h = s.get::<i32>("height").ok()? as u32;
    let map = sample.buffer()?.map_readable().ok()?;
    let stride = map.len() / h.max(1) as usize;
    let mut rgba = Vec::with_capacity((w * h * 4) as usize);
    for row in map.chunks(stride).take(h as usize) {
        rgba.extend_from_slice(&row[..(w * 4) as usize]);
    }
    Some(Frame { width: w, height: h, rgba })
}
