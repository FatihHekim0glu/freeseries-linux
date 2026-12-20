// Prevents additional console window on Windows in release, DO NOT REMOVE!!
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg(target_os = "linux")]
mod linux_client;

#[cfg(windows)]
fn main() {
    app_lib::run()
}

#[cfg(target_os = "linux")]
fn main() {
    linux_client::run()
}

#[cfg(not(any(windows, target_os = "linux")))]
fn main() {
    compile_error!("FreeSeries runs on Windows and Linux");
}
