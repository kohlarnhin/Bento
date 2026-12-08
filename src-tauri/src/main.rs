// Prevents additional console window on Windows in release, DO NOT REMOVE!!
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    // ssh may start Bento as its askpass helper for a saved password; answer and leave
    // before anything of the app starts.
    if let Some(code) = apphub_lib::askpass_main() {
        std::process::exit(code);
    }
    apphub_lib::run();
}
