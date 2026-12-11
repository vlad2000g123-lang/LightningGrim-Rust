//! Experimental PumpkinMC/WASM adapter for LightningGrim.
//!
//! This first integration deliberately implements only a conservative movement
//! sanity guard. It is not yet a port of Grim's physics prediction engine.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use pumpkin_plugin_api::{
    Context, Plugin, PluginMetadata, Result, Server, register_plugin,
    events::{
        EventData, EventHandler, EventPriority, PlayerLeaveEvent, PlayerMoveEvent,
    },
};

const MAX_WORLD_COORDINATE: f64 = 30_000_000.0;

// A single ordinary move event should never represent a displacement this large.
// The threshold is intentionally conservative: this check is a safety gate, not
// a substitute for Grim's per-tick physics simulation.
const MAX_HORIZONTAL_DELTA: f64 = 32.0;
const MAX_VERTICAL_DELTA: f64 = 32.0;
const ALERT_COOLDOWN: Duration = Duration::from_secs(10);

type Position = (f64, f64, f64);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MovementViolation {
    NonFiniteCoordinate,
    OutsideWorldCoordinateLimit,
    ImplausibleSingleMove,
}

fn inspect_movement(from: Position, to: Position) -> Option<MovementViolation> {
    let coordinates = [from.0, from.1, from.2, to.0, to.1, to.2];

    if coordinates.iter().any(|coordinate| !coordinate.is_finite()) {
        return Some(MovementViolation::NonFiniteCoordinate);
    }

    if coordinates
        .iter()
        .any(|coordinate| coordinate.abs() > MAX_WORLD_COORDINATE)
    {
        return Some(MovementViolation::OutsideWorldCoordinateLimit);
    }

    let dx = to.0 - from.0;
    let dy = to.1 - from.1;
    let dz = to.2 - from.2;
    let horizontal_distance_squared = dx * dx + dz * dz;

    if horizontal_distance_squared > MAX_HORIZONTAL_DELTA * MAX_HORIZONTAL_DELTA
        || dy.abs() > MAX_VERTICAL_DELTA
    {
        return Some(MovementViolation::ImplausibleSingleMove);
    }

    None
}

#[derive(Clone, Default)]
struct SharedState {
    last_reported: Arc<Mutex<HashMap<String, Instant>>>,
}

impl SharedState {
    fn should_report(&self, player_name: &str) -> bool {
        let now = Instant::now();
        let mut last_reported = match self.last_reported.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };

        match last_reported.get(player_name) {
            Some(previous) if now.saturating_duration_since(*previous) < ALERT_COOLDOWN => false,
            _ => {
                last_reported.insert(player_name.to_owned(), now);
                true
            }
        }
    }

    fn forget(&self, player_name: &str) {
        let mut last_reported = match self.last_reported.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        last_reported.remove(player_name);
    }
}

struct MovementGuard {
    state: SharedState,
}

impl EventHandler<PlayerMoveEvent> for MovementGuard {
    fn handle(
        &self,
        _server: Server,
        mut movement: EventData<PlayerMoveEvent>,
    ) -> EventData<PlayerMoveEvent> {
        // Do not overwrite a decision made by an earlier blocking handler.
        if movement.cancelled {
            return movement;
        }

        if let Some(violation) = inspect_movement(movement.from_position, movement.to_position) {
            let player_name = movement.player.get_name();
            movement.cancelled = true;

            if self.state.should_report(&player_name) {
                tracing::warn!(
                    target: "lightninggrim::checks",
                    player = %player_name,
                    violation = ?violation,
                    from = ?movement.from_position,
                    to = ?movement.to_position,
                    "cancelled an implausible movement update"
                );
            }
        }

        movement
    }
}

struct PlayerLeaveCleanup {
    state: SharedState,
}

impl EventHandler<PlayerLeaveEvent> for PlayerLeaveCleanup {
    fn handle(
        &self,
        _server: Server,
        event: EventData<PlayerLeaveEvent>,
    ) -> EventData<PlayerLeaveEvent> {
        self.state.forget(&event.player.get_name());
        event
    }
}

struct LightningGrimPumpkin;

impl Plugin for LightningGrimPumpkin {
    fn new() -> Self {
        Self
    }

    fn metadata(&self) -> PluginMetadata {
        PluginMetadata {
            name: "LightningGrim-Pumpkin".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            authors: vec!["vlad2000g123-lang".into()],
            description: "Experimental LightningGrim movement checks for PumpkinMC.".into(),
            dependencies: Vec::new(),
            permissions: Vec::new(),
        }
    }

    fn on_load(&self, context: Context) -> Result<()> {
        let state = SharedState::default();

        // Blocking is required because the check cancels invalid movement events.
        context.register_event_handler::<PlayerMoveEvent, _>(
            MovementGuard {
                state: state.clone(),
            },
            EventPriority::High,
            true,
        )?;

        // Remove the per-player alert cooldown when a player disconnects.
        context.register_event_handler::<PlayerLeaveEvent, _>(
            PlayerLeaveCleanup { state },
            EventPriority::Normal,
            false,
        )?;

        tracing::info!(
            "LightningGrim Pumpkin adapter loaded: conservative movement sanity guard enabled"
        );
        Ok(())
    }
}

register_plugin!(LightningGrimPumpkin);

#[cfg(test)]
mod tests {
    use super::{MovementViolation, inspect_movement};

    #[test]
    fn accepts_normal_movement() {
        assert_eq!(
            inspect_movement((0.0, 64.0, 0.0), (0.25, 64.0, 0.25)),
            None
        );
    }

    #[test]
    fn rejects_non_finite_coordinates() {
        assert_eq!(
            inspect_movement((0.0, 64.0, 0.0), (f64::NAN, 64.0, 0.0)),
            Some(MovementViolation::NonFiniteCoordinate)
        );
    }

    #[test]
    fn rejects_coordinates_outside_the_world_limit() {
        assert_eq!(
            inspect_movement((0.0, 64.0, 0.0), (30_000_001.0, 64.0, 0.0)),
            Some(MovementViolation::OutsideWorldCoordinateLimit)
        );
    }

    #[test]
    fn rejects_implausible_horizontal_displacement() {
        assert_eq!(
            inspect_movement((0.0, 64.0, 0.0), (33.0, 64.0, 0.0)),
            Some(MovementViolation::ImplausibleSingleMove)
        );
    }

    #[test]
    fn rejects_implausible_vertical_displacement() {
        assert_eq!(
            inspect_movement((0.0, 64.0, 0.0), (0.0, 97.0, 0.0)),
            Some(MovementViolation::ImplausibleSingleMove)
        );
    }

    #[test]
    fn accepts_displacements_at_the_conservative_limit() {
        assert_eq!(
            inspect_movement((0.0, 64.0, 0.0), (32.0, 96.0, 0.0)),
            None
        );
    }
}
