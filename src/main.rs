#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    if let Err(e) = xw::app::run_app() {
        eprintln!("xw 启动失败: {e}");
        std::process::exit(1);
    }
}
