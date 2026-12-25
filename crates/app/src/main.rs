// Windowsでコンソール窓を出さないための指定。
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    seal_rust_app::run();
}
