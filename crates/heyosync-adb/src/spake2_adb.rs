//! BoringSSL Curve25519 (Ed25519 子群) SPAKE2 + AOSP AES-128-GCM PeerInfo 加密通道
//! 严格对齐 BoringSSL `crypto/curve25519/spake25519.c` 与 AOSP `packages/modules/adb/pairing_auth/`

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes128Gcm, Nonce};
use curve25519_dalek::constants::ED25519_BASEPOINT_POINT;
use curve25519_dalek::edwards::{CompressedEdwardsY, EdwardsPoint};
use curve25519_dalek::scalar::Scalar;
use hkdf::Hkdf;
use rand::RngCore;
use sha2::{Digest, Sha256, Sha512};

pub const ADB_PAIR_CLIENT_NAME: &[u8] = b"adb pair client";
pub const ADB_PAIR_SERVER_NAME: &[u8] = b"adb pair server";
const ADB_HKDF_INFO: &[u8] = b"adb pairing_auth aes-128-gcm key";

/// BoringSSL 官方 SPAKE2-Ed25519 固定基点 M（压缩 Edwards 坐标，32 字节）
const BORINGSSL_SPAKE2_M: [u8; 32] = [
    0x5a, 0xda, 0x7e, 0x4b, 0xf6, 0xdd, 0xd9, 0xad, 0xb6, 0x62, 0x6d, 0x32, 0x13, 0x1c, 0x6b, 0x5c,
    0x51, 0xa1, 0xe3, 0x47, 0xa3, 0x47, 0x8f, 0x53, 0xcf, 0xcf, 0x44, 0x1b, 0x88, 0xee, 0xd1, 0x2e,
];

/// BoringSSL 官方 SPAKE2-Ed25519 固定基点 N（压缩 Edwards 坐标，32 字节）
const BORINGSSL_SPAKE2_N: [u8; 32] = [
    0x10, 0xe3, 0xdf, 0x0a, 0xe3, 0x7d, 0x8e, 0x7a, 0x99, 0xb5, 0xfe, 0x74, 0xb4, 0x46, 0x72, 0x10,
    0x3d, 0xbd, 0xdc, 0xbd, 0x06, 0xaf, 0x68, 0x0d, 0x71, 0x32, 0x9a, 0x11, 0x69, 0x3b, 0xc7, 0x78,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Spake2Role {
    AliceClient,
    BobServer,
}

/// 纯 Rust BoringSSL 兼容 SPAKE2-Ed25519 状态机
pub struct BoringSpake2 {
    role: Spake2Role,
    my_name: Vec<u8>,
    their_name: Vec<u8>,
    pw_scalar: Scalar,
    pw_bytes: [u8; 32],
    private_key: Scalar,
    my_msg: [u8; 32],
}

impl BoringSpake2 {
    pub fn new(role: Spake2Role, my_name: &[u8], their_name: &[u8], password: &[u8]) -> Self {
        let mut h = Sha512::new();
        h.update(password);
        let digest: [u8; 64] = h.finalize().into();
        let pw_scalar = Scalar::from_bytes_mod_order_wide(&digest);
        let pw_bytes = pw_scalar.to_bytes();

        let mut rng_bytes = [0u8; 64];
        rand::rngs::OsRng.fill_bytes(&mut rng_bytes);
        let private_key = Scalar::from_bytes_mod_order_wide(&rng_bytes);

        let m_point = CompressedEdwardsY(BORINGSSL_SPAKE2_M)
            .decompress()
            .expect("valid BoringSSL M point");
        let n_point = CompressedEdwardsY(BORINGSSL_SPAKE2_N)
            .decompress()
            .expect("valid BoringSSL N point");

        let blind = match role {
            Spake2Role::AliceClient => m_point,
            Spake2Role::BobServer => n_point,
        };
        let pub_point = ED25519_BASEPOINT_POINT * private_key + blind * pw_scalar;
        let my_msg = pub_point.compress().to_bytes();

        Self {
            role,
            my_name: my_name.to_vec(),
            their_name: their_name.to_vec(),
            pw_scalar,
            pw_bytes,
            private_key,
            my_msg,
        }
    }

    pub fn outbound_message(&self) -> [u8; 32] {
        self.my_msg
    }

    /// 处理对端 32 字节 SPAKE2 消息并推导出 64 字节共享密钥材料
    pub fn finish(&self, their_msg: &[u8]) -> Result<[u8; 64], String> {
        if their_msg.len() != 32 {
            return Err(format!("对端 SPAKE2 消息长度无效: {}", their_msg.len()));
        }
        let mut arr = [0u8; 32];
        arr.copy_from_slice(their_msg);
        let their_point: EdwardsPoint = CompressedEdwardsY(arr)
            .decompress()
            .ok_or_else(|| "对端 SPAKE2 点解压缩失败".to_string())?;

        let m_point = CompressedEdwardsY(BORINGSSL_SPAKE2_M)
            .decompress()
            .expect("valid BoringSSL M");
        let n_point = CompressedEdwardsY(BORINGSSL_SPAKE2_N)
            .decompress()
            .expect("valid BoringSSL N");

        let unblind = match self.role {
            Spake2Role::AliceClient => n_point,
            Spake2Role::BobServer => m_point,
        };

        // 计算共享点 K = private_key * (their_point - unblind * pw_scalar)
        let k_point = (their_point - unblind * self.pw_scalar) * self.private_key;
        let k_bytes = k_point.compress().to_bytes();

        // BoringSSL transcript: 始终按 (AliceName, BobName, AliceMsg, BobMsg, K, w) 顺序 SHA-512
        let (a_name, b_name, a_msg, b_msg) = match self.role {
            Spake2Role::AliceClient => (
                self.my_name.as_slice(),
                self.their_name.as_slice(),
                &self.my_msg,
                &arr,
            ),
            Spake2Role::BobServer => (
                self.their_name.as_slice(),
                self.my_name.as_slice(),
                &arr,
                &self.my_msg,
            ),
        };

        let mut th = Sha512::new();
        for part in [a_name, b_name, a_msg.as_slice(), b_msg.as_slice(), k_bytes.as_slice(), self.pw_bytes.as_slice()] {
            th.update((part.len() as u64).to_le_bytes());
            th.update(part);
        }
        Ok(th.finalize().into())
    }
}

/// AOSP `Aes128Gcm` 配对加密器（HKDF-SHA256 推导 16 字节密钥，12 字节递增大端序 nonce）
pub struct AdbPairingCipher {
    cipher: Aes128Gcm,
    enc_seq: u64,
    dec_seq: u64,
}

impl AdbPairingCipher {
    pub fn from_spake2_key(spake2_key: &[u8]) -> Result<Self, String> {
        let hk = Hkdf::<Sha256>::new(None, spake2_key);
        let mut okm = [0u8; 16];
        hk.expand(ADB_HKDF_INFO, &mut okm)
            .map_err(|_| "HKDF 推导 AES-128-GCM 密钥失败".to_string())?;
        let cipher = Aes128Gcm::new_from_slice(&okm)
            .map_err(|_| "初始化 AES-128-GCM 失败".to_string())?;
        Ok(Self {
            cipher,
            enc_seq: 0,
            dec_seq: 0,
        })
    }

    pub fn encrypt(&mut self, plaintext: &[u8]) -> Result<Vec<u8>, String> {
        let mut nonce_bytes = [0u8; 12];
        nonce_bytes[4..12].copy_from_slice(&self.enc_seq.to_le_bytes());
        self.enc_seq += 1;
        self.cipher
            .encrypt(Nonce::from_slice(&nonce_bytes), plaintext)
            .map_err(|_| "AES-128-GCM 加密 PeerInfo 失败".to_string())
    }

    pub fn decrypt(&mut self, ciphertext: &[u8]) -> Result<Vec<u8>, String> {
        let mut nonce_bytes = [0u8; 12];
        nonce_bytes[4..12].copy_from_slice(&self.dec_seq.to_le_bytes());
        self.dec_seq += 1;
        self.cipher
            .decrypt(Nonce::from_slice(&nonce_bytes), ciphertext)
            .map_err(|_| "配对码错误或 PeerInfo 解密校验失败".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spake2_alice_and_bob_derive_identical_key_and_exchange_encrypted_peer_info() {
        let shared_pw = b"648291_plus_64byte_tls_exporter_material";
        let alice = BoringSpake2::new(
            Spake2Role::AliceClient,
            ADB_PAIR_CLIENT_NAME,
            ADB_PAIR_SERVER_NAME,
            shared_pw,
        );
        let bob = BoringSpake2::new(
            Spake2Role::BobServer,
            ADB_PAIR_SERVER_NAME,
            ADB_PAIR_CLIENT_NAME,
            shared_pw,
        );

        let k_a = alice.finish(&bob.outbound_message()).expect("alice finish");
        let k_b = bob.finish(&alice.outbound_message()).expect("bob finish");
        assert_eq!(k_a, k_b, "SPAKE2 双方必须推导出字节完全一致的会话密钥");

        let mut c_a = AdbPairingCipher::from_spake2_key(&k_a).expect("cipher a");
        let mut c_b = AdbPairingCipher::from_spake2_key(&k_b).expect("cipher b");
        let payload = vec![0x5Au8; 8192];
        let ct = c_a.encrypt(&payload).expect("encrypt");
        let pt = c_b.decrypt(&ct).expect("decrypt");
        assert_eq!(pt, payload);

        // 错误配对码必须解密失败
        let bob_wrong = BoringSpake2::new(
            Spake2Role::BobServer,
            ADB_PAIR_SERVER_NAME,
            ADB_PAIR_CLIENT_NAME,
            b"000000_wrong_password",
        );
        let k_wrong = bob_wrong.finish(&alice.outbound_message()).unwrap();
        let mut c_wrong = AdbPairingCipher::from_spake2_key(&k_wrong).unwrap();
        assert!(c_wrong.decrypt(&ct).is_err());
    }
}
