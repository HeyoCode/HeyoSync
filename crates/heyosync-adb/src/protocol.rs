//! 通用 ADB 协议帧收发与多路复用会话（传统 5555 TCP 明文与 Android 11+ A_STLS TLS 流完全复用）

use crate::keys::AdbIdentity;
use std::path::Path;
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub const A_SYNC: u32 = 0x434e_5953;
pub const A_CNXN: u32 = 0x4e58_4e43;
pub const A_AUTH: u32 = 0x4854_5541;
pub const A_OPEN: u32 = 0x4e45_504f;
pub const A_OKAY: u32 = 0x5941_4b4f;
pub const A_CLSE: u32 = 0x4553_4c43;
pub const A_WRTE: u32 = 0x4554_5257;
pub const A_STLS: u32 = 0x534c_5453;

pub const A_VERSION: u32 = 0x0100_0001;
pub const A_STLS_VERSION: u32 = 0x0100_0000;
pub const MAX_PAYLOAD_DEFAULT: u32 = 256 * 1024;

pub const AUTH_TOKEN: u32 = 1;
pub const AUTH_SIGNATURE: u32 = 2;
pub const AUTH_RSAPUBLICKEY: u32 = 3;

#[derive(Debug, Error)]
pub enum AdbError {
    #[error("网络连接或读写失败: {0}")]
    Io(#[from] std::io::Error),
    #[error("ADB 密钥错误: {0}")]
    Key(#[from] crate::keys::AdbKeyError),
    #[error("ADB 协议错误: {0}")]
    Protocol(String),
    #[error("请在电视屏幕弹窗上用遥控器点击「一律允许此计算机调试」，然后重试")]
    Unauthorized,
    #[error("Android 11+ 无线配对失败: {0}")]
    Pairing(String),
    #[error("安装或校验失败: {0}")]
    Deploy(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdbMessage {
    pub command: u32,
    pub arg0: u32,
    pub arg1: u32,
    pub data: Vec<u8>,
}

impl AdbMessage {
    pub fn new(command: u32, arg0: u32, arg1: u32, data: Vec<u8>) -> Self {
        Self {
            command,
            arg0,
            arg1,
            data,
        }
    }

    pub fn encode_header(&self) -> [u8; 24] {
        let checksum: u32 = self
            .data
            .iter()
            .fold(0u32, |acc, &b| acc.wrapping_add(b as u32));
        let magic = self.command ^ 0xFFFF_FFFF;
        let mut hdr = [0u8; 24];
        hdr[0..4].copy_from_slice(&self.command.to_le_bytes());
        hdr[4..8].copy_from_slice(&self.arg0.to_le_bytes());
        hdr[8..12].copy_from_slice(&self.arg1.to_le_bytes());
        hdr[12..16].copy_from_slice(&(self.data.len() as u32).to_le_bytes());
        hdr[16..20].copy_from_slice(&checksum.to_le_bytes());
        hdr[20..24].copy_from_slice(&magic.to_le_bytes());
        hdr
    }

    pub async fn write_to<W: AsyncWrite + Unpin>(&self, w: &mut W) -> Result<(), AdbError> {
        let hdr = self.encode_header();
        w.write_all(&hdr).await?;
        if !self.data.is_empty() {
            w.write_all(&self.data).await?;
        }
        w.flush().await?;
        Ok(())
    }

    pub async fn read_from<R: AsyncRead + Unpin>(r: &mut R) -> Result<Self, AdbError> {
        let mut hdr = [0u8; 24];
        r.read_exact(&mut hdr).await?;
        let command = u32::from_le_bytes(hdr[0..4].try_into().unwrap());
        let arg0 = u32::from_le_bytes(hdr[4..8].try_into().unwrap());
        let arg1 = u32::from_le_bytes(hdr[8..12].try_into().unwrap());
        let data_len = u32::from_le_bytes(hdr[12..16].try_into().unwrap());
        let magic = u32::from_le_bytes(hdr[20..24].try_into().unwrap());
        if (command ^ 0xFFFF_FFFF) != magic {
            return Err(AdbError::Protocol("ADB 帧魔数校验失败".into()));
        }
        if data_len > 2 * 1024 * 1024 {
            return Err(AdbError::Protocol(format!("ADB 帧负载过大: {data_len}")));
        }
        let mut data = vec![0u8; data_len as usize];
        if data_len > 0 {
            r.read_exact(&mut data).await?;
        }
        Ok(Self {
            command,
            arg0,
            arg1,
            data,
        })
    }

    pub async fn read_from_timeout<R: AsyncRead + Unpin>(
        r: &mut R,
        dur: std::time::Duration,
    ) -> Result<Self, AdbError> {
        tokio::time::timeout(dur, Self::read_from(r))
            .await
            .map_err(|_| AdbError::Protocol("等待电视 ADB 响应超时".into()))?
    }
}

/// 统一 ADB 客户端会话（底层可为 5555 明文 TcpStream 或 Android 11+ TLS 1.3 流）
pub struct AdbSession<S> {
    stream: S,
    pub max_payload: usize,
    pub banner: String,
    next_local_id: u32,
}

impl<S: AsyncRead + AsyncWrite + Unpin> AdbSession<S> {
    /// 执行 ADB CNXN + RSA AUTH 握手（TLS 1.3 连接时电视会直接回 CNXN 跳过 AUTH）
    pub async fn handshake(mut stream: S, identity: &AdbIdentity) -> Result<Self, AdbError> {
        let cnxn = AdbMessage::new(
            A_CNXN,
            A_VERSION,
            MAX_PAYLOAD_DEFAULT,
            b"host::features=stat_v2,shell_v2,cmd\0".to_vec(),
        );
        cnxn.write_to(&mut stream).await?;

        let mut sent_signature = false;
        let mut sent_pubkey = false;

        loop {
            let msg = tokio::time::timeout(
                std::time::Duration::from_secs(20),
                AdbMessage::read_from(&mut stream),
            )
            .await
            .map_err(|_| {
                if sent_pubkey {
                    AdbError::Unauthorized
                } else {
                    AdbError::Protocol("等待电视 ADB 握手响应超时".into())
                }
            })??;

            match msg.command {
                A_CNXN => {
                    let max_payload = (msg.arg1 as usize).clamp(4096, 1024 * 1024);
                    let banner = String::from_utf8_lossy(&msg.data)
                        .trim_end_matches('\0')
                        .to_string();
                    return Ok(Self {
                        stream,
                        max_payload,
                        banner,
                        next_local_id: 1,
                    });
                }
                A_AUTH if msg.arg0 == AUTH_TOKEN => {
                    if !sent_signature {
                        let sig = identity.sign_legacy_token(&msg.data)?;
                        AdbMessage::new(A_AUTH, AUTH_SIGNATURE, 0, sig)
                            .write_to(&mut stream)
                            .await?;
                        sent_signature = true;
                    } else if !sent_pubkey {
                        AdbMessage::new(A_AUTH, AUTH_RSAPUBLICKEY, 0, identity.adb_pubkey_bytes.clone())
                            .write_to(&mut stream)
                            .await?;
                        sent_pubkey = true;
                    } else {
                        return Err(AdbError::Unauthorized);
                    }
                }
                other => {
                    return Err(AdbError::Protocol(format!("握手阶段收到意外指令: 0x{other:08x}")));
                }
            }
        }
    }

    async fn open_channel(&mut self, destination: &str) -> Result<(u32, u32), AdbError> {
        let local_id = self.next_local_id;
        self.next_local_id = self.next_local_id.wrapping_add(1).max(1);
        let mut dest = destination.as_bytes().to_vec();
        dest.push(0);
        AdbMessage::new(A_OPEN, local_id, 0, dest)
            .write_to(&mut self.stream)
            .await?;

        loop {
            let msg =
                AdbMessage::read_from_timeout(&mut self.stream, std::time::Duration::from_secs(15))
                    .await?;
            match msg.command {
                A_OKAY if msg.arg1 == local_id => return Ok((local_id, msg.arg0)),
                A_CLSE if msg.arg1 == local_id => {
                    return Err(AdbError::Protocol(format!("电视拒绝打开通道: {destination}")));
                }
                _ => continue,
            }
        }
    }

    /// 执行远端 shell 命令并收集完整标准输出（兼容低性能老电视 pm install 耗时，单包超时 60s）
    pub async fn shell(&mut self, cmd: &str) -> Result<String, AdbError> {
        let (local_id, remote_id) = self.open_channel(&format!("shell:{cmd}")).await?;
        let mut output = Vec::new();
        loop {
            let msg =
                AdbMessage::read_from_timeout(&mut self.stream, std::time::Duration::from_secs(60))
                    .await?;
            match msg.command {
                A_WRTE if msg.arg1 == local_id => {
                    output.extend_from_slice(&msg.data);
                    AdbMessage::new(A_OKAY, local_id, remote_id, Vec::new())
                        .write_to(&mut self.stream)
                        .await?;
                }
                A_CLSE if msg.arg1 == local_id => {
                    let _ = AdbMessage::new(A_CLSE, local_id, remote_id, Vec::new())
                        .write_to(&mut self.stream)
                        .await;
                    break;
                }
                _ => continue,
            }
        }
        Ok(String::from_utf8_lossy(&output).into_owned())
    }

    /// 通过原生 ADB `sync:` 协议流式推送本地大文件（带实时已传字节回调）
    pub async fn sync_push_file<F>(
        &mut self,
        local_path: &Path,
        remote_path: &str,
        mut on_progress: F,
    ) -> Result<u64, AdbError>
    where
        F: FnMut(u64, u64),
    {
        let meta = tokio::fs::metadata(local_path).await?;
        let total = meta.len();
        let mut file = tokio::fs::File::open(local_path).await?;

        let (local_id, remote_id) = self.open_channel("sync:").await?;

        // 1. 发送 SEND 请求：<remote_path>,0644
        let spec = format!("{remote_path},33188"); // 0100644 regular file
        let mut send_req = Vec::with_capacity(8 + spec.len());
        send_req.extend_from_slice(b"SEND");
        send_req.extend_from_slice(&(spec.len() as u32).to_le_bytes());
        send_req.extend_from_slice(spec.as_bytes());
        self.write_channel_chunk(local_id, remote_id, &send_req)
            .await?;

        // 2. 分片发送 DATA（每片最大 64 KB）
        let chunk_max = self.max_payload.min(64 * 1024).saturating_sub(8).max(4096);
        let mut read_buf = vec![0u8; chunk_max];
        let mut sent: u64 = 0;

        loop {
            let n = file.read(&mut read_buf).await?;
            if n == 0 {
                break;
            }
            let mut pkt = Vec::with_capacity(8 + n);
            pkt.extend_from_slice(b"DATA");
            pkt.extend_from_slice(&(n as u32).to_le_bytes());
            pkt.extend_from_slice(&read_buf[..n]);
            self.write_channel_chunk(local_id, remote_id, &pkt).await?;
            sent += n as u64;
            on_progress(sent, total);
        }

        // 3. 发送 DONE + mtime
        let mtime = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as u32)
            .unwrap_or(0);
        let mut done_pkt = Vec::with_capacity(8);
        done_pkt.extend_from_slice(b"DONE");
        done_pkt.extend_from_slice(&mtime.to_le_bytes());
        self.write_channel_chunk(local_id, remote_id, &done_pkt)
            .await?;

        // 4. 等待设备回 OKAY 或 FAIL
        let mut sync_resp = Vec::new();
        while sync_resp.len() < 8 {
            let msg =
                AdbMessage::read_from_timeout(&mut self.stream, std::time::Duration::from_secs(30))
                    .await?;
            match msg.command {
                A_WRTE if msg.arg1 == local_id => {
                    sync_resp.extend_from_slice(&msg.data);
                    AdbMessage::new(A_OKAY, local_id, remote_id, Vec::new())
                        .write_to(&mut self.stream)
                        .await?;
                }
                A_CLSE if msg.arg1 == local_id => break,
                _ => continue,
            }
        }

        // 优雅关闭 sync 通道
        let _ = AdbMessage::new(A_CLSE, local_id, remote_id, Vec::new())
            .write_to(&mut self.stream)
            .await;

        if sync_resp.starts_with(b"OKAY") {
            Ok(sent)
        } else {
            let reason = if sync_resp.len() > 8 {
                String::from_utf8_lossy(&sync_resp[8..]).into_owned()
            } else {
                String::from_utf8_lossy(&sync_resp).into_owned()
            };
            Err(AdbError::Deploy(format!("ADB 推送文件失败: {reason}")))
        }
    }

    async fn write_channel_chunk(
        &mut self,
        local_id: u32,
        remote_id: u32,
        data: &[u8],
    ) -> Result<(), AdbError> {
        for slice in data.chunks(self.max_payload.max(4096)) {
            AdbMessage::new(A_WRTE, local_id, remote_id, slice.to_vec())
                .write_to(&mut self.stream)
                .await?;
            loop {
                let msg = AdbMessage::read_from_timeout(
                    &mut self.stream,
                    std::time::Duration::from_secs(20),
                )
                .await?;
                match msg.command {
                    A_OKAY if msg.arg1 == local_id => break,
                    A_CLSE if msg.arg1 == local_id => {
                        return Err(AdbError::Protocol("传输期间设备关闭了通道".into()));
                    }
                    _ => continue,
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn adb_message_roundtrip_verifies_header_and_checksum() {
        let msg = AdbMessage::new(A_CNXN, A_VERSION, MAX_PAYLOAD_DEFAULT, b"host::".to_vec());
        let mut buf = Vec::new();
        msg.write_to(&mut buf).await.expect("write");
        let mut cursor = std::io::Cursor::new(buf);
        let back = AdbMessage::read_from(&mut cursor).await.expect("read");
        assert_eq!(back, msg);
    }
}
