mod keys;
mod kwin;
mod overlay;
mod grid;
mod portal;

use std::io::Cursor;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use image::{RgbaImage, imageops};
use rmcp::handler::server::{router::tool::ToolRouter, wrapper::Parameters};
use rmcp::model::{CallToolResult, ContentBlock as Content, ErrorData};
use rmcp::{ServerHandler, ServiceExt, tool, tool_handler, tool_router};
use schemars::JsonSchema;
use serde::Deserialize;
use tokio::sync::Mutex;

use overlay::{Cmd, Overlay};
use portal::Target;

type ToolResult = Result<CallToolResult, ErrorData>;

#[derive(Clone)]
struct Server {
    target: Arc<Mutex<Option<Target>>>,
    overlay: Overlay,
    tracker: Option<kwin::Tracker>,
    /// KWin id of the shared window and whether the capture includes its decorations.
    window: Arc<std::sync::Mutex<Option<(String, bool)>>>,
    tool_router: ToolRouter<Self>,
}

#[derive(Deserialize, JsonSchema)]
struct ScreenshotArgs {
    /// Draw a labelled coordinate grid over the image (default true).
    grid: Option<bool>,
    /// Grid spacing in pixels (default 100).
    grid_step: Option<u32>,
}

#[derive(Deserialize, JsonSchema)]
struct ClickArgs {
    /// X in window coordinates, as shown on the screenshot.
    x: f64,
    /// Y in window coordinates, as shown on the screenshot.
    y: f64,
    /// left, right or middle (default left).
    button: Option<String>,
    /// Number of clicks, 2 for a double click (default 1).
    count: Option<u32>,
}

#[derive(Deserialize, JsonSchema)]
struct PointArgs {
    x: f64,
    y: f64,
}

#[derive(Deserialize, JsonSchema)]
struct DragArgs {
    from_x: f64,
    from_y: f64,
    to_x: f64,
    to_y: f64,
}

#[derive(Deserialize, JsonSchema)]
struct ScrollArgs {
    /// Where to scroll, in window coordinates.
    x: f64,
    y: f64,
    /// Wheel steps: positive scrolls down (or right), negative up (or left).
    steps: i32,
    /// Scroll sideways instead.
    horizontal: Option<bool>,
}

#[derive(Deserialize, JsonSchema)]
struct TypeArgs {
    /// Text to type, character by character.
    text: String,
}

#[derive(Deserialize, JsonSchema)]
struct KeysArgs {
    /// Key or combination, like "enter", "ctrl+s", "alt+f4", "shift+tab".
    keys: String,
}

fn err(e: impl std::fmt::Display) -> ErrorData {
    ErrorData::internal_error(e.to_string(), None)
}

fn ok(text: impl Into<String>) -> ToolResult {
    Ok(CallToolResult::success(vec![Content::text(text.into())]))
}

const PAUSE: Duration = Duration::from_millis(30);

impl Server {
    async fn new() -> Self {
        let tracker = match kwin::Tracker::start().await {
            Ok(t) => Some(t),
            Err(e) => {
                eprintln!("just-click-it: no window geometry from KWin, overlay disabled: {e}");
                None
            }
        };
        let server = Self {
            target: Arc::new(Mutex::new(None)),
            overlay: Overlay::start(),
            tracker,
            window: Arc::new(std::sync::Mutex::new(None)),
            tool_router: Self::tool_router(),
        };
        if let Some(t) = &server.tracker {
            let (window, overlay) = (server.window.clone(), server.overlay.clone());
            t.on_change(Box::new(move |info| {
                if let Some((id, deco)) = window.lock().unwrap().as_ref() {
                    if *id == info.id {
                        overlay.send(Cmd::Rect(visible_rect(info, *deco)));
                    }
                }
            }));
        }
        server
    }

    /// The shared window's rectangle on screen, if known.
    fn window_rect(&self) -> Option<kwin::Rect> {
        let (id, deco) = self.window.lock().unwrap().clone()?;
        let info = self.tracker.as_ref()?.get(&id)?;
        Some(if deco { info.frame } else { info.client })
    }

    /// Input goes to the window's current position on screen.
    async fn target_at_window(&self) -> Result<tokio::sync::MutexGuard<'_, Option<Target>>, ErrorData> {
        let guard = self.target.lock().await;
        let Some(t) = guard.as_ref() else {
            return Err(err("No window selected yet. Ask the user to pick one in the window picker, or call select_window."));
        };
        let r = self.window_rect().ok_or_else(|| err("Could not find where the window is on screen."))?;
        *t.offset.lock().unwrap() = (r.x, r.y);
        Ok(guard)
    }

    /// Size of the coordinate space for input: the window's logical size.
    fn logical_size(&self, t: &Target) -> Option<(u32, u32)> {
        if let Some(r) = self.window_rect() {
            return Some((r.w.round() as u32, r.h.round() as u32));
        }
        if t.size.0 > 0 && t.size.1 > 0 {
            return Some(t.size);
        }
        t.with_frame(|f| (f.width, f.height))
    }

    async fn identify_window(&self) {
        *self.window.lock().unwrap() = None;
        self.overlay.send(Cmd::Rect(None));
        let Some(tracker) = &self.tracker else { return };
        for _ in 0..50 {
            let size = self.target.lock().await.as_ref().and_then(|t| t.with_frame(|f| (f.width, f.height)));
            if let Some((fw, fh)) = size {
                if let Some((info, deco)) = tracker.find_by_frame_size(fw, fh) {
                    self.overlay.send(Cmd::Rect(visible_rect(&info, deco)));
                    *self.window.lock().unwrap() = Some((info.id, deco));
                }
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    async fn pick(&self) -> anyhow::Result<(u32, u32)> {
        if let Some(old) = self.target.lock().await.take() {
            old.close().await;
        }
        let t = Target::pick().await?;
        let size = t.size;
        *self.target.lock().await = Some(t);
        self.identify_window().await;
        let target = self.target.lock().await;
        Ok(target.as_ref().and_then(|t| self.logical_size(t)).unwrap_or(size))
    }
}

macro_rules! target {
    ($self:ident) => {
        $self.target_at_window().await?
    };
}

#[tool_router]
impl Server {
    #[tool(description = "Ask the user to pick the window to work with (opens the system picker). Only needed to switch windows or if the first pick was cancelled.")]
    async fn select_window(&self) -> ToolResult {
        let (w, h) = self.pick().await.map_err(err)?;
        ok(format!("Window selected, {w}x{h}."))
    }

    #[tool(description = "Screenshot of the window. Pixel coordinates in the image are the coordinates for click, drag, scroll and move. A grid labels x along the top and y along the left.")]
    async fn screenshot(&self, Parameters(a): Parameters<ScreenshotArgs>) -> ToolResult {
        let guard = self.target.lock().await;
        let t = guard.as_ref().ok_or_else(|| err("No window selected yet. Ask the user to pick one, or call select_window."))?;
        let mut img = None;
        for _ in 0..50 {
            img = t.with_frame(|f| RgbaImage::from_raw(f.width, f.height, f.rgba.clone()));
            if img.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let mut img = img.flatten().ok_or_else(|| err("no frame from the window yet"))?;
        let (w, h) = self.logical_size(t).unwrap_or((0, 0));
        if w > 0 && h > 0 && (w, h) != img.dimensions() {
            img = imageops::resize(&img, w, h, imageops::FilterType::Triangle);
        }
        if a.grid.unwrap_or(true) {
            grid::draw_grid(&mut img, a.grid_step.unwrap_or(100).max(20));
        }
        let mut png = Vec::new();
        img.write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png).map_err(err)?;
        let data = base64::engine::general_purpose::STANDARD.encode(png);
        Ok(CallToolResult::success(vec![
            Content::image(data, "image/png"),
            Content::text(format!("Window is {}x{}.", img.width(), img.height())),
        ]))
    }

    #[tool(description = "Click at a point in the window.")]
    async fn click(&self, Parameters(a): Parameters<ClickArgs>) -> ToolResult {
        let button = match a.button.as_deref().unwrap_or("left") {
            "left" => portal::BTN_LEFT,
            "right" => portal::BTN_RIGHT,
            "middle" => portal::BTN_MIDDLE,
            b => return Err(ErrorData::invalid_params(format!("unknown button {b}"), None)),
        };
        let guard = target!(self);
        let t = guard.as_ref().unwrap();
        t.move_to(a.x, a.y).await.map_err(err)?;
        self.overlay.send(Cmd::Cursor(a.x, a.y));
        tokio::time::sleep(PAUSE).await;
        for _ in 0..a.count.unwrap_or(1).clamp(1, 3) {
            t.button(button, true).await.map_err(err)?;
            t.button(button, false).await.map_err(err)?;
            self.overlay.send(Cmd::Click);
            tokio::time::sleep(PAUSE).await;
        }
        ok(format!("Clicked at {}, {}.", a.x, a.y))
    }

    #[tool(description = "Move the pointer without clicking, for hover effects.")]
    async fn move_pointer(&self, Parameters(a): Parameters<PointArgs>) -> ToolResult {
        let guard = target!(self);
        guard.as_ref().unwrap().move_to(a.x, a.y).await.map_err(err)?;
        self.overlay.send(Cmd::Cursor(a.x, a.y));
        ok("Moved.")
    }

    #[tool(description = "Press the left button at one point, move to another and release.")]
    async fn drag(&self, Parameters(a): Parameters<DragArgs>) -> ToolResult {
        let guard = target!(self);
        let t = guard.as_ref().unwrap();
        t.move_to(a.from_x, a.from_y).await.map_err(err)?;
        tokio::time::sleep(PAUSE).await;
        t.button(portal::BTN_LEFT, true).await.map_err(err)?;
        for i in 1..=10 {
            let f = i as f64 / 10.0;
            let (x, y) = (a.from_x + (a.to_x - a.from_x) * f, a.from_y + (a.to_y - a.from_y) * f);
            t.move_to(x, y).await.map_err(err)?;
            self.overlay.send(Cmd::Cursor(x, y));
            tokio::time::sleep(PAUSE).await;
        }
        t.button(portal::BTN_LEFT, false).await.map_err(err)?;
        ok("Dragged.")
    }

    #[tool(description = "Scroll the mouse wheel over a point.")]
    async fn scroll(&self, Parameters(a): Parameters<ScrollArgs>) -> ToolResult {
        let guard = target!(self);
        let t = guard.as_ref().unwrap();
        t.move_to(a.x, a.y).await.map_err(err)?;
        self.overlay.send(Cmd::Cursor(a.x, a.y));
        tokio::time::sleep(PAUSE).await;
        t.scroll(a.steps, a.horizontal.unwrap_or(false)).await.map_err(err)?;
        ok("Scrolled.")
    }

    #[tool(description = "Type text into the focused field. Click the field first if needed.")]
    async fn type_text(&self, Parameters(a): Parameters<TypeArgs>) -> ToolResult {
        let guard = target!(self);
        let t = guard.as_ref().unwrap();
        self.overlay.send(Cmd::Keys(typed_label(&a.text)));
        for c in a.text.chars() {
            let sym = keys::char_keysym(c);
            t.key(sym, true).await.map_err(err)?;
            t.key(sym, false).await.map_err(err)?;
            tokio::time::sleep(Duration::from_millis(8)).await;
        }
        ok("Typed.")
    }

    #[tool(description = "Press a key or key combination, like \"enter\", \"ctrl+s\", \"shift+tab\", \"f5\".")]
    async fn press_keys(&self, Parameters(a): Parameters<KeysArgs>) -> ToolResult {
        let syms = keys::parse_combo(&a.keys).map_err(|e| ErrorData::invalid_params(e.to_string(), None))?;
        let guard = target!(self);
        let t = guard.as_ref().unwrap();
        self.overlay.send(Cmd::Keys(keys::combo_label(&a.keys)));
        for &s in &syms {
            t.key(s, true).await.map_err(err)?;
        }
        for &s in syms.iter().rev() {
            t.key(s, false).await.map_err(err)?;
        }
        ok(format!("Pressed {}.", a.keys))
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for Server {}

fn visible_rect(info: &kwin::WindowInfo, deco: bool) -> Option<kwin::Rect> {
    (!info.minimized).then_some(if deco { info.frame } else { info.client })
}

fn typed_label(text: &str) -> String {
    let one_line = text.replace('\n', " \u{21b5} ");
    if one_line.chars().count() > 40 {
        format!("{}\u{2026}", one_line.chars().take(40).collect::<String>())
    } else {
        one_line
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let server = Server::new().await;
    let picker = server.clone();
    tokio::spawn(async move {
        if let Err(e) = picker.pick().await {
            eprintln!("just-click-it: window not selected: {e}");
        }
    });
    let service = server.serve(rmcp::transport::stdio()).await?;
    let tracker = service.service().tracker.clone();
    service.waiting().await?;
    if let Some(t) = tracker {
        t.stop().await;
    }
    Ok(())
}
