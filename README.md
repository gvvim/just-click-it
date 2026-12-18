# just-click-it

An MCP server that exposes one window of a running application to agents: look at it, click it,
type into it. It never hooks into the application. Frames come from the compositor's screen cast
of the window and input is injected by the compositor, through xdg-desktop-portal
(ScreenCast + RemoteDesktop). Works on Wayland desktops whose portal supports both (KDE Plasma, GNOME).

## Build

The tray settings dialog uses the system Python 3 and python3-pyqt5.

    sudo apt install libgstreamer1.0-dev libgstreamer-plugins-base1.0-dev
    ./build.sh            # release build, installed to ~/.local/bin
    ./build.sh --no-install

## Use

Run `just-click-it` (optionally `--port N`, default 7457). It stays in the tray until you quit it.
From the tray menu choose **Target a window...**: the system picker asks which window to share,
then KDE asks to allow remote control. **Stop targeting** releases it.

Agents connect over MCP at `http://127.0.0.1:7457/mcp` (localhost only; other Host headers are
refused), for example:

    claude mcp add --transport http just-click-it http://127.0.0.1:7457/mcp

Open **Settings...** in the tray menu to start at login, choose the overlay color, smooth cursor movement, or set a delay before each input action and screenshot. Port changes apply on restart. An explicit `--port` overrides the saved value.

While a window is targeted, an animated dashed border marks it, an arrow shows the agent's pointer, and the keys
it presses appear in the bottom right corner.

On KDE, KWin scripts report where the window is, so clicks land in it wherever it moves or however
it is resized. They read geometry only (no titles or contents): one snapshot of all window sizes
when you target a window, to tell which one you picked, then only that window.

Tools:

- `screenshot`: the window and its open menus/popups, with a labelled coordinate grid; image pixels
  are click coordinates
- `click`, `drag`: touch input, which leaves your mouse cursor alone
- `mouse_click`, `scroll`: the real pointer (left/right/middle), then your cursor is put back
- `move_pointer`: hover with the real pointer (moves your cursor)
- `type_text`, `press_keys`: keyboard input ("ctrl+s", "enter", ...)

Input brings the targeted window to the front first, so it never lands on a window covering it.
