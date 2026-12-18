//! State shared by the tray and every MCP session: the targeted window and its overlay.

use std::sync::Arc;
use std::time::Duration;

use image::{Rgba, RgbaImage, imageops};
use rmcp::model::ErrorData;
use tokio::sync::{Mutex, MutexGuard, watch};

use crate::kwin;
use crate::overlay::{Cmd, Overlay};
use crate::portal::Target;

pub const NO_TARGET: &str =
    "No window is targeted. Ask the user to choose one from the just-click-it tray icon (Target a window...).";

/// A temporary access token, kept in memory only.
pub struct Token {
    pub value: String,
    pub expires: Option<std::time::SystemTime>,
    /// Changes with every new token, so sessions authorized with an old one are locked again.
    pub generation: u64,
}

pub struct App {
    pub token: std::sync::Mutex<Option<Token>>,
    pub target: Mutex<Option<Target>>,
    pub overlay: Overlay,
    pub settings: watch::Sender<crate::settings::Settings>,
    cursor: Mutex<Option<(f64, f64)>>,
    tracker: Option<kwin::Tracker>,
    /// Whether the capture includes the window's decorations; None when its position is unknown.
    deco: std::sync::Mutex<Option<bool>>,
    /// True while a window is targeted, for the tray.
    pub targeting: watch::Sender<bool>,
}

impl App {
    pub async fn new(settings: crate::settings::Settings) -> Arc<Self> {
        let tracker = match kwin::Tracker::start().await {
            Ok(t) => Some(t),
            Err(e) => {
                eprintln!("just-click-it: no window geometry from KWin, input and overlay disabled: {e}");
                None
            }
        };
        let app = Arc::new(Self {
            target: Mutex::new(None),
            overlay: Overlay::start(settings.color),
            settings: watch::channel(settings).0,
            token: std::sync::Mutex::new(None),
            cursor: Mutex::new(None),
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

    pub async fn delay(&self) {
        let ms = self.settings.borrow().delay_ms;
        if ms > 0 {
            tokio::time::sleep(Duration::from_millis(ms.into())).await;
        }
    }

    pub async fn move_cursor(&self, x: f64, y: f64, animate: bool) {
        let mut cursor = self.cursor.lock().await;
        if let Some((sx, sy)) = *cursor {
            let distance = (x - sx).hypot(y - sy);
            if animate && self.settings.borrow().smooth && distance > 3.0 {
                let steps = (distance.sqrt() * 0.5).clamp(5.0, 16.0) as u32;
                let start = tokio::time::Instant::now();
                for i in 1..steps {
                    let t = i as f64 / steps as f64;
                    let f = t * t * (3.0 - 2.0 * t);
                    self.overlay.send(Cmd::Cursor(sx + (x - sx) * f, sy + (y - sy) * f));
                    tokio::time::sleep_until(start + Duration::from_millis(16 * i as u64)).await;
                }
            }
        }
        self.overlay.send(Cmd::Cursor(x, y));
        *cursor = Some((x, y));
    }

    pub async fn stop(&self) {
        if let Some(t) = self.target.lock().await.take() {
            t.close().await;
        }
        *self.deco.lock().unwrap() = None;
        if let Some(tr) = &self.tracker {
            tr.stop().await;
        }
        *self.cursor.lock().await = None;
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

    /// The generation of the current token, if one is set and not expired.
    pub fn valid_token(&self) -> Option<u64> {
        let mut token = self.token.lock().unwrap();
        if token.as_ref().is_some_and(|t| t.expires.is_some_and(|e| e <= std::time::SystemTime::now())) {
            *token = None;
        }
        token.as_ref().map(|t| t.generation)
    }

    /// Checks a token an agent presents; returns its generation when it matches.
    pub fn check_token(&self, presented: &str) -> Option<u64> {
        let generation = self.valid_token()?;
        let token = self.token.lock().unwrap();
        let value = token.as_ref()?.value.as_bytes();
        let presented = presented.trim().as_bytes();
        // Constant-time compare.
        let same = value.len() == presented.len() && value.iter().zip(presented).fold(0, |d, (a, b)| d | (a ^ b)) == 0;
        same.then_some(generation)
    }

    /// Where the user's pointer is now, to put it back after pointer input.
    pub async fn user_cursor(&self) -> Option<(f64, f64)> {
        self.tracker.as_ref()?.cursor().await.ok().flatten()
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
        self.delay().await;
        let guard = self.target.lock().await;
        let Some(t) = guard.as_ref() else {
            return Err(ErrorData::internal_error(NO_TARGET, None));
        };
        if let Some(tr) = &self.tracker {
            tr.activate().await.map_err(|e| ErrorData::internal_error(e.to_string(), None))?;
        }
        let r = self
            .window_rect()
            .ok_or_else(|| ErrorData::internal_error("Could not find where the window is on screen.", None))?;
        *t.offset.lock().unwrap() = (r.x, r.y);
        Ok(guard)
    }
}

impl App {
    /// The window as an image in its logical size, with its open popups pasted on top from the
    /// workspace capture. The canvas grows right and down to fit popups that reach past the window.
    pub fn compose(&self, t: &Target) -> Option<RgbaImage> {
        let f = t.with_frame(|f| RgbaImage::from_raw(f.width, f.height, f.rgba.clone()))??;
        let (w, h) = self.logical_size(t).unwrap_or(f.dimensions());
        let base = if (w, h) != f.dimensions() { imageops::resize(&f, w, h, imageops::FilterType::Triangle) } else { f };
        let (Some(win), Some(tr)) = (self.window_rect(), self.tracker.as_ref()) else { return Some(base) };
        let popups = tr.popups();
        if popups.is_empty() {
            return Some(base);
        }
        let screen = t.screen.latest()?;
        let scale = t.screen_size.filter(|s| s.0 > 0).map_or(1.0, |s| screen.width as f64 / s.0 as f64);
        let shot = RgbaImage::from_raw(screen.width, screen.height, screen.rgba.clone())?;

        let right = popups.iter().map(|p| p.x + p.w - win.x).fold(w as f64, f64::max);
        let bottom = popups.iter().map(|p| p.y + p.h - win.y).fold(h as f64, f64::max);
        let mut canvas = RgbaImage::from_pixel(right.ceil() as u32, bottom.ceil() as u32, Rgba([0, 0, 0, 255]));
        imageops::overlay(&mut canvas, &base, 0, 0);
        for p in popups {
            let sx = ((p.x - t.screen_origin.0) * scale).round().max(0.0) as u32;
            let sy = ((p.y - t.screen_origin.1) * scale).round().max(0.0) as u32;
            let sw = ((p.w * scale).round() as u32).min(shot.width().saturating_sub(sx));
            let sh = ((p.h * scale).round() as u32).min(shot.height().saturating_sub(sy));
            if sw == 0 || sh == 0 {
                continue;
            }
            let cut = imageops::crop_imm(&shot, sx, sy, sw, sh).to_image();
            let cut = imageops::resize(&cut, p.w.round().max(1.0) as u32, p.h.round().max(1.0) as u32, imageops::FilterType::Triangle);
            imageops::overlay(&mut canvas, &cut, (p.x - win.x).round() as i64, (p.y - win.y).round() as i64);
        }
        Some(canvas)
    }
}

fn visible_rect(info: &kwin::WindowInfo, deco: bool) -> Option<kwin::Rect> {
    (!info.minimized).then_some(if deco { info.frame } else { info.client })
}
