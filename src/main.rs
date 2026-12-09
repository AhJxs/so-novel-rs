// Windows release 下走 GUI subsystem，避免启动时弹出控制台黑窗。
#![cfg_attr(
    all(target_os = "windows", not(debug_assertions)),
    windows_subsystem = "windows"
)]

use anyhow::Result;

fn main() -> Result<()> {
    // guard 必须活到进程结束，否则非阻塞日志队列的尾部可能丢失。
    let _log_guard = so_novel_rs::logger::init();
    tracing::info!(version = env!("CARGO_PKG_VERSION"), "so-novel-rs starting");
    so_novel_rs::desktop::run()
}
