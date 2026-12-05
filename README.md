# Snapr

A tiny Lightshot-style screen snipping tool for Windows, written in Rust.

Snapr sits in the system tray. Press **PrtSc** and the screen freezes. Drag to pick an area, then copy it or save it.

- One small `.exe` (~260 KB), with no runtime or installer
- Uses almost nothing while idle. The captured image is freed as soon as you finish.
- Works across multiple monitors and with mixed DPI scaling

## Usage

| Action | How |
| --- | --- |
| Start a capture | **PrtSc**, or left-click the tray icon |
| Select an area | Drag with the left mouse button |
| Adjust the selection | Drag inside to move it, or drag an edge or corner to resize. Arrow keys nudge it (hold Shift for 10 px). |
| Select the whole monitor | **Ctrl+A** |
| Copy to clipboard | **Ctrl+C**, **Enter**, double-click the selection, or the copy button |
| Copy the whole screen | **PrtSc**, then **Ctrl+C** before selecting anything |
| Save as PNG | **Ctrl+S** or the save button. If you cancel the dialog, you go back to the selection. With nothing selected, it saves the whole screen. |
| Cancel | **Esc**. Right-click clears the selection, and a second right-click exits. |

Snapr copies to the clipboard in two formats: a bitmap, which every app accepts, and PNG, which some apps prefer.

Snapr only takes plain **PrtSc**. Alt+PrtSc, Win+PrtSc and other modified presses still do what Windows normally does.

Right-click the tray icon to turn **Start with Windows** on or off, or to exit.

## Build

Requires the Rust MSVC toolchain.

```powershell
cargo build --release
```

The binary is `target\release\snapr.exe`. Copy it anywhere and run it.

## Notes

- **Windows 11 "Use the Print screen key to open screen capture"**: Snapr reads PrtSc through a low-level keyboard hook before Windows handles the key, so it normally works with this setting on. If the Snipping Tool still opens, turn the setting off under *Settings → Accessibility → Keyboard*.
- If Snapr can't hook the keyboard, it falls back to a normal hotkey. If that fails too, it shows a notification, and you can still capture from the tray icon.
- Only one copy runs at a time. Starting it again shows a message instead of a second tray icon.

## Project layout

```
src/main.rs       tray icon, PrtSc keyboard hook, message loop
src/overlay.rs    full-screen selection window: input, layout, painting
src/capture.rs    virtual-screen capture into DIB sections, cropping
src/output.rs     clipboard (CF_DIB + PNG) and Save As dialog
src/icon.rs       tray icon drawn in code
src/autostart.rs  "Start with Windows" (HKCU Run key)
build.rs          embeds the manifest (per-monitor DPI v2, Common Controls v6)
```
