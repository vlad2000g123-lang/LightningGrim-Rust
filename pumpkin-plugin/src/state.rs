use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

const WINDOW: Duration = Duration::from_secs(1);
const ALERT_COOLDOWN: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum WorldUpdate {
    Block {
        position: (i32, i32, i32),
        state_id: i32,
    },
    UnloadChunk {
        x: i32,
        z: i32,
    },
}

#[derive(Default)]
pub(crate) struct PlayerState {
    pub(crate) is_bedrock: bool,
    pub(crate) packet_times: VecDeque<Instant>,
    pub(crate) movement_packet_times: VecDeque<Instant>,
    pub(crate) movement_distances: VecDeque<(Instant, f64)>,
    pub(crate) attack_times: VecDeque<Instant>,
    pub(crate) swing_times: VecDeque<Instant>,
    pub(crate) chat_times: VecDeque<Instant>,
    pub(crate) place_times: VecDeque<Instant>,
    pub(crate) break_times: VecDeque<Instant>,
    pub(crate) sprint_toggle_times: VecDeque<Instant>,
    pub(crate) inventory_click_times: VecDeque<Instant>,
    pub(crate) using_item: bool,
    pub(crate) using_item_since: Option<Instant>,
    pub(crate) outstanding_keepalives: HashSet<i64>,
    pub(crate) keepalive_tracking_started: bool,
    pub(crate) pending_world_updates: VecDeque<WorldUpdate>,
    pub(crate) pending_world_transactions: VecDeque<(i64, Vec<WorldUpdate>)>,
    pub(crate) confirmed_block_states: HashMap<(i32, i32, i32), i32>,
    pub(crate) unloaded_chunks: HashSet<(i32, i32)>,
    pub(crate) keepalive_sent_at: HashMap<i64, Instant>,
    pub(crate) keepalive_rtt: Duration,
    pub(crate) input_bits: u8,
    pub(crate) last_input_at: Option<Instant>,
    pub(crate) timer_last_movement_at: Option<Instant>,
    pub(crate) timer_pause_until: Option<Instant>,
    pub(crate) timer_balance_nanos: i128,
    pub(crate) physics_velocity: Option<(f64, f64, f64)>,
    pub(crate) physics_position: Option<(f64, f64, f64)>,
    pub(crate) physics_last_at: Option<Instant>,
    pub(crate) physics_mismatch_streak: u8,
    pub(crate) elytra_boost_until: Option<Instant>,
    pub(crate) active_dig: Option<((i32, i32, i32), Instant)>,
    pub(crate) active_dig_predicted_ms: Option<f64>,
    pub(crate) last_finish_break_at: Option<Instant>,
    pub(crate) fast_break_balance_ms: f64,
    pub(crate) break_delay_balance_ms: f64,
    pub(crate) unsupported_ground_claims: u8,
    pub(crate) last_rotation: Option<(f32, f32)>,
    pub(crate) last_delta_yaw: f32,
    pub(crate) aim_exempt_until: Option<Instant>,
    pub(crate) last_rotation_at: Option<Instant>,
    pub(crate) last_held_slot: Option<i32>,
    pub(crate) last_sequence: Option<i32>,
    pub(crate) no_position_ticks: u16,
    pub(crate) last_sprinting: Option<bool>,
    pub(crate) last_sneaking: Option<bool>,
    pub(crate) sprint_action_seen: bool,
    pub(crate) sneak_action_seen: bool,
    pub(crate) player_input_seen: bool,
    pub(crate) swing_seen_in_tick: bool,
    pub(crate) block_break_seen_in_tick: bool,
    pub(crate) last_broken_block_in_tick: Option<(i32, i32, i32)>,
    violation_levels: HashMap<&'static str, u32>,
    last_alerts: HashMap<&'static str, Instant>,
}

impl PlayerState {
    pub(crate) fn push_time(queue: &mut VecDeque<Instant>, now: Instant) -> usize {
        queue.push_back(now);
        while queue
            .front()
            .is_some_and(|then| now.saturating_duration_since(*then) > WINDOW)
        {
            queue.pop_front();
        }
        queue.len()
    }

    pub(crate) fn push_distance(&mut self, now: Instant, distance: f64) -> f64 {
        self.movement_distances.push_back((now, distance));
        while self
            .movement_distances
            .front()
            .is_some_and(|(then, _)| now.saturating_duration_since(*then) > WINDOW)
        {
            self.movement_distances.pop_front();
        }
        self.movement_distances
            .iter()
            .map(|(_, distance)| distance)
            .sum()
    }

    pub(crate) fn record_violation(&mut self, check: &'static str, now: Instant) -> (u32, bool) {
        let level = self.violation_levels.entry(check).or_default();
        *level = level.saturating_add(1);

        let should_alert = self
            .last_alerts
            .get(check)
            .is_none_or(|last| now.saturating_duration_since(*last) >= ALERT_COOLDOWN);
        if should_alert {
            self.last_alerts.insert(check, now);
        }
        (*level, should_alert)
    }

    pub(crate) fn reset_motion_windows(&mut self) {
        self.movement_packet_times.clear();
        self.movement_distances.clear();
        self.physics_velocity = None;
        self.physics_position = None;
        self.physics_last_at = None;
        self.physics_mismatch_streak = 0;
        self.active_dig = None;
        self.active_dig_predicted_ms = None;
        self.fast_break_balance_ms = 0.0;
        self.break_delay_balance_ms = 0.0;
        self.last_finish_break_at = None;
        self.last_rotation = None;
        self.last_delta_yaw = 0.0;
        // Grim exempts the first rotation update after a server teleport.
        self.aim_exempt_until = Some(Instant::now() + Duration::from_secs(1));
    }

    /// Returns duplicate-look and modulo-360 signatures for one client rotation update.
    /// Teleports and vehicle transitions re-seed the baseline without producing flags.
    pub(crate) fn observe_rotation(
        &mut self,
        yaw: f32,
        pitch: f32,
        now: Instant,
        exempt: bool,
    ) -> (bool, bool) {
        let teleport_exempt = self.aim_exempt_until.is_some_and(|until| now < until);
        let previous = self.last_rotation;
        let delta_yaw = previous.map_or(0.0, |(old_yaw, _)| yaw - old_yaw);

        if exempt || teleport_exempt {
            self.last_rotation = Some((yaw, pitch));
            self.last_rotation_at = Some(now);
            self.last_delta_yaw = 0.0;
            return (false, false);
        }

        let duplicate =
            previous.is_some_and(|(old_yaw, old_pitch)| old_yaw == yaw && old_pitch == pitch);
        let modulo_360 = (-360.0..360.0).contains(&yaw)
            && delta_yaw.abs() > 320.0
            && self.last_delta_yaw.abs() < 30.0;

        self.last_rotation = Some((yaw, pitch));
        self.last_rotation_at = Some(now);
        self.last_delta_yaw = delta_yaw;
        (duplicate, modulo_360)
    }

    /// Returns true if an item-use packet carries a rotation that disagrees with
    /// the most recent movement rotation from this client tick.
    pub(crate) fn item_use_rotation_mismatch(&self, yaw: f32, pitch: f32, now: Instant) -> bool {
        let Some((last_yaw, last_pitch)) = self.last_rotation else {
            return false;
        };
        let Some(last_at) = self.last_rotation_at else {
            return false;
        };
        now.saturating_duration_since(last_at) <= Duration::from_millis(150)
            && ((yaw - last_yaw).abs() > 0.001 || (pitch - last_pitch).abs() > 0.001)
    }

    /// Check modern block/action sequence IDs. Sequence zero is used by clients
    /// that do not send the 1.19+ sequence protocol, so those packets are ignored.
    pub(crate) fn observe_sequence(&mut self, sequence: i32) -> Option<bool> {
        if sequence == 0 {
            return None;
        }
        let expected = self.last_sequence.map_or(1, |last| last.wrapping_add(1));
        self.last_sequence = Some(sequence);
        Some(sequence != expected)
    }

    pub(crate) fn record_swing(&mut self) {
        self.swing_seen_in_tick = true;
    }

    /// Records a server-confirmed block break and returns whether another block
    /// position was already broken in the same client tick.
    pub(crate) fn record_block_break(&mut self, position: (i32, i32, i32)) -> bool {
        let multi_break = self
            .last_broken_block_in_tick
            .is_some_and(|previous| previous != position);
        self.last_broken_block_in_tick = Some(position);
        self.block_break_seen_in_tick = true;
        multi_break
    }

    /// Closes one client tick and returns whether a confirmed break lacked a swing.
    pub(crate) fn finish_client_tick(&mut self) -> bool {
        let no_swing = self.block_break_seen_in_tick && !self.swing_seen_in_tick;
        self.swing_seen_in_tick = false;
        self.block_break_seen_in_tick = false;
        self.last_broken_block_in_tick = None;
        self.player_input_seen = false;
        self.sprint_action_seen = false;
        self.sneak_action_seen = false;
        no_swing
    }

    pub(crate) fn observe_sprint_state(&mut self, sprinting: bool) -> bool {
        let duplicate = self.last_sprinting == Some(sprinting);
        self.last_sprinting = Some(sprinting);
        duplicate
    }

    pub(crate) fn observe_sneak_state(&mut self, sneaking: bool) -> bool {
        let duplicate = self.last_sneaking == Some(sneaking);
        self.last_sneaking = Some(sneaking);
        duplicate
    }

    pub(crate) fn stage_world_update(&mut self, update: WorldUpdate) {
        self.pending_world_updates.push_back(update);
    }

    /// The keep-alive is sent after the updates already queued on the connection.
    /// Its acknowledgement therefore confirms all updates in the checkpoint.
    pub(crate) fn checkpoint_world_updates(&mut self, keep_alive_id: i64) {
        let updates = self.pending_world_updates.drain(..).collect();
        self.pending_world_transactions
            .push_back((keep_alive_id, updates));
        self.outstanding_keepalives.insert(keep_alive_id);
        self.keepalive_tracking_started = true;
        self.keepalive_sent_at.insert(keep_alive_id, Instant::now());

        // Bound memory if a client stops acknowledging packets.
        while self.pending_world_transactions.len() > 64 {
            if let Some((expired_id, _)) = self.pending_world_transactions.pop_front() {
                self.outstanding_keepalives.remove(&expired_id);
                self.keepalive_sent_at.remove(&expired_id);
            }
        }
        while self.outstanding_keepalives.len() > 64 {
            if let Some(oldest) = self.outstanding_keepalives.iter().next().copied() {
                self.outstanding_keepalives.remove(&oldest);
            } else {
                break;
            }
        }
    }

    /// Confirms queued world updates up to the matching keep-alive checkpoint.
    /// Returns None for an unknown/expired ID, and Some(false) for an ACK which
    /// arrived out of send order.
    pub(crate) fn confirm_world_transaction(&mut self, keep_alive_id: i64) -> Option<bool> {
        let checkpoint_index = self
            .pending_world_transactions
            .iter()
            .position(|(id, _)| *id == keep_alive_id)?;
        let in_order = checkpoint_index == 0;
        if let Some(sent_at) = self.keepalive_sent_at.remove(&keep_alive_id) {
            self.keepalive_rtt = Instant::now().saturating_duration_since(sent_at);
        }

        for _ in 0..=checkpoint_index {
            let Some((id, updates)) = self.pending_world_transactions.pop_front() else {
                break;
            };
            self.outstanding_keepalives.remove(&id);
            self.keepalive_sent_at.remove(&id);
            for update in updates {
                self.apply_confirmed_world_update(update);
            }
        }

        Some(in_order)
    }

    /// Returns (balance, drift-limit) once enough movement packets have arrived.
    /// Long gaps reset the accumulator and create a short settling window so a
    /// burst after lag does not look like a fast client clock.
    pub(crate) fn observe_movement_packet(&mut self, now: Instant) -> Option<(i128, i128)> {
        if let Some(pause_until) = self.timer_pause_until {
            self.timer_last_movement_at = Some(now);
            if now < pause_until {
                return None;
            }
            self.timer_pause_until = None;
            self.timer_balance_nanos = 0;
            return None;
        }

        let previous = self.timer_last_movement_at.replace(now);
        let Some(previous) = previous else {
            return None;
        };

        let elapsed = now.saturating_duration_since(previous);
        if elapsed > Duration::from_millis(150) {
            self.timer_balance_nanos = 0;
            self.timer_pause_until = Some(now + Duration::from_millis(500));
            return None;
        }

        let elapsed_nanos = elapsed.as_nanos().min(i128::MAX as u128) as i128;
        self.timer_balance_nanos = self
            .timer_balance_nanos
            .saturating_add(50_000_000 - elapsed_nanos)
            .clamp(-2_000_000_000, 2_000_000_000);

        // Grim's default drift is 120 ms. Add a fraction of measured round-trip
        // time to account for timing jitter without allowing unlimited drift.
        let network_drift = (self.keepalive_rtt.as_nanos() as i128 / 4).clamp(0, 400_000_000);
        let drift_limit = 120_000_000 + network_drift;
        Some((self.timer_balance_nanos, drift_limit))
    }

    fn apply_confirmed_world_update(&mut self, update: WorldUpdate) {
        match update {
            WorldUpdate::Block { position, state_id } => {
                let chunk = (position.0.div_euclid(16), position.2.div_euclid(16));
                self.unloaded_chunks.remove(&chunk);
                self.confirmed_block_states.insert(position, state_id);
            }
            WorldUpdate::UnloadChunk { x, z } => {
                self.unloaded_chunks.insert((x, z));
                self.confirmed_block_states
                    .retain(|(block_x, _, block_z), _| {
                        block_x.div_euclid(16) != x || block_z.div_euclid(16) != z
                    });
            }
        }
    }
}

#[derive(Clone, Default)]
pub(crate) struct SharedState {
    players: Arc<Mutex<HashMap<String, PlayerState>>>,
}

impl SharedState {
    pub(crate) fn with_player<R>(
        &self,
        player_name: &str,
        callback: impl FnOnce(&mut PlayerState) -> R,
    ) -> R {
        let mut players = match self.players.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        callback(players.entry(player_name.to_owned()).or_default())
    }

    pub(crate) fn remove_player(&self, player_name: &str) {
        let mut players = match self.players.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        players.remove(player_name);
    }

    pub(crate) fn is_bedrock(&self, player_name: &str) -> bool {
        self.with_player(player_name, |state| state.is_bedrock)
    }
}

#[cfg(test)]
mod tests {
    use super::PlayerState;
    use std::collections::VecDeque;
    use std::time::{Duration, Instant};

    #[test]
    fn one_second_window_discards_old_samples() {
        let now = Instant::now();
        let mut samples = VecDeque::new();

        assert_eq!(PlayerState::push_time(&mut samples, now), 1);
        assert_eq!(
            PlayerState::push_time(&mut samples, now + Duration::from_millis(500)),
            2
        );
        assert_eq!(
            PlayerState::push_time(&mut samples, now + Duration::from_millis(1501)),
            1
        );
    }

    #[test]
    fn movement_distance_window_uses_only_recent_samples() {
        let now = Instant::now();
        let mut state = PlayerState::default();

        assert_eq!(state.push_distance(now, 3.0), 3.0);
        assert_eq!(
            state.push_distance(now + Duration::from_millis(500), 4.0),
            7.0
        );
        assert_eq!(
            state.push_distance(now + Duration::from_millis(1501), 2.0),
            2.0
        );
    }

    #[test]
    fn world_updates_are_not_visible_before_keepalive_ack() {
        use super::WorldUpdate;

        let mut state = PlayerState::default();
        let position = (12, 64, -4);
        state.stage_world_update(WorldUpdate::Block {
            position,
            state_id: 42,
        });
        state.checkpoint_world_updates(100);

        assert!(!state.confirmed_block_states.contains_key(&position));
        assert!(state.outstanding_keepalives.contains(&100));

        assert_eq!(state.confirm_world_transaction(100), Some(true));
        assert_eq!(state.confirmed_block_states.get(&position), Some(&42));
        assert!(!state.outstanding_keepalives.contains(&100));
    }

    #[test]
    fn world_transactions_apply_updates_in_send_order() {
        use super::WorldUpdate;

        let mut state = PlayerState::default();
        let first = (0, 64, 0);
        let second = (1, 64, 0);
        state.stage_world_update(WorldUpdate::Block {
            position: first,
            state_id: 1,
        });
        state.checkpoint_world_updates(200);
        state.stage_world_update(WorldUpdate::Block {
            position: second,
            state_id: 2,
        });
        state.checkpoint_world_updates(201);

        assert_eq!(state.confirm_world_transaction(201), Some(false));
        assert_eq!(state.confirmed_block_states.get(&first), Some(&1));
        assert_eq!(state.confirmed_block_states.get(&second), Some(&2));
    }

    #[test]
    fn unload_chunk_removes_confirmed_block_overrides() {
        use super::WorldUpdate;

        let mut state = PlayerState::default();
        let position = (18, 70, -3);
        state.stage_world_update(WorldUpdate::Block {
            position,
            state_id: 7,
        });
        state.checkpoint_world_updates(300);
        state.confirm_world_transaction(300);

        state.stage_world_update(WorldUpdate::UnloadChunk { x: 1, z: -1 });
        state.checkpoint_world_updates(301);
        state.confirm_world_transaction(301);

        assert!(!state.confirmed_block_states.contains_key(&position));
        assert!(state.unloaded_chunks.contains(&(1, -1)));
    }

    #[test]
    fn timer_balance_accumulates_a_fast_clock() {
        let start = Instant::now();
        let mut state = PlayerState::default();

        assert_eq!(state.observe_movement_packet(start), None);
        let mut last = None;
        for tick in 1..=250 {
            last = state.observe_movement_packet(start + Duration::from_micros(49_500 * tick));
        }
        let (balance, drift) = last.expect("the second and later packets produce a timer sample");
        assert!(balance > drift);
    }

    #[test]
    fn timer_balance_resets_after_a_network_pause() {
        let start = Instant::now();
        let mut state = PlayerState::default();

        state.observe_movement_packet(start);
        state.observe_movement_packet(start + Duration::from_millis(49));
        assert!(state.timer_balance_nanos > 0);

        assert_eq!(
            state.observe_movement_packet(start + Duration::from_millis(300)),
            None
        );
        assert_eq!(state.timer_balance_nanos, 0);
        assert_eq!(
            state.observe_movement_packet(start + Duration::from_millis(600)),
            None
        );
        assert_eq!(
            state.observe_movement_packet(start + Duration::from_millis(800)),
            None
        );
        assert_eq!(
            state.observe_movement_packet(start + Duration::from_millis(850)),
            Some((0, 120_000_000))
        );
    }

    #[test]
    fn duplicate_rotation_signature_requires_identical_angles() {
        let now = Instant::now();
        let mut state = PlayerState::default();

        assert_eq!(
            state.observe_rotation(45.0, 10.0, now, false),
            (false, false)
        );
        assert_eq!(
            state.observe_rotation(45.0, 10.0, now + Duration::from_millis(50), false),
            (true, false)
        );
        assert_eq!(
            state.observe_rotation(46.0, 10.0, now + Duration::from_millis(100), false),
            (false, false)
        );
    }

    #[test]
    fn sprint_and_sneak_state_checks_only_flag_repeated_states() {
        let mut state = PlayerState::default();
        assert!(!state.observe_sprint_state(true));
        assert!(state.observe_sprint_state(true));
        assert!(!state.observe_sprint_state(false));
        assert!(!state.observe_sneak_state(true));
        assert!(state.observe_sneak_state(true));
        assert!(!state.observe_sneak_state(false));
    }

    #[test]
    fn finish_tick_flags_confirmed_break_without_swing() {
        let mut state = PlayerState::default();
        state.record_block_break((1, 64, 1));
        assert!(state.finish_client_tick());
        assert!(!state.finish_client_tick());

        state.record_swing();
        state.record_block_break((2, 64, 2));
        assert!(!state.finish_client_tick());
    }

    #[test]
    fn record_block_break_detects_different_positions_in_one_tick() {
        let mut state = PlayerState::default();
        assert!(!state.record_block_break((1, 64, 1)));
        assert!(!state.record_block_break((1, 64, 1)));
        assert!(state.record_block_break((2, 64, 1)));
        state.finish_client_tick();
        assert!(!state.record_block_break((2, 64, 1)));
    }

    #[test]
    fn sequence_tracker_accepts_incrementing_ids_and_detects_gaps() {
        let mut state = PlayerState::default();
        assert_eq!(state.observe_sequence(1), Some(false));
        assert_eq!(state.observe_sequence(2), Some(false));
        assert_eq!(state.observe_sequence(4), Some(true));
        assert_eq!(state.observe_sequence(0), None);
        assert_eq!(state.observe_sequence(5), Some(false));
    }

    #[test]
    fn sequence_tracker_wraps_at_i32_boundary() {
        let mut state = PlayerState::default();
        assert_eq!(state.observe_sequence(i32::MAX), Some(true));
        assert_eq!(state.observe_sequence(i32::MIN), Some(false));
    }

    #[test]
    fn use_item_rotation_comparison_expires_after_the_tick_window() {
        let now = Instant::now();
        let mut state = PlayerState::default();
        state.observe_rotation(10.0, 20.0, now, false);
        assert!(state.item_use_rotation_mismatch(11.0, 20.0, now + Duration::from_millis(20)));
        assert!(!state.item_use_rotation_mismatch(11.0, 20.0, now + Duration::from_millis(200)));
    }

    #[test]
    fn modulo_360_signature_requires_a_large_yaw_delta_after_a_small_delta() {
        let now = Instant::now();
        let mut state = PlayerState::default();

        assert_eq!(state.observe_rotation(0.0, 0.0, now, false), (false, false));
        assert_eq!(
            state.observe_rotation(330.0, 0.0, now + Duration::from_millis(50), false),
            (false, true)
        );
    }

    #[test]
    fn teleport_and_vehicle_rotation_updates_are_exempt() {
        let now = Instant::now();
        let mut state = PlayerState::default();

        state.reset_motion_windows();
        assert_eq!(
            state.observe_rotation(90.0, 20.0, now, false),
            (false, false)
        );
        assert_eq!(
            state.observe_rotation(90.0, 20.0, now + Duration::from_millis(20), true),
            (false, false)
        );
    }
}
