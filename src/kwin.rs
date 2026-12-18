//! Window geometry from KWin. The portal does not say where a shared window is, so a small
//! KWin script reports the geometry of every normal window over D-Bus. It only reads.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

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

pub type OnChange = Box<dyn Fn(&WindowInfo) + Send + Sync>;

#[derive(Default)]
struct State {
    windows: HashMap<String, WindowInfo>,
    on_change: Option<OnChange>,
}

#[derive(Clone)]
pub struct Tracker {
    state: Arc<Mutex<State>>,
    _conn: zbus::Connection,
    plugin: String,
    path: String,
}

struct Receiver(Arc<Mutex<State>>);

#[zbus::interface(name = "org.justclickit.Windows")]
impl Receiver {
    fn update(&self, json: String) {
        let Ok(info) = serde_json::from_str::<WindowInfo>(&json) else { return };
        let mut s = self.0.lock().unwrap();
        if let Some(cb) = &s.on_change {
            cb(&info);
        }
        s.windows.insert(info.id.clone(), info);
    }

    fn closed(&self, id: String) {
        self.0.lock().unwrap().windows.remove(&id);
    }
}

const SCRIPT: &str = r#"
const me = "__NAME__";
function rect(g) { return { x: g.x, y: g.y, w: g.width, h: g.height }; }
function send(w) {
    callDBus(me, "/", "org.justclickit.Windows", "Update", JSON.stringify({
        id: w.internalId.toString(), frame: rect(w.frameGeometry), client: rect(w.clientGeometry),
        active: w.active, minimized: w.minimized }));
}
function track(w) {
    if (!w.normalWindow) return;
    send(w);
    w.frameGeometryChanged.connect(() => send(w));
    w.activeChanged.connect(() => send(w));
    w.minimizedChanged.connect(() => send(w));
    w.closed.connect(() => callDBus(me, "/", "org.justclickit.Windows", "Closed", w.internalId.toString()));
}
workspace.windowList().forEach(track);
workspace.windowAdded.connect(track);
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
        let plugin = format!("just-click-it-{}", std::process::id());
        let dir = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".into());
        let path = format!("{dir}/{plugin}.js");
        std::fs::write(&path, SCRIPT.replace("__NAME__", &name))?;
        let scripting = zbus::Proxy::new(&conn, "org.kde.KWin", "/Scripting", "org.kde.kwin.Scripting").await?;
        let _: bool = scripting.call("unloadScript", &(plugin.as_str(),)).await.unwrap_or(false);
        let id: i32 = scripting.call("loadScript", &(path.as_str(), plugin.as_str())).await?;
        let script = zbus::Proxy::new(&conn, "org.kde.KWin", format!("/Scripting/Script{id}"), "org.kde.kwin.Script").await?;
        let _: () = script.call("run", &()).await?;
        Ok(Self { state, _conn: conn, plugin, path })
    }

    pub fn on_change(&self, cb: OnChange) {
        self.state.lock().unwrap().on_change = Some(cb);
    }

    pub fn get(&self, id: &str) -> Option<WindowInfo> {
        self.state.lock().unwrap().windows.get(id).cloned()
    }

    /// The window whose size matches a captured frame of `fw` x `fh` pixels.
    /// Returns the window and whether the capture includes its decorations.
    pub fn find_by_frame_size(&self, fw: u32, fh: u32) -> Option<(WindowInfo, bool)> {
        let s = self.state.lock().unwrap();
        let mut best: Option<(f64, WindowInfo, bool)> = None;
        for w in s.windows.values().filter(|w| !w.minimized) {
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
                    best = Some((score, w.clone(), deco));
                }
            }
        }
        best.filter(|b| b.0 < 2.0).map(|b| (b.1, b.2))
    }

    pub async fn stop(&self) {
        if let Ok(p) = zbus::Proxy::new(&self._conn, "org.kde.KWin", "/Scripting", "org.kde.kwin.Scripting").await {
            let _: Result<bool, _> = p.call("unloadScript", &(self.plugin.as_str(),)).await;
        }
        let _ = std::fs::remove_file(&self.path);
    }
}
