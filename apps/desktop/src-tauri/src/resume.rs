//! 轻量级本地影片断点续播记忆（仅记录文件名 + 体积指纹 + 秒数，最多保留最近 50 部，片尾 >94% 自动清除）
//! - 进程内互斥锁串行读写 + 同目录临时文件原子替换落盘，防止并发写或断电损坏清空全部记录；
//! - 短看 < 15 秒绝不删除已有历史老断点（仅片尾 >=94% 才清除）。

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_RESUME_ENTRIES: usize = 50;

static RESUME_IO_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

fn io_lock() -> &'static Mutex<()> {
    RESUME_IO_LOCK.get_or_init(|| Mutex::new(()))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ResumeEntry {
    position_sec: u64,
    duration_sec: u64,
    updated_at: u64,
}

fn storage_path() -> PathBuf {
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        return PathBuf::from(local).join("HeyoSync").join("resume-history.json");
    }
    heyosync_core::default_log_dir()
        .parent()
        .map(|p| p.join("resume-history.json"))
        .unwrap_or_else(|| PathBuf::from("resume-history.json"))
}

fn media_fingerprint(video_path: &str, size_bytes: u64) -> String {
    let file_name = Path::new(video_path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(video_path);
    format!("{file_name}::{size_bytes}")
}

fn backup_path_for(path: &Path) -> PathBuf {
    let fname = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("resume-history.json");
    path.with_file_name(format!("{fname}.bak"))
}

fn load_map_at(path: &Path) -> HashMap<String, ResumeEntry> {
    if let Ok(raw) = fs::read_to_string(path) {
        if let Ok(map) = serde_json::from_str::<HashMap<String, ResumeEntry>>(&raw) {
            return map;
        }
    }
    // 若主文件因异常断电缺失或半截损坏，自动从同目录 .bak 备份恢复，绝不静默清空 50 部历史断点
    let backup = backup_path_for(path);
    if let Ok(raw) = fs::read_to_string(&backup) {
        if let Ok(map) = serde_json::from_str::<HashMap<String, ResumeEntry>>(&raw) {
            let _ = fs::copy(&backup, path);
            return map;
        }
    }
    HashMap::new()
}

fn save_map_atomic_at(path: &Path, map: &HashMap<String, ResumeEntry>) {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let Ok(json) = serde_json::to_string_pretty(map) else {
        return;
    };
    let tmp_name = format!(
        "{}.{}.tmp",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("resume-history.json"),
        std::process::id()
    );
    let tmp_path = path.with_file_name(tmp_name);
    let write_ok = File::create(&tmp_path)
        .and_then(|mut f| {
            f.write_all(json.as_bytes())?;
            f.sync_all()
        })
        .is_ok();
    if !write_ok {
        let _ = fs::remove_file(&tmp_path);
        return;
    }
    // 先尝试直接原子 rename；Windows 上若目标已存在则先转存 .bak 再 rename，配合 load_map_at 的 .bak 兜底恢复
    if fs::rename(&tmp_path, path).is_err() {
        let backup = backup_path_for(path);
        let _ = fs::remove_file(&backup);
        let backed_up = fs::rename(path, &backup).is_ok();
        if fs::rename(&tmp_path, path).is_ok() {
            if backed_up {
                let _ = fs::remove_file(&backup);
            }
        } else {
            if backed_up {
                let _ = fs::rename(&backup, path);
            }
            let _ = fs::remove_file(&tmp_path);
        }
    }
}

/// 查询上次观看进度（若无记录或进度不足 15 秒 / 已接近片尾则返回 None）
pub fn load_resume_position(video_path: &str, size_bytes: u64) -> Option<u64> {
    let _guard = io_lock().lock().ok()?;
    load_resume_position_at(&storage_path(), video_path, size_bytes)
}

fn load_resume_position_at(path: &Path, video_path: &str, size_bytes: u64) -> Option<u64> {
    let map = load_map_at(path);
    let key = media_fingerprint(video_path, size_bytes);
    let entry = map.get(&key)?;
    if entry.position_sec < 15 {
        return None;
    }
    if entry.duration_sec > 0 && entry.position_sec * 100 >= entry.duration_sec * 94 {
        return None;
    }
    Some(entry.position_sec)
}

/// 保存或清理某部影片的断点续播进度
pub fn save_resume_position(
    video_path: &str,
    size_bytes: u64,
    position_sec: u64,
    duration_sec: u64,
) {
    let Ok(_guard) = io_lock().lock() else {
        return;
    };
    save_resume_position_at(&storage_path(), video_path, size_bytes, position_sec, duration_sec);
}

fn save_resume_position_at(
    path: &Path,
    video_path: &str,
    size_bytes: u64,
    position_sec: u64,
    duration_sec: u64,
) {
    let near_end = duration_sec > 0 && position_sec * 100 >= duration_sec * 94;
    // 短看不足 15 秒直接忽略，严禁误删原有的历史长断点（如 45:00 续播记录）
    if position_sec < 15 && !near_end {
        return;
    }

    let mut map = load_map_at(path);
    let key = media_fingerprint(video_path, size_bytes);

    if near_end {
        if map.remove(&key).is_some() {
            save_map_atomic_at(path, &map);
        }
        return;
    }

    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    map.insert(
        key,
        ResumeEntry {
            position_sec,
            duration_sec,
            updated_at: now,
        },
    );

    if map.len() > MAX_RESUME_ENTRIES {
        let mut pairs: Vec<(String, u64)> = map
            .iter()
            .map(|(k, v)| (k.clone(), v.updated_at))
            .collect();
        pairs.sort_by_key(|(_, ts)| *ts);
        let to_drop = map.len() - MAX_RESUME_ENTRIES;
        for (old_key, _) in pairs.into_iter().take(to_drop) {
            map.remove(&old_key);
        }
    }
    save_map_atomic_at(path, &map);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_playback_never_erases_existing_resume_point_and_near_end_clears_it() {
        let tmp = std::env::temp_dir().join(format!(
            "heyosync-resume-test-{}.json",
            uuid::Uuid::new_v4()
        ));
        let movie = r"F:\Movies\Interstellar.4K.mkv";
        let size = 62_000_000_000u64;
        let dur = 10_000u64;

        // 1. 写入 45 分钟断点
        save_resume_position_at(&tmp, movie, size, 2700, dur);
        assert_eq!(load_resume_position_at(&tmp, movie, size), Some(2700));

        // 2. 重开后短看 5 秒退出，绝不能删除原有的 2700 秒断点
        save_resume_position_at(&tmp, movie, size, 5, dur);
        assert_eq!(
            load_resume_position_at(&tmp, movie, size),
            Some(2700),
            "短看 <15s 严禁误删已有老断点"
        );

        // 3. 播放到片尾 >=94% 时正常清除断点
        save_resume_position_at(&tmp, movie, size, 9500, dur);
        assert_eq!(load_resume_position_at(&tmp, movie, size), None);

        // 4. 模拟断电导致主文件丢失仅余 .bak，应自动恢复历史断点
        save_resume_position_at(&tmp, movie, size, 1800, dur);
        let bak = backup_path_for(&tmp);
        fs::rename(&tmp, &bak).unwrap();
        assert_eq!(load_resume_position_at(&tmp, movie, size), Some(1800));

        let _ = fs::remove_file(&tmp);
        let _ = fs::remove_file(&bak);
    }
}
