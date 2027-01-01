//! 传统 5555 TCP 连接 + Android 11+/Google TV 无线调试（TLS 1.3 + RFC 8446 Exporter + SPAKE2 配对与 A_STLS 升级）

use crate::keys::AdbIdentity;
use crate::protocol::{AdbError, AdbMessage, AdbSession, A_STLS, A_STLS_VERSION};
use crate::spake2_adb::{AdbPairingCipher, BoringSpake2, Spake2Role, ADB_PAIR_CLIENT_NAME, ADB_PAIR_SERVER_NAME};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, SignatureScheme};
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_rustls::client::TlsStream;
use tokio_rustls::TlsConnector;

const PAIRING_HEADER_SIZE: usize = 6;
const PAIRING_PROTOCOL_VERSION: u8 = 1;
const PAIRING_TYPE_SPAKE2: u8 = 0;
const PAIRING_TYPE_PEER_INFO: u8 = 1;
const PEER_INFO_SIZE: usize = 8192;
const PEER_INFO_TYPE_ADB_RSA_PUB_KEY: u8 = 0;
const ADB_TLS_PAIRING_EXPORTER_LABEL: &[u8] = b"adb-tls-pairing";

/// Android 电视 ADB 无线调试使用设备临时自签名证书，身份真伪由上层 SPAKE2 6位配对码或已授信公钥保证
#[derive(Debug)]
struct AdbAcceptAnyTvCert;

impl ServerCertVerifier for AdbAcceptAnyTvCert {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![
            SignatureScheme::RSA_PKCS1_SHA256,
            SignatureScheme::RSA_PKCS1_SHA384,
            SignatureScheme::RSA_PKCS1_SHA512,
            SignatureScheme::RSA_PSS_SHA256,
            SignatureScheme::RSA_PSS_SHA384,
            SignatureScheme::RSA_PSS_SHA512,
            SignatureScheme::ECDSA_NISTP256_SHA256,
            SignatureScheme::ECDSA_NISTP384_SHA384,
            SignatureScheme::ED25519,
        ]
    }
}

#[allow(deprecated)]
fn build_adb_tls_config(identity: &AdbIdentity) -> Result<Arc<ClientConfig>, AdbError> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let cert_chain = vec![CertificateDer::from(identity.cert_der.clone())];
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(identity.key_der.clone()));

    let cfg = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| AdbError::Pairing(format!("配置 TLS 协议版本失败: {e}")))?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(AdbAcceptAnyTvCert))
        .with_client_auth_cert(cert_chain, key)
        .map_err(|e| AdbError::Pairing(format!("装载 ADB 客户端证书失败: {e}")))?;
    Ok(Arc::new(cfg))
}

/// 传统 5555 端口（明文 TCP + RSA AUTH 握手）
pub async fn connect_legacy_tcp(
    ip: Ipv4Addr,
    port: u16,
    identity: &AdbIdentity,
) -> Result<AdbSession<TcpStream>, AdbError> {
    let addr = SocketAddr::from((ip, port));
    let stream = tokio::time::timeout(Duration::from_secs(6), TcpStream::connect(addr))
        .await
        .map_err(|_| AdbError::Protocol(format!("连接 {addr} 超时，请确认电视已开启网络调试")))??;
    let _ = stream.set_nodelay(true);
    AdbSession::handshake(stream, identity).await
}

/// Android 11+ / Google TV 6 位配对码无线配对（TLS 1.3 + RFC 8446 Exporter + BoringSSL SPAKE2 + AES-128-GCM）
pub async fn pair_wireless_adb(
    ip: Ipv4Addr,
    pair_port: u16,
    pair_code: &str,
    identity: &AdbIdentity,
) -> Result<(), AdbError> {
    let code = pair_code.trim();
    if code.len() != 6 || !code.chars().all(|c| c.is_ascii_digit()) {
        return Err(AdbError::Pairing("请输入电视屏幕上显示的 6 位数字配对码".into()));
    }

    let addr = SocketAddr::from((ip, pair_port));
    let tcp = tokio::time::timeout(Duration::from_secs(6), TcpStream::connect(addr))
        .await
        .map_err(|_| AdbError::Pairing(format!("连接无线配对端口 {addr} 超时")))?
        .map_err(|e| {
            AdbError::Pairing(format!(
                "连接无线配对端口 {addr} 失败（请确认电视 6 位配对码弹窗仍保持打开且端口未变）: {e}"
            ))
        })?;
    let _ = tcp.set_nodelay(true);

    let tls_cfg = build_adb_tls_config(identity)?;
    let connector = TlsConnector::from(tls_cfg);
    let server_name = ServerName::try_from("adb.local").expect("valid server name");
    let mut tls = tokio::time::timeout(Duration::from_secs(8), connector.connect(server_name, tcp))
        .await
        .map_err(|_| AdbError::Pairing("TLS 1.3 配对握手超时".into()))?
        .map_err(|e| AdbError::Pairing(format!("TLS 1.3 配对握手失败: {e}")))?;

    // 1. 导出 RFC 8446 Keying Material Exporter ("adb-tls-pairing", 64 bytes)
    let mut exporter_key = [0u8; 64];
    tls.get_ref()
        .1
        .export_keying_material(&mut exporter_key, ADB_TLS_PAIRING_EXPORTER_LABEL, None)
        .map_err(|e| AdbError::Pairing(format!("导出 TLS Exporter 密钥材料失败: {e}")))?;

    let mut combined_pw = Vec::with_capacity(code.len() + 64);
    combined_pw.extend_from_slice(code.as_bytes());
    combined_pw.extend_from_slice(&exporter_key);

    // 2. 交换 BoringSSL SPAKE2 消息
    let spake = BoringSpake2::new(
        Spake2Role::AliceClient,
        ADB_PAIR_CLIENT_NAME,
        ADB_PAIR_SERVER_NAME,
        &combined_pw,
    );
    let my_msg = spake.outbound_message();
    write_pairing_packet(&mut tls, PAIRING_TYPE_SPAKE2, &my_msg).await?;

    let (peer_type, peer_spake_msg) = read_pairing_packet(&mut tls).await?;
    if peer_type != PAIRING_TYPE_SPAKE2 {
        return Err(AdbError::Pairing("电视返回了非预期的配对数据包类型".into()));
    }
    let shared_key = spake
        .finish(&peer_spake_msg)
        .map_err(AdbError::Pairing)?;

    // 3. 通过 AES-128-GCM 交换 8192 字节 PeerInfo（写入本机 ADB RSA 公钥）
    let mut cipher = AdbPairingCipher::from_spake2_key(&shared_key).map_err(AdbError::Pairing)?;
    let mut peer_info = vec![0u8; PEER_INFO_SIZE];
    peer_info[0] = PEER_INFO_TYPE_ADB_RSA_PUB_KEY;
    let copy_len = identity.adb_pubkey_bytes.len().min(PEER_INFO_SIZE - 1);
    peer_info[1..1 + copy_len].copy_from_slice(&identity.adb_pubkey_bytes[..copy_len]);

    let enc_peer = cipher.encrypt(&peer_info).map_err(AdbError::Pairing)?;
    write_pairing_packet(&mut tls, PAIRING_TYPE_PEER_INFO, &enc_peer).await?;

    let (resp_type, resp_ct) = read_pairing_packet(&mut tls).await?;
    if resp_type != PAIRING_TYPE_PEER_INFO {
        return Err(AdbError::Pairing("配对被电视拒绝，请核对 6 位配对码".into()));
    }
    let _peer_plain = cipher.decrypt(&resp_ct).map_err(AdbError::Pairing)?;
    Ok(())
}

/// 配对完成后的 Android 11+ 动态端口 A_STLS 加密连接
pub async fn connect_wireless_tls(
    ip: Ipv4Addr,
    connect_port: u16,
    identity: &AdbIdentity,
) -> Result<AdbSession<TlsStream<TcpStream>>, AdbError> {
    let addr = SocketAddr::from((ip, connect_port));
    let mut tcp = tokio::time::timeout(Duration::from_secs(6), TcpStream::connect(addr))
        .await
        .map_err(|_| AdbError::Protocol(format!("连接无线调试端口 {addr} 超时")))?
        .map_err(|e| {
            AdbError::Protocol(format!(
                "连接 Android 11+ 无线调试端口 {addr} 失败（请核对无线调试主界面显示的连接端口）: {e}"
            ))
        })?;
    let _ = tcp.set_nodelay(true);

    // 按 AOSP 规范：发送 CNXN 或直接响应设备的 A_STLS 升级请求
    AdbMessage::new(
        crate::protocol::A_CNXN,
        crate::protocol::A_VERSION,
        crate::protocol::MAX_PAYLOAD_DEFAULT,
        b"host::features=stat_v2,shell_v2,cmd\0".to_vec(),
    )
    .write_to(&mut tcp)
    .await?;

    let first = AdbMessage::read_from_timeout(&mut tcp, Duration::from_secs(12)).await?;
    if first.command != A_STLS {
        return Err(AdbError::Protocol(format!(
            "预期设备发起 A_STLS 升级，实际收到 0x{:08x}",
            first.command
        )));
    }
    AdbMessage::new(A_STLS, A_STLS_VERSION, 0, Vec::new())
        .write_to(&mut tcp)
        .await?;

    let tls_cfg = build_adb_tls_config(identity)?;
    let connector = TlsConnector::from(tls_cfg);
    let server_name = ServerName::try_from("adb.local").expect("valid server name");
    let tls = tokio::time::timeout(Duration::from_secs(8), connector.connect(server_name, tcp))
        .await
        .map_err(|_| AdbError::Protocol("A_STLS TLS 1.3 升级超时".into()))?
        .map_err(|e| AdbError::Protocol(format!("A_STLS TLS 1.3 握手失败（请确认已完成 6 位码配对）: {e}")))?;

    AdbSession::handshake(tls, identity).await
}

async fn write_pairing_packet(
    stream: &mut TlsStream<TcpStream>,
    pkt_type: u8,
    payload: &[u8],
) -> Result<(), AdbError> {
    let mut hdr = [0u8; PAIRING_HEADER_SIZE];
    hdr[0] = PAIRING_PROTOCOL_VERSION;
    hdr[1] = pkt_type;
    hdr[2..6].copy_from_slice(&(payload.len() as u32).to_be_bytes());
    stream
        .write_all(&hdr)
        .await
        .map_err(|e| AdbError::Pairing(format!("发送无线配对数据失败（请确认电视配对弹窗未关闭）: {e}")))?;
    stream
        .write_all(payload)
        .await
        .map_err(|e| AdbError::Pairing(format!("发送无线配对负载失败: {e}")))?;
    stream
        .flush()
        .await
        .map_err(|e| AdbError::Pairing(format!("刷新无线配对通道失败: {e}")))?;
    Ok(())
}

async fn read_pairing_packet(stream: &mut TlsStream<TcpStream>) -> Result<(u8, Vec<u8>), AdbError> {
    let mut hdr = [0u8; PAIRING_HEADER_SIZE];
    tokio::time::timeout(Duration::from_secs(15), stream.read_exact(&mut hdr))
        .await
        .map_err(|_| AdbError::Pairing("等待电视无线配对响应超时".into()))?
        .map_err(|e| {
            AdbError::Pairing(format!(
                "读取电视无线配对响应失败（请核对 6 位配对码并保持配对弹窗开启）: {e}"
            ))
        })?;
    let pkt_type = hdr[1];
    let len = u32::from_be_bytes(hdr[2..6].try_into().unwrap()) as usize;
    if len > 32 * 1024 {
        return Err(AdbError::Pairing(format!("配对数据包长度异常: {len}")));
    }
    let mut payload = vec![0u8; len];
    tokio::time::timeout(Duration::from_secs(15), stream.read_exact(&mut payload))
        .await
        .map_err(|_| AdbError::Pairing("读取电视无线配对负载超时".into()))?
        .map_err(|e| AdbError::Pairing(format!("读取电视无线配对负载中断: {e}")))?;
    Ok((pkt_type, payload))
}
