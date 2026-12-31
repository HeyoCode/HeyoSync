//! 断线无感重连调度器：3 秒心跳超时判定 + 15 秒窗口内 0.5s / 1s / 2s / 4s 指数退避

use std::time::{Duration, Instant};

pub const HEARTBEAT_TIMEOUT: Duration = Duration::from_secs(3);
pub const RECONNECT_WINDOW: Duration = Duration::from_secs(15);
const BACKOFF_SCHEDULE_MS: &[u64] = &[500, 1000, 2000, 4000, 4000];

#[derive(Debug, Clone)]
pub struct ReconnectScheduler {
    disconnected_at: Option<Instant>,
    attempt: usize,
}

impl Default for ReconnectScheduler {
    fn default() -> Self {
        Self::new()
    }
}

impl ReconnectScheduler {
    pub fn new() -> Self {
        Self {
            disconnected_at: None,
            attempt: 0,
        }
    }

    /// 检测距离上次有效心跳是否已超过 3 秒超时红线
    pub fn is_heartbeat_timed_out(last_heartbeat: Instant, now: Instant) -> bool {
        now.saturating_duration_since(last_heartbeat) >= HEARTBEAT_TIMEOUT
    }

    /// 请求下一次重连等待时长；超出 15 秒总窗口后返回 None 提示用户手动排查
    pub fn next_backoff(&mut self, now: Instant) -> Option<Duration> {
        let start = *self.disconnected_at.get_or_insert(now);
        if now.saturating_duration_since(start) >= RECONNECT_WINDOW {
            return None;
        }
        let idx = self.attempt.min(BACKOFF_SCHEDULE_MS.len() - 1);
        self.attempt += 1;
        let wait = Duration::from_millis(BACKOFF_SCHEDULE_MS[idx]);
        let remaining = RECONNECT_WINDOW.saturating_sub(now.saturating_duration_since(start));
        Some(wait.min(remaining))
    }

    pub fn reset_connected(&mut self) {
        self.disconnected_at = None;
        self.attempt = 0;
    }

    pub fn attempts(&self) -> usize {
        self.attempt
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_exponential_backoff_and_stops_after_15s_window() {
        let mut sched = ReconnectScheduler::new();
        let t0 = Instant::now();
        assert_eq!(sched.next_backoff(t0), Some(Duration::from_millis(500)));
        assert_eq!(
            sched.next_backoff(t0 + Duration::from_millis(500)),
            Some(Duration::from_millis(1000))
        );
        assert_eq!(
            sched.next_backoff(t0 + Duration::from_millis(1500)),
            Some(Duration::from_millis(2000))
        );
        assert_eq!(
            sched.next_backoff(t0 + Duration::from_millis(3500)),
            Some(Duration::from_millis(4000))
        );
        // 超过 15 秒总重连窗口后停止自动重试
        assert_eq!(sched.next_backoff(t0 + Duration::from_secs(16)), None);

        sched.reset_connected();
        assert_eq!(sched.attempts(), 0);
    }
}
