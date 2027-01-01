use serde::{Deserialize, Serialize};

const MIN_SIGNAL_STEP_KBPS: u32 = 500;
const ABSOLUTE_MIN_KBPS: u32 = 500;
const ABSOLUTE_MAX_KBPS: u32 = 100_000;
const HEALTHY_TICKS_REQUIRED: u32 = 5;
const PRE_CONGESTED_COOLDOWN_TICKS: u32 = 2;
const PROBE_UP_INTERVAL_TICKS: u32 = 3;
const FLOOR_CONGESTED_FPS_DROP_TICKS: u32 = 3;

/// Current congestion classification of the client-side adaptive bitrate loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum AbrState {
    #[default]
    Healthy,
    PreCongested,
    Congested,
    IdleHold,
}

/// Periodic 500 ms telemetry snapshot fed into [`AbrController::evaluate`].
#[derive(Debug, Clone, Copy)]
pub struct AbrSample {
    pub rtt_ms: f32,
    pub min_rtt_ms: f32,
    pub lost_pkts_delta: u64,
    pub sent_pkts_delta: u64,
    pub congestion_events_delta: u64,
    pub dec_queue_depth: usize,
    pub dec_drops_delta: u64,
    pub kf_reqs_delta: u64,
    /// Truncated/reset incoming VideoGop streams or frame sequence gaps indicating downlink loss.
    pub downlink_stalls_delta: u64,
    pub rx_video_kbps: u32,
    pub width: u32,
    pub height: u32,
    pub ceiling_kbps: u32,
    pub target_fps: u32,
}

/// Action emitted by [`AbrController`] for the current 500 ms tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AbrDecision {
    pub state: AbrState,
    pub current_bitrate_kbps: u32,
    pub current_fps: u32,
    pub send_bitrate_kbps: Option<u32>,
    pub send_fps: Option<u32>,
}

/// Resolution-aware minimum bitrate floor preventing severe macroblock collapse.
pub fn floor_bitrate_kbps(width: u32, height: u32, ceiling_kbps: u32) -> u32 {
    let pixels = (width as u64).saturating_mul(height as u64);
    let raw_floor = if pixels <= 1280 * 720 {
        1_500
    } else if pixels <= 1920 * 1080 {
        3_000
    } else if pixels <= 2560 * 1440 {
        5_000
    } else {
        8_000
    };
    let clamped_ceiling = ceiling_kbps.clamp(ABSOLUTE_MIN_KBPS, ABSOLUTE_MAX_KBPS);
    raw_floor.min(clamped_ceiling).max(ABSOLUTE_MIN_KBPS)
}

/// Deterministic AIMD adaptive bitrate controller driven on 500 ms client ticks.
#[derive(Debug, Clone)]
pub struct AbrController {
    current_kbps: u32,
    last_sent_kbps: u32,
    current_fps: u32,
    state: AbrState,
    healthy_streak: u32,
    cooldown_ticks: u32,
    floor_congested_streak: u32,
}

impl AbrController {
    pub fn new(initial_kbps: u32, initial_fps: u32) -> Self {
        let kbps = initial_kbps.clamp(ABSOLUTE_MIN_KBPS, ABSOLUTE_MAX_KBPS);
        let fps = initial_fps.clamp(15, 240);
        Self {
            current_kbps: kbps,
            last_sent_kbps: kbps,
            current_fps: fps,
            state: AbrState::Healthy,
            healthy_streak: 0,
            cooldown_ticks: 0,
            floor_congested_streak: 0,
        }
    }

    pub fn current_bitrate_kbps(&self) -> u32 {
        self.current_kbps
    }

    pub fn current_fps(&self) -> u32 {
        self.current_fps
    }

    pub fn state(&self) -> AbrState {
        self.state
    }

    /// Synchronize user-selected target FPS so subsequent congestion step-down knows the active baseline.
    pub fn set_target_fps(&mut self, target_fps: u32) {
        self.current_fps = target_fps.clamp(15, 240);
        self.floor_congested_streak = 0;
    }

    /// Reset ceiling immediately when the user manually moves the bitrate slider.
    pub fn reset_to_ceiling(&mut self, ceiling_kbps: u32, target_fps: u32) {
        let kbps = ceiling_kbps.clamp(ABSOLUTE_MIN_KBPS, ABSOLUTE_MAX_KBPS);
        self.current_kbps = kbps;
        self.last_sent_kbps = kbps;
        self.current_fps = target_fps.clamp(15, 240);
        self.state = AbrState::Healthy;
        self.healthy_streak = 0;
        self.cooldown_ticks = 0;
        self.floor_congested_streak = 0;
    }

    pub fn evaluate(&mut self, s: &AbrSample) -> AbrDecision {
        let ceiling = s.ceiling_kbps.clamp(ABSOLUTE_MIN_KBPS, ABSOLUTE_MAX_KBPS);
        let floor = floor_bitrate_kbps(s.width, s.height, ceiling);
        let desired_fps = s.target_fps.clamp(15, 240);
        self.current_kbps = self.current_kbps.clamp(floor, ceiling);

        if self.cooldown_ticks > 0 {
            self.cooldown_ticks -= 1;
        }

        let rtt_inflation = if s.min_rtt_ms > 0.0 && s.rtt_ms >= s.min_rtt_ms {
            s.rtt_ms - s.min_rtt_ms
        } else {
            0.0
        };
        let loss_over_2pct =
            s.sent_pkts_delta >= 20 && s.lost_pkts_delta.saturating_mul(100) > s.sent_pkts_delta * 2;

        if loss_over_2pct
            || s.congestion_events_delta > 0
            || rtt_inflation > 25.0
            || s.kf_reqs_delta > 0
            || s.dec_drops_delta > 2
            || s.downlink_stalls_delta > 0
        {
            return self.apply_congested(floor, desired_fps);
        }

        if rtt_inflation > 10.0 || s.dec_queue_depth >= 6 {
            return self.apply_pre_congested(floor);
        }

        self.apply_healthy_or_idle(s, floor, ceiling, desired_fps, rtt_inflation)
    }

    fn apply_congested(&mut self, floor: u32, desired_fps: u32) -> AbrDecision {
        self.state = AbrState::Congested;
        self.healthy_streak = 0;
        self.cooldown_ticks = 0;

        let reduced = ((self.current_kbps as u64 * 70) / 100) as u32;
        self.current_kbps = reduced.max(floor);

        let mut send_fps = None;
        if self.current_kbps <= floor {
            self.floor_congested_streak = self.floor_congested_streak.saturating_add(1);
            if self.floor_congested_streak >= FLOOR_CONGESTED_FPS_DROP_TICKS {
                let stepped_fps = if desired_fps > 60 { 60 } else { 30.min(desired_fps) };
                if stepped_fps < self.current_fps {
                    self.current_fps = stepped_fps;
                    send_fps = Some(stepped_fps);
                }
            }
        } else {
            self.floor_congested_streak = 0;
        }

        self.build_decision(floor, floor, send_fps)
    }

    fn apply_pre_congested(&mut self, floor: u32) -> AbrDecision {
        self.state = AbrState::PreCongested;
        self.healthy_streak = 0;
        self.floor_congested_streak = 0;

        if self.cooldown_ticks == 0 {
            let reduced = ((self.current_kbps as u64 * 90) / 100) as u32;
            self.current_kbps = reduced.max(floor);
            self.cooldown_ticks = PRE_CONGESTED_COOLDOWN_TICKS;
        }
        self.build_decision(floor, u32::MAX, None)
    }

    fn apply_healthy_or_idle(
        &mut self,
        s: &AbrSample,
        floor: u32,
        ceiling: u32,
        desired_fps: u32,
        rtt_inflation: f32,
    ) -> AbrDecision {
        self.floor_congested_streak = 0;
        if rtt_inflation > 6.0 || s.dec_queue_depth > 2 || s.lost_pkts_delta > 0 {
            self.state = AbrState::Healthy;
            return self.build_decision(floor, ceiling, None);
        }

        // Static desktop naturally emits very low VBR traffic; avoid blind upward probing
        // only when FPS has already recovered to `desired_fps` and bitrate is >= 60% ceiling.
        if self.current_fps == desired_fps
            && s.rx_video_kbps < self.current_kbps / 4
            && self.current_kbps >= (ceiling * 60) / 100
        {
            self.state = AbrState::IdleHold;
            return self.build_decision(floor, ceiling, None);
        }

        self.state = AbrState::Healthy;
        self.healthy_streak = self.healthy_streak.saturating_add(1);
        if self.healthy_streak < HEALTHY_TICKS_REQUIRED {
            return self.build_decision(floor, ceiling, None);
        }

        let mut send_fps = None;
        if self.current_fps != desired_fps {
            self.current_fps = desired_fps;
            send_fps = Some(desired_fps);
        }

        if self.current_kbps < ceiling && self.cooldown_ticks == 0 && s.rx_video_kbps >= self.current_kbps / 4 {
            let next = if self.current_kbps < ceiling / 2 {
                ((ceiling as u64 * 60) / 100) as u32
            } else {
                let step = (self.current_kbps / 10).max(1_000);
                self.current_kbps.saturating_add(step)
            };
            self.current_kbps = next.clamp(floor, ceiling);
            self.cooldown_ticks = PROBE_UP_INTERVAL_TICKS - 1;
        }

        self.build_decision(floor, ceiling, send_fps)
    }

    fn build_decision(&mut self, floor: u32, ceiling: u32, send_fps: Option<u32>) -> AbrDecision {
        let diff = self.current_kbps.abs_diff(self.last_sent_kbps);
        let hit_bound = (self.current_kbps == floor || self.current_kbps == ceiling) && diff > 0;
        let send_bitrate_kbps = if diff >= MIN_SIGNAL_STEP_KBPS || hit_bound {
            self.last_sent_kbps = self.current_kbps;
            Some(self.current_kbps)
        } else {
            None
        };
        AbrDecision {
            state: self.state,
            current_bitrate_kbps: self.current_kbps,
            current_fps: self.current_fps,
            send_bitrate_kbps,
            send_fps,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_sample() -> AbrSample {
        AbrSample {
            rtt_ms: 4.0,
            min_rtt_ms: 3.5,
            lost_pkts_delta: 0,
            sent_pkts_delta: 200,
            congestion_events_delta: 0,
            dec_queue_depth: 0,
            dec_drops_delta: 0,
            kf_reqs_delta: 0,
            downlink_stalls_delta: 0,
            rx_video_kbps: 15_000,
            width: 1920,
            height: 1080,
            ceiling_kbps: 20_000,
            target_fps: 120,
        }
    }

    #[test]
    fn floor_scales_with_resolution_and_respects_low_ceiling() {
        assert_eq!(floor_bitrate_kbps(1280, 720, 20_000), 1_500);
        assert_eq!(floor_bitrate_kbps(1920, 1080, 20_000), 3_000);
        assert_eq!(floor_bitrate_kbps(2560, 1440, 20_000), 5_000);
        assert_eq!(floor_bitrate_kbps(3840, 2160, 20_000), 8_000);
        assert_eq!(floor_bitrate_kbps(3840, 2160, 2_000), 2_000);
    }

    #[test]
    fn packet_loss_or_downlink_stall_cuts_bitrate_instead_of_idle_hold() {
        let mut abr = AbrController::new(20_000, 120);
        let mut s = base_sample();
        s.rx_video_kbps = 1_200; // Low received throughput due to host GOP resets
        s.downlink_stalls_delta = 1;
        let d = abr.evaluate(&s);
        assert_eq!(d.state, AbrState::Congested);
        assert_eq!(d.current_bitrate_kbps, 14_000);
        assert_eq!(d.send_bitrate_kbps, Some(14_000));
    }

    #[test]
    fn set_target_fps_syncs_baseline_and_low_ceiling_idle_still_recovers_fps() {
        // Start at 60 FPS, then user switches session to 120 FPS with low ceiling (4000, floor=3000 >= 60%*4000).
        let mut abr = AbrController::new(4_000, 60);
        abr.set_target_fps(120);

        let mut s = base_sample();
        s.ceiling_kbps = 4_000;
        s.target_fps = 120;
        s.rtt_ms = 40.0; // Congested -> hits floor 3000

        let _ = abr.evaluate(&s);
        let _ = abr.evaluate(&s);
        let d3 = abr.evaluate(&s);
        assert_eq!(d3.send_fps, Some(60));

        // Link heals while screen is static (`rx_video_kbps` very low and `floor >= 0.6 * ceiling`):
        // FPS MUST still recover back to 120 before entering IdleHold!
        let mut static_healthy = base_sample();
        static_healthy.ceiling_kbps = 4_000;
        static_healthy.target_fps = 120;
        static_healthy.rx_video_kbps = 200;
        let mut recovered = d3;
        for _ in 0..5 {
            recovered = abr.evaluate(&static_healthy);
        }
        assert_eq!(recovered.send_fps, Some(120));
        assert_eq!(recovered.current_fps, 120);
        // Once FPS is restored to 120, next static tick cleanly enters IdleHold.
        let idle = abr.evaluate(&static_healthy);
        assert_eq!(idle.state, AbrState::IdleHold);
    }

    #[test]
    fn pre_congested_applies_gentle_10_percent_trim_with_cooldown() {
        let mut abr = AbrController::new(20_000, 60);
        let mut s = base_sample();
        s.rtt_ms = 18.0;
        let d1 = abr.evaluate(&s);
        assert_eq!(d1.state, AbrState::PreCongested);
        assert_eq!(d1.current_bitrate_kbps, 18_000);

        let d2 = abr.evaluate(&s);
        assert_eq!(d2.current_bitrate_kbps, 18_000);
        assert_eq!(d2.send_bitrate_kbps, None);
    }

    #[test]
    fn static_desktop_enters_idle_hold_without_probing_ceiling() {
        let mut abr = AbrController::new(15_000, 60);
        let mut s = base_sample();
        s.target_fps = 60;
        s.rx_video_kbps = 800;
        for _ in 0..10 {
            let d = abr.evaluate(&s);
            assert_eq!(d.state, AbrState::IdleHold);
            assert_eq!(d.current_bitrate_kbps, 15_000);
        }
    }

    #[test]
    fn current_fps_tracks_floor_step_down_and_reset_to_ceiling_restores_target() {
        let mut abr = AbrController::new(4_000, 120);
        assert_eq!(abr.current_fps(), 120);

        let mut congested = base_sample();
        congested.ceiling_kbps = 4_000;
        congested.target_fps = 120;
        congested.rtt_ms = 50.0;

        let _ = abr.evaluate(&congested);
        let _ = abr.evaluate(&congested);
        let d3 = abr.evaluate(&congested);
        assert_eq!(d3.send_fps, Some(60));
        assert_eq!(abr.current_fps(), 60);

        abr.reset_to_ceiling(10_000, 120);
        assert_eq!(abr.current_fps(), 120);
        assert_eq!(abr.current_bitrate_kbps(), 10_000);
        assert_eq!(abr.state(), AbrState::Healthy);
    }
}
