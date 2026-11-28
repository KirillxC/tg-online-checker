use crate::db::{TrackerDb, now_ts};
use crate::proxy_bridge::MtprotoProxyBridge;
use anyhow::{Context, Result, bail};
use grammers_client::{Client, SenderPool, SignInError};
use grammers_mtsender::ConnectionParams;
use grammers_session::{Session, SessionData, storages::MemorySession};
use rusqlite::Connection;
use serde_json::json;
use std::fs;
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::Arc;

const DEFAULT_API_ID: i32 = 2040;
const DEFAULT_API_HASH: &str = "b18441a1ff607e10a989891a5462e627";

fn prompt(label: &str) -> Result<String> {
    print!("{label}");
    io::stdout().flush()?;
    let mut buf = String::new();
    io::stdin().read_line(&mut buf)?;
    Ok(buf.trim().to_string())
}

pub async fn run_phone_login(sessions_dir: PathBuf, db_path: PathBuf) -> Result<()> {
    println!("=== Безопасный вход в Telegram по номеру телефона ===");
    println!("Совет: лучше использовать свой api_id/api_hash с my.telegram.org.");
    println!("Если их нет — просто нажми Enter (подставится профиль Telegram Desktop).\n");

    let api_id_str = prompt("api_id [Enter = 2040]: ")?;
    let (api_id, api_hash) = if api_id_str.is_empty() {
        (DEFAULT_API_ID, DEFAULT_API_HASH.to_string())
    } else {
        let id: i32 = api_id_str.parse().context("api_id должен быть числом")?;
        let hash = prompt("api_hash: ")?;
        if hash.is_empty() {
            bail!("api_hash не может быть пустым");
        }
        (id, hash)
    };

    let phone = prompt("Номер телефона (например +79991234567): ")?;
    if phone.is_empty() {
        bail!("Номер телефона не указан");
    }

    // Берём активный прокси из tracker.db, чтобы логин шёл через тот же маршрут, что и демон
    let db = TrackerDb::open(&db_path)?;
    let active_proxy = db.get_active_proxy()?;
    drop(db);

    let mut bridge: Option<MtprotoProxyBridge> = None;
    let proxy_url: Option<String> = match active_proxy {
        Some(ref p) if p.kind == "mtproto" => {
            println!("Используется активный MTProto Proxy: {}", p.name);
            let secret = p.secret.clone().context("У MTProto Proxy нет secret")?;
            let b = MtprotoProxyBridge::start(p.server.clone(), p.port, secret).await?;
            let url = b.local_socks5_url.clone();
            bridge = Some(b);
            Some(url)
        }
        Some(ref p) => {
            println!("Используется активный прокси: {}://{}", p.kind, p.name);
            let auth = p
                .secret
                .as_ref()
                .map(|s| format!("{s}@"))
                .unwrap_or_default();
            Some(format!("{}://{}{}:{}", p.kind, auth, p.server, p.port))
        }
        None => {
            println!("Прокси не выбран — прямое подключение.");
            None
        }
    };

    let device_model = "Desktop".to_string();
    let system_version = "Windows 10".to_string();
    let app_version = "5.8.3 x64".to_string();
    let lang_code = "ru".to_string();
    let system_lang_code = "ru-RU".to_string();

    let mut params = ConnectionParams::default();
    params.device_model = device_model.clone();
    params.system_version = system_version.clone();
    params.app_version = app_version.clone();
    params.lang_code = lang_code.clone();
    params.system_lang_code = system_lang_code.clone();
    params.proxy_url = proxy_url;

    let session = Arc::new(MemorySession::from(SessionData::default()));
    let pool = SenderPool::with_configuration(Arc::clone(&session), api_id, params);
    let client = Client::new(pool.handle.clone());
    let runner = pool.runner;
    let pool_task = tokio::spawn(async move {
        let _ = runner.run().await;
    });

    println!("Отправка запроса кода подтверждения...");
    let token = tokio::time::timeout(
        std::time::Duration::from_secs(45),
        client.request_login_code(&phone, &api_hash),
    )
    .await
    .context("Таймаут отправки кода (45с)")??;

    let mut signed_user = None;
    let mut password_token_opt = None;

    for attempt in 1..=3 {
        let code = prompt(&format!("Код из Telegram/SMS (попытка {attempt}/3): "))?;
        match client.sign_in(&token, &code).await {
            Ok(user) => {
                signed_user = Some(user);
                break;
            }
            Err(SignInError::PasswordRequired(pt)) => {
                password_token_opt = Some(pt);
                break;
            }
            Err(SignInError::InvalidCode) => {
                println!("Неверный код, попробуйте ещё раз.");
            }
            Err(SignInError::SignUpRequired) => {
                pool_task.abort();
                drop(bridge);
                bail!("Этот номер ещё не зарегистрирован в Telegram. Сначала зарегистрируйте его в официальном приложении.");
            }
            Err(SignInError::InvalidPassword(_)) => unreachable!(),
            Err(e) => {
                pool_task.abort();
                drop(bridge);
                bail!("Ошибка входа: {e}");
            }
        }
    }

    if let Some(mut pt) = password_token_opt {
        for attempt in 1..=3 {
            let pass = prompt(&format!("Облачный пароль 2FA (попытка {attempt}/3): "))?;
            match client.check_password(pt, pass.as_bytes()).await {
                Ok(user) => {
                    signed_user = Some(user);
                    break;
                }
                Err(SignInError::InvalidPassword(next_pt)) => {
                    println!("Неверный пароль 2FA, попробуйте ещё раз.");
                    pt = next_pt;
                }
                Err(e) => {
                    pool_task.abort();
                    drop(bridge);
                    bail!("Ошибка проверки 2FA: {e}");
                }
            }
        }
    }

    let Some(user) = signed_user else {
        pool_task.abort();
        drop(bridge);
        bail!("Не удалось завершить вход после 3 попыток.");
    };

    let home_dc = session.home_dc_id()?;
    let dc_opt = session
        .dc_option(home_dc)?
        .context("Не найдены данные DC после авторизации")?;
    let auth_key = dc_opt
        .auth_key
        .context("auth_key отсутствует после авторизации")?;

    // Сохраняем старые .session / .json в бэкап, чтобы демон подхватил новый аккаунт
    fs::create_dir_all(&sessions_dir)?;
    let existing: Vec<PathBuf> = fs::read_dir(&sessions_dir)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            matches!(
                p.extension().and_then(|s| s.to_str()),
                Some("session" | "json" | "session-journal")
            )
        })
        .collect();

    if !existing.is_empty() {
        let backup_dir = sessions_dir.join(format!("backup_{}", now_ts() as u64));
        fs::create_dir_all(&backup_dir)?;
        for old_file in existing {
            if let Some(fname) = old_file.file_name() {
                let _ = fs::rename(&old_file, backup_dir.join(fname));
            }
        }
        println!("Предыдущая сессия перенесена в {:?}", backup_dir);
    }

    let safe_phone: String = phone
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect();
    let stem = if safe_phone.is_empty() {
        "account".to_string()
    } else {
        safe_phone
    };

    let session_path = sessions_dir.join(format!("{stem}.session"));
    let json_path = sessions_dir.join(format!("{stem}.json"));

    // Записываем стандартную SQLite сессию (совместимую и с session_loader, и с Telethon)
    let conn = Connection::open(&session_path)?;
    conn.execute_batch(
        "
        CREATE TABLE version (version INTEGER PRIMARY KEY);
        INSERT INTO version (version) VALUES (7);
        CREATE TABLE sessions (
            dc_id INTEGER PRIMARY KEY,
            server_address TEXT,
            port INTEGER,
            auth_key BLOB,
            takeout_id INTEGER
        );
        ",
    )?;
    conn.execute(
        "INSERT INTO sessions (dc_id, server_address, port, auth_key, takeout_id) VALUES (?1, ?2, ?3, ?4, NULL)",
        rusqlite::params![
            home_dc,
            dc_opt.ipv4.ip().to_string(),
            dc_opt.ipv4.port() as i64,
            &auth_key[..],
        ],
    )?;
    drop(conn);

    // Сохраняем .json с тем же самым отпечатком устройства, с которым логинились
    let meta_json = json!({
        "app_id": api_id,
        "app_hash": api_hash,
        "device": device_model,
        "sdk": system_version,
        "app_version": app_version,
        "lang_code": lang_code,
        "system_lang_code": system_lang_code,
        "phone": phone,
        "id": user.raw.id(),
    });
    fs::write(&json_path, serde_json::to_string_pretty(&meta_json)?)?;

    pool_task.abort();
    drop(bridge);

    let uname = user
        .username()
        .map(|u| format!("@{u}"))
        .unwrap_or_else(|| user.raw.id().to_string());
    println!(
        "\nУспешный вход: {} ({}) [DC{}]",
        user.first_name().unwrap_or(""),
        uname,
        home_dc
    );
    println!("Сессия сохранена: {:?}", session_path);

    if crate::systemd::service_status() == "active" {
        println!("Перезапуск systemd-сервиса tg-tracker.service...");
        crate::systemd::restart_service()?;
        println!("Сервис перезапущен и работает с новым аккаунтом!");
    }

    Ok(())
}
