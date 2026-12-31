//! 弱网拥塞自适应流控器（符合协议红线：300ms 有界缓冲 -> 丢非关键 P 帧 + IDR + 阶梯降码率 25% -> 连续平稳 10s 平滑回升）

use std::time::{Duration, Instant};

pub const MAX_QUEUE_LATENCY_MS: u32 = 300;
pub const MIN_BITRATE_BPS: u32 = 1_500_000;
pub const STABLE_RECOVERY_SECS: u64 = 10;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CongestionAction {
    Keep,
    /// 拥塞触发：将编码码率阶梯下调至新值并请求即时 IDR 关键帧
    StepDown { new_bitrate_bps: u32, force_idr: bool },
    /// 连续平稳 10 秒：平滑回升码率至新值
    StepUp { new_bitrate_bps: u32 },
}

pub struct CongestionController {
    target_bitrate_bps: u32,
    current_bitrate_bps: u32,
    last_congestion_at: Option<Instant>,
    last_adjust_at: Instant,
}

impl CongestionController {
    pub fn new(target_bitrate_bps: u32) -> Self {
        let clamped = target_bitrate_bps.max(MIN_BITRATE_BPS);
        Self {
            target_bitrate_bps: clamped,
            current_bitrate_bps: clamped,
            last_congestion_at: None,
            last_adjust_at: Instant::now(),
        }
    }

    pub fn current_bitrate_bps(&self) -> u32 {
        self.current_bitrate_bps
    }

    /// 每秒或发生广播队列 Lagged / 延迟飙升时调用评估
    pub fn on_sample(&mut self, queue_delay_ms: u32, lagged: bool, now: Instant) -> CongestionAction {
        if lagged || queue_delay_ms > MAX_QUEUE_LATENCY_MS {
            self.last_congestion_at = Some(now);
            // 至少间隔 1.5s 才再次阶梯降码率避免震荡
            if now.saturating_duration_since(self.last_adjust_at) >= Duration::from_millis(1500) {
                let lowered = ((self.current_bitrate_bps as f64) * 0.75)
                    .round()
                    .max(MIN_BITRATE_BPS as f64) as u32;
                self.last_adjust_at = now;
                if lowered < self.current_bitrate_bps {
                    self.current_bitrate_bps = lowered;
                    return CongestionAction::StepDown {
                        new_bitrate_bps: lowered,
                        force_idr: true,
                    };
                }
                return CongestionAction::StepDown {
                    new_bitrate_bps: self.current_bitrate_bps,
                    force_idr: true,
                };
            }
            return CongestionAction::Keep;
        }

        // 若当前码率低于目标且已连续平稳 >= 10 秒，则平滑回升 15%
        if self.current_bitrate_bps < self.target_bitrate_bps {
            let quiet_since = self.last_congestion_at.unwrap_or(self.last_adjust_at);
            if now.saturating_duration_since(quiet_since) >= Duration::from_secs(STABLE_RECOVERY_SECS)
                && now.saturating_duration_since(self.last_adjust_at)
                    >= Duration::from_secs(STABLE_RECOVERY_SECS)
            {
                let raised = ((self.current_bitrate_bps as f64) * 1.15)
                    .round()
                    .min(self.target_bitrate_bps as f64) as u32;
                self.current_bitrate_bps = raised;
                self.last_adjust_at = now;
                return CongestionAction::StepUp {
                    new_bitrate_bps: raised,
                };
            }
        }

        CongestionAction::Keep
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_down_25_percent_on_congestion_and_recovers_after_10s_stable() {
        let t0 = Instant::now();
        let mut cc = CongestionController::new(8_000_000);
        cc.last_adjust_at = t0 - Duration::from_secs(5);

        let a1 = cc.on_sample(350, true, t0);
        assert_eq!(
            a1,
            CongestionAction::StepDown {
                new_bitrate_bps: 6_000_000,
                force_idr: true
            }
        );

        // 平稳 5 秒尚不应回升
        assert_eq!(
            cc.on_sample(20, false, t0 + Duration::from_secs(5)),
            CongestionAction::Keep
        );

        // 平稳满 10 秒平滑回升 15% -> 6.9 Mbps
        assert_eq!(
            cc.on_sample(18, false, t0 + Duration::from_secs(11)),
            CongestionAction::StepUp {
                new_bitrate_bps: 6_900_000
            }
        );
    }
}
