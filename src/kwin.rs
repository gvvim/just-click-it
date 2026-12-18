//! Window geometry from KWin. The portal does not say where a shared window is, so small KWin
//! scripts report it over D-Bus. They only read geometry: no titles, no contents.
//! At pick time one snapshot of all window sizes identifies the shared window; after that only
//! that window is followed.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Result;
use serde::Deserialize;

#[derive(Clone, Copy, Debug, Deserialize, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

#[derive(Clone, Debug, Deserialize)]
pub struct WindowInfo {
    pub id: String,
    pub frame: Rect,
    pub client: Rect,
    pub active: bool,
    pub minimized: bool,
}

pub enum Event<'a> {
    Changed(&'a WindowInfo),
    Closed,
}

pub type Listener = Box<dyn Fn(Event) + Send + Sync>;

#[derive(Default)]
struct State {
    snapshot: Vec<WindowInfo>,
    followed: Option<WindowInfo>,
    popups: Vec<Rect>,
    cursor: Option<(f64, f64)>,
    listener: Option<Listener>,
}

#[derive(Clone)]
pub struct Tracker {
    state: Arc<Mutex<State>>,
    conn: zbus::Connection,
    name: String,
}

struct Receiver(Arc<Mutex<State>>);

#[zbus::interface(name = "org.justclickit.Windows")]
impl Receiver {
    fn snapshot(&self, json: String) {
        if let Ok(info) = serde_json::from_str::<WindowInfo>(&json) {
            self.0.lock().unwrap().snapshot.push(info);
        }
    }

    fn update(&self, json: String) {
        let Ok(info) = serde_json::from_str::<WindowInfo>(&json) else { return };
        let mut s = self.0.lock().unwrap();
        if let Some(l) = &s.listener {
            l(Event::Changed(&info));
        }
        s.followed = Some(info);
    }

    fn cursor(&self, json: String) {
        if let Ok((x, y)) = serde_json::from_str::<(f64, f64)>(&json) {
            self.0.lock().unwrap().cursor = Some((x, y));
        }
    }

    fn popups(&self, json: String) {
        if let Ok(list) = serde_json::from_str::<Vec<Rect>>(&json) {
            self.0.lock().unwrap().popups = list;
        }
    }

    fn closed(&self) {
        let mut s = self.0.lock().unwrap();
        s.followed = None;
        if let Some(l) = &s.listener {
            l(Event::Closed);
        }
    }
}

const COMMON: &str = r#"
const me = "__NAME__";
function rect(g) { return { x: g.x, y: g.y, w: g.width, h: g.height }; }
function info(w) {
    return JSON.stringify({ id: w.internalId.toString(), frame: rect(w.frameGeometry),
        client: rect(w.clientGeometry), active: w.active, minimized: w.minimized });
}
"#;

const SNAPSHOT: &str = r#"
for (const w of workspace.windowList()) {
    if (w.normalWindow) callDBus(me, "/", "org.justclickit.Windows", "Snapshot", info(w));
}
"#;

const FOLLOW: &str = r#"
const target = workspace.windowList().find(w => w.internalId.toString() === "__ID__");
const closed = () => callDBus(me, "/", "org.justclickit.Windows", "Closed");
if (target) {
    const send = () => callDBus(me, "/", "org.justclickit.Windows", "Update", info(target));
    send();
    target.frameGeometryChanged.connect(send);
    target.minimizedChanged.connect(send);
    target.activeChanged.connect(send);
    target.closed.connect(closed);

    // Menus, dropdowns and tooltips of the same app are separate windows.
    const popups = new Map();
    const isPopup = w => w.popupWindow || w.dropdownMenu || w.popupMenu || w.comboBox || w.tooltip || w.menu;
    const sendPopups = () => callDBus(me, "/", "org.justclickit.Windows", "Popups",
        JSON.stringify(Array.from(popups.values(), w => rect(w.frameGeometry))));
    const trackPopup = w => {
        if (w === target || w.pid !== target.pid || !isPopup(w)) return;
        const id = w.internalId.toString();
        popups.set(id, w);
        w.frameGeometryChanged.connect(sendPopups);
        w.closed.connect(() => { popups.delete(id); sendPopups(); });
        sendPopups();
    };
    workspace.windowList().forEach(trackPopup);
    workspace.windowAdded.connect(trackPopup);
} else {
    closed();
}
"#;

const ACTIVATE: &str = r#"
const target = workspace.windowList().find(w => w.internalId.toString() === "__ID__");
if (target) {
    target.minimized = false;
    workspace.activeWindow = target;
}
"#;

const CURSOR: &str = r#"
callDBus(me, "/", "org.justclickit.Windows", "Cursor", JSON.stringify([workspace.cursorPos.x, workspace.cursorPos.y]));
"#;

impl Tracker {
    pub async fn start() -> Result<Self> {
        let state = Arc::new(Mutex::new(State::default()));
        let name = format!("org.justclickit.p{}", std::process::id());
        let conn = zbus::connection::Builder::session()
            .name(name.as_str())
            .serve_at("/", Receiver(state.clone()))
            .build()
            .await?;
        Ok(Self { state, conn, name })
    }

    pub fn on_event(&self, l: Listener) {
        self.state.lock().unwrap().listener = Some(l);
    }

    /// Open popups of the followed window's app, in screen coordinates.
    pub fn popups(&self) -> Vec<Rect> {
        self.state.lock().unwrap().popups.clone()
    }

    pub fn followed(&self) -> Option<WindowInfo> {
        self.state.lock().unwrap().followed.clone()
    }

    fn plugin(&self, kind: &str) -> String {
        format!("just-click-it-{}-{kind}", std::process::id())
    }

    async fn scripting(&self) -> Result<zbus::Proxy<'static>> {
        Ok(zbus::Proxy::new(&self.conn, "org.kde.KWin", "/Scripting", "org.kde.kwin.Scripting").await?)
    }

    async fn load(&self, kind: &str, body: &str) -> Result<()> {
        let plugin = self.plugin(kind);
        self.unload(kind).await;
        let path = self.path(kind);
        std::fs::write(&path, format!("{}{}", COMMON.replace("__NAME__", &self.name), body))?;
        let scripting = self.scripting().await?;
        let result = async {
            let id: i32 = scripting.call("loadScript", &(path.as_str(), plugin.as_str())).await?;
            let script = zbus::Proxy::new(&self.conn, "org.kde.KWin", format!("/Scripting/Script{id}"), "org.kde.kwin.Script").await?;
            let _: () = script.call("run", &()).await?;
            anyhow::Ok(())
        }
        .await;
        result
    }

    fn path(&self, kind: &str) -> String {
        let dir = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".into());
        format!("{dir}/{}.js", self.plugin(kind))
    }

    async fn unload(&self, kind: &str) {
        let _ = std::fs::remove_file(self.path(kind));
        if let Ok(p) = self.scripting().await {
            let _: zbus::Result<bool> = p.call("unloadScript", &(self.plugin(kind).as_str(),)).await;
        }
    }

    /// Identifies the window whose size matches a captured frame of `fw` x `fh` pixels, from a
    /// one-time snapshot of window sizes, and starts following only that window.
    /// Returns whether the capture includes the window's decorations.
    pub async fn identify(&self, fw: u32, fh: u32) -> Result<Option<bool>> {
        self.stop().await;
        self.state.lock().unwrap().snapshot.clear();
        self.load("snapshot", SNAPSHOT).await?;
        tokio::time::sleep(Duration::from_millis(300)).await;
        self.unload("snapshot").await;
        let windows = std::mem::take(&mut self.state.lock().unwrap().snapshot);
        let Some((info, deco)) = best_match(&windows, fw, fh) else { return Ok(None) };
        self.state.lock().unwrap().followed = Some(info.clone());
        self.load("follow", &FOLLOW.replace("__ID__", &info.id)).await?;
        Ok(Some(deco))
    }

    /// Brings the followed window to the front, so input reaches it and not what covers it.
    pub async fn activate(&self) -> Result<()> {
        let Some(info) = self.followed() else { return Ok(()) };
        if info.active && !info.minimized {
            return Ok(());
        }
        self.load("activate", &ACTIVATE.replace("__ID__", &info.id)).await?;
        for _ in 0..20 {
            tokio::time::sleep(Duration::from_millis(25)).await;
            if self.followed().is_some_and(|w| w.active) {
                break;
            }
        }
        self.unload("activate").await;
        Ok(())
    }

    /// Where the user's pointer is on screen.
    pub async fn cursor(&self) -> Result<Option<(f64, f64)>> {
        self.state.lock().unwrap().cursor = None;
        self.load("cursor", CURSOR).await?;
        let mut pos = None;
        for _ in 0..20 {
            tokio::time::sleep(Duration::from_millis(10)).await;
            pos = self.state.lock().unwrap().cursor;
            if pos.is_some() {
                break;
            }
        }
        self.unload("cursor").await;
        Ok(pos)
    }

    pub async fn stop(&self) {
        self.unload("follow").await;
        let mut s = self.state.lock().unwrap();
        s.followed = None;
        s.popups.clear();
    }
}

fn best_match(windows: &[WindowInfo], fw: u32, fh: u32) -> Option<(WindowInfo, bool)> {
    let mut best: Option<(f64, &WindowInfo, bool)> = None;
    for w in windows.iter().filter(|w| !w.minimized) {
        for (r, deco) in [(w.frame, true), (w.client, false)] {
            if r.w < 1.0 || r.h < 1.0 {
                continue;
            }
            let (sx, sy) = (fw as f64 / r.w, fh as f64 / r.h);
            if !(0.5..=4.0).contains(&sx) {
                continue;
            }
            let mut score = (sx - sy).abs() * 100.0;
            if w.active {
                score -= 0.5;
            }
            if best.as_ref().is_none_or(|b| score < b.0) {
                best = Some((score, w, deco));
            }
        }
    }
    best.filter(|b| b.0 < 2.0).map(|b| (b.1.clone(), b.2))
}
