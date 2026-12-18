import json
import secrets
import sys
import time
from pathlib import Path

from PyQt5.QtCore import QSaveFile, QIODevice
from PyQt5.QtGui import QColor, QIcon, QPixmap
from PyQt5.QtWidgets import (
    QApplication, QCheckBox, QColorDialog, QComboBox, QDialog, QDialogButtonBox,
    QFormLayout, QHBoxLayout, QLabel, QLineEdit, QMessageBox, QPushButton, QSpinBox, QVBoxLayout,
)

config = Path(sys.argv[1])
executable = sys.argv[2]
settings = json.loads(sys.argv[3])
token = json.loads(sys.stdin.read() or "{}")
startup = config.parents[1] / "autostart/just-click-it.desktop"
app = QApplication(["just-click-it"])
dialog = QDialog()
dialog.setWindowTitle("just-click-it Settings")
dialog.setWindowIcon(QIcon.fromTheme("input-mouse"))
layout = QVBoxLayout(dialog)
layout.setContentsMargins(24, 20, 24, 20)
layout.setSpacing(14)
form = QFormLayout()
form.setSpacing(12)
layout.addLayout(form)


def section(title):
    form.addRow(QLabel(f"<b>{title}</b>"))


def show_color():
    swatch = QPixmap(26, 16)
    swatch.fill(color)
    picker.setIcon(QIcon(swatch))
    picker.setText(color.name().upper())


def choose_color():
    global color
    chosen = QColorDialog.getColor(color, dialog, "Overlay color")
    if chosen.isValid():
        color = chosen
        show_color()


section("Overlay")
color = QColor(*settings["color"])
picker = QPushButton()
picker.clicked.connect(choose_color)
show_color()
form.addRow("Accent color", picker)
smooth = QCheckBox("Smooth cursor movement")
smooth.setChecked(settings["smooth"])
form.addRow("", smooth)

section("Agent actions")
delay = QSpinBox()
delay.setRange(0, 60000)
delay.setSingleStep(100)
delay.setSuffix(" ms")
delay.setValue(settings["delay_ms"])
delay.setSpecialValueText("No delay")
form.addRow("Default delay", delay)
form.addRow("", QLabel("Before each input action or screenshot"))

section("Access")
require = QCheckBox("Require a token")
require.setChecked(settings.get("require_token", False))
form.addRow("", require)
token_field = QLineEdit()
token_field.setReadOnly(True)
token_field.setPlaceholderText("No token")
lifetime = QComboBox()
LIFETIMES = [("15 minutes", 15), ("1 hour", 60), ("8 hours", 480), ("Until quit", None)]
for label, _ in LIFETIMES:
    lifetime.addItem(label)
lifetime.setCurrentIndex(1)
new_token = QPushButton("New")
copy_token = QPushButton("Copy")
revoke_token = QPushButton("Revoke")
row = QHBoxLayout()
for widget in (token_field, new_token, copy_token, revoke_token):
    row.addWidget(widget)
form.addRow("Token", row)
form.addRow("Lasts", lifetime)
token_note = QLabel()
token_note.setWordWrap(True)
form.addRow("", token_note)


def show_token():
    token_field.setText(token.get("token") or "")
    has = bool(token.get("token"))
    copy_token.setEnabled(has)
    revoke_token.setEnabled(has)
    if not has:
        note = "Paste a token to the agent; it calls the authorize tool with it."
    elif token.get("expires"):
        left = max(0, int(token["expires"] - time.time()))
        note = f"Expires in {left // 3600}h {left % 3600 // 60}m. Kept in memory only."
    else:
        note = "Lasts until just-click-it quits. Kept in memory only."
    token_note.setText(note)


def make_token():
    minutes = LIFETIMES[lifetime.currentIndex()][1]
    token.update(token=secrets.token_urlsafe(24),
                 expires=int(time.time()) + minutes * 60 if minutes else None)
    require.setChecked(True)
    show_token()


def remove_token():
    token.update(token=None, expires=None)
    show_token()


new_token.clicked.connect(make_token)
copy_token.clicked.connect(lambda: QApplication.clipboard().setText(token.get("token") or ""))
revoke_token.clicked.connect(remove_token)
show_token()

section("Application")
login = QCheckBox("Start when I log in")
login.setChecked(startup.exists())
form.addRow("", login)
port = QSpinBox()
port.setRange(1, 65535)
port.setValue(settings["port"])
form.addRow("MCP port", port)
form.addRow("", QLabel("Port changes take effect after restart."))
buttons = QDialogButtonBox(QDialogButtonBox.Save | QDialogButtonBox.Cancel)
layout.addWidget(buttons)


def write(path, data):
    path.parent.mkdir(parents=True, exist_ok=True)
    file = QSaveFile(str(path))
    if not file.open(QIODevice.WriteOnly) or file.write(data) != len(data) or not file.commit():
        raise OSError(file.errorString())


def save():
    try:
        if login.isChecked() and not startup.exists():
            path = executable.replace("%", "%%")
            for char in ('\\', '"', '$', '`'):
                path = path.replace(char, '\\' + char)
            path = path.replace('\\', '\\\\')
            entry = f'[Desktop Entry]\nType=Application\nName=just-click-it\nExec="{path}"\n'
            write(startup, entry.encode())
        elif not login.isChecked() and startup.exists():
            startup.unlink()
        settings.update(port=port.value(), delay_ms=delay.value(),
                        color=color.getRgb()[:3], smooth=smooth.isChecked(),
                        require_token=require.isChecked())
        write(config, json.dumps(settings, indent=2).encode())
    except OSError as error:
        QMessageBox.warning(dialog, "Could not save settings", str(error))
        return
    sys.stdout.write(json.dumps({"token": token.get("token"), "expires": token.get("expires")}))
    sys.stdout.flush()
    dialog.accept()


buttons.accepted.connect(save)
buttons.rejected.connect(dialog.reject)
sys.exit(0 if dialog.exec_() else 2)
