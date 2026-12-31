//! Windows Defender 防火墙入站规则检测与单次 UAC 精准放行（仅放行本程序局域网入站）
//!
//! 关键工程保障：
//! 1. 查询走 `chcp 65001 & netsh ... verbose` 逐块结构化解析，约 130ms 返回、无 PowerShell CIM 冷启动卡顿、无中文 GBK 乱码；
//! 2. 严格校验 `Enabled=Yes`、`Direction=In`、`Action=Allow`、`Service=Any` 及当前 `exe_path`，绝不把历史 `Service: Inbound` 坏规则误认放行；
//! 3. 提权写入脚本通过 UTF-16LE Base64 (`-EncodedCommand`) 传递给 `Start-Process -Verb RunAs -Wait -PassThru`，彻底杜绝双引号被吞并透传真实退出码（区分用户取消 1223）。

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use serde::{Deserialize, Serialize};
use std::os::windows::process::CommandExt;
use std::process::Command;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
pub const RULE_NAME: &str = "HeyoSync-LAN-Inbound";
const LEGACY_RULE_NAME: &str = "HeyoSync LAN Inbound";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FirewallStatus {
    pub allowed: bool,
    pub rule_name: String,
    pub exe_path: String,
    pub message: String,
}

#[derive(Debug, Default)]
struct ParsedNetshRule {
    description: String,
    enabled: String,
    direction: String,
    program: String,
    service: String,
    action: String,
}

/// 将 PowerShell 脚本文本编码为 `-EncodedCommand` 所需的 UTF-16LE Base64
fn encode_ps_utf16le_base64(script: &str) -> String {
    let mut bytes = Vec::with_capacity(script.len() * 2);
    for u in script.encode_utf16() {
        bytes.extend_from_slice(&u.to_le_bytes());
    }
    B64.encode(bytes)
}

/// PowerShell 单引号字符串安全转义
fn ps_single_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// 构造 UAC 提权后的防火墙放行脚本（同时自动清理旧版误建的失效规则）
fn build_apply_script(exe_path: &str) -> String {
    let exe_lit = ps_single_quote(exe_path);
    format!(
        r#"$ErrorActionPreference = 'Stop'
$exe = {exe_lit}
if (Get-Command New-NetFirewallRule -ErrorAction SilentlyContinue) {{
  Get-NetFirewallRule -DisplayName @('{RULE_NAME}', '{LEGACY_RULE_NAME}') -ErrorAction SilentlyContinue | Remove-NetFirewallRule -ErrorAction SilentlyContinue
  Get-NetFirewallRule -DisplayName 'HeyoSync' -ErrorAction SilentlyContinue | Where-Object {{ $_.Description -eq 'LAN' }} | Remove-NetFirewallRule -ErrorAction SilentlyContinue
  New-NetFirewallRule -DisplayName '{RULE_NAME}' -Description 'Allow HeyoSync local LAN casting inbound traffic' -Direction Inbound -Action Allow -Enabled True -Profile Private,Domain -Program $exe | Out-Null
}} else {{
  & netsh advfirewall firewall delete rule name="{RULE_NAME}" | Out-Null
  & netsh advfirewall firewall delete rule name="{LEGACY_RULE_NAME}" | Out-Null
  & netsh advfirewall firewall add rule name="{RULE_NAME}" dir=in action=allow program="$exe" enable=yes profile=private,domain | Out-Null
  if ($LASTEXITCODE -ne 0) {{ exit $LASTEXITCODE }}
}}
exit 0"#
    )
}

/// 解析 `netsh advfirewall firewall show rule ... verbose` 的 UTF-8 输出（兼容英文与中文 Windows）
fn parse_netsh_rules(stdout: &str) -> Vec<ParsedNetshRule> {
    let mut rules = Vec::new();
    let mut cur: Option<ParsedNetshRule> = None;

    for raw_line in stdout.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with("---") {
            continue;
        }
        let Some((k, v)) = line.split_once(':').or_else(|| line.split_once('：')) else {
            continue;
        };
        let key = k.trim().to_ascii_lowercase();
        let val = v.trim().to_string();

        if key == "rule name" || key == "规则名称" {
            if let Some(prev) = cur.take() {
                rules.push(prev);
            }
            cur = Some(ParsedNetshRule::default());
            continue;
        }

        if let Some(r) = cur.as_mut() {
            match key.as_str() {
                "description" | "描述" => r.description = val,
                "enabled" | "已启用" => r.enabled = val,
                "direction" | "方向" => r.direction = val,
                "program" | "程序" => r.program = val,
                "service" | "服务" => r.service = val,
                "action" | "操作" => r.action = val,
                _ => {}
            }
        }
    }
    if let Some(last) = cur {
        rules.push(last);
    }
    rules
}

fn is_valid_allow_rule_for_exe(rule: &ParsedNetshRule, exe_path: &str) -> bool {
    let enabled = rule.enabled.trim().to_ascii_lowercase();
    let dir = rule.direction.trim().to_ascii_lowercase();
    let action = rule.action.trim().to_ascii_lowercase();
    let svc = rule.service.trim().to_ascii_lowercase();
    let prog = rule.program.trim().to_ascii_lowercase();
    let target = exe_path.trim().to_ascii_lowercase();

    let enabled_ok = matches!(enabled.as_str(), "yes" | "true" | "是");
    let dir_ok = matches!(dir.as_str(), "in" | "inbound" | "入");
    let action_ok = matches!(action.as_str(), "allow" | "允许");
    // 严禁把绑定到不存在服务（例如历史坏规则 `Service: Inbound`）的条目当成有效放行
    let svc_ok = svc.is_empty() || matches!(svc.as_str(), "any" | "任何");
    let prog_ok = !target.is_empty() && prog == target;

    enabled_ok && dir_ok && action_ok && svc_ok && prog_ok
}

fn is_legacy_broken_rule(rule: &ParsedNetshRule) -> bool {
    rule.description.trim().eq_ignore_ascii_case("lan")
        && rule.service.trim().eq_ignore_ascii_case("inbound")
}

/// 以 UTF-8 代码页查询指定名称的防火墙规则（约 120ms，避免中文 GBK 乱码）
fn query_netsh_rule(rule_name: &str) -> Vec<ParsedNetshRule> {
    let cmd = format!(
        "chcp 65001 >nul & netsh advfirewall firewall show rule name=\"{rule_name}\" verbose"
    );
    let output = Command::new("cmd")
        .args(["/C", &cmd])
        .creation_flags(CREATE_NO_WINDOW)
        .output();

    match output {
        Ok(out) if out.status.success() => {
            let text = String::from_utf8_lossy(&out.stdout);
            parse_netsh_rules(&text)
        }
        _ => Vec::new(),
    }
}

/// 检查当前可执行文件是否已在 Windows Defender 防火墙存在有效启用的入站允许规则
pub fn check_firewall_status() -> FirewallStatus {
    let exe_path = std::env::current_exe()
        .ok()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();

    let mut rules = query_netsh_rule(RULE_NAME);
    if !rules.iter().any(|r| is_valid_allow_rule_for_exe(r, &exe_path)) {
        rules.extend(query_netsh_rule(LEGACY_RULE_NAME));
    }

    if rules.iter().any(|r| is_valid_allow_rule_for_exe(r, &exe_path)) {
        return FirewallStatus {
            allowed: true,
            rule_name: RULE_NAME.to_string(),
            exe_path,
            message: "防火墙已放行局域网入站".to_string(),
        };
    }

    let broken = query_netsh_rule("HeyoSync")
        .iter()
        .any(is_legacy_broken_rule);

    FirewallStatus {
        allowed: false,
        rule_name: RULE_NAME.to_string(),
        exe_path,
        message: if broken {
            "检测到旧版异常防火墙规则，请点击「一键放行」自动清理并重新放行".to_string()
        } else {
            "尚未配置防火墙入站放行规则，电视可能无法连接本机媒体流".to_string()
        },
    }
}

/// 通过单次 Windows UAC 提权，自动清理旧脏规则并为当前可执行文件添加专用/域网络入站允许规则
pub fn apply_firewall_rule_elevated() -> Result<FirewallStatus, String> {
    let exe_path = std::env::current_exe()
        .map_err(|e| format!("无法获取程序路径: {e}"))?
        .to_string_lossy()
        .into_owned();

    let inner_b64 = encode_ps_utf16le_base64(&build_apply_script(&exe_path));
    let launcher_script = format!(
        r#"[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
try {{
  $p = Start-Process -FilePath 'powershell.exe' -Verb RunAs -Wait -PassThru -WindowStyle Hidden -ArgumentList '-NoProfile','-NonInteractive','-WindowStyle','Hidden','-EncodedCommand','{inner_b64}'
  if ($null -eq $p) {{ exit 1 }}
  exit $p.ExitCode
}} catch [System.ComponentModel.Win32Exception] {{
  if ($_.Exception.NativeErrorCode -eq 1223) {{ exit 1223 }}
  [Console]::Error.WriteLine($_.Exception.Message)
  exit 1
}} catch {{
  [Console]::Error.WriteLine($_.Exception.Message)
  exit 1
}}"#
    );
    let outer_b64 = encode_ps_utf16le_base64(&launcher_script);

    let out = Command::new("powershell")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-WindowStyle",
            "Hidden",
            "-EncodedCommand",
            &outer_b64,
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("发起防火墙放行提权失败: {e}"))?;

    let code = out.status.code().unwrap_or(-1);
    if code == 1223 {
        return Err("已取消管理员授权，未修改防火墙设置".to_string());
    }
    if code != 0 {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let detail = if stderr.is_empty() {
            format!("退出码 {code}")
        } else {
            stderr
        };
        return Err(format!(
            "写入防火墙规则失败（{detail}），请检查系统防火墙服务或安全软件拦截"
        ));
    }

    let verified = check_firewall_status();
    if verified.allowed {
        Ok(verified)
    } else {
        Ok(FirewallStatus {
            allowed: false,
            rule_name: verified.rule_name,
            exe_path: verified.exe_path,
            message: "已执行提权但未检测到生效规则，请检查第三方安全软件是否接管了系统防火墙"
                .to_string(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_utf16le_base64_for_powershell() {
        let b64 = encode_ps_utf16le_base64("Write-Output 'OK'");
        let raw = B64.decode(&b64).unwrap();
        assert_eq!(raw.len() % 2, 0);
        let units: Vec<u16> = raw
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        assert_eq!(String::from_utf16(&units).unwrap(), "Write-Output 'OK'");
    }

    #[test]
    fn escapes_paths_with_spaces_chinese_and_apostrophe() {
        let script = build_apply_script(r"C:\Users\O'Connor\中文 目录\HeyoSync.exe");
        assert!(script.contains(r"'C:\Users\O''Connor\中文 目录\HeyoSync.exe'"));
        assert!(script.contains("HeyoSync-LAN-Inbound"));
        assert!(script.contains("$_.Description -eq 'LAN'"));
    }

    #[test]
    fn distinguishes_valid_rule_from_legacy_broken_service_rule() {
        let sample = r#"
Rule Name:                            HeyoSync
----------------------------------------------------------------------
Description:                          LAN
Enabled:                              Yes
Direction:                            In
Program:                              F:\source\HeyoSync\HeyoSync.exe
Service:                              Inbound
Action:                               Allow

Rule Name:                            HeyoSync-LAN-Inbound
----------------------------------------------------------------------
Description:                          Allow HeyoSync
Enabled:                              Yes
Direction:                            In
Program:                              F:\source\HeyoSync\HeyoSync.exe
Service:                              Any
Action:                               Allow
"#;
        let rules = parse_netsh_rules(sample);
        assert_eq!(rules.len(), 2);
        assert!(!is_valid_allow_rule_for_exe(
            &rules[0],
            r"F:\source\HeyoSync\HeyoSync.exe"
        ));
        assert!(is_legacy_broken_rule(&rules[0]));
        assert!(is_valid_allow_rule_for_exe(
            &rules[1],
            r"F:\source\HeyoSync\HeyoSync.exe"
        ));
    }
}
