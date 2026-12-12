// Prevents additional console window on Windows in release, DO NOT REMOVE!!
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    // Native Wayland windows from tao/wry have unresponsive titlebar buttons
    // on KDE Plasma; run through XWayland instead. Respect an explicit
    // override so this can be tested/reverted via the environment.
    #[cfg(target_os = "linux")]
    if std::env::var_os("GDK_BACKEND").is_none() {
        std::env::set_var("GDK_BACKEND", "x11");
    }

    gsync_lib::run()
}
