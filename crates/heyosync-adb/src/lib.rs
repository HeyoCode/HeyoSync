//! 纯 Rust 新老全协议 ADB 客户端（传统 5555 RSA AUTH + Android 11+ TLS 1.3 / SPAKE2 6位配对码 + 安全部署与自动拉起）

pub mod deployer;
pub mod keys;
pub mod protocol;
pub mod spake2_adb;
pub mod wireless_tls;

pub use deployer::{
    deploy_tv_apk, launch_tv_app, AdbTarget, DeployProgress, DeployResult, REMOTE_TMP_APK,
    TV_MAIN_ACTIVITY, TV_PACKAGE_NAME,
};
pub use keys::AdbIdentity;
pub use protocol::AdbError;
pub use wireless_tls::{connect_legacy_tcp, connect_wireless_tls, pair_wireless_adb};
