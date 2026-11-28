use crate::db::{ProxyEntry, TargetUser, TrackerDb};
use crate::ipc::{DaemonCommand, DaemonResponse, socket_path};
use crate::proxy_bridge::{MtprotoProxyBridge, check_proxy_latency};
use crate::session_loader::load_account;
use anyhow::{Context, Result};
use grammers_client::peer::Peer;
use grammers_client::update::Update;
use grammers_client::{Client, SenderPool};
use grammers_mtsender::{ConnectionParams, UpdatesConfiguration};
use grammers_tl_types as tl;
use rand::Rng;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;
use tokio::sync::mpsc;

pub fn extract_status(status: Option<&tl::enums::UserStatus>) -> (&'static str, Option<f64>) {
    match status {
        Some(tl::enums::UserStatus::Online(_)) => ("online", Some(crate::db::now_ts())),
        Some(tl::enums::UserStatus::Offline(o)) => ("offline", Some(o.was_online as f64)),
        Some(tl::enums::UserStatus::Recently(_)) => ("recently", None),
        Some(tl::enums::UserStatus::LastWeek(_)) => ("last_week", None),
        Some(tl::enums::UserStatus::LastMonth(_)) => ("last_month", None),
        Some(tl::enums::UserStatus::Empty) | None => ("hidden", None),
    }
}

struct ActiveClient {
    client: Client,
    _bridge: Option<MtprotoProxyBridge>,
    pool_task: tokio::task::JoinHandle<()>,
    updates_task: tokio::task::JoinHandle<()>,
}

impl ActiveClient {
    async fn shutdown(self) {
        self.updates_task.abort();
        self.pool_task.abort();
        drop(self._bridge);
    }
}

async fn connect_client(
    sessions_dir: &PathBuf,
    db: &Arc<Mutex<TrackerDb>>,
    proxy: Option<ProxyEntry>,
) -> Result<ActiveClient> {
    let acc = load_account(sessions_dir)?;

    let mut bridge: Option<MtprotoProxyBridge> = None;
    let proxy_url: Option<String> = match proxy {
        Some(ref p) if p.kind == "mtproto" => {
            let secret = p
                .secret
                .clone()
                .context("У MTProto Proxy отсутствует secret")?;
            let b = MtprotoProxyBridge::start(p.server.clone(), p.port, secret).await?;
            let url = b.local_socks5_url.clone();
            bridge = Some(b);
            Some(url)
        }
        Some(ref p) => {
            let auth = p
                .secret
                .as_ref()
                .map(|s| format!("{s}@"))
                .unwrap_or_default();
            Some(format!("{}://{}{}:{}", p.kind, auth, p.server, p.port))
        }
        None => None,
    };

    let mut params = ConnectionParams::default();
    params.device_model = acc.device_model;
    params.system_version = acc.system_version;
    params.app_version = acc.app_version;
    params.lang_code = acc.lang_code;
    params.system_lang_code = acc.system_lang_code;
    params.proxy_url = proxy_url;

    let pool = SenderPool::with_configuration(acc.session, acc.api_id, params);
    let client = Client::new(pool.handle.clone());
    let updates_rx = pool.updates;
    let runner = pool.runner;
    let pool_task = tokio::spawn(async move {
        let _ = runner.run().await;
    });

    let me = tokio::time::timeout(std::time::Duration::from_secs(20), client.get_me())
        .await
        .context("Таймаут подключения к Telegram (20с)")??;

    let full_name = [
        me.first_name().unwrap_or(""),
        me.last_name().unwrap_or(""),
    ]
    .join(" ")
    .trim()
    .to_string();
    let label = if let Some(un) = me.username() {
        format!("{full_name} (@{un})")
    } else {
        format!("{full_name} ({})", me.raw.id())
    };

    {
        let db_guard = db.lock().unwrap();
        let _ = db_guard.set_daemon_status("account_label", &label);
        let _ = db_guard.set_daemon_status("conn_state", "connected");
        let _ = db_guard.add_log("info", &format!("Успешный вход как {label}"));
    }

    // Открываем видимость времени захода (Все), чтобы не получать "недавно"
    if let Ok(tl::enums::account::PrivacyRules::Rules(rules)) = client
        .invoke(&tl::functions::account::GetPrivacy {
            key: tl::enums::InputPrivacyKey::StatusTimestamp,
        })
        .await
    {
        let has_allow_all = rules
            .rules
            .iter()
            .any(|r| matches!(r, tl::enums::PrivacyRule::PrivacyValueAllowAll));
        if !has_allow_all {
            let _ = client
                .invoke(&tl::functions::account::SetPrivacy {
                    key: tl::enums::InputPrivacyKey::StatusTimestamp,
                    rules: vec![tl::enums::InputPrivacyRule::InputPrivacyValueAllowAll],
                })
                .await;
            let db_guard = db.lock().unwrap();
            let _ = db_guard.add_log(
                "info",
                "Приватность аккаунта обновлена: время захода открыто для всех",
            );
        }
    }

    let mut stream = client
        .stream_updates(
            updates_rx,
            UpdatesConfiguration {
                catch_up: false,
                ..Default::default()
            },
        )
        .await
        .map_err(|e| anyhow::anyhow!("stream_updates error: {e}"))?;

    let db_for_updates = Arc::clone(db);
    let updates_task = tokio::spawn(async move {
        while let Ok(update) = stream.next().await {
            if let Update::Raw(raw) = update {
                if let tl::enums::Update::UserStatus(us) = raw.raw {
                    let (st_str, last_seen) = extract_status(Some(&us.status));
                    let db_guard = db_for_updates.lock().unwrap();
                    let _ = db_guard.record_status(us.user_id, st_str, last_seen);
                }
            }
        }
    });

    Ok(ActiveClient {
        client,
        _bridge: bridge,
        pool_task,
        updates_task,
    })
}

async fn poll_targets(client: &Client, db: &Arc<Mutex<TrackerDb>>) {
    let targets: Vec<TargetUser> = {
        let g = db.lock().unwrap();
        g.get_active_targets().unwrap_or_default()
    };
    if targets.is_empty() {
        return;
    }

    let mut input_users = Vec::new();
    for t in &targets {
        if let Some(ah) = t.access_hash {
            input_users.push(tl::enums::InputUser::User(tl::types::InputUser {
                user_id: t.user_id,
                access_hash: ah,
            }));
        }
    }

    if !input_users.is_empty() {
        match client
            .invoke(&tl::functions::users::GetUsers { id: input_users })
            .await
        {
            Ok(users) => {
                let db_guard = db.lock().unwrap();
                for u_enum in users {
                    if let tl::enums::User::User(u) = u_enum {
                        let (st_str, last_seen) = extract_status(u.status.as_ref());
                        let _ = db_guard.record_status(u.id, st_str, last_seen);
                    }
                }
                let _ = db_guard.set_daemon_status(
                    "last_poll_ts",
                    &format!("{}", crate::db::now_ts() as i64),
                );
            }
            Err(e) => {
                let db_guard = db.lock().unwrap();
                let _ = db_guard.add_log("error", &format!("Ошибка опроса: {e}"));
            }
        }
    }
}

pub async fn run_daemon(
    sessions_dir: PathBuf,
    db_path: PathBuf,
    interval_secs: u64,
) -> Result<()> {
    let db = Arc::new(Mutex::new(TrackerDb::open(&db_path)?));
    {
        let g = db.lock().unwrap();
        let _ = g.set_daemon_status("conn_state", "connecting");
        let _ = g.add_log("info", "Запуск демона TG Online Tracker...");
    }

    // Удаляем старый сокет если остался
    let sock = socket_path();
    if sock.exists() {
        let _ = std::fs::remove_file(&sock);
    }
    let listener = UnixListener::bind(&sock)
        .with_context(|| format!("Не удалось открыть Unix-сокет {:?}", sock))?;

    enum InternalMsg {
        Cmd(DaemonCommand, tokio::sync::oneshot::Sender<DaemonResponse>),
    }
    let (tx, mut rx) = mpsc::channel::<InternalMsg>(32);

    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let tx_c = tx.clone();
            tokio::spawn(async move {
                let (reader, mut writer) = stream.into_split();
                let mut br = BufReader::new(reader);
                let mut line = String::new();
                if br.read_line(&mut line).await.is_ok() && !line.trim().is_empty() {
                    let resp = match serde_json::from_str::<DaemonCommand>(line.trim()) {
                        Ok(cmd) => {
                            let (rtx, rrx) = tokio::sync::oneshot::channel();
                            if tx_c.send(InternalMsg::Cmd(cmd, rtx)).await.is_ok() {
                                rrx.await.unwrap_or(DaemonResponse {
                                    ok: false,
                                    message: "Внутренняя ошибка канала".into(),
                                })
                            } else {
                                DaemonResponse {
                                    ok: false,
                                    message: "Демон останавливается".into(),
                                }
                            }
                        }
                        Err(e) => DaemonResponse {
                            ok: false,
                            message: format!("Некорректная команда: {e}"),
                        },
                    };
                    if let Ok(mut s) = serde_json::to_string(&resp) {
                        s.push('\n');
                        let _ = writer.write_all(s.as_bytes()).await;
                    }
                }
            });
        }
    });

    let mut active_client: Option<ActiveClient> = None;
    let (conn_tx, mut conn_rx) = mpsc::channel::<Result<ActiveClient>>(4);

    let spawn_connect = |sessions_dir: PathBuf,
                         db: Arc<Mutex<TrackerDb>>,
                         conn_tx: mpsc::Sender<Result<ActiveClient>>| {
        {
            let g = db.lock().unwrap();
            let _ = g.set_daemon_status("conn_state", "connecting");
        }
        let proxy = db.lock().unwrap().get_active_proxy().ok().flatten();
        tokio::spawn(async move {
            let res = connect_client(&sessions_dir, &db, proxy).await;
            let _ = conn_tx.send(res).await;
        })
    };

    // Первичное подключение в фоне (не блокирует приём команд от TUI!)
    let mut connect_task: Option<tokio::task::JoinHandle<()>> = Some(spawn_connect(
        sessions_dir.clone(),
        Arc::clone(&db),
        conn_tx.clone(),
    ));

    let mut next_poll = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
    let mut next_update_check = tokio::time::Instant::now() + std::time::Duration::from_secs(120);

    loop {
        tokio::select! {
            _ = tokio::time::sleep_until(next_update_check) => {
                next_update_check = tokio::time::Instant::now() + std::time::Duration::from_secs(86_400);
                let db_u = Arc::clone(&db);
                let updated = tokio::task::spawn_blocking(move || {
                    match crate::updater::check_latest_version() {
                        Ok(Some(tag)) => {
                            {
                                let g = db_u.lock().unwrap();
                                let _ = g.add_log("info", &format!("Найдено обновление {tag}, скачиваем..."));
                            }
                            match crate::updater::download_and_replace(&tag) {
                                Ok(msg) => {
                                    let g = db_u.lock().unwrap();
                                    let _ = g.add_log("info", &format!("{msg}. Перезапуск..."));
                                    true
                                }
                                Err(e) => {
                                    let g = db_u.lock().unwrap();
                                    let _ = g.add_log("error", &format!("Ошибка автообновления: {e}"));
                                    false
                                }
                            }
                        }
                        Ok(None) => false,
                        Err(_) => false,
                    }
                }).await.unwrap_or(false);

                if updated {
                    // Выходим из цикла — systemd (Restart=always) сразу поднимет новый бинарник
                    break;
                }
            }
            Some(conn_res) = conn_rx.recv() => {
                connect_task = None;
                match conn_res {
                    Ok(ac) => {
                        active_client = Some(ac);
                        next_poll = tokio::time::Instant::now() + std::time::Duration::from_secs(1);
                    }
                    Err(e) => {
                        let g = db.lock().unwrap();
                        let _ = g.set_daemon_status("conn_state", "error");
                        let _ = g.add_log("error", &format!("Ошибка подключения: {e}"));
                    }
                }
            }
            _ = tokio::time::sleep_until(next_poll) => {
                if let Some(ref ac) = active_client {
                    poll_targets(&ac.client, &db).await;
                }
                let jitter: i64 = rand::rng().random_range(-3..=3);
                let wait = (interval_secs as i64 + jitter).max(5) as u64;
                next_poll = tokio::time::Instant::now() + std::time::Duration::from_secs(wait);
            }
            msg = rx.recv() => {
                let Some(InternalMsg::Cmd(cmd, reply)) = msg else { break; };
                match cmd {
                    DaemonCommand::AddUser { identifier } => {
                        let resp = if let Some(ref ac) = active_client {
                            let clean = identifier.trim().trim_start_matches('@');
                            match ac.client.resolve_username(clean).await {
                                Ok(Some(peer)) => {
                                    let mut uid = peer.id().bare_id().unwrap_or(0);
                                    let name = peer.name().unwrap_or(clean).to_string();
                                    let uname = peer.username().map(|s| s.to_string());
                                    let mut access_hash = None;
                                    let mut st_str = "unknown";
                                    let mut last_seen = None;
                                    if let Peer::User(u) = peer {
                                        if let tl::enums::User::User(raw_u) = u.raw {
                                            uid = raw_u.id;
                                            access_hash = raw_u.access_hash;
                                            let (s, ls) = extract_status(raw_u.status.as_ref());
                                            st_str = s;
                                            last_seen = ls;
                                        }
                                    }
                                    let g = db.lock().unwrap();
                                    let _ = g.upsert_target(uid, &name, uname.as_deref(), access_hash);
                                    let _ = g.record_status(uid, st_str, last_seen);
                                    let _ = g.add_log("info", &format!("Добавлен: {name} (@{})", uname.as_deref().unwrap_or("")));
                                    DaemonResponse { ok: true, message: format!("Добавлен: {name}") }
                                }
                                Ok(None) => DaemonResponse { ok: false, message: format!("Пользователь '{identifier}' не найден") },
                                Err(e) => DaemonResponse { ok: false, message: format!("Ошибка поиска: {e}") },
                            }
                        } else {
                            DaemonResponse { ok: false, message: "Демон не подключён к Telegram".into() }
                        };
                        let _ = reply.send(resp);
                    }
                    DaemonCommand::RemoveUser { user_id } => {
                        let g = db.lock().unwrap();
                        let _ = g.remove_target(user_id);
                        let _ = g.add_log("info", &format!("Удалён юзер ID {user_id}"));
                        let _ = reply.send(DaemonResponse { ok: true, message: "Удалён".into() });
                    }
                    DaemonCommand::PollNow => {
                        if let Some(ref ac) = active_client {
                            poll_targets(&ac.client, &db).await;
                            let _ = reply.send(DaemonResponse { ok: true, message: "Статусы обновлены".into() });
                        } else {
                            let _ = reply.send(DaemonResponse { ok: false, message: "Нет подключения".into() });
                        }
                    }
                    DaemonCommand::ReloadProxy => {
                        if let Some(t) = connect_task.take() {
                            t.abort();
                        }
                        if let Some(old) = active_client.take() {
                            old.shutdown().await;
                        }
                        {
                            let g = db.lock().unwrap();
                            let _ = g.add_log("info", "Переподключение с новым прокси...");
                        }
                        connect_task = Some(spawn_connect(
                            sessions_dir.clone(),
                            Arc::clone(&db),
                            conn_tx.clone(),
                        ));
                        let _ = reply.send(DaemonResponse {
                            ok: true,
                            message: "Переподключение запущено...".into(),
                        });
                    }
                    DaemonCommand::PingProxies => {
                        let db_p = Arc::clone(&db);
                        tokio::spawn(async move {
                            let proxies = db_p.lock().unwrap().list_proxies().unwrap_or_default();
                            for p in proxies {
                                let lat = check_proxy_latency(&p.server, p.port).await;
                                let g = db_p.lock().unwrap();
                                let _ = g.update_proxy_latency(p.id, lat);
                            }
                        });
                        let _ = reply.send(DaemonResponse {
                            ok: true,
                            message: "Проверка пинга запущена".into(),
                        });
                    }
                }
            }
            _ = tokio::signal::ctrl_c() => {
                break;
            }
        }
    }

    if let Some(ac) = active_client {
        ac.shutdown().await;
    }
    let g = db.lock().unwrap();
    let _ = g.close_all_open_sessions();
    let _ = g.set_daemon_status("conn_state", "stopped");
    let _ = std::fs::remove_file(&sock);
    Ok(())
}
