//! State shared by the tray and every MCP session: the targeted window and its overlay.

use std::sync::Arc;
use std::time::Duration;

use rmcp::model::ErrorData;
use tokio::sync::{Mutex, MutexGuard, watch};

use crate::kwin;
use crate::overlay::{Cmd, Overlay};
use crate::portal::Target;

pub const NO_TARGET: &str =
    "No window is targeted. Ask the user to choose one from the just-click-it tray icon (Target a window...).";

pub struct App {
    pub target: Mutex<Option<Target>>,
    pub overlay: Overlay,
    tracker: Option<kwin::Tracker>,
    /// Whether the capture includes the window's decorations; None when its position is unknown.
    deco: std::sync::Mutex<Option<bool>>,
    /// True while a window is targeted, for the tray.
    pub targeting: watch::Sender<bool>,
}

impl App {
    pub async fn new() -> Arc<Self> {
        let tracker = match kwin::Tracker::start().await {
            Ok(t) => Some(t),
            Err(e) => {
                eprintln!("just-click-it: no window geometry from KWin, input and overlay disabled: {e}");
                None
            }
        };
        let app = Arc::new(Self {
            target: Mutex::new(None),
            overlay: Overlay::start(),
            tracker,
            deco: std::sync::Mutex::new(None),
            targeting: watch::channel(false).0,
        });
        if let Some(t) = &app.tracker {
            let weak = Arc::downgrade(&app);
            t.on_event(Box::new(move |event| {
                let Some(app) = weak.upgrade() else { return };
                match event {
                    kwin::Event::Changed(info) => {
                        if let Some(deco) = *app.deco.lock().unwrap() {
                            app.overlay.send(Cmd::Rect(visible_rect(info, deco)));
                        }
                    }
                    kwin::Event::Closed => {
                        tokio::spawn(async move { app.stop().await });
                    }
                }
            }));
        }
        app
    }

    /// Shows the system window picker and targets the chosen window.
    pub async fn pick(&self) -> anyhow::Result<()> {
        self.stop().await;
        let t = Target::pick().await?;
        *self.target.lock().await = Some(t);
        self.targeting.send_replace(true);
        self.identify_window().await;
        Ok(())
    }

    pub async fn stop(&self) {
        if let Some(t) = self.target.lock().await.take() {
            t.close().await;
        }
        *self.deco.lock().unwrap() = None;
        if let Some(tr) = &self.tracker {
            tr.stop().await;
        }
        self.overlay.send(Cmd::Rect(None));
        self.targeting.send_replace(false);
    }

    pub async fn shutdown(&self) {
        self.stop().await;
    }

    async fn identify_window(&self) {
        let Some(tracker) = &self.tracker else { return };
        for _ in 0..50 {
            let size = self.target.lock().await.as_ref().and_then(|t| t.with_frame(|f| (f.width, f.height)));
            if let Some((fw, fh)) = size {
                match tracker.identify(fw, fh).await {
                    Ok(Some(deco)) => {
                        *self.deco.lock().unwrap() = Some(deco);
                        if let Some(info) = tracker.followed() {
                            self.overlay.send(Cmd::Rect(visible_rect(&info, deco)));
                        }
                    }
                    Ok(None) => eprintln!("just-click-it: could not tell where the window is"),
                    Err(e) => eprintln!("just-click-it: KWin script failed: {e}"),
                }
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// The targeted window's rectangle on screen, if known.
    pub fn window_rect(&self) -> Option<kwin::Rect> {
        let deco = (*self.deco.lock().unwrap())?;
        let info = self.tracker.as_ref()?.followed()?;
        Some(if deco { info.frame } else { info.client })
    }

    /// Size of the coordinate space for input: the window's logical size.
    pub fn logical_size(&self, t: &Target) -> Option<(u32, u32)> {
        if let Some(r) = self.window_rect() {
            return Some((r.w.round() as u32, r.h.round() as u32));
        }
        if t.size.0 > 0 && t.size.1 > 0 {
            return Some(t.size);
        }
        t.with_frame(|f| (f.width, f.height))
    }

    /// The target, with input aimed at the window's current position on screen.
    pub async fn target_for_input(&self) -> Result<MutexGuard<'_, Option<Target>>, ErrorData> {
        let guard = self.target.lock().await;
        let Some(t) = guard.as_ref() else {
            return Err(ErrorData::internal_error(NO_TARGET, None));
        };
        let r = self
            .window_rect()
            .ok_or_else(|| ErrorData::internal_error("Could not find where the window is on screen.", None))?;
        *t.offset.lock().unwrap() = (r.x, r.y);
        Ok(guard)
    }
}

fn visible_rect(info: &kwin::WindowInfo, deco: bool) -> Option<kwin::Rect> {
    (!info.minimized).then_some(if deco { info.frame } else { info.client })
}
