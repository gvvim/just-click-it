# just-click-it

A Linux tray app that lets an AI agent see and control a window you choose through the Model Context Protocol (MCP). The agent can inspect screenshots, click, drag, scroll and type without an application-specific plugin.

The app uses the Wayland desktop's ScreenCast and RemoteDesktop portals for capture and input. On KDE Plasma, KWin scripts track window geometry so the agent can follow the window when you move or resize it. The scripts read geometry only, including a snapshot of window sizes when you first select a target.

## Build and install

Use a Wayland session with PipeWire and a desktop portal that supports both ScreenCast and RemoteDesktop. Install a current stable Rust toolchain with Cargo and Rust 2024 support.

On KDE neon or Ubuntu, install the build dependencies, PipeWire plugin for GStreamer and PyQt5 for the settings dialog.

```sh
sudo apt install build-essential pkg-config libgstreamer1.0-dev libgstreamer-plugins-base1.0-dev gstreamer1.0-pipewire python3-pyqt5
./build.sh
```

The script installs the release binary to `~/.local/bin/just-click-it`. Use `./build.sh --no-install` to build it in `target/release/` only.

## Connect an agent

1. Run `~/.local/bin/just-click-it`. The app stays in the system tray until you quit.
2. Configure your MCP client to use `http://127.0.0.1:7457/mcp` over HTTP. For Claude Code, run

   ```sh
   claude mcp add --transport http just-click-it http://127.0.0.1:7457/mcp
   ```

3. Choose **Target a window...** from the tray, select a window in the system picker and approve remote control.
4. Ask the agent to take a screenshot and describe what it sees. A dashed border marks the target, an arrow shows the agent's pointer and key presses appear in the bottom right.
5. Choose **Stop targeting** in the tray to release the window.

## Access and settings

The server listens on localhost and rejects requests with an `Origin` header. **By default, local clients can use the tools without a token.** Only share windows you trust the agent to control. The app tries to raise the target before sending input, and keyboard input goes to the focused field.

To restrict access, open **Settings...**, enable **Require a token**, select **New**, copy the token and save the settings. Give the token to your trusted agent and ask it to call `authorize`. Each MCP session needs authorization. Tokens are kept in memory and stop working when they expire, are revoked or replaced, or the app quits.

Settings also control startup at login, overlay color, smooth cursor movement and the delay before each input action or screenshot. Restart the app after changing the port and update your client's URL. Running `just-click-it --port N` overrides the saved port.

## MCP tools

| Tool | Behavior |
| --- | --- |
| `authorize` | Unlocks the current session when a token is required. |
| `screenshot` | Captures the window and open menus or popups with a labeled coordinate grid. |
| `click`, `drag` | Use touch input without moving your cursor. |
| `mouse_click` | Clicks with the left, right or middle mouse button and restores your cursor. Useful for apps that ignore touch. |
| `scroll` | Scrolls over a point and restores your cursor. |
| `move_pointer` | Moves your cursor to a point and leaves it there for hover effects. |
| `type_text` | Types into the focused field. |
| `press_keys` | Sends a key or shortcut such as `enter`, `ctrl+s` or `shift+tab`. |

Screenshot pixels are input coordinates. Take a fresh screenshot after scrolling, resizing or changing the layout.
