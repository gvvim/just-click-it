//! Click-through layer-shell overlay over the shared window: a red border, the agent's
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
use tiny_skia::{Color, FillRule, Paint, PathBuilder, Pixmap, Rect, Stroke, Transform};

use crate::kwin;

const BORDER: f32 = 3.0;
const MARGIN: i32 = 4;
const KEY_SHOWN: Duration = Duration::from_millis(2500);
const CLICK_SHOWN: Duration = Duration::from_millis(400);

pub enum Cmd {
    /// Window rectangle on screen in logical pixels, or None to hide.
    Rect(Option<kwin::Rect>),
    /// Pointer position in window coordinates.
    Cursor(f64, f64),
    Click,
    Keys(String),
}

#[derive(Clone)]
pub struct Overlay(Sender<Cmd>);

impl Overlay {
    pub fn start() -> Self {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            if let Err(e) = run(rx) {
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
    clicked: Option<Instant>,
    keys: Vec<(String, Instant)>,
}

fn run(rx: Receiver<Cmd>) -> anyhow::Result<()> {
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
        clicked: None,
        keys: Vec::new(),
    };
    queue.roundtrip(&mut state)?;

    loop {
        let animating = state.clicked.is_some() || !state.keys.is_empty();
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
                    self.rect = r;
                    self.place(qh);
                }
            }
            Cmd::Cursor(x, y) => self.cursor = Some((x, y)),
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
        let Some(mut pix) = Pixmap::new(w, h) else { return };
        let m = MARGIN as f32;

        let mut red = Paint::default();
        red.set_color(Color::from_rgba8(230, 30, 30, 255));
        red.anti_alias = true;
        if let Some(rect) = Rect::from_xywh(m - BORDER / 2.0, m - BORDER / 2.0, w as f32 - 2.0 * m + BORDER, h as f32 - 2.0 * m + BORDER) {
            let path = PathBuilder::from_rect(rect);
            pix.stroke_path(&path, &red, &Stroke { width: BORDER, ..Default::default() }, Transform::identity(), None);
        }

        if let Some((cx, cy)) = self.cursor {
            let (x, y) = (cx as f32 + m, cy as f32 + m);
            if let Some(t) = self.clicked {
                let f = (now - t).as_secs_f32() / CLICK_SHOWN.as_secs_f32();
                let mut ring = Paint::default();
                ring.set_color(Color::from_rgba(1.0, 0.2, 0.2, 1.0 - f).unwrap_or(Color::BLACK));
                ring.anti_alias = true;
                if let Some(c) = PathBuilder::from_circle(x, y, 6.0 + 18.0 * f) {
                    pix.stroke_path(&c, &ring, &Stroke { width: 3.0, ..Default::default() }, Transform::identity(), None);
                }
            }
            draw_arrow(&mut pix, x, y);
        }

        if let Some(font) = &self.font {
            let mut by = h as f32 - m - 14.0;
            for (text, t) in self.keys.iter().rev() {
                let fade = 1.0 - ((now - *t).as_secs_f32() / KEY_SHOWN.as_secs_f32()).powi(4);
                by = draw_key_label(&mut pix, font, text, w as f32 - m - 14.0, by, fade) - 8.0;
            }
        }

        let stride = w as i32 * 4;
        let Ok((buffer, canvas)) = self.pool.create_buffer(w as i32, h as i32, stride, wl_shm::Format::Argb8888) else { return };
        for (dst, src) in canvas.chunks_exact_mut(4).zip(pix.data().chunks_exact(4)) {
            dst.copy_from_slice(&[src[2], src[1], src[0], src[3]]);
        }
        let surface = layer.wl_surface();
        surface.damage_buffer(0, 0, w as i32, h as i32);
        if buffer.attach_to(surface).is_ok() {
            layer.commit();
        }
    }
}

fn draw_arrow(pix: &mut Pixmap, x: f32, y: f32) {
    let pts = [(0.0, 0.0), (0.0, 20.0), (5.0, 15.5), (9.0, 24.0), (12.5, 22.5), (8.5, 14.5), (15.0, 14.5)];
    let mut pb = PathBuilder::new();
    pb.move_to(x + pts[0].0, y + pts[0].1);
    for p in &pts[1..] {
        pb.line_to(x + p.0, y + p.1);
    }
    pb.close();
    let Some(path) = pb.finish() else { return };
    let mut fill = Paint::default();
    fill.set_color(Color::WHITE);
    fill.anti_alias = true;
    pix.fill_path(&path, &fill, FillRule::Winding, Transform::identity(), None);
    let mut edge = Paint::default();
    edge.set_color(Color::from_rgba8(230, 30, 30, 255));
    edge.anti_alias = true;
    pix.stroke_path(&path, &edge, &Stroke { width: 1.5, ..Default::default() }, Transform::identity(), None);
}

/// Draws a rounded label whose bottom-right corner is at (right, bottom). Returns its top.
fn draw_key_label(pix: &mut Pixmap, font: &fontdue::Font, text: &str, right: f32, bottom: f32, alpha: f32) -> f32 {
    const SIZE: f32 = 22.0;
    const PAD: f32 = 10.0;
    let glyphs: Vec<_> = text.chars().map(|c| font.rasterize(c, SIZE)).collect();
    let text_w: f32 = glyphs.iter().map(|g| g.0.advance_width).sum();
    let bw = text_w + 2.0 * PAD;
    let bh = SIZE + 2.0 * PAD * 0.7;
    let (bx, by) = (right - bw, bottom - bh);

    let mut bg = Paint::default();
    bg.set_color(Color::from_rgba(0.08, 0.08, 0.1, 0.8 * alpha).unwrap_or(Color::BLACK));
    bg.anti_alias = true;
    if let Some(path) = rounded_rect(bx, by, bw, bh, 8.0) {
        pix.fill_path(&path, &bg, FillRule::Winding, Transform::identity(), None);
    }

    let ascent = font.horizontal_line_metrics(SIZE).map_or(SIZE * 0.8, |m| m.ascent);
    let baseline = by + PAD * 0.7 + ascent;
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
                for c in 0..4 {
                    data[i + c] = (255.0 * a + data[i + c] as f32 * (1.0 - a)) as u8;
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
