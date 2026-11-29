use anyhow::{Context, Result, bail};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

pub const SERVICE_NAME: &str = "tg-tracker.service";

pub fn service_file_path() -> Result<PathBuf> {
    let home = std::env::var("HOME").context("Не задана переменная HOME")?;
    Ok(PathBuf::from(home)
        .join(".config/systemd/user")
        .join(SERVICE_NAME))
}

pub fn service_status() -> String {
    let Ok(path) = service_file_path() else {
        return "unknown".to_string();
    };
    if !path.exists() {
        return "not-installed".to_string();
    }
    let out = Command::new("systemctl")
        .args(["--user", "is-active", SERVICE_NAME])
        .output();
    match out {
        Ok(o) => {
            let s = String::from_utf8_lossy(&o.stdout).trim().to_string();
            if s.is_empty() {
                "inactive".to_string()
            } else {
                s
            }
        }
        Err(_) => "unknown".to_string(),
    }
}

pub fn install_and_start(work_dir: &Path, bin_path: &Path) -> Result<String> {
    let svc_path = service_file_path()?;
    if let Some(parent) = svc_path.parent() {
        fs::create_dir_all(parent)?;
    }

    let unit = format!(
        "[Unit]
Description=TG Online Tracker Daemon
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
WorkingDirectory={work_dir}
ExecStart={bin_path} --daemon
Restart=always
RestartSec=5
Environment=RUST_BACKTRACE=1

[Install]
WantedBy=default.target
",
        work_dir = work_dir.display(),
        bin_path = bin_path.display(),
    );

    fs::write(&svc_path, unit)?;

    run_systemctl(&["--user", "daemon-reload"])?;
    run_systemctl(&["--user", "enable", "--now", SERVICE_NAME])?;
    if let Ok(user) = std::env::var("USER") {
        let _ = Command::new("loginctl")
            .args(["enable-linger", &user])
            .output();
    }
    Ok(format!("Сервис {} установлен и запущен", SERVICE_NAME))
}

pub fn restart_service() -> Result<()> {
    run_systemctl(&["--user", "restart", SERVICE_NAME])
}

pub fn start_service() -> Result<()> {
    run_systemctl(&["--user", "start", SERVICE_NAME])
}

pub fn uninstall_all() -> Result<()> {
    let home = std::env::var("HOME").context("Не задана переменная HOME")?;
    let home_path = PathBuf::from(&home);

    println!("Остановка и удаление systemd-сервиса...");
    let _ = Command::new("systemctl")
        .args(["--user", "disable", "--now", SERVICE_NAME])
        .output();

    if let Ok(svc) = service_file_path() {
        let _ = fs::remove_file(svc);
    }
    let _ = Command::new("systemctl")
        .args(["--user", "daemon-reload"])
        .output();

    let sock = crate::ipc::socket_path();
    let _ = fs::remove_file(sock);

    let desktop = home_path.join(".local/share/applications/tg-online-tracker.desktop");
    if desktop.exists() {
        let _ = fs::remove_file(&desktop);
        let _ = Command::new("update-desktop-database")
            .arg(home_path.join(".local/share/applications"))
            .output();
    }

    let data_dir = home_path.join(".local/share/tg-online-checker");
    if data_dir.exists() {
        println!("Удаление данных {:?}...", data_dir);
        fs::remove_dir_all(&data_dir)?;
    }

    let bin_wrapper = home_path.join(".local/bin/tg-tracker");
    let bin_real = home_path.join(".local/bin/tg-tracker-bin");
    let _ = fs::remove_file(&bin_wrapper);
    let _ = fs::remove_file(&bin_real);

    println!("TG Online Tracker полностью удалён с устройства.");
    Ok(())
}

fn run_systemctl(args: &[&str]) -> Result<()> {
    let out = Command::new("systemctl").args(args).output()?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        bail!("systemctl {:?} failed: {}", args, err.trim());
    }
    Ok(())
}
