use anyhow::{Context, Result, bail};
use serde::Deserialize;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

const REPO: &str = "KirillxC/tg-online-checker";
pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Deserialize)]
struct GithubRelease {
    tag_name: String,
}

fn parse_semver(v: &str) -> (u64, u64, u64) {
    let clean = v.trim().trim_start_matches('v');
    let mut parts = clean.split('.').map(|s| s.parse::<u64>().unwrap_or(0));
    (
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
    )
}

fn target_bin_path() -> Result<PathBuf> {
    if let Ok(exe) = std::env::current_exe() {
        return Ok(exe);
    }
    let home = std::env::var("HOME").context("Не задана переменная HOME")?;
    Ok(PathBuf::from(home).join(".local/bin/tg-tracker-bin"))
}

pub fn check_latest_version() -> Result<Option<String>> {
    let api_url = format!("https://api.github.com/repos/{REPO}/releases/latest");
    let out = Command::new("curl")
        .args([
            "-fsSL",
            "-m",
            "10",
            "-H",
            "Accept: application/vnd.github+json",
            "-H",
            "User-Agent: tg-online-checker",
            &api_url,
        ])
        .output()
        .context("Не удалось запустить curl")?;

    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        bail!("GitHub API ошибка: {}", err.trim());
    }

    let rel: GithubRelease = serde_json::from_slice(&out.stdout)
        .context("Некорректный JSON от GitHub Releases API")?;

    let latest = parse_semver(&rel.tag_name);
    let current = parse_semver(CURRENT_VERSION);
    if latest > current {
        Ok(Some(rel.tag_name))
    } else {
        Ok(None)
    }
}

pub fn download_and_replace(tag: &str) -> Result<String> {
    let arch = std::env::consts::ARCH;
    if arch != "x86_64" {
        bail!("Автообновление поддерживается только на x86_64 (сейчас {arch})");
    }

    let url = format!(
        "https://github.com/{REPO}/releases/download/{tag}/tg-tracker-linux-x86_64.tar.gz"
    );

    let tmp_dir = std::env::temp_dir().join(format!("tg-tracker-upd-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp_dir);
    fs::create_dir_all(&tmp_dir)?;

    let archive = tmp_dir.join("tg-tracker.tar.gz");
    let dl = Command::new("curl")
        .args(["-fsSL", "-m", "60", &url, "-o"])
        .arg(&archive)
        .output()
        .context("Ошибка запуска curl при скачивании релиза")?;

    if !dl.status.success() {
        let _ = fs::remove_dir_all(&tmp_dir);
        let err = String::from_utf8_lossy(&dl.stderr);
        bail!("Не удалось скачать релиз {tag}: {}", err.trim());
    }

    let tar = Command::new("tar")
        .args(["-xzf"])
        .arg(&archive)
        .arg("-C")
        .arg(&tmp_dir)
        .output()
        .context("Ошибка запуска tar")?;

    if !tar.status.success() {
        let _ = fs::remove_dir_all(&tmp_dir);
        bail!("Не удалось распаковать архив релиза");
    }

    let new_bin = tmp_dir.join("tg-tracker");
    if !new_bin.exists() {
        let _ = fs::remove_dir_all(&tmp_dir);
        bail!("В архиве не найден бинарник tg-tracker");
    }

    let dest = target_bin_path()?;
    // Удаляем старый inode перед копированием, чтобы не словить Text file busy (ETXTBSY)
    let _ = fs::remove_file(&dest);
    fs::copy(&new_bin, &dest)
        .with_context(|| format!("Не удалось записать новый бинарник в {:?}", dest))?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = fs::metadata(&dest)?.permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&dest, perms)?;
    }

    let _ = fs::remove_dir_all(&tmp_dir);
    Ok(format!("Обновлено с v{CURRENT_VERSION} до {tag}"))
}

pub fn run_manual_update() -> Result<()> {
    println!("Текущая версия: v{CURRENT_VERSION}");
    println!("Проверка обновлений на GitHub...");
    match check_latest_version()? {
        Some(tag) => {
            println!("Найдена новая версия {tag}, скачиваем...");
            let msg = download_and_replace(&tag)?;
            println!("{msg}");
            if crate::systemd::service_status() == "active" {
                println!("Перезапуск systemd-сервиса...");
                crate::systemd::restart_service()?;
                println!("Сервис перезапущен.");
            }
        }
        None => {
            println!("Установлена актуальная версия (v{CURRENT_VERSION}).");
        }
    }
    Ok(())
}
