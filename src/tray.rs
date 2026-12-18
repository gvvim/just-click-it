//! Tray icon: target a window, stop targeting, quit.

use ksni::TrayMethods;
use ksni::menu::StandardItem;
use tokio::sync::mpsc::UnboundedSender;

pub enum Action {
    Target,
    Stop,
    Settings,
    Quit,
}

struct Tray {
    targeting: bool,
    address: String,
    actions: UnboundedSender<Action>,
}

impl ksni::Tray for Tray {
    fn id(&self) -> String {
        "just-click-it".into()
    }

    fn title(&self) -> String {
        "just-click-it".into()
    }

    fn icon_name(&self) -> String {
        if self.targeting { "input-mouse" } else { "input-mouse-symbolic" }.into()
    }

    fn status(&self) -> ksni::Status {
        if self.targeting { ksni::Status::NeedsAttention } else { ksni::Status::Active }
    }

    fn tool_tip(&self) -> ksni::ToolTip {
        ksni::ToolTip {
            title: "just-click-it".into(),
            description: format!(
                "{}\nMCP: {}",
                if self.targeting { "Targeting a window" } else { "No window targeted" },
                self.address
            ),
            ..Default::default()
        }
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        if !self.targeting {
            let _ = self.actions.send(Action::Target);
        }
    }

    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        let status = if self.targeting { "Targeting a window" } else { "No window targeted" };
        vec![
            StandardItem { label: status.into(), enabled: false, ..Default::default() }.into(),
            StandardItem { label: format!("MCP: {}", self.address), enabled: false, ..Default::default() }.into(),
            ksni::MenuItem::Separator,
            StandardItem {
                label: if self.targeting { "Target another window..." } else { "Target a window..." }.into(),
                icon_name: "window-new".into(),
                activate: Box::new(|t: &mut Self| {
                    let _ = t.actions.send(Action::Target);
                }),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "Stop targeting".into(),
                icon_name: "process-stop".into(),
                enabled: self.targeting,
                activate: Box::new(|t: &mut Self| {
                    let _ = t.actions.send(Action::Stop);
                }),
                ..Default::default()
            }
            .into(),
            ksni::MenuItem::Separator,
            StandardItem {
                label: "Settings...".into(),
                icon_name: "configure".into(),
                activate: Box::new(|t: &mut Self| {
                    let _ = t.actions.send(Action::Settings);
                }),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "Quit".into(),
                icon_name: "application-exit".into(),
                activate: Box::new(|t: &mut Self| {
                    let _ = t.actions.send(Action::Quit);
                }),
                ..Default::default()
            }
            .into(),
        ]
    }
}

pub struct Handle(ksni::Handle<Tray>);

impl Handle {
    pub async fn set_targeting(&self, targeting: bool) {
        self.0.update(|t| t.targeting = targeting).await;
    }
}

pub async fn spawn(address: String, actions: UnboundedSender<Action>) -> anyhow::Result<Handle> {
    let tray = Tray { targeting: false, address, actions };
    Ok(Handle(tray.spawn().await?))
}
