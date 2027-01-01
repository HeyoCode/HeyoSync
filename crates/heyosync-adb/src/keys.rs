//! ADB RSA-2048 密钥对、AOSP 524 字节专有公钥编码、自签名 TLS 客户端证书与 NTFS 权限保护

use base64::Engine;
use rand::rngs::OsRng;
use rsa::pkcs8::{DecodePrivateKey, EncodePrivateKey, LineEnding};
use rsa::traits::PublicKeyParts;
use rsa::{BigUint, Pkcs1v15Sign, RsaPrivateKey, RsaPublicKey};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use thiserror::Error;

const ANDROID_PUBKEY_MODULUS_SIZE_WORDS: usize = 64; // 2048 bits / 32 bits

#[derive(Debug, Error)]
pub enum AdbKeyError {
    #[error("读写 ADB 密钥文件失败: {0}")]
    Io(#[from] std::io::Error),
    #[error("RSA 密钥生成或解析失败: {0}")]
    Crypto(String),
}

/// 持久化在 %LOCALAPPDATA%\HeyoSync\adb\ 的本机唯一 ADB 身份凭证
#[derive(Clone)]
pub struct AdbIdentity {
    pub private_key: RsaPrivateKey,
    pub private_pem: String,
    pub cert_der: Vec<u8>,
    pub key_der: Vec<u8>,
    pub adb_pubkey_bytes: Vec<u8>,
    pub pubkey_fingerprint_hex: String,
}

impl AdbIdentity {
    pub fn load_or_create_default() -> Result<Self, AdbKeyError> {
        let dir = default_adb_key_dir();
        Self::load_or_create_in(&dir)
    }

    pub fn load_or_create_in(dir: &Path) -> Result<Self, AdbKeyError> {
        std::fs::create_dir_all(dir)?;
        harden_dir_acl_windows(dir);

        let key_path = dir.join("adbkey");
        let private_key = if key_path.exists() {
            let pem = std::fs::read_to_string(&key_path)?;
            RsaPrivateKey::from_pkcs8_pem(&pem)
                .map_err(|e| AdbKeyError::Crypto(format!("解析既有 adbkey 失败: {e}")))?
        } else {
            let generated = RsaPrivateKey::new(&mut OsRng, 2048)
                .map_err(|e| AdbKeyError::Crypto(format!("生成 RSA-2048 密钥失败: {e}")))?;
            let pem = generated
                .to_pkcs8_pem(LineEnding::LF)
                .map_err(|e| AdbKeyError::Crypto(format!("编码 PKCS8 PEM 失败: {e}")))?;
            std::fs::write(&key_path, pem.as_bytes())?;
            harden_dir_acl_windows(dir);
            generated
        };

        let private_pem = private_key
            .to_pkcs8_pem(LineEnding::LF)
            .map_err(|e| AdbKeyError::Crypto(e.to_string()))?
            .to_string();
        let key_der = private_key
            .to_pkcs8_der()
            .map_err(|e| AdbKeyError::Crypto(e.to_string()))?
            .as_bytes()
            .to_vec();

        // 构造与该 RSA-2048 私钥严格绑定的自签名 X.509 客户端证书（Android 11+ ADB TLS 1.3 双向认证要求）
        let rcgen_key = rcgen::KeyPair::from_pem(&private_pem)
            .map_err(|e| AdbKeyError::Crypto(format!("构建 TLS 证书密钥失败: {e}")))?;
        let mut params = rcgen::CertificateParams::new(vec!["heyosync.local".to_string()])
            .map_err(|e| AdbKeyError::Crypto(e.to_string()))?;
        params.distinguished_name.push(rcgen::DnType::CommonName, "HeyoSync");
        params.distinguished_name.push(rcgen::DnType::OrganizationName, "HeyoSync");
        let cert = params
            .self_signed(&rcgen_key)
            .map_err(|e| AdbKeyError::Crypto(format!("签发自签名客户端证书失败: {e}")))?;
        let cert_der = cert.der().to_vec();

        let pubkey = RsaPublicKey::from(&private_key);
        let adb_pubkey_bytes = encode_adb_rsa_public_key(&pubkey, "heyosync@windows")?;
        let pubkey_fingerprint_hex = hex_lower(&Sha256::digest(&adb_pubkey_bytes));

        Ok(Self {
            private_key,
            private_pem,
            cert_der,
            key_der,
            adb_pubkey_bytes,
            pubkey_fingerprint_hex,
        })
    }

    /// 传统 5555 端口 AUTH_TOKEN (20 字节 SHA-1 摘要) 的 RSA-PKCS1v1.5 签名
    pub fn sign_legacy_token(&self, token_20bytes: &[u8]) -> Result<Vec<u8>, AdbKeyError> {
        self.private_key
            .sign(Pkcs1v15Sign::new::<sha1::Sha1>(), token_20bytes)
            .map_err(|e| AdbKeyError::Crypto(format!("ADB AUTH 签名失败: {e}")))
    }
}

pub fn default_adb_key_dir() -> PathBuf {
    let base = dirs::data_local_dir().unwrap_or_else(|| PathBuf::from("."));
    base.join("HeyoSync").join("adb")
}

/// 编码 AOSP 原生 524 字节 RSAPublicKey 结构，再 Base64 并附加 ` user@host\0`
pub fn encode_adb_rsa_public_key(pubkey: &RsaPublicKey, label: &str) -> Result<Vec<u8>, AdbKeyError> {
    let n = pubkey.n();
    let e = pubkey.e();

    let n_bytes = n.to_bytes_le();
    if n_bytes.len() > ANDROID_PUBKEY_MODULUS_SIZE_WORDS * 4 {
        return Err(AdbKeyError::Crypto("仅支持 2048-bit RSA 公钥".into()));
    }

    // 计算 Montgomery 常数：r = 2^2048, rr = r^2 mod n, n0inv = -n^(-1) mod 2^32
    let r = BigUint::from(1u32) << 2048;
    let rr = (&r * &r) % n;
    let n0 = u32::from_le_bytes([
        n_bytes.first().copied().unwrap_or(0),
        n_bytes.get(1).copied().unwrap_or(0),
        n_bytes.get(2).copied().unwrap_or(0),
        n_bytes.get(3).copied().unwrap_or(0),
    ]);
    let n0inv = mod_inverse_u32(n0).wrapping_neg();

    let mut raw = Vec::with_capacity(524);
    raw.extend_from_slice(&(ANDROID_PUBKEY_MODULUS_SIZE_WORDS as u32).to_le_bytes());
    raw.extend_from_slice(&n0inv.to_le_bytes());

    let mut n_padded = [0u8; 256];
    n_padded[..n_bytes.len()].copy_from_slice(&n_bytes);
    raw.extend_from_slice(&n_padded);

    let rr_bytes = rr.to_bytes_le();
    let mut rr_padded = [0u8; 256];
    let copy_len = rr_bytes.len().min(256);
    rr_padded[..copy_len].copy_from_slice(&rr_bytes[..copy_len]);
    raw.extend_from_slice(&rr_padded);

    let e_bytes = e.to_bytes_le();
    let e_u32 = u32::from_le_bytes([
        e_bytes.first().copied().unwrap_or(0),
        e_bytes.get(1).copied().unwrap_or(0),
        e_bytes.get(2).copied().unwrap_or(0),
        e_bytes.get(3).copied().unwrap_or(0),
    ]);
    raw.extend_from_slice(&e_u32.to_le_bytes());
    debug_assert_eq!(raw.len(), 524);

    let b64 = base64::engine::general_purpose::STANDARD.encode(&raw);
    let mut out = format!("{b64} {label}\0").into_bytes();
    if out.last() != Some(&0) {
        out.push(0);
    }
    Ok(out)
}

/// 奇数模 2^32 乘法逆元（牛顿迭代 5 轮即可收敛到 32 位精确逆元）
fn mod_inverse_u32(a: u32) -> u32 {
    let mut x = 1u32;
    for _ in 0..5 {
        x = x.wrapping_mul(2u32.wrapping_sub(a.wrapping_mul(x)));
    }
    x
}

pub(crate) fn hex_lower(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut s, "{b:02x}");
    }
    s
}

/// 收紧 Windows 下 ADB 密钥目录 NTFS ACL：仅当前用户完全控制，防止同机其他账号读取私钥
#[cfg(windows)]
fn harden_dir_acl_windows(dir: &Path) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    if let Ok(user) = std::env::var("USERNAME") {
        let grant = format!("{user}:(OI)(CI)F");
        let _ = std::process::Command::new("icacls")
            .args([
                dir.to_string_lossy().as_ref(),
                "/inheritance:r",
                "/grant:r",
                &grant,
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
    }
}

#[cfg(not(windows))]
fn harden_dir_acl_windows(_dir: &Path) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_persists_and_encodes_524byte_adb_rsa_key() {
        let tmp = std::env::temp_dir().join(format!("heyosync_adb_key_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let id1 = AdbIdentity::load_or_create_in(&tmp).expect("create identity");
        assert!(id1.adb_pubkey_bytes.ends_with(b" heyosync@windows\0"));
        assert_eq!(id1.pubkey_fingerprint_hex.len(), 64);
        assert!(!id1.cert_der.is_empty());

        // 二次加载必须复用同一私钥与指纹
        let id2 = AdbIdentity::load_or_create_in(&tmp).expect("reload identity");
        assert_eq!(id1.pubkey_fingerprint_hex, id2.pubkey_fingerprint_hex);

        let sig = id2.sign_legacy_token(&[0x42u8; 20]).expect("sign token");
        assert_eq!(sig.len(), 256);
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
