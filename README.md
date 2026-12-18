# just-click-it

An MCP server that exposes one window of a running application to agents: look at it, click it,
type into it. It never hooks into the application. Frames come from the compositor's screen cast
of the window and input is injected by the compositor, through xdg-desktop-portal
(ScreenCast + RemoteDesktop). Works on Wayland desktops whose portal supports both (KDE Plasma, GNOME).

## Build

    sudo apt install libgstreamer1.0-dev libgstreamer-plugins-base1.0-dev
    cargo build --release

## Use

Add it to your MCP client as a stdio server, for example:

    claude mcp add just-click-it -- /path/to/just-click-it/target/release/just-click-it

When it starts, the system picker asks which window to share, then KDE asks to allow remote
control. While it runs, a red border marks the shared window, an arrow shows the agent's pointer,
and the keys it presses appear in the bottom right corner. On KDE a small read-only KWin script
reports where the window is, so clicks land in it wherever it moves. Then agents have:

- `screenshot`: the window with a labelled coordinate grid; image pixels are click coordinates
- `click`, `move_pointer`, `drag`, `scroll`: pointer input at window coordinates
- `type_text`, `press_keys`: keyboard input ("ctrl+s", "enter", ...)
- `select_window`: pick another window
