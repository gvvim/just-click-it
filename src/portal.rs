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
use gstreamer_app::{AppSink, AppSinkCallbacks};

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
    frame: Arc<Mutex<Option<Frame>>>,
    pipeline: gst::Pipeline,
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
                SelectDevicesOptions::default().set_devices(DeviceType::KEYBOARD | DeviceType::POINTER),
            )
            .await?;
        screencast
            .select_sources(&session, SelectSourcesOptions::default().set_sources(SourceType::MONITOR))
            .await?;
        let response = remote.start(&session, None, Default::default()).await?.response()?;
        let input = response.streams().first().cloned().context("no input stream")?;
        let (ix, iy) = input.position().unwrap_or((0, 0));

        let frame = Arc::new(Mutex::new(None));
        let pipeline = start_capture(&fd, stream.pipe_wire_node_id(), frame.clone())?;
        Ok(Self {
            remote,
            session,
            input_stream: input.pipe_wire_node_id(),
            input_origin: (ix as f64, iy as f64),
            offset: Mutex::new((0.0, 0.0)),
            capture,
            size: (w.max(0) as u32, h.max(0) as u32),
            frame,
            pipeline,
            _fd: fd,
        })
    }

    pub fn with_frame<T>(&self, f: impl FnOnce(&Frame) -> T) -> Option<T> {
        self.frame.lock().unwrap().as_ref().map(f)
    }

    pub async fn move_to(&self, x: f64, y: f64) -> Result<()> {
        let (ox, oy) = *self.offset.lock().unwrap();
        let (x, y) = (x + ox - self.input_origin.0, y + oy - self.input_origin.1);
        Ok(self
            .remote
            .notify_pointer_motion_absolute(&self.session, self.input_stream, x, y, Default::default())
            .await?)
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
        let _ = self.pipeline.set_state(gst::State::Null);
        let _ = self.session.close().await;
        let _ = self.capture.close().await;
    }
}

fn state(pressed: bool) -> KeyState {
    if pressed { KeyState::Pressed } else { KeyState::Released }
}

fn start_capture(fd: &OwnedFd, node: u32, out: Arc<Mutex<Option<Frame>>>) -> Result<gst::Pipeline> {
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
    sink.set_callbacks(
        AppSinkCallbacks::builder()
            .new_sample(move |sink| {
                let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                let s = sample.caps().and_then(|c| c.structure(0).map(|s| s.to_owned()));
                let (Some(s), Some(buf)) = (s, sample.buffer()) else {
                    return Ok(gst::FlowSuccess::Ok);
                };
                let w = s.get::<i32>("width").unwrap_or(0) as u32;
                let h = s.get::<i32>("height").unwrap_or(0) as u32;
                let map = buf.map_readable().map_err(|_| gst::FlowError::Error)?;
                let stride = map.len() / h.max(1) as usize;
                let mut rgba = Vec::with_capacity((w * h * 4) as usize);
                for row in map.chunks(stride).take(h as usize) {
                    rgba.extend_from_slice(&row[..(w * 4) as usize]);
                }
                *out.lock().unwrap() = Some(Frame { width: w, height: h, rgba });
                Ok(gst::FlowSuccess::Ok)
            })
            .build(),
    );
    pipeline.set_state(gst::State::Playing)?;
    Ok(pipeline)
}
