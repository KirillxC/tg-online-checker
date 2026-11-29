use crate::db::{LogEntry, ProxyEntry, TargetUser, TrackerDb, UserStats};
use crate::ipc::{DaemonCommand, send_command};
use crate::proxy_bridge::parse_proxy_input;
use crate::systemd;
use anyhow::Result;
use chrono::{Local, TimeZone};
use crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEventKind, KeyModifiers,
    MouseButton, MouseEventKind,
};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, Borders, Cell, Clear, Paragraph, Row, Table, TableState, Wrap,
};
use std::io;
use std::path::PathBuf;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq, Eq)]
enum ChartMode {
    Hourly,
    Timeline,
    Weekly,
}

#[derive(Clone, PartialEq, Eq)]
enum Modal {
    None,
    AddUser(String),
    ProxyManager,
    AddProxy(String),
}

#[derive(Default)]
struct HitAreas {
    btn_proxy_header: Rect,
    btn_systemd_restart: Rect,
    users_table: Rect,
    users_row_start_y: u16,
    tab_hourly: Rect,
    tab_timeline: Rect,
    tab_weekly: Rect,
    footer_add: Rect,
    footer_del: Rect,
    footer_refresh: Rect,
    footer_proxy: Rect,
    footer_quit: Rect,
    // Proxy modal areas
    proxy_table: Rect,
    proxy_row_start_y: u16,
    proxy_btn_activate: Rect,
    proxy_btn_add: Rect,
    proxy_btn_ping: Rect,
    proxy_btn_delete: Rect,
    proxy_btn_close: Rect,
}

fn contains(r: Rect, x: u16, y: u16) -> bool {
    r.width > 0 && r.height > 0 && x >= r.x && x < r.x + r.width && y >= r.y && y < r.y + r.height
}

fn format_duration(seconds: f64) -> String {
    let sec = seconds.max(0.0).round() as u64;
    if sec < 60 {
        return format!("{sec}с");
    }
    let minutes = sec / 60;
    let rem_s = sec % 60;
    let hours = minutes / 60;
    let rem_m = minutes % 60;
    if hours > 0 {
        format!("{hours}ч {rem_m:02}м")
    } else {
        format!("{minutes}м {rem_s:02}с")
    }
}

fn format_last_seen(ts: Option<f64>, status: &str) -> String {
    if status == "online" {
        return "сейчас".to_string();
    }
    let Some(t) = ts else {
        return "—".to_string();
    };
    let Some(dt) = Local.timestamp_opt(t as i64, 0).single() else {
        return "—".to_string();
    };
    if dt.date_naive() == Local::now().date_naive() {
        dt.format("%H:%M:%S").to_string()
    } else {
        dt.format("%d.%m %H:%M").to_string()
    }
}

fn status_badge(status: &str) -> (&'static str, Color) {
    match status {
        "online" => ("● ONLINE", Color::LightGreen),
        "offline" => ("○ OFFLINE", Color::DarkGray),
        "recently" => ("◐ НЕДАВНО", Color::Yellow),
        "last_week" => ("◌ НЕДЕЛЯ", Color::Rgb(255, 165, 0)),
        "last_month" => ("◌ МЕСЯЦ", Color::Red),
        "hidden" => ("✕ СКРЫТ", Color::Gray),
        _ => ("? —", Color::DarkGray),
    }
}

struct TuiState {
    db: TrackerDb,
    targets: Vec<TargetUser>,
    selected_idx: usize,
    selected_stats: Option<UserStats>,
    proxies: Vec<ProxyEntry>,
    proxy_selected_idx: usize, // 0 = Без прокси (Прямое), 1.. = proxies[idx-1]
    logs: Vec<LogEntry>,
    account_label: String,
    conn_state: String,
    systemd_state: String,
    chart_mode: ChartMode,
    modal: Modal,
    toast: Option<(String, bool, Instant)>,
    hits: HitAreas,
    last_proxy_click: Option<(usize, Instant)>,
}

impl TuiState {
    fn new(db_path: &PathBuf) -> Result<Self> {
        let db = TrackerDb::open(db_path)?;
        let mut s = Self {
            db,
            targets: Vec::new(),
            selected_idx: 0,
            selected_stats: None,
            proxies: Vec::new(),
            proxy_selected_idx: 0,
            logs: Vec::new(),
            account_label: "—".to_string(),
            conn_state: "unknown".to_string(),
            systemd_state: systemd::service_status(),
            chart_mode: ChartMode::Hourly,
            modal: Modal::None,
            toast: None,
            hits: HitAreas::default(),
            last_proxy_click: None,
        };
        s.reload_from_db();
        Ok(s)
    }

    fn set_toast(&mut self, msg: impl Into<String>, is_err: bool) {
        self.toast = Some((msg.into(), is_err, Instant::now()));
    }

    fn reload_from_db(&mut self) {
        self.targets = self.db.get_active_targets().unwrap_or_default();
        if self.selected_idx >= self.targets.len() && !self.targets.is_empty() {
            self.selected_idx = self.targets.len() - 1;
        }
        self.selected_stats = self
            .targets
            .get(self.selected_idx)
            .and_then(|t| self.db.get_user_stats(t.user_id).ok());

        self.proxies = self.db.list_proxies().unwrap_or_default();
        if self.proxy_selected_idx > self.proxies.len() {
            self.proxy_selected_idx = self.proxies.len();
        }
        self.logs = self.db.get_combined_feed(60).unwrap_or_default();
        self.account_label = self
            .db
            .get_daemon_status("account_label")
            .ok()
            .flatten()
            .unwrap_or_else(|| "не подключен".to_string());
        self.conn_state = self
            .db
            .get_daemon_status("conn_state")
            .ok()
            .flatten()
            .unwrap_or_else(|| "stopped".to_string());
        self.systemd_state = systemd::service_status();

        if let Some((_, _, t)) = self.toast {
            if t.elapsed() > Duration::from_secs(4) {
                self.toast = None;
            }
        }
    }
}

pub async fn run_tui(db_path: PathBuf, debug: bool) -> Result<()> {
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen, EnableMouseCapture)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let mut state = TuiState::new(&db_path)?;
    let mut last_refresh = Instant::now();

    let res = loop {
        if last_refresh.elapsed() >= Duration::from_millis(800) {
            state.reload_from_db();
            last_refresh = Instant::now();
        }

        terminal.draw(|f| draw_ui(f, &mut state))?;

        if event::poll(Duration::from_millis(100))? {
            match event::read()? {
                Event::Key(key) if matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) => {
                    if handle_key(&mut state, key).await {
                        break Ok(());
                    }
                    state.reload_from_db();
                }
                Event::Mouse(mouse) => {
                    if handle_mouse(&mut state, mouse).await {
                        break Ok(());
                    }
                    state.reload_from_db();
                }
                _ => {}
            }
        }
    };

    disable_raw_mode()?;
    execute!(
        terminal.backend_mut(),
        LeaveAlternateScreen,
        DisableMouseCapture
    )?;
    terminal.show_cursor()?;

    state.reload_from_db();
    let limit = if debug { 30 } else { 10 };
    let logs = state.db.get_recent_logs(limit).unwrap_or_default();
    if debug || logs.iter().any(|l| l.level == "error") {
        eprintln!("\n--- Логи TG Online Tracker (conn: {}, systemd: {}) ---", state.conn_state, state.systemd_state);
        for l in logs {
            let t = Local
                .timestamp_opt(l.ts as i64, 0)
                .single()
                .map(|d| d.format("%H:%M:%S").to_string())
                .unwrap_or_default();
            eprintln!("[{t}] [{}] {}", l.level, l.message);
        }
    }

    res
}

async fn handle_key(state: &mut TuiState, key: event::KeyEvent) -> bool {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    if ctrl && matches!(key.code, KeyCode::Char('q' | 'Q' | 'й' | 'Й')) {
        return true;
    }

    match &mut state.modal {
        Modal::AddUser(buf) => {
            match key.code {
                KeyCode::Esc => state.modal = Modal::None,
                KeyCode::Enter => {
                    let ident = buf.trim().to_string();
                    state.modal = Modal::None;
                    if !ident.is_empty() {
                        match send_command(&DaemonCommand::AddUser { identifier: ident }).await {
                            Ok(r) => state.set_toast(r.message, !r.ok),
                            Err(e) => state.set_toast(format!("Демон недоступен: {e}"), true),
                        }
                    }
                }
                KeyCode::Backspace => {
                    buf.pop();
                }
                KeyCode::Char(c) => {
                    buf.push(c);
                }
                _ => {}
            }
            return false;
        }
        Modal::AddProxy(buf) => {
            match key.code {
                KeyCode::Esc => state.modal = Modal::ProxyManager,
                KeyCode::Enter => {
                    let raw = buf.trim().to_string();
                    if !raw.is_empty() {
                        match parse_proxy_input(&raw) {
                            Ok(p) => {
                                if let Ok(id) = state.db.add_proxy(
                                    &p.name,
                                    &p.kind,
                                    &p.server,
                                    p.port,
                                    p.secret.as_deref(),
                                ) {
                                    state.set_toast(format!("Прокси {} добавлен", p.name), false);
                                    state.reload_from_db();
                                    if let Some(pos) = state.proxies.iter().position(|x| x.id == id) {
                                        state.proxy_selected_idx = pos + 1;
                                    }
                                    let _ = send_command(&DaemonCommand::PingProxies).await;
                                }
                                state.modal = Modal::ProxyManager;
                            }
                            Err(e) => {
                                state.set_toast(format!("Ошибка прокси: {e}"), true);
                            }
                        }
                    } else {
                        state.modal = Modal::ProxyManager;
                    }
                }
                KeyCode::Backspace => {
                    buf.pop();
                }
                KeyCode::Char(c) => {
                    buf.push(c);
                }
                _ => {}
            }
            return false;
        }
        Modal::ProxyManager => {
            match key.code {
                KeyCode::Esc | KeyCode::Char('p' | 'P' | 'з' | 'З') => {
                    state.modal = Modal::None;
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    if state.proxy_selected_idx > 0 {
                        state.proxy_selected_idx -= 1;
                    }
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    if state.proxy_selected_idx < state.proxies.len() {
                        state.proxy_selected_idx += 1;
                    }
                }
                KeyCode::Enter => {
                    activate_selected_proxy(state).await;
                }
                KeyCode::Char('a' | 'A' | 'ф' | 'Ф') => {
                    state.modal = Modal::AddProxy(String::new());
                }
                KeyCode::Char('t' | 'T' | 'е' | 'Е') => {
                    ping_proxies(state).await;
                }
                KeyCode::Char('d' | 'D' | 'в' | 'В') | KeyCode::Delete => {
                    delete_selected_proxy(state).await;
                }
                _ => {}
            }
            return false;
        }
        Modal::None => {}
    }

    match key.code {
        KeyCode::Up | KeyCode::Char('k') => {
            if state.selected_idx > 0 {
                state.selected_idx -= 1;
            }
        }
        KeyCode::Down | KeyCode::Char('j') => {
            if state.selected_idx + 1 < state.targets.len() {
                state.selected_idx += 1;
            }
        }
        KeyCode::Char('1') => state.chart_mode = ChartMode::Hourly,
        KeyCode::Char('2') => state.chart_mode = ChartMode::Timeline,
        KeyCode::Char('3') => state.chart_mode = ChartMode::Weekly,
        KeyCode::Char('a' | 'A' | 'ф' | 'Ф') => {
            state.modal = Modal::AddUser(String::new());
        }
        KeyCode::Char('d' | 'D' | 'в' | 'В') | KeyCode::Delete => {
            delete_selected_user(state).await;
        }
        KeyCode::Char('r' | 'R' | 'к' | 'К') => {
            refresh_now(state).await;
        }
        KeyCode::Char('p' | 'P' | 'з' | 'З') => {
            state.modal = Modal::ProxyManager;
        }
        KeyCode::Char('s' | 'S' | 'ы' | 'Ы') => {
            restart_systemd_action(state);
        }
        _ => {}
    }
    false
}

async fn handle_mouse(state: &mut TuiState, mouse: event::MouseEvent) -> bool {
    let x = mouse.column;
    let y = mouse.row;

    match mouse.kind {
        MouseEventKind::ScrollUp => {
            if state.modal == Modal::ProxyManager {
                if state.proxy_selected_idx > 0 {
                    state.proxy_selected_idx -= 1;
                }
            } else if state.modal == Modal::None && state.selected_idx > 0 {
                state.selected_idx -= 1;
            }
            return false;
        }
        MouseEventKind::ScrollDown => {
            if state.modal == Modal::ProxyManager {
                if state.proxy_selected_idx < state.proxies.len() {
                    state.proxy_selected_idx += 1;
                }
            } else if state.modal == Modal::None && state.selected_idx + 1 < state.targets.len() {
                state.selected_idx += 1;
            }
            return false;
        }
        MouseEventKind::Down(MouseButton::Left) => {}
        _ => return false,
    }

    if state.modal == Modal::ProxyManager {
        if contains(state.hits.proxy_btn_activate, x, y) {
            activate_selected_proxy(state).await;
        } else if contains(state.hits.proxy_btn_add, x, y) {
            state.modal = Modal::AddProxy(String::new());
        } else if contains(state.hits.proxy_btn_ping, x, y) {
            ping_proxies(state).await;
        } else if contains(state.hits.proxy_btn_delete, x, y) {
            delete_selected_proxy(state).await;
        } else if contains(state.hits.proxy_btn_close, x, y) {
            state.modal = Modal::None;
        } else if contains(state.hits.proxy_table, x, y) && y >= state.hits.proxy_row_start_y {
            let row = (y - state.hits.proxy_row_start_y) as usize;
            if row <= state.proxies.len() {
                let is_double = state
                    .last_proxy_click
                    .is_some_and(|(prev, t)| prev == row && t.elapsed() < Duration::from_millis(450));
                state.proxy_selected_idx = row;
                state.last_proxy_click = Some((row, Instant::now()));
                if is_double {
                    activate_selected_proxy(state).await;
                }
            }
        }
        return false;
    }

    if state.modal != Modal::None {
        return false;
    }

    if contains(state.hits.btn_proxy_header, x, y) || contains(state.hits.footer_proxy, x, y) {
        state.modal = Modal::ProxyManager;
    } else if contains(state.hits.btn_systemd_restart, x, y) {
        restart_systemd_action(state);
    } else if contains(state.hits.tab_hourly, x, y) {
        state.chart_mode = ChartMode::Hourly;
    } else if contains(state.hits.tab_timeline, x, y) {
        state.chart_mode = ChartMode::Timeline;
    } else if contains(state.hits.tab_weekly, x, y) {
        state.chart_mode = ChartMode::Weekly;
    } else if contains(state.hits.footer_add, x, y) {
        state.modal = Modal::AddUser(String::new());
    } else if contains(state.hits.footer_del, x, y) {
        delete_selected_user(state).await;
    } else if contains(state.hits.footer_refresh, x, y) {
        refresh_now(state).await;
    } else if contains(state.hits.footer_quit, x, y) {
        return true;
    } else if contains(state.hits.users_table, x, y) && y >= state.hits.users_row_start_y {
        let row = (y - state.hits.users_row_start_y) as usize;
        if row < state.targets.len() {
            state.selected_idx = row;
        }
    }

    false
}

async fn delete_selected_user(state: &mut TuiState) {
    if let Some(t) = state.targets.get(state.selected_idx).cloned() {
        match send_command(&DaemonCommand::RemoveUser { user_id: t.user_id }).await {
            Ok(r) => state.set_toast(r.message, !r.ok),
            Err(_) => {
                let _ = state.db.remove_target(t.user_id);
                state.set_toast(format!("Удалён: {}", t.display_name), false);
            }
        }
    }
}

async fn refresh_now(state: &mut TuiState) {
    match send_command(&DaemonCommand::PollNow).await {
        Ok(r) => state.set_toast(r.message, !r.ok),
        Err(e) => state.set_toast(format!("Демон не отвечает: {e}"), true),
    }
}

fn restart_systemd_action(state: &mut TuiState) {
    let res = if systemd::service_status() == "not-installed" {
        if let (Ok(cwd), Ok(exe)) = (std::env::current_dir(), std::env::current_exe()) {
            systemd::install_and_start(&cwd, &exe).map(|_| ())
        } else {
            Err(anyhow::anyhow!("Не удалось определить путь"))
        }
    } else {
        systemd::restart_service()
    };
    match res {
        Ok(()) => state.set_toast("systemd сервис перезапущен", false),
        Err(e) => state.set_toast(format!("Ошибка systemd: {e}"), true),
    }
}

async fn activate_selected_proxy(state: &mut TuiState) {
    let proxy_id = if state.proxy_selected_idx == 0 {
        None
    } else {
        state.proxies.get(state.proxy_selected_idx - 1).map(|p| p.id)
    };
    if let Err(e) = state.db.set_active_proxy(proxy_id) {
        state.set_toast(format!("Ошибка БД: {e}"), true);
        return;
    }
    match send_command(&DaemonCommand::ReloadProxy).await {
        Ok(r) => state.set_toast(r.message, !r.ok),
        Err(e) => state.set_toast(format!("Сохранён, но демон не отвечает: {e}"), true),
    }
}

async fn ping_proxies(state: &mut TuiState) {
    state.set_toast("Проверка задержки прокси...", false);
    match send_command(&DaemonCommand::PingProxies).await {
        Ok(r) => state.set_toast(r.message, !r.ok),
        Err(e) => state.set_toast(format!("Ошибка пинга: {e}"), true),
    }
}

async fn delete_selected_proxy(state: &mut TuiState) {
    if state.proxy_selected_idx == 0 {
        state.set_toast("Прямое подключение нельзя удалить", true);
        return;
    }
    if let Some(p) = state.proxies.get(state.proxy_selected_idx - 1).cloned() {
        let was_active = p.is_active;
        let _ = state.db.delete_proxy(p.id);
        state.set_toast(format!("Прокси {} удалён", p.name), false);
        if was_active {
            let _ = send_command(&DaemonCommand::ReloadProxy).await;
        }
    }
}

fn draw_ui(f: &mut ratatui::Frame, state: &mut TuiState) {
    let area = f.area();
    let root = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3), // Header
            Constraint::Min(10),   // Main body
            Constraint::Length(3), // Footer
        ])
        .split(area);

    draw_header(f, root[0], state);
    draw_body(f, root[1], state);
    draw_footer(f, root[2], state);

    match &state.modal {
        Modal::None => {}
        Modal::AddUser(buf) => draw_input_modal(
            f,
            area,
            " Добавить пользователя ",
            "Введите @username (Enter — добавить, Esc — отмена):",
            buf,
        ),
        Modal::ProxyManager => draw_proxy_modal(f, area, state),
        Modal::AddProxy(buf) => draw_input_modal(
            f,
            area,
            " Добавить MTProto / SOCKS5 прокси ",
            "Вставьте tg://proxy?server=...&port=...&secret=... или socks5://ip:port:",
            buf,
        ),
    }
}

fn draw_header(f: &mut ratatui::Frame, area: Rect, state: &mut TuiState) {
    let chunks = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Min(30),
            Constraint::Length(18),
            Constraint::Length(22),
        ])
        .split(area);

    let active_proxy = state
        .proxies
        .iter()
        .find(|p| p.is_active)
        .map(|p| {
            let lat = p
                .latency_ms
                .map(|ms| format!(" ({ms}ms)"))
                .unwrap_or_default();
            format!("MTProto: {}{}", p.name, lat)
        })
        .unwrap_or_else(|| "Прямое подключение".to_string());

    let svc_color = if state.systemd_state == "active" {
        Color::LightGreen
    } else {
        Color::Red
    };
    let tg_color = if state.conn_state == "connected" {
        Color::LightGreen
    } else if state.conn_state == "connecting" {
        Color::Yellow
    } else {
        Color::Red
    };

    let info_line = Line::from(vec![
        Span::styled(
            " TG Tracker ",
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw("│ systemd: "),
        Span::styled(&state.systemd_state, Style::default().fg(svc_color)),
        Span::raw(" │ TG: "),
        Span::styled(&state.account_label, Style::default().fg(tg_color)),
        Span::raw(" │ Прокси: "),
        Span::styled(active_proxy, Style::default().fg(Color::Yellow)),
    ]);

    let title_block = Paragraph::new(info_line)
        .block(Block::default().borders(Borders::ALL).border_style(Style::default().fg(Color::DarkGray)));
    f.render_widget(title_block, chunks[0]);

    state.hits.btn_proxy_header = chunks[1];
    let proxy_btn = Paragraph::new(Line::from(Span::styled(
        " [P] Прокси ",
        Style::default()
            .fg(Color::Black)
            .bg(Color::Yellow)
            .add_modifier(Modifier::BOLD),
    )))
    .alignment(ratatui::layout::Alignment::Center)
    .block(Block::default().borders(Borders::ALL).border_style(Style::default().fg(Color::Yellow)));
    f.render_widget(proxy_btn, chunks[1]);

    state.hits.btn_systemd_restart = chunks[2];
    let svc_btn = Paragraph::new(Line::from(Span::styled(
        " [S] Рестарт сервиса ",
        Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD),
    )))
    .alignment(ratatui::layout::Alignment::Center)
    .block(Block::default().borders(Borders::ALL).border_style(Style::default().fg(Color::Cyan)));
    f.render_widget(svc_btn, chunks[2]);
}

fn draw_body(f: &mut ratatui::Frame, area: Rect, state: &mut TuiState) {
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(42), Constraint::Percentage(58)])
        .split(area);

    // Left: Users table
    state.hits.users_table = cols[0];
    state.hits.users_row_start_y = cols[0].y + 2; // border(1) + header(1)

    let rows: Vec<Row> = state
        .targets
        .iter()
        .map(|t| {
            let (st_text, st_col) = status_badge(&t.last_status);
            let today_sec = state
                .db
                .get_user_stats(t.user_id)
                .map(|s| s.today_seconds)
                .unwrap_or(0.0);
            let uname = t
                .username
                .as_ref()
                .map(|u| format!("@{u}"))
                .unwrap_or_else(|| t.user_id.to_string());
            Row::new(vec![
                Cell::from(t.display_name.clone()),
                Cell::from(uname),
                Cell::from(Span::styled(st_text, Style::default().fg(st_col))),
                Cell::from(format_duration(today_sec)),
                Cell::from(format_last_seen(t.last_seen, &t.last_status)),
            ])
        })
        .collect();

    let header = Row::new(vec!["Имя", "Юзер", "Статус", "Сегодня", "Был"])
        .style(Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD));

    let table = Table::new(
        rows,
        [
            Constraint::Min(10),
            Constraint::Min(10),
            Constraint::Length(11),
            Constraint::Length(8),
            Constraint::Length(11),
        ],
    )
    .header(header)
    .block(
        Block::default()
            .title(" Отслеживаемые пользователи ")
            .borders(Borders::ALL)
            .border_style(Style::default().fg(Color::Blue)),
    )
    .row_highlight_style(
        Style::default()
            .bg(Color::Rgb(30, 60, 100))
            .add_modifier(Modifier::BOLD),
    );

    let mut tstate = TableState::default();
    if !state.targets.is_empty() {
        tstate.select(Some(state.selected_idx));
    }
    f.render_stateful_widget(table, cols[0], &mut tstate);

    // Right: Summary + Tabs + Chart + Logs
    let right = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(5),  // Summary
            Constraint::Length(3),  // Chart tabs
            Constraint::Length(13), // Chart
            Constraint::Min(5),     // Logs
        ])
        .split(cols[1]);

    draw_summary(f, right[0], state);
    draw_chart_tabs(f, right[1], state);
    draw_chart(f, right[2], state);
    draw_logs(f, right[3], state);
}

fn draw_summary(f: &mut ratatui::Frame, area: Rect, state: &TuiState) {
    let content = if let (Some(t), Some(st)) = (
        state.targets.get(state.selected_idx),
        state.selected_stats.as_ref(),
    ) {
        let (st_text, st_col) = status_badge(&t.last_status);
        let uname = t
            .username
            .as_ref()
            .map(|u| format!("@{u}"))
            .unwrap_or_else(|| format!("ID {}", t.user_id));
        let peak = st
            .peak_hour
            .map(|h| format!("{h:02}:00–{h:02}:59"))
            .unwrap_or_else(|| "—".to_string());
        vec![
            Line::from(vec![
                Span::styled(&t.display_name, Style::default().add_modifier(Modifier::BOLD)),
                Span::raw(format!(" ({uname})  ")),
                Span::styled(st_text, Style::default().fg(st_col).add_modifier(Modifier::BOLD)),
            ]),
            Line::from(vec![
                Span::raw("Сегодня: "),
                Span::styled(
                    format_duration(st.today_seconds),
                    Style::default().fg(Color::LightGreen).add_modifier(Modifier::BOLD),
                ),
                Span::raw("  │  7 дней: "),
                Span::styled(
                    format_duration(st.week_seconds),
                    Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD),
                ),
                Span::raw("  │  Всего: "),
                Span::raw(format_duration(st.total_seconds)),
            ]),
            Line::from(vec![
                Span::raw(format!("Заходов сегодня: {}  │  Ср. сессия: {}  │  Пик: ", st.sessions_today, format_duration(st.avg_session_seconds))),
                Span::styled(peak, Style::default().fg(Color::Yellow)),
            ]),
        ]
    } else {
        vec![Line::from(
            "Нет выбранного пользователя. Нажмите [a] чтобы добавить @username.",
        )]
    };

    let p = Paragraph::new(content).block(
        Block::default()
            .title(" Сводка ")
            .borders(Borders::ALL)
            .border_style(Style::default().fg(Color::Blue)),
    );
    f.render_widget(p, area);
}

fn draw_chart_tabs(f: &mut ratatui::Frame, area: Rect, state: &mut TuiState) {
    let tabs = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Length(16),
            Constraint::Length(16),
            Constraint::Length(14),
            Constraint::Min(1),
        ])
        .split(area);

    state.hits.tab_hourly = tabs[0];
    state.hits.tab_timeline = tabs[1];
    state.hits.tab_weekly = tabs[2];

    fn render_tab<'a>(title: &'a str, active: bool) -> Paragraph<'a> {
        let style = if active {
            Style::default()
                .fg(Color::Black)
                .bg(Color::Cyan)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(Color::Gray)
        };
        Paragraph::new(Line::from(Span::styled(title, style)))
            .alignment(ratatui::layout::Alignment::Center)
            .block(Block::default().borders(Borders::ALL))
    }

    f.render_widget(
        render_tab("[1] 24 часа", state.chart_mode == ChartMode::Hourly),
        tabs[0],
    );
    f.render_widget(
        render_tab("[2] Таймлайн", state.chart_mode == ChartMode::Timeline),
        tabs[1],
    );
    f.render_widget(
        render_tab("[3] 7 дней", state.chart_mode == ChartMode::Weekly),
        tabs[2],
    );
}

fn draw_chart(f: &mut ratatui::Frame, area: Rect, state: &TuiState) {
    let lines: Vec<Line> = if let Some(st) = state.selected_stats.as_ref() {
        match state.chart_mode {
            ChartMode::Hourly => render_hourly_lines(st),
            ChartMode::Timeline => render_timeline_lines(st),
            ChartMode::Weekly => render_weekly_lines(st),
        }
    } else {
        vec![Line::from("Нет данных для графика")]
    };

    let p = Paragraph::new(lines).block(
        Block::default()
            .title(" График активности ")
            .borders(Borders::ALL)
            .border_style(Style::default().fg(Color::Blue)),
    );
    f.render_widget(p, area);
}

fn render_hourly_lines(st: &UserStats) -> Vec<Line<'static>> {
    const BLOCKS: [char; 9] = [' ', '▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    let max_val = st.hourly_minutes_24h.iter().copied().fold(0.0_f64, f64::max);
    let scale_max = if max_val > 0.0 {
        (max_val * 1.15).clamp(10.0, 60.0)
    } else {
        60.0
    };
    let height = 7;
    let mut lines = Vec::new();

    for row in (1..=height).rev() {
        let mut spans = Vec::new();
        let y_val = ((scale_max * row as f64) / height as f64).round() as i32;
        if row == height || row == (height + 1) / 2 || row == 1 {
            spans.push(Span::styled(
                format!("{y_val:>2}м │ "),
                Style::default().fg(Color::DarkGray),
            ));
        } else {
            spans.push(Span::styled("    │ ", Style::default().fg(Color::DarkGray)));
        }

        for &val in &st.hourly_minutes_24h {
            let norm = (val / scale_max) * height as f64;
            let full = (row - 1) as f64;
            let (ch, col) = if norm >= row as f64 {
                (
                    "██".to_string(),
                    if val >= scale_max * 0.6 {
                        Color::LightGreen
                    } else {
                        Color::Green
                    },
                )
            } else if norm > full {
                let idx = ((norm - full) * 8.0).round().clamp(1.0, 8.0) as usize;
                let c = BLOCKS[idx];
                (format!("{c}{c}"), Color::Green)
            } else {
                ("  ".to_string(), Color::DarkGray)
            };
            spans.push(Span::styled(ch, Style::default().fg(col)));
            spans.push(Span::raw(" "));
        }
        lines.push(Line::from(spans));
    }

    let mut axis = vec![Span::styled("    └─", Style::default().fg(Color::DarkGray))];
    axis.push(Span::styled(
        "───".repeat(st.hourly_labels_24h.len()),
        Style::default().fg(Color::DarkGray),
    ));
    lines.push(Line::from(axis));

    let mut lbls = vec![Span::raw("      ")];
    for &h in &st.hourly_labels_24h {
        let st_h = if h % 3 == 0 {
            Style::default().fg(Color::White).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(Color::DarkGray)
        };
        lbls.push(Span::styled(format!("{h:02} "), st_h));
    }
    lines.push(Line::from(lbls));
    lines
}

fn render_timeline_lines(st: &UserStats) -> Vec<Line<'static>> {
    let mut lines = vec![
        Line::from(Span::styled(
            "Таймлайн сегодня (1 символ = 15 минут):",
            Style::default().fg(Color::Cyan),
        )),
        Line::from(""),
    ];

    for block in 0..4 {
        let start_h = block * 6;
        let end_h = start_h + 6;
        let mut spans = vec![Span::styled(
            format!(" {start_h:02}:00–{:02}:59  ", end_h - 1),
            Style::default().fg(Color::White).add_modifier(Modifier::BOLD),
        )];
        for h in start_h..end_h {
            for q in 0..4 {
                let val = st.timeline_today_slots[h * 4 + q];
                let (ch, col) = if val < 0.0 {
                    ("·", Color::DarkGray)
                } else if val == 0.0 {
                    ("░", Color::Gray)
                } else if val < 0.2 {
                    ("▒", Color::Green)
                } else if val < 0.6 {
                    ("▓", Color::Green)
                } else {
                    ("█", Color::LightGreen)
                };
                spans.push(Span::styled(ch, Style::default().fg(col)));
            }
            spans.push(Span::raw(" "));
        }
        lines.push(Line::from(spans));
    }

    lines.push(Line::from(""));
    lines.push(Line::from(vec![
        Span::raw(" "),
        Span::styled("█", Style::default().fg(Color::LightGreen)),
        Span::raw(" >60%  "),
        Span::styled("▓", Style::default().fg(Color::Green)),
        Span::raw(" 20-60%  "),
        Span::styled("░", Style::default().fg(Color::Gray)),
        Span::raw(" оффлайн  "),
        Span::styled("·", Style::default().fg(Color::DarkGray)),
        Span::raw(" впереди"),
    ]));
    lines
}

fn render_weekly_lines(st: &UserStats) -> Vec<Line<'static>> {
    let max_m = st
        .daily_minutes_7d
        .iter()
        .map(|(_, m)| *m)
        .fold(0.0_f64, f64::max)
        .max(10.0);
    let bar_w = 32usize;
    let mut lines = vec![
        Line::from(Span::styled(
            "Онлайн по дням за последние 7 дней:",
            Style::default().fg(Color::Cyan),
        )),
        Line::from(""),
    ];

    for (i, (lbl, mins)) in st.daily_minutes_7d.iter().enumerate() {
        let is_today = i + 1 == st.daily_minutes_7d.len();
        let filled = if *mins > 0.0 {
            ((*mins / max_m) * bar_w as f64)
                .round()
                .clamp(1.0, bar_w as f64) as usize
        } else {
            0
        };
        let empty = bar_w - filled;
        let bar_col = if is_today {
            Color::LightGreen
        } else {
            Color::Green
        };
        lines.push(Line::from(vec![
            Span::styled(
                format!(" {lbl} │ "),
                if is_today {
                    Style::default().fg(Color::White).add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(Color::Gray)
                },
            ),
            Span::styled("█".repeat(filled), Style::default().fg(bar_col)),
            Span::styled("░".repeat(empty), Style::default().fg(Color::DarkGray)),
            Span::raw(format!("  {}", format_duration(mins * 60.0))),
            if is_today {
                Span::styled(" (сегодня)", Style::default().fg(Color::Cyan))
            } else {
                Span::raw("")
            },
        ]));
    }
    lines
}

fn draw_logs(f: &mut ratatui::Frame, area: Rect, state: &TuiState) {
    let max_rows = area.height.saturating_sub(2) as usize;
    let start = state.logs.len().saturating_sub(max_rows);
    let lines: Vec<Line> = state.logs[start..]
        .iter()
        .map(|l| {
            let time_str = Local
                .timestamp_opt(l.ts as i64, 0)
                .single()
                .map(|d| d.format("%H:%M:%S").to_string())
                .unwrap_or_default();
            let col = match l.level.as_str() {
                "error" => Color::Red,
                "warn" => Color::Yellow,
                "online" => Color::LightGreen,
                "offline" => Color::DarkGray,
                "status" => Color::Yellow,
                _ => Color::Gray,
            };
            Line::from(vec![
                Span::styled(format!("{time_str} "), Style::default().fg(Color::DarkGray)),
                Span::styled(&l.message, Style::default().fg(col)),
            ])
        })
        .collect();

    let p = Paragraph::new(lines)
        .wrap(Wrap { trim: true })
        .block(
            Block::default()
                .title(" Логи демона ")
                .borders(Borders::ALL)
                .border_style(Style::default().fg(Color::DarkGray)),
        );
    f.render_widget(p, area);
}

fn draw_footer(f: &mut ratatui::Frame, area: Rect, state: &mut TuiState) {
    let chunks = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Length(14),
            Constraint::Length(13),
            Constraint::Length(14),
            Constraint::Length(13),
            Constraint::Length(16),
            Constraint::Min(10),
        ])
        .split(area);

    state.hits.footer_add = chunks[0];
    state.hits.footer_del = chunks[1];
    state.hits.footer_refresh = chunks[2];
    state.hits.footer_proxy = chunks[3];
    state.hits.footer_quit = chunks[4];

    fn btn<'a>(text: &'a str, col: Color) -> Paragraph<'a> {
        Paragraph::new(Line::from(Span::styled(
            text,
            Style::default().fg(col).add_modifier(Modifier::BOLD),
        )))
        .alignment(ratatui::layout::Alignment::Center)
        .block(Block::default().borders(Borders::ALL).border_style(Style::default().fg(Color::DarkGray)))
    }

    f.render_widget(btn("[a] Добавить", Color::LightGreen), chunks[0]);
    f.render_widget(btn("[d] Удалить", Color::Red), chunks[1]);
    f.render_widget(btn("[r] Обновить", Color::Cyan), chunks[2]);
    f.render_widget(btn("[p] Прокси", Color::Yellow), chunks[3]);
    f.render_widget(btn("[Ctrl+Q] Выход", Color::Gray), chunks[4]);

    let toast_line = if let Some((msg, is_err, _)) = &state.toast {
        Line::from(Span::styled(
            format!(" {msg}"),
            Style::default()
                .fg(if *is_err { Color::Red } else { Color::LightGreen })
                .add_modifier(Modifier::BOLD),
        ))
    } else {
        Line::from(Span::styled(
            " Поддержка мыши и RU/EN раскладки включена",
            Style::default().fg(Color::DarkGray),
        ))
    };
    let status_box = Paragraph::new(toast_line)
        .block(Block::default().borders(Borders::ALL).border_style(Style::default().fg(Color::DarkGray)));
    f.render_widget(status_box, chunks[5]);
}

fn centered_rect(percent_x: u16, height: u16, r: Rect) -> Rect {
    let v = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Min(1),
            Constraint::Length(height),
            Constraint::Min(1),
        ])
        .split(r);
    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ])
        .split(v[1])[1]
}

fn draw_input_modal(f: &mut ratatui::Frame, area: Rect, title: &str, hint: &str, buf: &str) {
    let popup = centered_rect(60, 7, area);
    f.render_widget(Clear, popup);
    let block = Block::default()
        .title(title)
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::Cyan));
    let inner = block.inner(popup);
    f.render_widget(block, popup);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(2), Constraint::Length(3)])
        .split(inner);

    f.render_widget(
        Paragraph::new(hint).style(Style::default().fg(Color::Gray)),
        chunks[0],
    );
    f.render_widget(
        Paragraph::new(format!("{buf}▌")).block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(Color::Yellow)),
        ),
        chunks[1],
    );
}

fn draw_proxy_modal(f: &mut ratatui::Frame, area: Rect, state: &mut TuiState) {
    let popup = centered_rect(76, 20, area);
    f.render_widget(Clear, popup);

    let outer = Block::default()
        .title(" Управление MTProto / SOCKS5 Proxy (мышь и клавиатура) ")
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::Yellow));
    let inner = outer.inner(popup);
    f.render_widget(outer, popup);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(8), Constraint::Length(3)])
        .split(inner);

    state.hits.proxy_table = chunks[0];
    state.hits.proxy_row_start_y = chunks[0].y + 2;

    let any_active = state.proxies.iter().any(|p| p.is_active);
    let mut rows = vec![Row::new(vec![
        Cell::from(if !any_active { "● АКТИВЕН" } else { "○" }),
        Cell::from("DIRECT"),
        Cell::from("Без прокси (прямое подключение)"),
        Cell::from("—"),
        Cell::from("—"),
    ])];

    for p in &state.proxies {
        let act = if p.is_active { "● АКТИВЕН" } else { "○" };
        let sec = p
            .secret
            .as_deref()
            .map(|s| {
                if s.len() > 10 {
                    format!("{}…{}", &s[..6], &s[s.len() - 4..])
                } else {
                    s.to_string()
                }
            })
            .unwrap_or_else(|| "—".to_string());
        let lat = p
            .latency_ms
            .map(|ms| format!("{ms} ms"))
            .unwrap_or_else(|| "—".to_string());
        rows.push(Row::new(vec![
            Cell::from(Span::styled(
                act,
                Style::default().fg(if p.is_active {
                    Color::LightGreen
                } else {
                    Color::DarkGray
                }),
            )),
            Cell::from(p.kind.to_uppercase()),
            Cell::from(p.name.clone()),
            Cell::from(sec),
            Cell::from(lat),
        ]));
    }

    let hdr = Row::new(vec!["Статус", "Тип", "Сервер:Порт", "Секрет", "Пинг"])
        .style(Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD));

    let table = Table::new(
        rows,
        [
            Constraint::Length(12),
            Constraint::Length(9),
            Constraint::Min(22),
            Constraint::Length(14),
            Constraint::Length(9),
        ],
    )
    .header(hdr)
    .block(Block::default().borders(Borders::ALL))
    .row_highlight_style(
        Style::default()
            .bg(Color::Rgb(50, 60, 20))
            .add_modifier(Modifier::BOLD),
    );

    let mut pstate = TableState::default();
    pstate.select(Some(state.proxy_selected_idx));
    f.render_stateful_widget(table, chunks[0], &mut pstate);

    let btns = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Length(19),
            Constraint::Length(16),
            Constraint::Length(13),
            Constraint::Length(14),
            Constraint::Length(14),
            Constraint::Min(1),
        ])
        .split(chunks[1]);

    state.hits.proxy_btn_activate = btns[0];
    state.hits.proxy_btn_add = btns[1];
    state.hits.proxy_btn_ping = btns[2];
    state.hits.proxy_btn_delete = btns[3];
    state.hits.proxy_btn_close = btns[4];

    fn pbtn<'a>(label: &'a str, col: Color) -> Paragraph<'a> {
        Paragraph::new(Line::from(Span::styled(
            label,
            Style::default().fg(col).add_modifier(Modifier::BOLD),
        )))
        .alignment(ratatui::layout::Alignment::Center)
        .block(Block::default().borders(Borders::ALL))
    }

    f.render_widget(pbtn("[Enter] Включить", Color::LightGreen), btns[0]);
    f.render_widget(pbtn("[a] Добавить", Color::Cyan), btns[1]);
    f.render_widget(pbtn("[t] Пинг", Color::Yellow), btns[2]);
    f.render_widget(pbtn("[d] Удалить", Color::Red), btns[3]);
    f.render_widget(pbtn("[Esc] Закрыть", Color::Gray), btns[4]);
}
