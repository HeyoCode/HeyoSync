# HeyoSync 虚拟音频驱动模块说明

本目录用于管理 Windows 端防回声音频路由的虚拟音频驱动抽象契约与安装/卸载元数据。

## V1 双层合规策略

1. **免驱优先层（默认）**：在存在物理播放设备的 Windows 10 20H1+ / Windows 11 主机上，优先利用 `AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS` 上游截获特性配合本地输出静音，并执行 `200ms` 非零信号回采探活；验证通过即零驱动实现“仅电视发声防回声”。
2. **虚拟音频端点兜底层（`VirtualAudioSink`）**：针对无物理音箱/耳机的台式机，或少数静音后回采归零的特殊 OEM 声卡，自动探测并复用本机已安装的合法签名虚拟音频端点（如用户自行安装的 VB-Cable / Steam Streaming Speakers 等）。
   - **合规红线**：严禁未经商业授权在仓库或安装包内捆绑、静默下载或代装第三方闭源虚拟声卡驱动；缺失时仅在界面引导用户前往官网手动安装。
   - **正式版自有驱动预留**：后续完成 EV 代码签名证书采购与 Microsoft Hardware Dev Center (WHQL / Attestation) 认证后，可将基于微软开源 `SysVAD` 裁剪的单端点虚拟声卡驱动（`< 500 KB`）置入本目录实现安装包一键静默装卸，业务层 `VirtualAudioSink` 零改动切换。

## 防“电脑失声”三级自愈

- 切换静音或虚拟声卡前将原始物理设备 ID 持久化落盘至 `%LOCALAPPDATA%\HeyoSync\audio_recovery.json`；
- 停止投屏或正常退出时立即还原；
- 遭遇强杀/异常断电后下次启动自动自愈，同时托盘常驻“恢复电脑默认声音”急救入口。
