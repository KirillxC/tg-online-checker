use aes::cipher::{KeyIvInit, StreamCipher};
use anyhow::{Context, Result, bail};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use rand::RngCore;
use sha2::{Digest, Sha256};
use std::net::Ipv4Addr;
use std::time::Instant;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use url::Url;

type Aes256Ctr = ctr::Ctr128BE<aes::Aes256>;

#[derive(Debug, Clone)]
pub struct ParsedProxy {
    pub name: String,
    pub kind: String, // "mtproto" | "socks5" | "http"
    pub server: String,
    pub port: u16,
    pub secret: Option<String>,
}

pub fn parse_proxy_input(raw: &str) -> Result<ParsedProxy> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("Пустая строка прокси");
    }

    if trimmed.starts_with("tg://") || trimmed.starts_with("https://") || trimmed.starts_with("http://t.me/") {
        let url = Url::parse(trimmed).context("Некорректная ссылка прокси")?;
        if url.scheme() == "tg" || url.host_str() == Some("t.me") {
            let mut server = None;
            let mut port = None;
            let mut secret = None;
            for (k, v) in url.query_pairs() {
                match k.as_ref() {
                    "server" => server = Some(v.into_owned()),
                    "port" => port = v.parse::<u16>().ok(),
                    "secret" => secret = Some(v.into_owned()),
                    _ => {}
                }
            }
            let srv = server.context("В ссылке нет параметра server")?;
            let prt = port.context("В ссылке нет корректного параметра port")?;
            let sec = secret.context("В ссылке нет параметра secret")?;
            return Ok(ParsedProxy {
                name: format!("{srv}:{prt}"),
                kind: "mtproto".to_string(),
                server: srv,
                port: prt,
                secret: Some(sec),
            });
        }
    }

    if trimmed.starts_with("socks5://") || trimmed.starts_with("http://") {
        let url = Url::parse(trimmed).context("Некорректный URL прокси")?;
        let srv = url.host_str().context("Нет хоста в URL")?.to_string();
        let prt = url.port().context("Нет порта в URL")?;
        let auth = if !url.username().is_empty() {
            Some(format!(
                "{}:{}",
                url.username(),
                url.password().unwrap_or("")
            ))
        } else {
            None
        };
        return Ok(ParsedProxy {
            name: format!("{srv}:{prt}"),
            kind: url.scheme().to_string(),
            server: srv,
            port: prt,
            secret: auth,
        });
    }

    // Короткий формат: server:port:secret
    let parts: Vec<&str> = trimmed.split(':').collect();
    if parts.len() == 3 {
        let srv = parts[0].trim().to_string();
        let prt: u16 = parts[1].trim().parse().context("Некорректный порт")?;
        let sec = parts[2].trim().to_string();
        return Ok(ParsedProxy {
            name: format!("{srv}:{prt}"),
            kind: "mtproto".to_string(),
            server: srv,
            port: prt,
            secret: Some(sec),
        });
    }

    bail!("Неизвестный формат. Вставьте tg://proxy?server=...&port=...&secret=... или socks5://ip:port");
}

pub async fn check_proxy_latency(server: &str, port: u16) -> Option<i64> {
    let addr = format!("{server}:{port}");
    let start = Instant::now();
    match tokio::time::timeout(std::time::Duration::from_secs(4), TcpStream::connect(&addr)).await {
        Ok(Ok(stream)) => {
            drop(stream);
            Some(start.elapsed().as_millis() as i64)
        }
        _ => None,
    }
}

fn decode_mtproto_secret(secret_str: &str) -> Result<([u8; 16], bool)> {
    let clean = secret_str.trim();
    let raw_bytes = if let Ok(b) = hex::decode(clean) {
        b
    } else if let Ok(b) = URL_SAFE_NO_PAD.decode(clean.trim_end_matches('=')) {
        b
    } else {
        bail!("Секрет MTProto Proxy должен быть в hex или base64");
    };

    if raw_bytes.len() == 16 {
        let mut s = [0u8; 16];
        s.copy_from_slice(&raw_bytes);
        Ok((s, false))
    } else if raw_bytes.len() >= 17 && (raw_bytes[0] == 0xdd || raw_bytes[0] == 0xee) {
        let mut s = [0u8; 16];
        s.copy_from_slice(&raw_bytes[1..17]);
        let is_dd = raw_bytes[0] == 0xdd;
        Ok((s, is_dd))
    } else {
        bail!("Неподдерживаемая длина секрета MTProto ({} байт)", raw_bytes.len());
    }
}

fn map_ip_to_dc(ip: Ipv4Addr) -> i16 {
    let oct = ip.octets();
    match (oct[0], oct[1], oct[2]) {
        (149, 154, 175) => 1,
        (149, 154, 167) => {
            if oct[3] >= 90 && oct[3] <= 100 {
                4
            } else {
                2
            }
        }
        (149, 154, 165) => 4,
        (91, 108, 56) => 5,
        _ => 2,
    }
}

pub struct MtprotoProxyBridge {
    pub local_socks5_url: String,
    shutdown_tx: Option<oneshot::Sender<()>>,
}

impl MtprotoProxyBridge {
    pub async fn start(server: String, port: u16, secret: String) -> Result<Self> {
        let (secret_16, is_dd) = decode_mtproto_secret(&secret)?;
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let local_port = listener.local_addr()?.port();
        let local_socks5_url = format!("socks5://127.0.0.1:{local_port}");

        let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();

        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = &mut shutdown_rx => break,
                    accept_res = listener.accept() => {
                        let Ok((client_stream, _)) = accept_res else {
                            break;
                        };
                        let srv = server.clone();
                        tokio::spawn(async move {
                            let _ = handle_socks5_conn(client_stream, &srv, port, secret_16, is_dd).await;
                        });
                    }
                }
            }
        });

        Ok(Self {
            local_socks5_url,
            shutdown_tx: Some(shutdown_tx),
        })
    }
}

impl Drop for MtprotoProxyBridge {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

async fn handle_socks5_conn(
    mut client: TcpStream,
    proxy_host: &str,
    proxy_port: u16,
    secret_16: [u8; 16],
    is_dd: bool,
) -> Result<()> {
    // 1. SOCKS5 greeting
    let mut ver_nmethods = [0u8; 2];
    client.read_exact(&mut ver_nmethods).await?;
    if ver_nmethods[0] != 0x05 {
        bail!("Not SOCKS5");
    }
    let mut methods = vec![0u8; ver_nmethods[1] as usize];
    client.read_exact(&mut methods).await?;
    client.write_all(&[0x05, 0x00]).await?;

    // 2. SOCKS5 CONNECT request
    let mut req_hdr = [0u8; 4];
    client.read_exact(&mut req_hdr).await?;
    let dc_id: i16 = match req_hdr[3] {
        0x01 => {
            let mut ip_bytes = [0u8; 4];
            client.read_exact(&mut ip_bytes).await?;
            let mut port_bytes = [0u8; 2];
            client.read_exact(&mut port_bytes).await?;
            map_ip_to_dc(Ipv4Addr::from(ip_bytes))
        }
        0x03 => {
            let mut len = [0u8; 1];
            client.read_exact(&mut len).await?;
            let mut domain = vec![0u8; len[0] as usize];
            client.read_exact(&mut domain).await?;
            let mut port_bytes = [0u8; 2];
            client.read_exact(&mut port_bytes).await?;
            2
        }
        0x04 => {
            let mut ip6 = [0u8; 16];
            client.read_exact(&mut ip6).await?;
            let mut port_bytes = [0u8; 2];
            client.read_exact(&mut port_bytes).await?;
            2
        }
        _ => bail!("Unsupported ATYP"),
    };

    // 3. Connect to MTProto Proxy
    let mut upstream = TcpStream::connect((proxy_host, proxy_port)).await?;

    // 4. Obfuscated2 handshake
    let mut init = [0u8; 64];
    loop {
        rand::rng().fill_bytes(&mut init);
        let first = init[0];
        let first4 = &init[0..4];
        if first == 0xef
            || first4 == [0x48, 0x45, 0x41, 0x44]
            || first4 == [0x50, 0x4f, 0x53, 0x54]
            || first4 == [0x47, 0x45, 0x54, 0x20]
            || first4 == [0x4f, 0x50, 0x54, 0x49]
            || first4 == [0xee, 0xee, 0xee, 0xee]
            || first4 == [0xdd, 0xdd, 0xdd, 0xdd]
            || first4 == [0x16, 0x03, 0x01, 0x02]
            || init[4..8] == [0, 0, 0, 0]
        {
            continue;
        }
        break;
    }

    let proto_tag = if is_dd {
        [0xdd, 0xdd, 0xdd, 0xdd]
    } else {
        [0xee, 0xee, 0xee, 0xee]
    };
    init[56..60].copy_from_slice(&proto_tag);
    let dc_bytes = dc_id.to_le_bytes();
    init[60..62].copy_from_slice(&dc_bytes);

    let init_rev: Vec<u8> = init.iter().copied().rev().collect();

    let mut enc_hasher = Sha256::new();
    enc_hasher.update(&init[8..40]);
    enc_hasher.update(&secret_16);
    let enc_key: [u8; 32] = enc_hasher.finalize().into();
    let enc_iv: [u8; 16] = init[40..56].try_into().unwrap();

    let mut dec_hasher = Sha256::new();
    dec_hasher.update(&init_rev[8..40]);
    dec_hasher.update(&secret_16);
    let dec_key: [u8; 32] = dec_hasher.finalize().into();
    let dec_iv: [u8; 16] = init_rev[40..56].try_into().unwrap();

    let mut tx_cipher = Aes256Ctr::new(&enc_key.into(), &enc_iv.into());
    let mut rx_cipher = Aes256Ctr::new(&dec_key.into(), &dec_iv.into());

    let mut encrypted_init = init;
    tx_cipher.apply_keystream(&mut encrypted_init);
    // Байты 0..56 отправляются открытыми, шифруются только 56..64
    let mut final_init = init;
    final_init[56..64].copy_from_slice(&encrypted_init[56..64]);
    upstream.write_all(&final_init).await?;

    // 5. Отвечаем SOCKS5 клиенту успехом
    client
        .write_all(&[0x05, 0x00, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
        .await?;

    // 6. Двусторонний перевод Full (grammers) <-> Intermediate (MTProto Proxy)
    let (mut c_read, mut c_write) = client.into_split();
    let (mut u_read, mut u_write) = upstream.into_split();

    let c2u = tokio::spawn(async move {
        let mut hdr = [0u8; 8];
        while c_read.read_exact(&mut hdr).await.is_ok() {
            let total_len = u32::from_le_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]) as usize;
            if total_len < 12 || total_len > 16 * 1024 * 1024 {
                break;
            }
            let payload_len = total_len - 12;
            let mut body = vec![0u8; payload_len + 4]; // payload + crc32
            if c_read.read_exact(&mut body).await.is_err() {
                break;
            }
            let payload = &body[..payload_len];
            let mut pkt = Vec::with_capacity(4 + payload_len);
            pkt.extend_from_slice(&(payload_len as u32).to_le_bytes());
            pkt.extend_from_slice(payload);
            tx_cipher.apply_keystream(&mut pkt);
            if u_write.write_all(&pkt).await.is_err() {
                break;
            }
        }
    });

    let u2c = tokio::spawn(async move {
        let mut seq: i32 = 0;
        let mut len_buf = [0u8; 4];
        while u_read.read_exact(&mut len_buf).await.is_ok() {
            rx_cipher.apply_keystream(&mut len_buf);
            let payload_len = u32::from_le_bytes(len_buf) as usize;
            if payload_len > 16 * 1024 * 1024 {
                break;
            }
            let mut payload = vec![0u8; payload_len];
            if u_read.read_exact(&mut payload).await.is_err() {
                break;
            }
            rx_cipher.apply_keystream(&mut payload);

            let total_len = (payload_len + 12) as u32;
            let mut full_pkt = Vec::with_capacity(total_len as usize);
            full_pkt.extend_from_slice(&total_len.to_le_bytes());
            full_pkt.extend_from_slice(&seq.to_le_bytes());
            full_pkt.extend_from_slice(&payload);
            let crc = crc32fast::hash(&full_pkt);
            full_pkt.extend_from_slice(&crc.to_le_bytes());
            seq = seq.wrapping_add(1);

            if c_write.write_all(&full_pkt).await.is_err() {
                break;
            }
        }
    });

    tokio::select! {
        _ = c2u => {},
        _ = u2c => {},
    }
    Ok(())
}
