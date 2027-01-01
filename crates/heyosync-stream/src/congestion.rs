//! 双环梯度弱网自适应拥塞流控器：
//! 1) 自动跟踪链路最低基准 RTT (`min_rtt_ms`)，感知无线信道队列膨胀（Bufferbloat）；
//! 2) 严格解耦「无丢帧轻度拥塞」与「真实丢帧重度拥塞」：
//!    - 轻度拥塞（RTT 抬升或短时写阻塞但 TCP 未丢帧）：仅平滑下调码率 15%，**绝不强插 IDR 关键帧**（杜绝 IDR 体积突增 15 倍引发无线队列雪崩）；
//!    - 重度丢帧（广播 `Lagged` 跳帧或接收端上报丢帧）：下调码率 25% 并请求即时 IDR 重建参考帧；
//! 3) 快速画质恢复：链路恢复平稳 `3 秒` 后，每 `2 秒` 阶梯回升 `+20%`，从低谷恢复满血超清仅需 `6~8 秒`。

use std::time::{Duration, Instant};

pub const MAX_QUEUE_LATENCY_MS: u32 = 300;
pub const SOFT_RTT_INFLATION_MS: u32 = 65;
pub const SOFT_RTT_FLOOR_MS: u32 = 85;
pub const SOFT_SEND_STALL_MS: u32 = 40;
pub const HARD_SEND_STALL_MS: u32 = 110;
pub const MIN_BITRATE_BPS: u32 = 1_500_000;
pub const FAST_RECOVERY_QUIET_SECS: u64 = 3;
pub const RECOVERY_STEP_INTERVAL_SECS: u64 = 2;
pub const MIN_RTT_DRIFT_INTERVAL_SECS: u64 = 10;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CongestionAction {
    Keep,
    /// 拥塞触发：下调编码码率；仅当 `force_idr == true`（发生真实帧丢失）时才强制插入 IDR
    StepDown { new_bitrate_bps: u32, force_idr: bool },
    /// 网络平稳恢复：平滑回升码率至新值
    StepUp { new_bitrate_bps: u32 },
}

pub struct CongestionController {
    target_bitrate_bps: u32,
    current_bitrate_bps: u32,
    min_rtt_ms: Option<u32>,
    last_min_rtt_drift_at: Instant,
    last_congestion_at: Option<Instant>,
    last_adjust_at: Instant,
}

impl CongestionController {
    pub fn new(target_bitrate_bps: u32) -> Self {
        let clamped = target_bitrate_bps.max(MIN_BITRATE_BPS);
        let now = Instant::now();
        Self {
            target_bitrate_bps: clamped,
            current_bitrate_bps: clamped,
            min_rtt_ms: None,
            last_min_rtt_drift_at: now,
            last_congestion_at: None,
            // 消除开播首秒大 IDR 最易拥塞窗口的冷却盲区
            last_adjust_at: now.checked_sub(Duration::from_secs(2)).unwrap_or(now),
        }
    }

    pub fn current_bitrate_bps(&self) -> u32 {
        self.current_bitrate_bps
    }

    pub fn target_bitrate_bps(&self) -> u32 {
        self.target_bitrate_bps
    }

    /// 双环高频采样入口（默认允许平稳回升）
    pub fn evaluate(
        &mut self,
        rtt_ms: u32,
        send_stall_ms: u32,
        packet_lost: bool,
        now: Instant,
    ) -> CongestionAction {
        self.evaluate_with_options(rtt_ms, send_stall_ms, packet_lost, true, now)
    }

    /// 双环高频采样完整入口（建议每 250ms 调用一次）：
    /// - `rtt_ms`: 最新实测控制信道 RTT（0 表示暂未测得）
    /// - `send_stall_ms`: 本周期内媒体套接字单帧最大写阻塞毫秒数
    /// - `packet_lost`: 是否发生发送侧广播 `Lagged` 跳帧或接收端解码队列满丢帧
    /// - `allow_step_up`: 当前是否允许码率回升（VFR 静态低流量期或 TV RTT 未就绪时传 `false`，防止静默虚涨）
    pub fn evaluate_with_options(
        &mut self,
        rtt_ms: u32,
        send_stall_ms: u32,
        packet_lost: bool,
        allow_step_up: bool,
        now: Instant,
    ) -> CongestionAction {
        if rtt_ms > 0 {
            self.min_rtt_ms = Some(match self.min_rtt_ms {
                Some(prev) if rtt_ms <= prev => {
                    self.last_min_rtt_drift_at = now;
                    rtt_ms
                }
                // 按 10s 时间门限最多上漂 +1ms，杜绝 250ms 高频轮询把无线积压快速同化为基准 RTT
                Some(prev)
                    if now.saturating_duration_since(self.last_min_rtt_drift_at)
                        >= Duration::from_secs(MIN_RTT_DRIFT_INTERVAL_SECS) =>
                {
                    self.last_min_rtt_drift_at = now;
                    prev.saturating_add(1).min(rtt_ms)
                }
                Some(prev) => prev,
                None => {
                    self.last_min_rtt_drift_at = now;
                    rtt_ms
                }
            });
        }

        let base_rtt = self.min_rtt_ms.unwrap_or(10);
        let hard_congested = packet_lost
            || rtt_ms > MAX_QUEUE_LATENCY_MS
            || send_stall_ms >= HARD_SEND_STALL_MS;
        let soft_congested = !hard_congested
            && ((rtt_ms >= SOFT_RTT_FLOOR_MS
                && rtt_ms > base_rtt.saturating_add(SOFT_RTT_INFLATION_MS))
                || send_stall_ms >= SOFT_SEND_STALL_MS);

        if hard_congested || soft_congested {
            self.last_congestion_at = Some(now);
            let cooldown = if hard_congested {
                Duration::from_millis(800)
            } else {
                Duration::from_millis(1000)
            };

            if now.saturating_duration_since(self.last_adjust_at) >= cooldown {
                let factor = if hard_congested { 0.75 } else { 0.85 };
                let lowered = ((self.current_bitrate_bps as f64) * factor)
                    .round()
                    .max(MIN_BITRATE_BPS as f64) as u32;
                self.last_adjust_at = now;
                self.current_bitrate_bps = lowered;
                return CongestionAction::StepDown {
                    new_bitrate_bps: lowered,
                    // 关键设计：仅当确实丢失了帧（参考链断裂）时才发 IDR，单纯队列排队延迟绝不发 IDR 添堵！
                    force_idr: packet_lost,
                };
            }
            if packet_lost {
                return CongestionAction::StepDown {
                    new_bitrate_bps: self.current_bitrate_bps,
                    force_idr: true,
                };
            }
            return CongestionAction::Keep;
        }

        // 快速画质恢复：仅在真实负载期（allow_step_up = true）连续平稳 3s 后，每 2s 阶梯回升 +20%
        if allow_step_up && self.current_bitrate_bps < self.target_bitrate_bps {
            let quiet_since = self.last_congestion_at.unwrap_or(self.last_adjust_at);
            if now.saturating_duration_since(quiet_since)
                >= Duration::from_secs(FAST_RECOVERY_QUIET_SECS)
                && now.saturating_duration_since(self.last_adjust_at)
                    >= Duration::from_secs(RECOVERY_STEP_INTERVAL_SECS)
            {
                let raised = (((self.current_bitrate_bps as f64) * 1.20).round() as u32)
                    .max(self.current_bitrate_bps.saturating_add(500_000))
                    .min(self.target_bitrate_bps);
                self.current_bitrate_bps = raised;
                self.last_adjust_at = now;
                return CongestionAction::StepUp {
                    new_bitrate_bps: raised,
                };
            }
        }

        CongestionAction::Keep
    }

    /// 兼容旧双参数入口
    pub fn on_sample(&mut self, queue_delay_ms: u32, lagged: bool, now: Instant) -> CongestionAction {
        self.evaluate(queue_delay_ms, 0, lagged, now)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn soft_congestion_lowers_bitrate_without_idr_storm_while_packet_loss_requests_idr() {
        let t0 = Instant::now();
        let mut cc = CongestionController::new(20_000_000);
        cc.last_adjust_at = t0 - Duration::from_secs(2);

        // 先建立正常局域网 8ms 基准 RTT
        assert_eq!(cc.evaluate(8, 2, false, t0), CongestionAction::Keep);

        // 1. 轻度队列膨胀（RTT 升至 110ms / 写耗时 48ms，但未丢帧）：降码 15% 至 17Mbps，且 force_idr 必须为 false！
        let soft = cc.evaluate(110, 48, false, t0 + Duration::from_millis(250));
        assert_eq!(
            soft,
            CongestionAction::StepDown {
                new_bitrate_bps: 17_000_000,
                force_idr: false
            }
        );

        // 2. 真实广播跳帧 (packet_lost = true)：降码 25% 至 12.75Mbps，且 force_idr = true 重建参考帧
        let hard = cc.evaluate(140, 20, true, t0 + Duration::from_millis(1200));
        assert_eq!(
            hard,
            CongestionAction::StepDown {
                new_bitrate_bps: 12_750_000,
                force_idr: true
            }
        );

        // 3. 仅平稳 2 秒尚未满 3 秒静默期，保持不动
        assert_eq!(
            cc.evaluate(9, 1, false, t0 + Duration::from_millis(3000)),
            CongestionAction::Keep
        );

        // 4. 平稳满 3 秒后快速回升 +20% (12.75M -> 15.3M)，再过 2 秒继续回升 (15.3M -> 18.36M)，再过 2 秒回到 20M 满血
        assert_eq!(
            cc.evaluate(8, 1, false, t0 + Duration::from_millis(4300)),
            CongestionAction::StepUp {
                new_bitrate_bps: 15_300_000
            }
        );
        assert_eq!(
            cc.evaluate(8, 1, false, t0 + Duration::from_millis(6400)),
            CongestionAction::StepUp {
                new_bitrate_bps: 18_360_000
            }
        );
        assert_eq!(
            cc.evaluate(8, 1, false, t0 + Duration::from_millis(8500)),
            CongestionAction::StepUp {
                new_bitrate_bps: 20_000_000
            }
        );
    }

    #[test]
    fn min_rtt_drifts_slowly_and_idle_vfr_freezes_step_up() {
        let t0 = Instant::now();
        let mut cc = CongestionController::new(20_000_000);
        // 1. 首秒直接降码不受冷却盲区阻塞
        assert_eq!(cc.evaluate(8, 0, false, t0), CongestionAction::Keep);
        // 2. 连续 16 秒每 250ms 轮询持续 82ms 队列积压：min_rtt 仅慢漂 +1ms（至 9ms），绝不被同化为 82ms
        for step in 1..=64u64 {
            let _ = cc.evaluate(82, 0, false, t0 + Duration::from_millis(step * 250));
        }
        assert!(
            cc.min_rtt_ms.unwrap_or(99) <= 10,
            "16 秒高频轮询下 min_rtt 应仅慢漂至 <=10ms，实际={:?}",
            cc.min_rtt_ms
        );
        // 3. 突发丢帧降码后，在 VFR 静态低流量期（allow_step_up = false）满 5 秒也不应虚涨码率
        let t_drop = t0 + Duration::from_secs(20);
        assert!(matches!(
            cc.evaluate_with_options(100, 0, true, true, t_drop),
            CongestionAction::StepDown { force_idr: true, .. }
        ));
        assert_eq!(
            cc.evaluate_with_options(8, 0, false, false, t_drop + Duration::from_secs(5)),
            CongestionAction::Keep
        );
        // 4. 恢复动态负载（allow_step_up = true）立即回升
        assert!(matches!(
            cc.evaluate_with_options(8, 0, false, true, t_drop + Duration::from_millis(5250)),
            CongestionAction::StepUp { .. }
        ));
    }
}
