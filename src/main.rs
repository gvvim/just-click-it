mod keys;
mod overlay;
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

use portal::Target;

type ToolResult = Result<CallToolResult, ErrorData>;

#[derive(Clone)]
struct Server {
    target: Arc<Mutex<Option<Target>>>,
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
    fn new() -> Self {
        Self { target: Arc::new(Mutex::new(None)), tool_router: Self::tool_router() }
    }

    async fn pick(&self) -> anyhow::Result<(u32, u32)> {
        if let Some(old) = self.target.lock().await.take() {
            old.close().await;
        }
        let t = Target::pick().await?;
        let size = t.size;
        *self.target.lock().await = Some(t);
        Ok(size)
    }
}

macro_rules! target {
    ($self:ident) => {{
        let guard = $self.target.lock().await;
        if guard.is_none() {
            return Err(err("No window selected yet. Ask the user to pick one in the window picker, or call select_window."));
        }
        guard
    }};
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
        let guard = target!(self);
        let t = guard.as_ref().unwrap();
        let mut img = None;
        for _ in 0..50 {
            img = t.with_frame(|f| RgbaImage::from_raw(f.width, f.height, f.rgba.clone()));
            if img.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let mut img = img.flatten().ok_or_else(|| err("no frame from the window yet"))?;
        let (w, h) = t.size;
        if w > 0 && h > 0 && (w, h) != img.dimensions() {
            img = imageops::resize(&img, w, h, imageops::FilterType::Triangle);
        }
        if a.grid.unwrap_or(true) {
            overlay::draw_grid(&mut img, a.grid_step.unwrap_or(100).max(20));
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
        tokio::time::sleep(PAUSE).await;
        for _ in 0..a.count.unwrap_or(1).clamp(1, 3) {
            t.button(button, true).await.map_err(err)?;
            t.button(button, false).await.map_err(err)?;
            tokio::time::sleep(PAUSE).await;
        }
        ok(format!("Clicked at {}, {}.", a.x, a.y))
    }

    #[tool(description = "Move the pointer without clicking, for hover effects.")]
    async fn move_pointer(&self, Parameters(a): Parameters<PointArgs>) -> ToolResult {
        let guard = target!(self);
        guard.as_ref().unwrap().move_to(a.x, a.y).await.map_err(err)?;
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
            t.move_to(a.from_x + (a.to_x - a.from_x) * f, a.from_y + (a.to_y - a.from_y) * f)
                .await
                .map_err(err)?;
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
        tokio::time::sleep(PAUSE).await;
        t.scroll(a.steps, a.horizontal.unwrap_or(false)).await.map_err(err)?;
        ok("Scrolled.")
    }

    #[tool(description = "Type text into the focused field. Click the field first if needed.")]
    async fn type_text(&self, Parameters(a): Parameters<TypeArgs>) -> ToolResult {
        let guard = target!(self);
        let t = guard.as_ref().unwrap();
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

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let server = Server::new();
    let picker = server.clone();
    tokio::spawn(async move {
        if let Err(e) = picker.pick().await {
            eprintln!("just-click-it: window not selected: {e}");
        }
    });
    let service = server.serve(rmcp::transport::stdio()).await?;
    service.waiting().await?;
    Ok(())
}
