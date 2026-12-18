//! Click-through layer-shell overlay over the shared window: a dashed border, the agent's
//! virtual cursor, and the keys it presses in the bottom right corner.

use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use smithay_client_toolkit::compositor::{CompositorHandler, CompositorState, Region};
use smithay_client_toolkit::output::{OutputHandler, OutputState};
use smithay_client_toolkit::reexports::client::globals::registry_queue_init;
use smithay_client_toolkit::reexports::client::protocol::{wl_output, wl_shm, wl_surface};
use smithay_client_toolkit::reexports::client::{Connection, QueueHandle};
use smithay_client_toolkit::registry::{ProvidesRegistryState, RegistryState};
use smithay_client_toolkit::shell::WaylandSurface;
use smithay_client_toolkit::shell::wlr_layer::{
    Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface, LayerSurfaceConfigure,
};
use smithay_client_toolkit::shm::{Shm, ShmHandler, slot::SlotPool};
use smithay_client_toolkit::{delegate_dispatch2, delegate_registry, registry_handlers};
use tiny_skia::{Color, FillRule, Paint, PathBuilder, PixmapMut, LineCap, LineJoin, StrokeDash, Stroke, Transform};

use crate::kwin;

const BORDER: f32 = 1.5;
const MARGIN: i32 = 4;
const KEY_SHOWN: Duration = Duration::from_millis(2500);
const EYE_SHOWN: Duration = Duration::from_millis(850);
const CLICK_SHOWN: Duration = Duration::from_millis(400);

pub enum Cmd {
    /// Window rectangle on screen in logical pixels, or None to hide.
    Rect(Option<kwin::Rect>),
    /// Pointer position in window coordinates.
    Cursor(f64, f64),
    Click,
    Screenshot,
    Color([u8; 3]),
    Keys(String),
}

#[derive(Clone)]
pub struct Overlay(Sender<Cmd>);

impl Overlay {
    pub fn start(color: [u8; 3]) -> Self {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            if let Err(e) = run(rx, color) {
                eprintln!("just-click-it: overlay unavailable: {e}");
            }
        });
        Self(tx)
    }

    pub fn send(&self, cmd: Cmd) {
        let _ = self.0.send(cmd);
    }
}

struct State {
    registry: RegistryState,
    outputs: OutputState,
    shm: Shm,
    compositor: CompositorState,
    layer_shell: LayerShell,
    layer: Option<LayerSurface>,
    layer_output: Option<wl_output::WlOutput>,
    configured: bool,
    pool: SlotPool,
    font: Option<fontdue::Font>,

    rect: Option<kwin::Rect>,
    cursor: Option<(f64, f64)>,
    color: [u8; 3],
    started: Instant,
    screenshot: Option<Instant>,
    clicked: Option<Instant>,
    keys: Vec<(String, Instant)>,
}

fn run(rx: Receiver<Cmd>, color: [u8; 3]) -> anyhow::Result<()> {
    let conn = Connection::connect_to_env()?;
    let (globals, mut queue) = registry_queue_init(&conn)?;
    let qh = queue.handle();
    let shm = Shm::bind(&globals, &qh)?;
    let mut state = State {
        registry: RegistryState::new(&globals),
        outputs: OutputState::new(&globals, &qh),
        compositor: CompositorState::bind(&globals, &qh)?,
        layer_shell: LayerShell::bind(&globals, &qh)?,
        pool: SlotPool::new(256 * 256 * 4, &shm)?,
        shm,
        layer: None,
        layer_output: None,
        configured: false,
        font: load_font(),
        rect: None,
        cursor: None,
        color,
        started: Instant::now(),
        screenshot: None,
        clicked: None,
        keys: Vec::new(),
    };
    queue.roundtrip(&mut state)?;

    loop {
        let animating = state.layer.is_some();
        let wait = if animating { Duration::from_millis(50) } else { Duration::from_secs(1) };
        let mut dirty = animating;
        match rx.recv_timeout(wait) {
            Ok(cmd) => {
                state.apply(cmd, &qh);
                while let Ok(cmd) = rx.try_recv() {
                    state.apply(cmd, &qh);
                }
                dirty = true;
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
        }
        queue.roundtrip(&mut state)?;
        if dirty {
            state.draw();
            queue.flush()?;
        }
    }
}

fn load_font() -> Option<fontdue::Font> {
    let out = std::process::Command::new("fc-match").args(["-f", "%{file}", "sans:bold"]).output().ok()?;
    let data = std::fs::read(String::from_utf8(out.stdout).ok()?).ok()?;
    fontdue::Font::from_bytes(data, fontdue::FontSettings::default()).ok()
}

impl State {
    fn apply(&mut self, cmd: Cmd, qh: &QueueHandle<Self>) {
        match cmd {
            Cmd::Rect(r) => {
                if r != self.rect {
                    if r.is_none() {
                        self.cursor = None;
                        self.keys.clear();
                        self.clicked = None;
                        self.screenshot = None;
                    }
                    self.rect = r;
                    self.place(qh);
                }
            }
            Cmd::Color(color) => self.color = color,
            Cmd::Cursor(x, y) => self.cursor = Some((x, y)),
            Cmd::Screenshot => self.screenshot = Some(Instant::now()),
            Cmd::Click => self.clicked = Some(Instant::now()),
            Cmd::Keys(k) => {
                self.keys.push((k, Instant::now()));
                if self.keys.len() > 5 {
                    self.keys.remove(0);
                }
            }
        }
    }

    /// The output containing the window's centre, and its logical origin.
    fn output_for(&self, r: &kwin::Rect) -> Option<(wl_output::WlOutput, (i32, i32))> {
        let (cx, cy) = (r.x + r.w / 2.0, r.y + r.h / 2.0);
        let mut first = None;
        for o in self.outputs.outputs() {
            let Some(info) = self.outputs.info(&o) else { continue };
            let (Some((ox, oy)), Some((ow, oh))) = (info.logical_position, info.logical_size) else { continue };
            if first.is_none() {
                first = Some((o.clone(), (ox, oy)));
            }
            if cx >= ox as f64 && cx < (ox + ow) as f64 && cy >= oy as f64 && cy < (oy + oh) as f64 {
                return Some((o, (ox, oy)));
            }
        }
        first
    }

    fn place(&mut self, qh: &QueueHandle<Self>) {
        let Some(r) = self.rect else {
            self.layer = None;
            self.layer_output = None;
            return;
        };
        let Some((output, (ox, oy))) = self.output_for(&r) else { return };
        if self.layer_output.as_ref() != Some(&output) {
            let surface = self.compositor.create_surface(qh);
            let layer = self.layer_shell.create_layer_surface(qh, surface, Layer::Overlay, Some("just-click-it"), Some(&output));
            layer.set_anchor(Anchor::TOP | Anchor::LEFT);
            layer.set_keyboard_interactivity(KeyboardInteractivity::None);
            layer.set_exclusive_zone(-1);
            if let Ok(region) = Region::new(&self.compositor) {
                layer.wl_surface().set_input_region(Some(region.wl_region()));
            }
            self.layer = Some(layer);
            self.layer_output = Some(output);
            self.configured = false;
        }
        let layer = self.layer.as_ref().unwrap();
        let (w, h) = self.surface_size();
        layer.set_size(w, h);
        layer.set_margin(r.y.round() as i32 - oy - MARGIN, 0, 0, r.x.round() as i32 - ox - MARGIN);
        layer.commit();
    }

    fn surface_size(&self) -> (u32, u32) {
        let r = self.rect.unwrap();
        ((r.w.round() as i32 + 2 * MARGIN).max(1) as u32, (r.h.round() as i32 + 2 * MARGIN).max(1) as u32)
    }

    fn draw(&mut self) {
        let now = Instant::now();
        self.keys.retain(|k| now - k.1 < KEY_SHOWN);
        if self.clicked.is_some_and(|t| now - t >= CLICK_SHOWN) {
            self.clicked = None;
        }
        let (Some(layer), true, Some(_)) = (&self.layer, self.configured, self.rect) else { return };
        let (w, h) = self.surface_size();
        let stride = w as i32 * 4;
        let Ok((buffer, canvas)) = self.pool.create_buffer(w as i32, h as i32, stride, wl_shm::Format::Argb8888) else { return };
        canvas.fill(0);
        let Some(mut pix) = PixmapMut::from_bytes(canvas, w, h) else { return };
        let [r, g, b] = self.color;
        let m = MARGIN as f32;
        let (bw, bh) = (w as f32 - 2.0 * m, h as f32 - 2.0 * m);
        let radius = 8.0_f32.min(bw.min(bh) / 2.0);
        if let Some(path) = rounded_rect(m, m, bw, bh, radius) {
            let phase = (now - self.started).as_secs_f32() * 18.0 % 16.0;
            let mut stroke = Stroke {
                width: BORDER + 1.5,
                line_cap: LineCap::Round,
                dash: StrokeDash::new(vec![9.0, 7.0], -phase),
                ..Default::default()
            };
            pix.stroke_path(&path, &paint(20, 15, 28, 95), &stroke, Transform::identity(), None);
            stroke.width = BORDER;
            pix.stroke_path(&path, &paint(r, g, b, 245), &stroke, Transform::identity(), None);
        }

        if let Some((cx, cy)) = self.cursor {
            let (x, y) = (cx as f32 + m, cy as f32 + m);
            if let Some(t) = self.clicked {
                let f = (now - t).as_secs_f32() / CLICK_SHOWN.as_secs_f32();
                let ring = paint(r, g, b, (235.0 * (1.0 - f)) as u8);
                if let Some(c) = PathBuilder::from_circle(x, y, 6.0 + 18.0 * f) {
                    pix.stroke_path(&c, &ring, &Stroke { width: 3.0, ..Default::default() }, Transform::identity(), None);
                }
            }
            draw_arrow(&mut pix, x, y, self.color);
        }

        if let Some(font) = &self.font {
            let mut by = h as f32 - m - 14.0;
            for (text, t) in self.keys.iter().rev() {
                let fade = 1.0 - ((now - *t).as_secs_f32() / KEY_SHOWN.as_secs_f32()).powi(4);
                by = draw_key_label(&mut pix, font, text, w as f32 - m - 14.0, by, fade, self.color) - 8.0;
            }
        }

        if let Some(t) = self.screenshot {
            let f = (now - t).as_secs_f32() / EYE_SHOWN.as_secs_f32();
            if f < 1.0 {
                draw_eye(&mut pix, w as f32 / 2.0, h as f32 / 2.0, 1.0 - f.powi(3));
            } else {
                self.screenshot = None;
            }
        }

        let surface = layer.wl_surface();
        surface.damage_buffer(0, 0, w as i32, h as i32);
        if buffer.attach_to(surface).is_ok() {
            layer.commit();
        }
    }
}

// Wayland ARGB8888 stores blue first on little-endian systems.
fn paint(r: u8, g: u8, b: u8, a: u8) -> Paint<'static> {
    let mut paint = Paint::default();
    paint.set_color(Color::from_rgba8(b, g, r, a));
    paint
}

fn draw_eye(pix: &mut PixmapMut, x: f32, y: f32, alpha: f32) {
    let transform = Transform::from_translate(x, y);
    if let Some(disc) = PathBuilder::from_circle(0.0, 0.0, 32.0) {
        let bg = paint(17, 20, 34, (145.0 * alpha) as u8);
        pix.fill_path(&disc, &bg, FillRule::Winding, transform, None);
    }
    let mut eye = PathBuilder::new();
    eye.move_to(-20.0, 0.0);
    eye.cubic_to(-9.0, -17.0, 9.0, -17.0, 20.0, 0.0);
    eye.cubic_to(9.0, 17.0, -9.0, 17.0, -20.0, 0.0);
    eye.close();
    eye.push_circle(0.0, 0.0, 6.0);
    if let Some(path) = eye.finish() {
        let ink = paint(255, 255, 255, (220.0 * alpha) as u8);
        let stroke = Stroke { width: 2.5, line_join: LineJoin::Round, ..Default::default() };
        pix.stroke_path(&path, &ink, &stroke, transform, None);
    }
}

fn draw_arrow(pix: &mut PixmapMut, x: f32, y: f32, [r, g, b]: [u8; 3]) {
    let pts = [(0.0, 0.0), (3.0, 23.0), (8.0, 17.0), (13.0, 26.0), (17.5, 23.5), (12.5, 14.5), (20.5, 13.5)];
    let mut pb = PathBuilder::new();
    pb.move_to(x + pts[0].0, y + pts[0].1);
    for p in &pts[1..] {
        pb.line_to(x + p.0 * 0.72, y + p.1 * 0.72);
    }
    pb.close();
    let Some(path) = pb.finish() else { return };
    for (width, ink) in [(3.5, paint(20, 15, 28, 170)), (1.7, paint(r, g, b, 255))] {
        let stroke = Stroke { width, line_join: LineJoin::Round, ..Default::default() };
        pix.stroke_path(&path, &ink, &stroke, Transform::identity(), None);
    }
}

/// Draws a rounded label whose bottom-right corner is at (right, bottom). Returns its top.
fn draw_key_label(pix: &mut PixmapMut, font: &fontdue::Font, text: &str, right: f32, bottom: f32, alpha: f32, [r, g, b]: [u8; 3]) -> f32 {
    const SIZE: f32 = 18.0;
    const PAD: f32 = 12.0;
    let glyphs: Vec<_> = text.chars().map(|c| font.rasterize(c, SIZE)).collect();
    let text_w: f32 = glyphs.iter().map(|g| g.0.advance_width).sum();
    let bw = text_w + 2.0 * PAD;
    let bh = SIZE + 2.0 * PAD * 0.7;
    let (bx, by) = (right - bw, bottom - bh);

    let opacity = (175.0 * alpha) as u8;
    let bg = if 3 * r as u16 + 6 * g as u16 + (b as u16) < 950 {
        paint(245, 246, 250, opacity)
    } else {
        paint(17, 20, 34, opacity)
    };
    if let Some(path) = rounded_rect(bx, by, bw, bh, 10.0) {
        pix.fill_path(&path, &bg, FillRule::Winding, Transform::identity(), None);
        let rim = paint(255, 255, 255, (68.0 * alpha) as u8);
        pix.stroke_path(&path, &rim, &Stroke::default(), Transform::identity(), None);
    }

    let baseline = by + (bh + font.horizontal_line_metrics(SIZE)
        .map_or(SIZE * 0.6, |m| m.ascent + m.descent)) / 2.0;
    let mut pen = bx + PAD;
    let (pw, ph) = (pix.width() as i32, pix.height() as i32);
    let data = pix.data_mut();
    for (m, bitmap) in &glyphs {
        let gx = (pen + m.xmin as f32).round() as i32;
        let gy = (baseline - m.height as f32 - m.ymin as f32).round() as i32;
        for row in 0..m.height {
            for col in 0..m.width {
                let (px, py) = (gx + col as i32, gy + row as i32);
                if px < 0 || py < 0 || px >= pw || py >= ph {
                    continue;
                }
                let a = bitmap[row * m.width + col] as f32 / 255.0 * alpha;
                let i = ((py * pw + px) * 4) as usize;
                for (c, value) in [b, g, r, 255].into_iter().enumerate() {
                    data[i + c] = (value as f32 * a + data[i + c] as f32 * (1.0 - a)) as u8;
                }
            }
        }
        pen += m.advance_width;
    }
    by
}

fn rounded_rect(x: f32, y: f32, w: f32, h: f32, r: f32) -> Option<tiny_skia::Path> {
    let mut pb = PathBuilder::new();
    pb.move_to(x + r, y);
    pb.line_to(x + w - r, y);
    pb.quad_to(x + w, y, x + w, y + r);
    pb.line_to(x + w, y + h - r);
    pb.quad_to(x + w, y + h, x + w - r, y + h);
    pb.line_to(x + r, y + h);
    pb.quad_to(x, y + h, x, y + h - r);
    pb.line_to(x, y + r);
    pb.quad_to(x, y, x + r, y);
    pb.close();
    pb.finish()
}

impl CompositorHandler for State {
    fn scale_factor_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: i32) {}
    fn transform_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: wl_output::Transform) {}
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {}
    fn surface_enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
    fn surface_leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
}

impl OutputHandler for State {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.outputs
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl LayerShellHandler for State {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &LayerSurface) {
        self.layer = None;
        self.layer_output = None;
    }
    fn configure(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &LayerSurface, _: LayerSurfaceConfigure, _: u32) {
        self.configured = true;
        self.draw();
    }
}

impl ShmHandler for State {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl ProvidesRegistryState for State {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry
    }
    registry_handlers![OutputState];
}

delegate_registry!(State);
delegate_dispatch2!(State);
