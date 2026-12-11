use std::time::{Duration, Instant};

use pumpkin_plugin_api::{
    Attribute, Server,
    common::BlockPos,
    events::{EventData, EventHandler, PlayerMoveEvent},
    player::Player,
};

use crate::state::SharedState;

type Position = (f64, f64, f64);

const INPUT_FRESHNESS: Duration = Duration::from_millis(150);
const MIN_SAMPLE_INTERVAL: Duration = Duration::from_millis(35);
const MAX_SAMPLE_INTERVAL: Duration = Duration::from_millis(75);
const MAX_WORLD_COORDINATE: f64 = 30_000_000.0;
const MOVEMENT_OFFSET_ALERT: f64 = 0.22;
const MOVEMENT_OFFSET_SAMPLES: u8 = 3;
const COLLISION_EPSILON: f64 = 1.0e-7;

#[derive(Debug, Clone, Copy)]
struct Aabb {
    min: Position,
    max: Position,
}

impl Aabb {
    fn from_player(position: Position, width: f64, height: f64) -> Self {
        let half_width = width * 0.5;
        Self {
            min: (position.0 - half_width, position.1, position.2 - half_width),
            max: (
                position.0 + half_width,
                position.1 + height,
                position.2 + half_width,
            ),
        }
    }

    fn translated(self, axis: usize, amount: f64) -> Self {
        let mut min = self.min;
        let mut max = self.max;
        match axis {
            0 => {
                min.0 += amount;
                max.0 += amount;
            }
            1 => {
                min.1 += amount;
                max.1 += amount;
            }
            _ => {
                min.2 += amount;
                max.2 += amount;
            }
        }
        Self { min, max }
    }
}

#[derive(Debug, Clone, Copy)]
struct MovementInput {
    sideways: f64,
    forward: f64,
}

fn input_from_bits(bits: u8) -> MovementInput {
    let left = if bits & 0b0000_0100 != 0 { 1.0 } else { 0.0 };
    let right = if bits & 0b0000_1000 != 0 { 1.0 } else { 0.0 };
    let forward_pressed = if bits & 0b0000_0001 != 0 { 1.0 } else { 0.0 };
    let backward = if bits & 0b0000_0010 != 0 { 1.0 } else { 0.0 };
    MovementInput {
        sideways: left - right,
        forward: forward_pressed - backward,
    }
}

fn uncertain_inputs() -> Vec<MovementInput> {
    let mut inputs = Vec::with_capacity(9);
    for sideways in -1..=1 {
        for forward in -1..=1 {
            inputs.push(MovementInput {
                sideways: f64::from(sideways),
                forward: f64::from(forward),
            });
        }
    }
    inputs
}

fn normalize_input(input: MovementInput, multiplier: f64) -> MovementInput {
    let length_squared = input.sideways * input.sideways + input.forward * input.forward;
    if length_squared <= 1.0 {
        return MovementInput {
            sideways: input.sideways * 0.98 * multiplier,
            forward: input.forward * 0.98 * multiplier,
        };
    }

    let inverse_length = length_squared.sqrt().recip();
    MovementInput {
        sideways: input.sideways * inverse_length * 0.98 * multiplier,
        forward: input.forward * inverse_length * 0.98 * multiplier,
    }
}

fn rotate_input(input: MovementInput, yaw_degrees: f32, acceleration: f64) -> (f64, f64) {
    let yaw = f64::from(yaw_degrees).to_radians();
    let sin = yaw.sin();
    let cos = yaw.cos();
    let sideways = input.sideways * acceleration;
    let forward = input.forward * acceleration;
    (
        sideways * cos - forward * sin,
        forward * cos + sideways * sin,
    )
}

fn block_slipperiness(block_name: &str) -> f64 {
    match block_name.rsplit(':').next().unwrap_or(block_name) {
        "ice" | "packed_ice" | "frosted_ice" => 0.98,
        "blue_ice" => 0.989,
        "slime_block" => 0.8,
        _ => 0.6,
    }
}

fn clip_axis(box_: Aabb, mut movement: f64, shapes: &[Aabb], axis: usize) -> f64 {
    for shape in shapes {
        let overlaps = match axis {
            0 => {
                box_.min.1 < shape.max.1 - COLLISION_EPSILON
                    && box_.max.1 > shape.min.1 + COLLISION_EPSILON
                    && box_.min.2 < shape.max.2 - COLLISION_EPSILON
                    && box_.max.2 > shape.min.2 + COLLISION_EPSILON
            }
            1 => {
                box_.min.0 < shape.max.0 - COLLISION_EPSILON
                    && box_.max.0 > shape.min.0 + COLLISION_EPSILON
                    && box_.min.2 < shape.max.2 - COLLISION_EPSILON
                    && box_.max.2 > shape.min.2 + COLLISION_EPSILON
            }
            _ => {
                box_.min.0 < shape.max.0 - COLLISION_EPSILON
                    && box_.max.0 > shape.min.0 + COLLISION_EPSILON
                    && box_.min.1 < shape.max.1 - COLLISION_EPSILON
                    && box_.max.1 > shape.min.1 + COLLISION_EPSILON
            }
        };
        if !overlaps {
            continue;
        }

        let (box_min, box_max, shape_min, shape_max) = match axis {
            0 => (box_.min.0, box_.max.0, shape.min.0, shape.max.0),
            1 => (box_.min.1, box_.max.1, shape.min.1, shape.max.1),
            _ => (box_.min.2, box_.max.2, shape.min.2, shape.max.2),
        };

        if movement > 0.0 && box_max <= shape_min + COLLISION_EPSILON {
            movement = movement.min(shape_min - box_max);
        } else if movement < 0.0 && box_min >= shape_max - COLLISION_EPSILON {
            movement = movement.max(shape_max - box_min);
        }
    }
    movement
}

fn resolve_collision(
    start: Aabb,
    movement: Position,
    shapes: &[Aabb],
    order: [usize; 3],
) -> Position {
    let mut box_ = start;
    let mut result = [movement.0, movement.1, movement.2];
    for axis in order {
        result[axis] = clip_axis(box_, result[axis], shapes, axis);
        box_ = box_.translated(axis, result[axis]);
    }
    (result[0], result[1], result[2])
}

fn finite_position(position: Position) -> bool {
    position.0.is_finite() && position.1.is_finite() && position.2.is_finite()
}

fn horizontal_error(actual: Position, predicted: Position) -> f64 {
    let dx = actual.0 - predicted.0;
    let dz = actual.2 - predicted.2;
    (dx * dx + dz * dz).sqrt()
}

fn vertical_error(actual: Position, predicted: Position) -> f64 {
    (actual.1 - predicted.1).abs()
}

fn movement_candidates(
    previous_velocity: Position,
    inputs: &[MovementInput],
    yaw: f32,
    movement_speed: f64,
    slipperiness: f64,
    on_ground: bool,
    sneaking_multiplier: f64,
    item_use_multipliers: &[f64],
    jump_strength: f64,
    gravity: f64,
    jump_options: &[bool],
    sprinting: bool,
) -> Vec<Position> {
    let friction = if on_ground { slipperiness * 0.91 } else { 0.91 };

    // Grim supports both the pre-1.14 and modern ground acceleration formulas.
    // The client protocol is not exposed by Pumpkin's Player resource, so both
    // are included as legal predictions rather than guessing a client version.
    let ground_accelerations = if on_ground {
        vec![
            movement_speed * (0.216_000_02 / slipperiness.powi(3)),
            movement_speed * (0.162_771_36 / (slipperiness * 0.91).powi(3)),
        ]
    } else if sprinting {
        vec![0.025_999_999]
    } else {
        vec![0.02]
    };

    let vertical_options = if on_ground {
        jump_options
            .iter()
            .map(|jump| if *jump { jump_strength } else { 0.0 })
            .collect::<Vec<_>>()
    } else {
        vec![(previous_velocity.1 - gravity) * 0.98]
    };

    let mut candidates = Vec::with_capacity(inputs.len() * item_use_multipliers.len() * 4);
    for input in inputs {
        for item_use_multiplier in item_use_multipliers {
            let input_multiplier = sneaking_multiplier * *item_use_multiplier;
            let normalized = normalize_input(*input, input_multiplier);
            for acceleration in &ground_accelerations {
                let (input_x, input_z) = rotate_input(normalized, yaw, *acceleration);
                for vertical in &vertical_options {
                    candidates.push((
                        previous_velocity.0 * friction + input_x,
                        *vertical,
                        previous_velocity.2 * friction + input_z,
                    ));
                }
            }
        }
    }
    candidates
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MovementMode {
    Ground,
    Water,
    Lava,
    Elytra,
}

fn water_candidates(
    previous_velocity: Position,
    inputs: &[MovementInput],
    yaw: f32,
    pitch: f32,
    movement_speed: f64,
    water_efficiency: f64,
    gravity: f64,
    using_item: bool,
    sprinting: bool,
    jump_pressed: Option<bool>,
) -> Vec<Position> {
    let frictions: &[f64] = if sprinting { &[0.8, 0.9] } else { &[0.8, 0.96] };
    let efficiency_speed =
        0.02 + (movement_speed.clamp(0.01, 1.0) - 0.02) * water_efficiency.clamp(0.0, 1.0);
    let swim_speeds = [0.02, efficiency_speed];
    let item_slowdown = if using_item { 0.2 } else { 1.0 };
    let input_multiplier = item_slowdown;
    let look_y = -f64::from(pitch).to_radians().sin();
    let mut result = Vec::new();

    for input in inputs {
        let normalized = normalize_input(*input, input_multiplier);
        for friction in frictions {
            for swim_speed in swim_speeds {
                let (input_x, input_z) = rotate_input(normalized, yaw, swim_speed);
                let x = previous_velocity.0 * friction + input_x;
                let z = previous_velocity.2 * friction + input_z;

                // Grim's 1.13+ water engine damps Y by 0.8 and then applies
                // fluid-falling gravity. Include a small range for the falling
                // adjustment and both surface/active-swimming vertical paths.
                let base_y = previous_velocity.1 * 0.8;
                let gravity_options = [
                    base_y,
                    base_y - gravity * 0.02,
                    base_y - gravity * 0.1,
                    base_y - gravity * 0.25,
                ];
                let swim_scalar = if look_y < -0.2 { 0.085 } else { 0.06 };
                for vertical in gravity_options {
                    result.push((x, vertical, z));
                    result.push((x, vertical + (look_y - vertical) * swim_scalar, z));
                    if jump_pressed != Some(false) {
                        result.push((x, vertical + 0.04, z));
                    }
                }
            }
        }
    }

    result
}

fn lava_candidates(
    previous_velocity: Position,
    inputs: &[MovementInput],
    yaw: f32,
    gravity: f64,
    using_item: bool,
) -> Vec<Position> {
    let mut result = Vec::new();
    let item_multiplier = if using_item { 0.2 } else { 1.0 };
    for input in inputs {
        let normalized = normalize_input(*input, item_multiplier);
        let (input_x, input_z) = rotate_input(normalized, yaw, 0.02);
        let x = previous_velocity.0 * 0.5 + input_x;
        let z = previous_velocity.2 * 0.5 + input_z;
        // Pre-1.16 and post-1.16 clients use different vertical fluid drag.
        result.push((x, previous_velocity.1 * 0.5 - gravity * 0.25, z));
        result.push((x, previous_velocity.1 * 0.8 - gravity * 0.25, z));
    }
    result
}

fn look_vector(yaw: f32, pitch: f32) -> Position {
    let yaw = f64::from(yaw).to_radians();
    let pitch = f64::from(pitch).to_radians();
    let cos_pitch = pitch.cos();
    (-yaw.sin() * cos_pitch, -pitch.sin(), yaw.cos() * cos_pitch)
}

fn elytra_candidate(previous_velocity: Position, yaw: f32, pitch: f32, gravity: f64) -> Position {
    let look = look_vector(yaw, pitch);
    let horizontal_look = (look.0 * look.0 + look.2 * look.2).sqrt();
    let horizontal_speed = (previous_velocity.0 * previous_velocity.0
        + previous_velocity.2 * previous_velocity.2)
        .sqrt();
    let pitch_radians = f64::from(pitch).to_radians();
    let vert_cos_rotation = pitch_radians.cos().powi(2);

    let mut x = previous_velocity.0;
    let mut y = previous_velocity.1;
    let mut z = previous_velocity.2;

    y += gravity * (-1.0 + vert_cos_rotation * 0.75);

    if y < 0.0 && horizontal_look > 0.0 {
        let lift = y * -0.1 * vert_cos_rotation;
        x += look.0 * lift / horizontal_look;
        y += lift;
        z += look.2 * lift / horizontal_look;
    }

    // Looking upward increases lift. The original implementation switches
    // trig providers around client versions; Pumpkin does not expose that
    // client-version detail, so we retain the vanilla Java-math branch.
    if pitch_radians < 0.0 && horizontal_look > 0.0 {
        let lift = horizontal_speed * (-pitch_radians.sin()) * 0.04;
        x -= look.0 * lift / horizontal_look;
        y += lift * 3.2;
        z -= look.2 * lift / horizontal_look;
    }

    if horizontal_look > 0.0 {
        x += (look.0 / horizontal_look * horizontal_speed - x) * 0.1;
        z += (look.2 / horizontal_look * horizontal_speed - z) * 0.1;
    }

    (x * 0.99, y * 0.98, z * 0.99)
}

fn special_candidates(
    mode: MovementMode,
    previous_velocity: Position,
    inputs: &[MovementInput],
    yaw: f32,
    pitch: f32,
    movement_speed: f64,
    water_efficiency: f64,
    gravity: f64,
    using_item: bool,
    sprinting: bool,
    jump_pressed: Option<bool>,
) -> Vec<Position> {
    match mode {
        MovementMode::Water => water_candidates(
            previous_velocity,
            inputs,
            yaw,
            pitch,
            movement_speed,
            water_efficiency,
            gravity,
            using_item,
            sprinting,
            jump_pressed,
        ),
        MovementMode::Lava => lava_candidates(previous_velocity, inputs, yaw, gravity, using_item),
        MovementMode::Elytra => vec![
            elytra_candidate(previous_velocity, yaw, pitch, gravity),
            // Include a small drag/velocity uncertainty for potion and client
            // protocol differences that are not exposed by Pumpkin's Player API.
            (
                previous_velocity.0 * 0.99,
                (previous_velocity.1 - gravity) * 0.98,
                previous_velocity.2 * 0.99,
            ),
        ],
        MovementMode::Ground => Vec::new(),
    }
}

fn collect_collision_shapes(
    player: &Player,
    position: Position,
    width: f64,
    height: f64,
) -> Option<Vec<Aabb>> {
    if !finite_position(position)
        || position.0.abs() > MAX_WORLD_COORDINATE
        || position.2.abs() > MAX_WORLD_COORDINATE
        || position.1 < -2048.0
        || position.1 > 4096.0
    {
        return None;
    }

    let entity = player.as_entity();
    let world = entity.get_world();
    let half_width = width * 0.5;
    let min_x = (position.0 - half_width - 1.0).floor() as i32;
    let max_x = (position.0 + half_width + 1.0).floor() as i32;
    let min_y = (position.1 - 1.0).floor() as i32;
    let max_y = (position.1 + height + 1.0).floor() as i32;
    let min_z = (position.2 - half_width - 1.0).floor() as i32;
    let max_z = (position.2 + half_width + 1.0).floor() as i32;

    let mut shapes = Vec::new();
    for x in min_x..=max_x {
        for z in min_z..=max_z {
            if world
                .get_chunk(x.div_euclid(16), z.div_euclid(16))
                .is_none()
            {
                return None;
            }
            for y in min_y..=max_y {
                let state = world.get_block_state(BlockPos { x, y, z });
                for shape in state.collision_shapes {
                    let block_x = f64::from(x);
                    let block_y = f64::from(y);
                    let block_z = f64::from(z);
                    shapes.push(Aabb {
                        min: (
                            block_x + shape.min.0,
                            block_y + shape.min.1,
                            block_z + shape.min.2,
                        ),
                        max: (
                            block_x + shape.max.0,
                            block_y + shape.max.1,
                            block_z + shape.max.2,
                        ),
                    });
                }
            }
        }
    }
    Some(shapes)
}

fn supporting_slipperiness(player: &Player, position: Position) -> Option<f64> {
    let entity = player.as_entity();
    let world = entity.get_world();
    let x = position.0.floor() as i32;
    let y = (position.1 - 0.500_001).floor() as i32;
    let z = position.2.floor() as i32;
    world.get_chunk(x.div_euclid(16), z.div_euclid(16))?;
    let block = world.get_block_state(BlockPos { x, y, z });
    Some(block_slipperiness(&block.block_name))
}

#[derive(Default)]
pub(crate) struct PhysicsMovementChecks {
    pub(crate) state: SharedState,
}

impl EventHandler<PlayerMoveEvent> for PhysicsMovementChecks {
    fn handle(
        &self,
        _server: Server,
        event: EventData<PlayerMoveEvent>,
    ) -> EventData<PlayerMoveEvent> {
        if event.cancelled {
            return event;
        }

        let player_name = event.player.get_name();
        let entity = event.player.as_entity();

        // Vehicle and creative flight still use separate prediction engines.
        // Water, lava and elytra are modeled in dedicated branches below.
        if event.player.is_flying() || entity.get_vehicle().is_some() || !entity.has_gravity() {
            self.state.with_player(&player_name, |state| {
                state.physics_velocity = None;
                state.physics_position = None;
                state.physics_last_at = None;
                state.physics_mismatch_streak = 0;
            });
            return event;
        }

        let mode = if entity.is_fall_flying() {
            MovementMode::Elytra
        } else if entity.is_in_water() {
            MovementMode::Water
        } else if entity.is_in_lava() {
            MovementMode::Lava
        } else {
            MovementMode::Ground
        };

        let now = Instant::now();
        let boost_active = self.state.with_player(&player_name, |state| {
            state.elytra_boost_until.is_some_and(|until| now < until)
        });
        if boost_active {
            self.state.with_player(&player_name, |state| {
                state.physics_position = Some(event.to_position);
                state.physics_last_at = Some(now);
                state.physics_velocity = Some(entity.get_velocity());
                state.physics_mismatch_streak = 0;
            });
            return event;
        }

        let from = event.from_position;
        let to = event.to_position;
        let velocity = entity.get_velocity();
        let width = f64::from(entity.get_width());
        let height = f64::from(entity.get_height());

        if !width.is_finite()
            || !height.is_finite()
            || width <= 0.0
            || height <= 0.0
            || width > 4.0
            || height > 8.0
        {
            return event;
        }

        let snapshot = self.state.with_player(&player_name, |state| {
            let previous_position = state.physics_position.unwrap_or(from);
            let Some(previous_at) = state.physics_last_at else {
                state.physics_position = Some(from);
                state.physics_last_at = Some(now);
                state.physics_velocity = Some(velocity);
                return None;
            };

            let elapsed = now.saturating_duration_since(previous_at);
            if elapsed < MIN_SAMPLE_INTERVAL {
                return None;
            }
            if elapsed > MAX_SAMPLE_INTERVAL {
                state.physics_position = Some(to);
                state.physics_last_at = Some(now);
                state.physics_velocity = Some(velocity);
                state.physics_mismatch_streak = 0;
                return None;
            }

            let input = state
                .last_input_at
                .filter(|input_at| now.saturating_duration_since(*input_at) <= INPUT_FRESHNESS)
                .map(|_| state.input_bits);

            Some((
                previous_position,
                state.physics_velocity.unwrap_or(velocity),
                input,
                state.physics_mismatch_streak,
                state.using_item
                    && state.using_item_since.is_some_and(|started| {
                        now.saturating_duration_since(started) <= Duration::from_secs(3)
                    }),
            ))
        });

        let Some((previous_position, previous_velocity, known_input, prior_streak, using_item)) =
            snapshot
        else {
            return event;
        };

        if !finite_position(previous_position) || !finite_position(to) {
            self.state.with_player(&player_name, |state| {
                state.physics_position = Some(to);
                state.physics_last_at = Some(now);
                state.physics_velocity = Some(velocity);
                state.physics_mismatch_streak = 0;
            });
            return event;
        }

        let slipperiness = if mode == MovementMode::Ground {
            let Some(value) = supporting_slipperiness(&event.player, previous_position) else {
                self.state.with_player(&player_name, |state| {
                    state.physics_position = Some(to);
                    state.physics_last_at = Some(now);
                    state.physics_velocity = Some(velocity);
                    state.physics_mismatch_streak = 0;
                });
                return event;
            };
            value
        } else {
            0.6
        };

        let Some(shapes) =
            collect_collision_shapes(&event.player, previous_position, width, height)
        else {
            self.state.with_player(&player_name, |state| {
                state.physics_position = Some(to);
                state.physics_last_at = Some(now);
                state.physics_velocity = Some(velocity);
                state.physics_mismatch_streak = 0;
            });
            return event;
        };

        let Some(living) = entity.as_living() else {
            return event;
        };
        let movement_speed = living.get_attribute_value(Attribute::MovementSpeed);
        let sneaking_attribute = living.get_attribute_value(Attribute::SneakingSpeed);
        let jump_strength = living.get_attribute_value(Attribute::JumpStrength);
        let gravity = living.get_attribute_value(Attribute::Gravity);
        if !movement_speed.is_finite()
            || !sneaking_attribute.is_finite()
            || !jump_strength.is_finite()
            || !gravity.is_finite()
            || movement_speed <= 0.0
            || movement_speed > 2.0
            || gravity < 0.0
            || gravity > 2.0
        {
            return event;
        }

        let on_ground = entity.is_on_ground();
        let sneaking_multiplier = if entity.is_sneaking() {
            sneaking_attribute.clamp(0.05, 1.0)
        } else {
            1.0
        };
        let inputs = known_input
            .map(|bits| vec![input_from_bits(bits)])
            .unwrap_or_else(uncertain_inputs);
        let jump_options = if !on_ground {
            vec![false]
        } else if let Some(bits) = known_input {
            vec![bits & 0b0001_0000 != 0]
        } else {
            vec![false, true]
        };
        let candidates = if mode == MovementMode::Ground {
            movement_candidates(
                previous_velocity,
                &inputs,
                entity.get_yaw(),
                movement_speed.clamp(0.01, 1.0),
                slipperiness,
                on_ground,
                sneaking_multiplier,
                if using_item { &[0.2][..] } else { &[1.0][..] },
                jump_strength.clamp(0.1, 1.5),
                gravity.clamp(0.001, 1.0),
                &jump_options,
                entity.is_sprinting(),
            )
        } else {
            special_candidates(
                mode,
                previous_velocity,
                &inputs,
                entity.get_yaw(),
                event.player.get_pitch(),
                movement_speed.clamp(0.01, 1.0),
                living.get_attribute_value(Attribute::WaterMovementEfficiency),
                gravity.clamp(0.001, 1.0),
                using_item,
                entity.is_sprinting(),
                known_input.map(|bits| bits & 0b0001_0000 != 0),
            )
        };

        let start_box = Aabb::from_player(previous_position, width, height);
        let actual = (
            to.0 - previous_position.0,
            to.1 - previous_position.1,
            to.2 - previous_position.2,
        );

        let mut best_score = f64::MAX;
        let mut best_horizontal_error = f64::MAX;
        let mut best_vertical_error = f64::MAX;
        let mut best_velocity = actual;
        for candidate in candidates {
            // Different Minecraft versions use different collision axis orders.
            // Evaluate all three common orders and retain the closest legal path.
            for order in [[1, 0, 2], [0, 1, 2], [2, 1, 0]] {
                let resolved = resolve_collision(start_box, candidate, &shapes, order);
                let horizontal = horizontal_error(actual, resolved);
                let vertical = vertical_error(actual, resolved);
                // Grim tracks horizontal and vertical uncertainty separately. A
                // weighted score selects the best candidate; the final envelope
                // below still applies distinct horizontal and vertical limits.
                let score = horizontal + vertical * 0.75;
                if score < best_score {
                    best_score = score;
                    best_horizontal_error = horizontal;
                    best_vertical_error = vertical;
                    best_velocity = resolved;
                }
            }
        }

        let has_recent_input = known_input.is_some();
        let horizontal_limit = match mode {
            MovementMode::Ground => {
                if has_recent_input {
                    MOVEMENT_OFFSET_ALERT * 0.82
                } else {
                    MOVEMENT_OFFSET_ALERT * 1.18
                }
            }
            // Fluid and elytra formulas include broader protocol, potion and
            // client-version uncertainty than ordinary ground movement.
            MovementMode::Water => 0.45,
            MovementMode::Lava => 0.40,
            MovementMode::Elytra => 0.55,
        };
        let vertical_limit = match mode {
            MovementMode::Ground if on_ground => 0.28,
            MovementMode::Ground => 0.42,
            MovementMode::Water => 0.60,
            MovementMode::Lava => 0.60,
            MovementMode::Elytra => 0.75,
        };
        let movement_mismatch =
            best_horizontal_error > horizontal_limit || best_vertical_error > vertical_limit;
        let new_streak = if movement_mismatch {
            prior_streak.saturating_add(1)
        } else {
            0
        };

        self.state.with_player(&player_name, |state| {
            state.physics_position = Some(to);
            state.physics_last_at = Some(now);
            // Carry the observed movement forward after a mismatch. This lets
            // knockback and other external velocity changes re-seed the model.
            state.physics_velocity = Some(if movement_mismatch {
                actual
            } else {
                best_velocity
            });
            state.physics_mismatch_streak = new_streak;
        });

        if new_streak >= MOVEMENT_OFFSET_SAMPLES {
            let (level, should_alert) = self.state.with_player(&player_name, |state| {
                state.record_violation(
                    if using_item {
                        "NoSlow.NoSlow"
                    } else if best_vertical_error > vertical_limit {
                        "Movement.VerticalPrediction"
                    } else {
                        "Movement.Prediction"
                    },
                    now,
                )
            });
            if should_alert {
                if using_item {
                    tracing::warn!(
                        target: "lightninggrim::checks",
                        player = %player_name,
                        horizontal_offset = best_horizontal_error,
                        vertical_offset = best_vertical_error,
                        input_known = has_recent_input,
                        samples = new_streak,
                        violations = level,
                        "NoSlow: movement exceeded the item-use slowdown envelope"
                    );
                } else {
                    tracing::warn!(
                        target: "lightninggrim::checks",
                        player = %player_name,
                        horizontal_offset = best_horizontal_error,
                        vertical_offset = best_vertical_error,
                        input_known = has_recent_input,
                        samples = new_streak,
                        violations = level,
                        "Movement prediction offset exceeded the conservative horizontal or vertical envelope"
                    );
                }
            }
        }

        event
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Aabb, MovementInput, MovementMode, block_slipperiness, clip_axis, elytra_candidate,
        finite_position, horizontal_error, input_from_bits, look_vector, movement_candidates,
        normalize_input, resolve_collision, rotate_input, special_candidates, uncertain_inputs,
        vertical_error,
    };

    #[test]
    fn vertical_error_is_checked_separately_from_horizontal_offset() {
        assert!((vertical_error((0.0, 1.0, 0.0), (0.0, 1.3, 0.0)) - 0.3).abs() < 1.0e-9);
        assert_eq!(vertical_error((4.0, 1.0, 2.0), (4.0, 1.0, 2.0)), 0.0);
    }

    #[test]
    fn known_input_bits_map_to_forward_and_left() {
        let input = input_from_bits(0b0000_0101);
        assert_eq!(input.forward, 1.0);
        assert_eq!(input.sideways, 1.0);
    }

    #[test]
    fn unknown_input_expands_to_all_nine_directions() {
        let inputs = uncertain_inputs();
        assert_eq!(inputs.len(), 9);
        assert!(inputs.iter().any(|i| i.sideways == 0.0 && i.forward == 0.0));
    }

    #[test]
    fn diagonal_input_is_normalized_before_rotation() {
        let input = normalize_input(
            MovementInput {
                sideways: 1.0,
                forward: 1.0,
            },
            1.0,
        );
        let magnitude = (input.sideways.powi(2) + input.forward.powi(2)).sqrt();
        assert!((magnitude - 0.98).abs() < 1.0e-9);
    }

    #[test]
    fn zero_yaw_keeps_forward_on_positive_z() {
        let (x, z) = rotate_input(
            MovementInput {
                sideways: 0.0,
                forward: 1.0,
            },
            0.0,
            0.1,
        );
        assert!(x.abs() < 1.0e-9);
        assert!((z - 0.1).abs() < 1.0e-9);
    }

    #[test]
    fn grounded_modern_acceleration_from_stone_matches_speed_attribute() {
        let candidates = movement_candidates(
            (0.0, 0.0, 0.0),
            &[MovementInput {
                sideways: 0.0,
                forward: 1.0,
            }],
            0.0,
            0.1,
            0.6,
            true,
            1.0,
            &[1.0],
            0.42,
            0.08,
            &[false],
            false,
        );
        assert!(
            candidates
                .iter()
                .any(|candidate| (candidate.2 - 0.1 * 0.98).abs() < 1.0e-8)
        );
    }

    #[test]
    fn air_sprint_acceleration_uses_modern_grim_value() {
        let candidates = movement_candidates(
            (0.0, 0.0, 0.0),
            &[MovementInput {
                sideways: 0.0,
                forward: 1.0,
            }],
            0.0,
            0.1,
            0.6,
            false,
            1.0,
            &[1.0],
            0.42,
            0.08,
            &[false],
            true,
        );
        assert!(
            candidates
                .iter()
                .any(|candidate| (candidate.2 - 0.025_999_999 * 0.98).abs() < 1.0e-8)
        );
    }

    #[test]
    fn using_item_reduces_movement_input_to_twenty_percent() {
        let candidates = movement_candidates(
            (0.0, 0.0, 0.0),
            &[MovementInput {
                sideways: 0.0,
                forward: 1.0,
            }],
            0.0,
            0.1,
            0.6,
            true,
            1.0,
            &[0.2],
            0.42,
            0.08,
            &[false],
            false,
        );
        assert!(
            candidates
                .iter()
                .any(|candidate| (candidate.2 - 0.02 * 0.98).abs() < 1.0e-8)
        );
    }

    #[test]
    fn known_slipperiness_values_match_vanilla_materials() {
        assert_eq!(block_slipperiness("minecraft:stone"), 0.6);
        assert_eq!(block_slipperiness("minecraft:ice"), 0.98);
        assert_eq!(block_slipperiness("minecraft:blue_ice"), 0.989);
        assert_eq!(block_slipperiness("minecraft:slime_block"), 0.8);
    }

    #[test]
    fn horizontal_collision_clips_motion_at_a_wall() {
        let player = Aabb {
            min: (0.0, 0.0, 0.0),
            max: (0.6, 1.8, 0.6),
        };
        let wall = Aabb {
            min: (0.8, 0.0, 0.0),
            max: (1.8, 2.0, 1.0),
        };
        let clipped = clip_axis(player, 0.5, &[wall], 0);
        assert!((clipped - 0.2).abs() < 1.0e-9);
    }

    #[test]
    fn movement_collision_order_returns_a_legal_path() {
        let player = Aabb {
            min: (0.0, 0.0, 0.0),
            max: (0.6, 1.8, 0.6),
        };
        let wall = Aabb {
            min: (0.8, 0.0, 0.0),
            max: (1.8, 2.0, 1.0),
        };
        let result = resolve_collision(player, (0.5, 0.0, 0.0), &[wall], [1, 0, 2]);
        assert!((result.0 - 0.2).abs() < 1.0e-9);
        assert!(horizontal_error((0.2, 0.0, 0.0), result) < 1.0e-9);
    }

    #[test]
    fn elytra_look_vector_matches_forward_direction_at_zero_yaw() {
        let look = look_vector(0.0, 0.0);
        assert!(look.0.abs() < 1.0e-9);
        assert!(look.1.abs() < 1.0e-9);
        assert!((look.2 - 1.0).abs() < 1.0e-9);
    }

    #[test]
    fn elytra_candidate_keeps_horizontal_velocity_when_pitch_is_level() {
        let candidate = elytra_candidate((0.2, 0.0, 0.0), 90.0, 0.0, 0.08);
        assert!(candidate.0.is_finite());
        assert!(candidate.1.is_finite());
        assert!(candidate.2.is_finite());
        assert!(candidate.0.abs() > 0.0);
    }

    #[test]
    fn water_and_lava_models_produce_finite_motion_candidates() {
        let input = [MovementInput {
            sideways: 0.0,
            forward: 1.0,
        }];
        let water = special_candidates(
            MovementMode::Water,
            (0.0, 0.0, 0.0),
            &input,
            0.0,
            0.0,
            0.1,
            0.0,
            0.08,
            false,
            false,
            Some(false),
        );
        let lava = special_candidates(
            MovementMode::Lava,
            (0.0, 0.0, 0.0),
            &input,
            0.0,
            0.0,
            0.1,
            0.0,
            0.08,
            false,
            false,
            Some(false),
        );
        assert!(!water.is_empty());
        assert!(!lava.is_empty());
        assert!(water.iter().all(|candidate| finite_position(*candidate)));
        assert!(lava.iter().all(|candidate| finite_position(*candidate)));
    }
}
