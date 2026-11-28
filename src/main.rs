mod daemon;
mod db;
mod ipc;
mod proxy_bridge;
mod session_loader;
mod systemd;
mod tui;

use anyhow::Result;
use clap::Parser;
use std::path::PathBuf;

#[derive(Parser, Debug)]
#[command(
    name = "tg-tracker",
    about = "TUI-трекер онлайн-статусов Telegram на Rust с systemd-демоном и MTProto Proxy"
)]
struct Args {
    /// Запуск в режиме фонового демона (для systemd)
    #[arg(long)]
    daemon: bool,

    /// Установить и запустить systemd --user сервис
    #[arg(long)]
    install_systemd: bool,

    /// Папка с файлами .session и .json
    #[arg(long, default_value = "sessions")]
    sessions: PathBuf,

    /// Путь к SQLite базе данных
    #[arg(long, default_value = "tracker.db")]
    db: PathBuf,

    /// Интервал опроса статусов в секундах
    #[arg(long, default_value_t = 30)]
    interval: u64,
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();

    if args.install_systemd {
        let cwd = std::env::current_dir()?;
        let exe = std::env::current_exe()?;
        let msg = systemd::install_and_start(&cwd, &exe)?;
        println!("{msg}");
        return Ok(());
    }

    if args.daemon {
        return daemon::run_daemon(args.sessions, args.db, args.interval).await;
    }

    // Если сервис установлен, но не запущен — поднимем его автоматически
    if systemd::service_status() == "inactive" {
        let _ = systemd::start_service();
    }

    tui::run_tui(args.db).await
}
