use std::path::PathBuf;
use serde::{Deserialize, Serialize};

#[derive(Clone, Deserialize, Serialize)]
pub struct Settings {
    pub port: u16,
    pub color: [u8; 3],
    pub smooth: bool,
    pub delay_ms: u32,
    #[serde(default)]
    pub require_token: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self { port: 7457, color: [255, 70, 88], smooth: true, delay_ms: 0, require_token: false }
    }
}

fn path() -> PathBuf {
    let config = std::env::var_os("XDG_CONFIG_HOME").filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap()).join(".config"));
    config.join("just-click-it/settings.json")
}

impl Settings {
    pub fn load() -> anyhow::Result<Self> {
        let data = match std::fs::read(path()) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            result => result?,
        };
        let settings: Self = serde_json::from_slice(&data)?;
        anyhow::ensure!(settings.port > 0 && settings.delay_ms <= 60000, "Invalid port or delay");
        Ok(settings)
    }

    /// Opens the settings dialog. The token goes in and out over stdin/stdout, never argv or disk.
    pub async fn edit(self, token: TokenState) -> anyhow::Result<Option<(Self, TokenState)>> {
        use tokio::io::AsyncWriteExt;
        let mut child = tokio::process::Command::new("/usr/bin/python3")
            .args(["-c", include_str!("settings.py")])
            .arg(path())
            .arg(std::env::current_exe()?)
            .arg(serde_json::to_string(&self)?)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(&serde_json::to_vec(&token)?).await?;
        drop(stdin);
        let out = child.wait_with_output().await?;
        if out.status.code() == Some(2) {
            return Ok(None);
        }
        anyhow::ensure!(out.status.success(), "Could not open settings. Install python3-pyqt5.");
        let token: TokenState = serde_json::from_slice(&out.stdout)?;
        Ok(Some((Self::load()?, token)))
    }
}

/// The temporary token as the settings dialog sees it.
#[derive(Clone, Default, Deserialize, Serialize)]
pub struct TokenState {
    pub token: Option<String>,
    /// Unix seconds; None means until quit.
    pub expires: Option<u64>,
}
