mod daemon;
mod db;
mod ipc;
mod proxy_bridge;
mod session_loader;
mod systemd;
mod tui;
mod updater;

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

    /// Проверить и установить обновление с GitHub
    #[arg(long = "upd", alias = "update")]
    upd: bool,

    /// Выводить расширенные логи при выходе (можно также -debug)
    #[arg(long)]
    debug: bool,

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
    let raw_args: Vec<String> = std::env::args().collect();
    if raw_args.iter().any(|a| a == "-upd" || a == "--upd" || a == "--update") {
        return updater::run_manual_update();
    }
    let force_debug = raw_args.iter().any(|a| a == "-debug" || a == "--debug");
    let filtered_args: Vec<String> = raw_args
        .into_iter()
        .filter(|a| a != "-debug")
        .collect();

    let args = Args::parse_from(filtered_args);

    if args.upd {
        return updater::run_manual_update();
    }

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

    tui::run_tui(args.db, args.debug || force_debug).await
}
