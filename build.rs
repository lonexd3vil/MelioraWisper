//! Tauri's build step: embeds `tauri.conf.json` and the `ui/` frontend into the
//! binary, and generates the permission set the webview is given. Nothing here
//! is configurable at runtime — the card's assets ship inside the executable.

fn main() {
    tauri_build::build()
}
