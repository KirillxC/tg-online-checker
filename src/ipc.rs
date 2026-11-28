use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

pub fn socket_path() -> PathBuf {
    if let Ok(dir) = std::env::var("XDG_RUNTIME_DIR") {
        PathBuf::from(dir).join("tg-tracker.sock")
    } else {
        PathBuf::from("/tmp/tg-tracker.sock")
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum DaemonCommand {
    AddUser { identifier: String },
    RemoveUser { user_id: i64 },
    PollNow,
    ReloadProxy,
    PingProxies,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DaemonResponse {
    pub ok: bool,
    pub message: String,
}

pub async fn send_command(cmd: &DaemonCommand) -> Result<DaemonResponse> {
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        let path = socket_path();
        let stream = UnixStream::connect(&path).await?;
        let (reader, mut writer) = stream.into_split();

        let mut payload = serde_json::to_string(cmd)?;
        payload.push('\n');
        writer.write_all(payload.as_bytes()).await?;
        writer.flush().await?;

        let mut buf_reader = BufReader::new(reader);
        let mut line = String::new();
        buf_reader.read_line(&mut line).await?;
        let resp: DaemonResponse = serde_json::from_str(line.trim())?;
        Ok(resp)
    })
    .await
    .map_err(|_| anyhow::anyhow!("Таймаут ответа от демона (3с)"))?
}
