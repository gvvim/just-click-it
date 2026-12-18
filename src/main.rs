mod app;
mod keys;
mod kwin;
mod overlay;
mod tray;
mod grid;
mod portal;

use std::io::Cursor;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use rmcp::handler::server::{router::tool::ToolRouter, wrapper::Parameters};
use rmcp::model::{CallToolResult, ContentBlock as Content, ErrorData};
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager};
use rmcp::{ServerHandler, tool, tool_handler, tool_router};
use schemars::JsonSchema;
use serde::Deserialize;

use app::{App, NO_TARGET};
use overlay::Cmd;

type ToolResult = Result<CallToolResult, ErrorData>;

#[derive(Clone)]
struct Server {
    app: Arc<App>,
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
const KEY_GAP: Duration = Duration::from_millis(6);

impl Server {
    fn new(app: Arc<App>) -> Self {
        Self { app, tool_router: Self::tool_router() }
    }
}

macro_rules! target {
    ($self:ident) => {
        $self.app.target_for_input().await?
    };
}

#[tool_router]
impl Server {
    #[tool(description = "Screenshot of the window. Pixel coordinates in the image are the coordinates for click, drag, scroll and move. A grid labels x along the top and y along the left. Take a new one after anything that may move or resize content, since old coordinates go stale.")]
    async fn screenshot(&self, Parameters(a): Parameters<ScreenshotArgs>) -> ToolResult {
        let guard = self.app.target.lock().await;
        let t = guard.as_ref().ok_or_else(|| err(NO_TARGET))?;
        let mut img = None;
        for _ in 0..50 {
            img = self.app.compose(t);
            if img.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let mut img = img.ok_or_else(|| err("no frame from the window yet"))?;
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
        self.app.overlay.send(Cmd::Cursor(a.x, a.y));
        tokio::time::sleep(PAUSE).await;
        for _ in 0..a.count.unwrap_or(1).clamp(1, 3) {
            t.button(button, true).await.map_err(err)?;
            t.button(button, false).await.map_err(err)?;
            self.app.overlay.send(Cmd::Click);
            tokio::time::sleep(PAUSE).await;
        }
        ok(format!("Clicked at {}, {}.", a.x, a.y))
    }

    #[tool(description = "Move the pointer without clicking, for hover effects.")]
    async fn move_pointer(&self, Parameters(a): Parameters<PointArgs>) -> ToolResult {
        let guard = target!(self);
        guard.as_ref().unwrap().move_to(a.x, a.y).await.map_err(err)?;
        self.app.overlay.send(Cmd::Cursor(a.x, a.y));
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
            self.app.overlay.send(Cmd::Cursor(x, y));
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
        self.app.overlay.send(Cmd::Cursor(a.x, a.y));
        tokio::time::sleep(PAUSE).await;
        t.scroll(a.steps, a.horizontal.unwrap_or(false)).await.map_err(err)?;
        ok("Scrolled.")
    }

    #[tool(description = "Type text into the focused field. Click the field first if needed.")]
    async fn type_text(&self, Parameters(a): Parameters<TypeArgs>) -> ToolResult {
        let guard = target!(self);
        let t = guard.as_ref().unwrap();
        self.app.overlay.send(Cmd::Keys(typed_label(&a.text)));
        for c in a.text.chars() {
            let (sym, shift) = keys::char_keystroke(c);
            if shift {
                t.key(keys::SHIFT, true).await.map_err(err)?;
                tokio::time::sleep(KEY_GAP).await;
            }
            t.key(sym, true).await.map_err(err)?;
            tokio::time::sleep(KEY_GAP).await;
            t.key(sym, false).await.map_err(err)?;
            if shift {
                tokio::time::sleep(KEY_GAP).await;
                t.key(keys::SHIFT, false).await.map_err(err)?;
            }
            tokio::time::sleep(KEY_GAP).await;
        }
        ok("Typed.")
    }

    #[tool(description = "Press a key or key combination, like \"enter\", \"ctrl+s\", \"shift+tab\", \"f5\".")]
    async fn press_keys(&self, Parameters(a): Parameters<KeysArgs>) -> ToolResult {
        let syms = keys::parse_combo(&a.keys).map_err(|e| ErrorData::invalid_params(e.to_string(), None))?;
        let guard = target!(self);
        let t = guard.as_ref().unwrap();
        self.app.overlay.send(Cmd::Keys(keys::combo_label(&a.keys)));
        for &s in &syms {
            t.key(s, true).await.map_err(err)?;
            tokio::time::sleep(KEY_GAP).await;
        }
        for &s in syms.iter().rev() {
            t.key(s, false).await.map_err(err)?;
            tokio::time::sleep(KEY_GAP).await;
        }
        ok(format!("Pressed {}.", a.keys))
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for Server {}

fn typed_label(text: &str) -> String {
    let one_line = text.replace('\n', " \u{21b5} ");
    if one_line.chars().count() > 40 {
        format!("{}\u{2026}", one_line.chars().take(40).collect::<String>())
    } else {
        one_line
    }
}

const DEFAULT_PORT: u16 = 7457;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let port = std::env::args()
        .skip_while(|a| a != "--port")
        .nth(1)
        .map(|p| p.parse::<u16>())
        .transpose()?
        .unwrap_or(DEFAULT_PORT);
    let address = format!("http://127.0.0.1:{port}/mcp");
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port)).await?;

    let app = App::new().await;
    let factory_app = app.clone();
    let mcp = StreamableHttpService::new(
        move || Ok(Server::new(factory_app.clone())),
        Arc::new(LocalSessionManager::default()),
        StreamableHttpServerConfig::default(),
    );
    let router = axum::Router::new().nest_service("/mcp", mcp);
    tokio::spawn(async move {
        if let Err(e) = axum::serve(listener, router).await {
            eprintln!("just-click-it: MCP server stopped: {e}");
        }
    });

    let (tx, mut actions) = tokio::sync::mpsc::unbounded_channel();
    let tray = tray::spawn(address.clone(), tx).await?;
    let mut targeting = app.targeting.subscribe();
    eprintln!("just-click-it: MCP at {address}");

    loop {
        tokio::select! {
            Some(action) = actions.recv() => match action {
                tray::Action::Target => {
                    let app = app.clone();
                    tokio::spawn(async move {
                        if let Err(e) = app.pick().await {
                            eprintln!("just-click-it: no window targeted: {e}");
                        }
                    });
                }
                tray::Action::Stop => app.stop().await,
                tray::Action::Quit => break,
            },
            Ok(()) = targeting.changed() => {
                let on = *targeting.borrow_and_update();
                tray.set_targeting(on).await;
            }
            _ = tokio::signal::ctrl_c() => break,
        }
    }
    app.shutdown().await;
    Ok(())
}
