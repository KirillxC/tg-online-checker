use anyhow::{Context, Result, bail};
use grammers_session::SessionData;
use grammers_session::storages::MemorySession;
use rusqlite::Connection;
use serde::Deserialize;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Debug, Clone, Deserialize)]
pub struct SessionMeta {
    #[serde(alias = "api_id")]
    pub app_id: Option<i32>,
    #[serde(alias = "api_hash")]
    pub app_hash: Option<String>,
    #[serde(alias = "device_model")]
    pub device: Option<String>,
    #[serde(alias = "system_version")]
    pub sdk: Option<String>,
    pub app_version: Option<String>,
    pub lang_code: Option<String>,
    pub system_lang_code: Option<String>,
}

pub struct LoadedAccount {
    pub api_id: i32,
    pub device_model: String,
    pub system_version: String,
    pub app_version: String,
    pub lang_code: String,
    pub system_lang_code: String,
    pub session: Arc<MemorySession>,
    pub session_file_name: String,
}

pub fn find_session_and_json(sessions_dir: &Path) -> Result<(PathBuf, PathBuf)> {
    if !sessions_dir.exists() {
        bail!("Папка {:?} не найдена", sessions_dir);
    }

    let mut sessions: Vec<PathBuf> = fs::read_dir(sessions_dir)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            p.extension().and_then(|s| s.to_str()) == Some("session")
                && !p
                    .file_name()
                    .and_then(|s| s.to_str())
                    .is_some_and(|n| n.ends_with(".telethon.session"))
        })
        .collect();
    sessions.sort();

    if sessions.is_empty() {
        sessions = fs::read_dir(sessions_dir)?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("session"))
            .collect();
        sessions.sort();
    }

    let session_path = sessions
        .into_iter()
        .next()
        .context("В папке sessions/ не найден .session файл")?;

    let matching_json = session_path.with_extension("json");
    let json_path = if matching_json.exists() {
        matching_json
    } else {
        let mut jsons: Vec<PathBuf> = fs::read_dir(sessions_dir)?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("json"))
            .collect();
        jsons.sort();
        jsons
            .into_iter()
            .next()
            .context("В папке sessions/ не найден .json файл с app_id и параметрами устройства")?
    };

    Ok((session_path, json_path))
}

pub fn load_account(sessions_dir: &Path) -> Result<LoadedAccount> {
    let (session_path, json_path) = find_session_and_json(sessions_dir)?;

    let raw_json = fs::read_to_string(&json_path)
        .with_context(|| format!("Не удалось прочитать {:?}", json_path))?;
    let meta: SessionMeta = serde_json::from_str(&raw_json)
        .with_context(|| format!("Некорректный JSON в {:?}", json_path))?;

    let api_id = meta
        .app_id
        .context("В .json файле отсутствует app_id / api_id")?;

    let conn = Connection::open(&session_path)
        .with_context(|| format!("Не удалось открыть SQLite сессию {:?}", session_path))?;

    let (dc_id, auth_key_vec): (i32, Vec<u8>) = conn
        .query_row(
            "SELECT dc_id, auth_key FROM sessions WHERE auth_key IS NOT NULL LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .context("Не удалось прочитать dc_id и auth_key из таблицы sessions")?;

    if auth_key_vec.len() != 256 {
        bail!(
            "Некорректная длина auth_key: {} байт (ожидалось 256)",
            auth_key_vec.len()
        );
    }

    let mut auth_key = [0u8; 256];
    auth_key.copy_from_slice(&auth_key_vec);

    let mut session_data = SessionData::default();
    session_data.home_dc = dc_id;
    let dc_opt = session_data
        .dc_options
        .get_mut(&dc_id)
        .with_context(|| format!("Неизвестный dc_id={dc_id}"))?;
    dc_opt.auth_key = Some(auth_key);

    let session = Arc::new(MemorySession::from(session_data));
    let session_file_name = session_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("account.session")
        .to_string();

    Ok(LoadedAccount {
        api_id,
        device_model: meta.device.unwrap_or_else(|| "Desktop".to_string()),
        system_version: meta.sdk.unwrap_or_else(|| "Linux".to_string()),
        app_version: meta.app_version.unwrap_or_else(|| "4.16.0".to_string()),
        lang_code: meta.lang_code.unwrap_or_else(|| "en".to_string()),
        system_lang_code: meta.system_lang_code.unwrap_or_else(|| "en-US".to_string()),
        session,
        session_file_name,
    })
}
