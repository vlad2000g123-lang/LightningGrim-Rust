use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

const WINDOW: Duration = Duration::from_secs(1);
const ALERT_COOLDOWN: Duration = Duration::from_secs(5);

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
    pub(crate) outstanding_keepalives: HashSet<i64>,
    pub(crate) keepalive_tracking_started: bool,
    pub(crate) active_dig: Option<((i32, i32, i32), Instant)>,
    pub(crate) unsupported_ground_claims: u8,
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
}
