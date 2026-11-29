use anyhow::Result;
use chrono::{Duration, Local, TimeZone};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

pub fn now_ts() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TargetUser {
    pub user_id: i64,
    pub access_hash: Option<i64>,
    pub username: Option<String>,
    pub display_name: String,
    pub last_status: String,
    pub last_seen: Option<f64>,
    pub added_at: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProxyEntry {
    pub id: i64,
    pub name: String,
    pub kind: String, // "mtproto" | "socks5" | "http"
    pub server: String,
    pub port: u16,
    pub secret: Option<String>,
    pub is_active: bool,
    pub latency_ms: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct LogEntry {
    pub id: i64,
    pub ts: f64,
    pub level: String,
    pub message: String,
}

#[derive(Debug, Clone)]
pub struct UserStats {
    pub today_seconds: f64,
    pub week_seconds: f64,
    pub total_seconds: f64,
    pub sessions_today: usize,
    pub avg_session_seconds: f64,
    pub peak_hour: Option<u32>,
    pub hourly_minutes_24h: Vec<f64>,
    pub hourly_labels_24h: Vec<u32>,
    pub timeline_today_slots: Vec<f64>,
    pub daily_minutes_7d: Vec<(String, f64)>,
}

pub struct TrackerDb {
    conn: Connection,
}

impl TrackerDb {
    pub fn open(path: &Path) -> Result<Self> {
        let conn = Connection::open(path)?;
        conn.execute_batch(
            "
            PRAGMA journal_mode=WAL;
            PRAGMA busy_timeout=5000;

            CREATE TABLE IF NOT EXISTS targets (
                user_id INTEGER PRIMARY KEY,
                access_hash INTEGER,
                username TEXT,
                display_name TEXT NOT NULL,
                last_status TEXT NOT NULL DEFAULT 'unknown',
                last_seen REAL,
                added_at REAL NOT NULL,
                is_active INTEGER NOT NULL DEFAULT 1
            );

            CREATE TABLE IF NOT EXISTS sessions (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                user_id INTEGER NOT NULL,
                started_at REAL NOT NULL,
                ended_at REAL
            );
            CREATE INDEX IF NOT EXISTS idx_sessions_user_time
                ON sessions(user_id, started_at, ended_at);

            CREATE TABLE IF NOT EXISTS status_events (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                user_id INTEGER NOT NULL,
                status TEXT NOT NULL,
                timestamp REAL NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_events_user_time
                ON status_events(user_id, timestamp);

            CREATE TABLE IF NOT EXISTS proxies (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name TEXT NOT NULL,
                kind TEXT NOT NULL,
                server TEXT NOT NULL,
                port INTEGER NOT NULL,
                secret TEXT,
                is_active INTEGER NOT NULL DEFAULT 0,
                latency_ms INTEGER,
                last_check REAL
            );

            CREATE TABLE IF NOT EXISTS daemon_logs (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                ts REAL NOT NULL,
                level TEXT NOT NULL,
                message TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS daemon_status (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );
            ",
        )?;
        Ok(Self { conn })
    }

    pub fn set_daemon_status(&self, key: &str, value: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO daemon_status (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    pub fn get_daemon_status(&self, key: &str) -> Result<Option<String>> {
        let val = self
            .conn
            .query_row(
                "SELECT value FROM daemon_status WHERE key = ?1",
                params![key],
                |r| r.get(0),
            )
            .optional()?;
        Ok(val)
    }

    pub fn add_log(&self, level: &str, message: &str) -> Result<()> {
        let ts = now_ts();
        self.conn.execute(
            "INSERT INTO daemon_logs (ts, level, message) VALUES (?1, ?2, ?3)",
            params![ts, level, message],
        )?;
        // Держим последние 250 записей
        self.conn.execute(
            "DELETE FROM daemon_logs WHERE id NOT IN (SELECT id FROM daemon_logs ORDER BY id DESC LIMIT 250)",
            [],
        )?;
        Ok(())
    }

    pub fn get_recent_logs(&self, limit: usize) -> Result<Vec<LogEntry>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, ts, level, message FROM daemon_logs ORDER BY id DESC LIMIT ?1",
        )?;
        let rows = stmt
            .query_map(params![limit as i64], |r| {
                Ok(LogEntry {
                    id: r.get(0)?,
                    ts: r.get(1)?,
                    level: r.get(2)?,
                    message: r.get(3)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let mut out = rows;
        out.reverse();
        Ok(out)
    }

    pub fn get_combined_feed(&self, limit: usize) -> Result<Vec<LogEntry>> {
        let mut stmt = self.conn.prepare(
            "
            SELECT ts, level, message FROM (
                SELECT ts, level, message FROM daemon_logs
                UNION ALL
                SELECT
                    e.timestamp AS ts,
                    CASE e.status
                        WHEN 'online' THEN 'online'
                        WHEN 'offline' THEN 'offline'
                        ELSE 'status'
                    END AS level,
                    CASE e.status
                        WHEN 'online' THEN '● ' || t.display_name || COALESCE(' (@' || t.username || ')', '') || ' зашёл в сеть'
                        WHEN 'offline' THEN '○ ' || t.display_name || COALESCE(' (@' || t.username || ')', '') || ' вышел из сети'
                        ELSE '◐ ' || t.display_name || COALESCE(' (@' || t.username || ')', '') || ' → ' || e.status
                    END AS message
                FROM status_events e
                JOIN targets t ON t.user_id = e.user_id
            )
            ORDER BY ts DESC
            LIMIT ?1
            ",
        )?;
        let rows = stmt
            .query_map(params![limit as i64], |r| {
                Ok(LogEntry {
                    id: 0,
                    ts: r.get(0)?,
                    level: r.get(1)?,
                    message: r.get(2)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let mut out = rows;
        out.reverse();
        Ok(out)
    }

    pub fn upsert_target(
        &self,
        user_id: i64,
        display_name: &str,
        username: Option<&str>,
        access_hash: Option<i64>,
    ) -> Result<()> {
        let now = now_ts();
        self.conn.execute(
            "INSERT INTO targets (user_id, access_hash, username, display_name, added_at, is_active)
             VALUES (?1, ?2, ?3, ?4, ?5, 1)
             ON CONFLICT(user_id) DO UPDATE SET
                access_hash = COALESCE(excluded.access_hash, targets.access_hash),
                username = COALESCE(excluded.username, targets.username),
                display_name = excluded.display_name,
                is_active = 1",
            params![user_id, access_hash, username, display_name, now],
        )?;
        Ok(())
    }

    pub fn remove_target(&self, user_id: i64) -> Result<()> {
        let now = now_ts();
        self.close_open_session(user_id, Some(now))?;
        self.conn.execute(
            "UPDATE targets SET is_active = 0 WHERE user_id = ?1",
            params![user_id],
        )?;
        Ok(())
    }

    pub fn get_active_targets(&self) -> Result<Vec<TargetUser>> {
        let mut stmt = self.conn.prepare(
            "SELECT user_id, access_hash, username, display_name, last_status, last_seen, added_at
             FROM targets WHERE is_active = 1 ORDER BY added_at ASC",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok(TargetUser {
                    user_id: r.get(0)?,
                    access_hash: r.get(1)?,
                    username: r.get(2)?,
                    display_name: r.get(3)?,
                    last_status: r.get(4)?,
                    last_seen: r.get(5)?,
                    added_at: r.get(6)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn get_target(&self, user_id: i64) -> Result<Option<TargetUser>> {
        let row = self
            .conn
            .query_row(
                "SELECT user_id, access_hash, username, display_name, last_status, last_seen, added_at
                 FROM targets WHERE user_id = ?1 AND is_active = 1",
                params![user_id],
                |r| {
                    Ok(TargetUser {
                        user_id: r.get(0)?,
                        access_hash: r.get(1)?,
                        username: r.get(2)?,
                        display_name: r.get(3)?,
                        last_status: r.get(4)?,
                        last_seen: r.get(5)?,
                        added_at: r.get(6)?,
                    })
                },
            )
            .optional()?;
        Ok(row)
    }

    pub fn close_open_session(&self, user_id: i64, ended_at: Option<f64>) -> Result<()> {
        let end_ts = ended_at.unwrap_or_else(now_ts);
        let row: Option<(i64, f64)> = self
            .conn
            .query_row(
                "SELECT id, started_at FROM sessions WHERE user_id = ?1 AND ended_at IS NULL ORDER BY id DESC LIMIT 1",
                params![user_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((id, started_at)) = row {
            let final_end = started_at.max(end_ts);
            self.conn.execute(
                "UPDATE sessions SET ended_at = ?1 WHERE id = ?2",
                params![final_end, id],
            )?;
        }
        Ok(())
    }

    pub fn close_all_open_sessions(&self) -> Result<()> {
        let now = now_ts();
        let mut stmt = self
            .conn
            .prepare("SELECT id, started_at FROM sessions WHERE ended_at IS NULL")?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, f64>(1)?)))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        for (id, started_at) in rows {
            self.conn.execute(
                "UPDATE sessions SET ended_at = ?1 WHERE id = ?2",
                params![started_at.max(now), id],
            )?;
        }
        Ok(())
    }

    pub fn record_status(
        &self,
        user_id: i64,
        new_status: &str,
        last_seen: Option<f64>,
    ) -> Result<bool> {
        let now = now_ts();
        let prev: Option<String> = self
            .conn
            .query_row(
                "SELECT last_status FROM targets WHERE user_id = ?1",
                params![user_id],
                |r| r.get(0),
            )
            .optional()?;
        let Some(prev_status) = prev else {
            return Ok(false);
        };
        let changed = prev_status != new_status;

        let effective_last_seen = if new_status == "online" {
            let open: Option<i64> = self
                .conn
                .query_row(
                    "SELECT id FROM sessions WHERE user_id = ?1 AND ended_at IS NULL LIMIT 1",
                    params![user_id],
                    |r| r.get(0),
                )
                .optional()?;
            if open.is_none() {
                self.conn.execute(
                    "INSERT INTO sessions (user_id, started_at, ended_at) VALUES (?1, ?2, NULL)",
                    params![user_id, now],
                )?;
            }
            Some(now)
        } else {
            let close_ts = match last_seen {
                Some(ls) if ls <= now => ls,
                _ => now,
            };
            self.close_open_session(user_id, Some(close_ts))?;
            last_seen
        };

        self.conn.execute(
            "UPDATE targets SET last_status = ?1, last_seen = COALESCE(?2, last_seen) WHERE user_id = ?3",
            params![new_status, effective_last_seen, user_id],
        )?;

        if changed {
            self.conn.execute(
                "INSERT INTO status_events (user_id, status, timestamp) VALUES (?1, ?2, ?3)",
                params![user_id, new_status, now],
            )?;
        }

        Ok(changed)
    }

    fn overlap_seconds(intervals: &[(f64, f64)], win_start: f64, win_end: f64) -> f64 {
        let mut total = 0.0;
        for &(s, e) in intervals {
            if e <= win_start || s >= win_end {
                continue;
            }
            total += e.min(win_end) - s.max(win_start);
        }
        total
    }

    pub fn get_user_stats(&self, user_id: i64) -> Result<UserStats> {
        let now_ts_val = now_ts();
        let now_dt = Local::now();
        let today_start_dt = now_dt
            .date_naive()
            .and_hms_opt(0, 0, 0)
            .unwrap();
        let today_start_local = Local.from_local_datetime(&today_start_dt).unwrap();
        let today_start_ts = today_start_local.timestamp() as f64;
        let week_start_ts = (today_start_local - Duration::days(6)).timestamp() as f64;

        let mut stmt = self.conn.prepare(
            "SELECT started_at, ended_at FROM sessions WHERE user_id = ?1 ORDER BY started_at ASC",
        )?;
        let intervals: Vec<(f64, f64)> = stmt
            .query_map(params![user_id], |r| {
                let s: f64 = r.get(0)?;
                let e: Option<f64> = r.get(1)?;
                Ok((s, e.unwrap_or(now_ts_val)))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;

        let today_seconds = Self::overlap_seconds(&intervals, today_start_ts, now_ts_val);
        let week_seconds = Self::overlap_seconds(&intervals, week_start_ts, now_ts_val);
        let total_seconds: f64 = intervals.iter().map(|&(s, e)| (e - s).max(0.0)).sum();

        let sessions_today = intervals
            .iter()
            .filter(|&&(s, e)| e > today_start_ts && s < now_ts_val)
            .count();

        let avg_session_seconds = if intervals.is_empty() {
            0.0
        } else {
            total_seconds / intervals.len() as f64
        };

        let current_hour_naive = now_dt.date_naive().and_hms_opt(now_dt.hour(), 0, 0).unwrap();
        let current_hour_local = Local.from_local_datetime(&current_hour_naive).unwrap();
        let mut hourly_minutes_24h = Vec::with_capacity(24);
        let mut hourly_labels_24h = Vec::with_capacity(24);

        for offset in (0..24).rev() {
            let h_start_dt = current_hour_local - Duration::hours(offset);
            let h_start = h_start_dt.timestamp() as f64;
            let h_end = now_ts_val.min((h_start_dt + Duration::hours(1)).timestamp() as f64);
            let sec = if h_end > h_start {
                Self::overlap_seconds(&intervals, h_start, h_end)
            } else {
                0.0
            };
            hourly_minutes_24h.push(sec / 60.0);
            hourly_labels_24h.push(h_start_dt.hour());
        }

        let peak_hour = if hourly_minutes_24h.iter().any(|&m| m > 0.0) {
            hourly_minutes_24h
                .iter()
                .enumerate()
                .max_by(|a, b| a.1.partial_cmp(b.1).unwrap_or(std::cmp::Ordering::Equal))
                .map(|(idx, _)| hourly_labels_24h[idx])
        } else {
            None
        };

        let mut timeline_today_slots = Vec::with_capacity(96);
        for slot in 0..96 {
            let s_start = today_start_ts + (slot as f64) * 900.0;
            let s_end = s_start + 900.0;
            if s_start >= now_ts_val {
                timeline_today_slots.push(-1.0);
            } else {
                let sec = Self::overlap_seconds(&intervals, s_start, s_end.min(now_ts_val));
                timeline_today_slots.push((sec / 900.0).min(1.0));
            }
        }

        let mut daily_minutes_7d = Vec::with_capacity(7);
        for d_off in (0..7).rev() {
            let d_start_dt = today_start_local - Duration::days(d_off);
            let d_start = d_start_dt.timestamp() as f64;
            let d_end = now_ts_val.min((d_start_dt + Duration::days(1)).timestamp() as f64);
            let sec = Self::overlap_seconds(&intervals, d_start, d_end);
            daily_minutes_7d.push((d_start_dt.format("%d.%m").to_string(), sec / 60.0));
        }

        Ok(UserStats {
            today_seconds,
            week_seconds,
            total_seconds,
            sessions_today,
            avg_session_seconds,
            peak_hour,
            hourly_minutes_24h,
            hourly_labels_24h,
            timeline_today_slots,
            daily_minutes_7d,
        })
    }

    // --- Proxy CRUD ---

    pub fn list_proxies(&self) -> Result<Vec<ProxyEntry>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, name, kind, server, port, secret, is_active, latency_ms
             FROM proxies ORDER BY id ASC",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok(ProxyEntry {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    kind: r.get(2)?,
                    server: r.get(3)?,
                    port: r.get::<_, i64>(4)? as u16,
                    secret: r.get(5)?,
                    is_active: r.get::<_, i64>(6)? != 0,
                    latency_ms: r.get(7)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn get_active_proxy(&self) -> Result<Option<ProxyEntry>> {
        let row = self
            .conn
            .query_row(
                "SELECT id, name, kind, server, port, secret, is_active, latency_ms
                 FROM proxies WHERE is_active = 1 LIMIT 1",
                [],
                |r| {
                    Ok(ProxyEntry {
                        id: r.get(0)?,
                        name: r.get(1)?,
                        kind: r.get(2)?,
                        server: r.get(3)?,
                        port: r.get::<_, i64>(4)? as u16,
                        secret: r.get(5)?,
                        is_active: r.get::<_, i64>(6)? != 0,
                        latency_ms: r.get(7)?,
                    })
                },
            )
            .optional()?;
        Ok(row)
    }

    pub fn add_proxy(
        &self,
        name: &str,
        kind: &str,
        server: &str,
        port: u16,
        secret: Option<&str>,
    ) -> Result<i64> {
        self.conn.execute(
            "INSERT INTO proxies (name, kind, server, port, secret, is_active)
             VALUES (?1, ?2, ?3, ?4, ?5, 0)",
            params![name, kind, server, port as i64, secret],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn set_active_proxy(&self, proxy_id: Option<i64>) -> Result<()> {
        self.conn.execute("UPDATE proxies SET is_active = 0", [])?;
        if let Some(id) = proxy_id {
            self.conn
                .execute("UPDATE proxies SET is_active = 1 WHERE id = ?1", params![id])?;
        }
        Ok(())
    }

    pub fn delete_proxy(&self, proxy_id: i64) -> Result<()> {
        self.conn
            .execute("DELETE FROM proxies WHERE id = ?1", params![proxy_id])?;
        Ok(())
    }

    pub fn update_proxy_latency(&self, proxy_id: i64, latency_ms: Option<i64>) -> Result<()> {
        let now = now_ts();
        self.conn.execute(
            "UPDATE proxies SET latency_ms = ?1, last_check = ?2 WHERE id = ?3",
            params![latency_ms, now, proxy_id],
        )?;
        Ok(())
    }
}

use chrono::Timelike;
