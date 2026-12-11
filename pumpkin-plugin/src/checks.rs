use std::time::{Duration, Instant};

use pumpkin_plugin_api::{
    Attribute, BlockState, Enchantment, Server,
    common::{BlockPos, ClickType, EntityPose, GameMode},
    wit::pumpkin::plugin::status_effect::StatusEffectType,
    events::{
        BlockBreakEvent, BlockPlaceEvent, ClientboundPacket, EventData, EventHandler,
        InventoryClickEvent, JavaClientboundPacket, JavaServerboundPacket, PacketReceivedEvent,
        PacketSentEvent, PlayerAnimationEvent, PlayerChatEvent, PlayerElytraBoostEvent,
        PlayerInputEvent, PlayerInteractEntityEvent, PlayerLeaveEvent, PlayerMoveEvent,
        PlayerTeleportEvent, PlayerToggleSprintEvent, PlayerVelocityEvent, ServerboundPacket,
    },
    player::Player,
    wit::pumpkin::plugin::event::EntityInteractionAction,
};

use crate::state::{PlayerState, SharedState, WorldUpdate};

const MAX_WORLD_COORDINATE: f64 = 30_000_000.0;
const MAX_SINGLE_MOVE: f64 = 32.0;
const MAX_PACKET_PAYLOAD: usize = 1_048_576;
const MAX_PACKETS_PER_SECOND: usize = 300;
const MAX_MOVEMENT_PACKETS_PER_SECOND: usize = 45;
const MAX_ATTACKS_PER_SECOND: usize = 25;
const MAX_SWINGS_PER_SECOND: usize = 30;
const MAX_CHAT_MESSAGES_PER_SECOND: usize = 6;
const MAX_BLOCK_PLACES_PER_SECOND: usize = 24;
const MAX_BLOCK_BREAKS_PER_SECOND: usize = 22;
const MAX_INTERACT_DISTANCE: f64 = 4.0;
const MAX_BLOCK_PLACE_DISTANCE: f64 = 7.0;

type Position = (f64, f64, f64);

fn preferred_tool_for_block(block_name: &str) -> Option<&'static str> {
    let name = block_name.strip_prefix("minecraft:").unwrap_or(block_name);

    if name.contains("leaves") || name.contains("cobweb") || name.ends_with("_wool") {
        return Some("shears");
    }
    if name.contains("ore")
        || name.contains("stone")
        || name.contains("deepslate")
        || name.contains("obsidian")
        || name.contains("netherrack")
        || name.contains("blackstone")
        || name.contains("basalt")
        || name.contains("terracotta")
        || name.contains("concrete")
        || name.contains("prismarine")
        || name.contains("end_stone")
        || name.contains("bricks")
        || name.contains("copper_block")
        || name.contains("iron_block")
        || name.contains("gold_block")
    {
        return Some("pickaxe");
    }
    if name.contains("log")
        || name.contains("wood")
        || name.contains("planks")
        || name.contains("stem")
        || name.contains("hyphae")
        || name.contains("chest")
        || name.contains("barrel")
        || name.contains("bookshelf")
        || name.contains("crafting_table")
        || name.contains("pumpkin")
        || name.contains("melon")
    {
        return Some("axe");
    }
    if name.contains("dirt")
        || name.contains("sand")
        || name.contains("gravel")
        || name.contains("clay")
        || name.contains("snow")
        || name.contains("mud")
        || name.contains("mycelium")
        || name.contains("podzol")
        || name.contains("soul_soil")
        || name.contains("soul_sand")
        || name.contains("farmland")
    {
        return Some("shovel");
    }

    None
}

fn material_tool_speed(item_name: &str, tool_kind: &str) -> f64 {
    if tool_kind == "shears" {
        return if item_name.ends_with(":shears") || item_name == "shears" {
            5.0
        } else {
            1.0
        };
    }

    if !(item_name.ends_with(&format!("_{tool_kind}")) || item_name == tool_kind) {
        return 1.0;
    }

    if item_name.contains("netherite") {
        9.0
    } else if item_name.contains("diamond") {
        8.0
    } else if item_name.contains("iron") {
        6.0
    } else if item_name.contains("stone") {
        4.0
    } else if item_name.contains("golden") || item_name.contains("gold") {
        12.0
    } else if item_name.contains("wooden") {
        2.0
    } else {
        1.0
    }
}

fn expected_break_delay_ms(
    hardness: f64,
    tool_speed: f64,
    tool_required: bool,
    can_harvest: bool,
    efficiency_level: u32,
    haste_amplifier: Option<u8>,
    fatigue_amplifier: Option<u8>,
    block_break_speed: f64,
    mining_efficiency: f64,
    underwater: bool,
    aqua_affinity: bool,
    on_ground: bool,
) -> Option<f64> {
    if !hardness.is_finite() || hardness < 0.0 {
        return None;
    }
    if hardness == 0.0 {
        return Some(50.0);
    }

    let mut speed = if tool_required && !can_harvest {
        1.0
    } else {
        tool_speed.max(1.0)
    };

    if speed > 1.0 && efficiency_level > 0 {
        let level = f64::from(efficiency_level);
        speed += level * level + 1.0;
    }

    if block_break_speed.is_finite() && block_break_speed > 0.0 {
        speed *= block_break_speed;
    }
    if mining_efficiency.is_finite() && mining_efficiency > 0.0 && can_harvest {
        speed += mining_efficiency;
    }

    if let Some(amplifier) = haste_amplifier {
        speed *= 1.0 + 0.2 * (f64::from(amplifier) + 1.0);
    }
    if let Some(amplifier) = fatigue_amplifier {
        speed *= match amplifier {
            0 => 0.3,
            1 => 0.09,
            2 => 0.0027,
            _ => 0.00081,
        };
    }
    if underwater && !aqua_affinity {
        speed /= 5.0;
    }
    if !on_ground {
        speed /= 5.0;
    }

    let divisor = if !tool_required || can_harvest { 30.0 } else { 100.0 };
    let damage_per_tick = speed / hardness / divisor;
    if !damage_per_tick.is_finite() || damage_per_tick <= 0.0 {
        return None;
    }

    Some((1.0 / damage_per_tick).ceil().max(1.0) * 50.0)
}

fn estimate_player_break_delay_ms(player: &Player, block: &BlockState) -> Option<f64> {
    if block.is_air || block.is_liquid || block.hardness <= 0.0 {
        return None;
    }

    let settings = player.get_settings();
    let main_hand = player.get_item_in_hand(settings.main_hand);
    let (item_name, efficiency_level) = main_hand
        .map(|stack| {
            let item_name = stack.get_registry_key();
            let efficiency = stack
                .get_enchantments()
                .into_iter()
                .filter(|entry| entry.enchantment == Enchantment::Efficiency)
                .map(|entry| entry.level)
                .max()
                .unwrap_or(0);
            (item_name, efficiency)
        })
        .unwrap_or_else(|| (String::new(), 0));

    let preferred_tool = preferred_tool_for_block(&block.block_name);
    let tool_speed = preferred_tool
        .map(|tool_kind| material_tool_speed(&item_name, tool_kind))
        .unwrap_or(1.0);
    let correct_tool = preferred_tool.is_some_and(|tool_kind| tool_speed > 1.0)
        || !block.tool_required;

    let living = player.as_entity().as_living();
    let block_break_speed = living
        .as_ref()
        .map(|entity| entity.get_attribute_value(Attribute::BlockBreakSpeed))
        .unwrap_or(1.0);
    let mining_efficiency = living
        .as_ref()
        .map(|entity| entity.get_attribute_value(Attribute::MiningEfficiency))
        .unwrap_or(0.0);

    let haste = player
        .get_effect(StatusEffectType::Haste)
        .map(|effect| effect.amplifier);
    let fatigue = player
        .get_effect(StatusEffectType::MiningFatigue)
        .map(|effect| effect.amplifier);
    let underwater = player.as_entity().is_in_water();
    let on_ground = player.as_entity().is_on_ground();
    let aqua_affinity = player
        .get_inventory()
        .get_helmet()
        .is_some_and(|helmet| {
            helmet
                .get_enchantments()
                .into_iter()
                .any(|entry| entry.enchantment == Enchantment::AquaAffinity)
        });

    expected_break_delay_ms(
        f64::from(block.hardness),
        tool_speed,
        block.tool_required,
        correct_tool,
        efficiency_level,
        haste,
        fatigue,
        block_break_speed,
        mining_efficiency,
        underwater,
        aqua_affinity,
        on_ground,
    )
}

fn finite_position(position: Position) -> bool {
    position.0.is_finite() && position.1.is_finite() && position.2.is_finite()
}

fn distance(from: Position, to: Position) -> f64 {
    let dx = to.0 - from.0;
    let dy = to.1 - from.1;
    let dz = to.2 - from.2;
    (dx * dx + dy * dy + dz * dz).sqrt()
}

fn look_direction(yaw: f32, pitch: f32) -> Position {
    let yaw = f64::from(yaw).to_radians();
    let pitch = f64::from(pitch).to_radians();
    let cos_pitch = pitch.cos();
    (-yaw.sin() * cos_pitch, -pitch.sin(), yaw.cos() * cos_pitch)
}

/// Returns the nearest non-negative ray parameter for an axis-aligned box.
/// The returned value is a distance because the caller supplies a normalized direction.
fn ray_box_intersection_distance(
    origin: Position,
    direction: Position,
    min: Position,
    max: Position,
) -> Option<f64> {
    let origins = [origin.0, origin.1, origin.2];
    let directions = [direction.0, direction.1, direction.2];
    let minimums = [min.0, min.1, min.2];
    let maximums = [max.0, max.1, max.2];

    let mut near = 0.0_f64;
    let mut far = f64::INFINITY;

    for axis in 0..3 {
        let component = directions[axis];
        if component.abs() < 1.0e-12 {
            if origins[axis] < minimums[axis] || origins[axis] > maximums[axis] {
                return None;
            }
            continue;
        }

        let inverse = 1.0 / component;
        let mut first = (minimums[axis] - origins[axis]) * inverse;
        let mut second = (maximums[axis] - origins[axis]) * inverse;
        if first > second {
            std::mem::swap(&mut first, &mut second);
        }

        near = near.max(first);
        far = far.min(second);
        if far < near {
            return None;
        }
    }

    (far >= 0.0).then_some(near.max(0.0))
}

fn cursor_hits_selected_face(cursor: Position, face: i32, min: Position, max: Position) -> bool {
    const FACE_EPSILON: f64 = 0.04;
    let within = |value: f64, low: f64, high: f64| {
        value >= low - FACE_EPSILON && value <= high + FACE_EPSILON
    };

    match face {
        0 => {
            (cursor.1 - min.1).abs() <= FACE_EPSILON
                && within(cursor.0, min.0, max.0)
                && within(cursor.2, min.2, max.2)
        }
        1 => {
            (cursor.1 - max.1).abs() <= FACE_EPSILON
                && within(cursor.0, min.0, max.0)
                && within(cursor.2, min.2, max.2)
        }
        2 => {
            (cursor.2 - min.2).abs() <= FACE_EPSILON
                && within(cursor.0, min.0, max.0)
                && within(cursor.1, min.1, max.1)
        }
        3 => {
            (cursor.2 - max.2).abs() <= FACE_EPSILON
                && within(cursor.0, min.0, max.0)
                && within(cursor.1, min.1, max.1)
        }
        4 => {
            (cursor.0 - min.0).abs() <= FACE_EPSILON
                && within(cursor.1, min.1, max.1)
                && within(cursor.2, min.2, max.2)
        }
        5 => {
            (cursor.0 - max.0).abs() <= FACE_EPSILON
                && within(cursor.1, min.1, max.1)
                && within(cursor.2, min.2, max.2)
        }
        _ => false,
    }
}

fn point_aabb_distance(point: Position, min: Position, max: Position) -> f64 {
    let closest = (
        point.0.clamp(min.0, max.0),
        point.1.clamp(min.1, max.1),
        point.2.clamp(min.2, max.2),
    );
    distance(point, closest)
}

fn horizontal_distance(from: Position, to: Position) -> f64 {
    let dx = to.0 - from.0;
    let dz = to.2 - from.2;
    (dx * dx + dz * dz).sqrt()
}

fn report(state: &SharedState, player: &str, check: &'static str, detail: &str) {
    let now = Instant::now();
    let (level, should_alert) = state.with_player(player, |player_state| {
        player_state.record_violation(check, now)
    });
    if should_alert {
        tracing::warn!(
            target: "lightninggrim::checks",
            player = %player,
            check,
            violations = level,
            detail,
            "LightningGrim check flagged"
        );
    }
}

/// Validates high-level movement, tracks a rolling movement budget and identifies
/// sustained speeds that cannot be explained by ordinary server-side movement.
pub(crate) struct MovementChecks {
    pub(crate) state: SharedState,
}

impl EventHandler<PlayerMoveEvent> for MovementChecks {
    fn handle(
        &self,
        _server: Server,
        mut event: EventData<PlayerMoveEvent>,
    ) -> EventData<PlayerMoveEvent> {
        if event.cancelled {
            return event;
        }

        let name = event.player.get_name();
        let from = event.from_position;
        let to = event.to_position;

        if !finite_position(from) || !finite_position(to) {
            event.cancelled = true;
            report(
                &self.state,
                &name,
                "BadPackets.InvalidPosition",
                "non-finite coordinates",
            );
            return event;
        }

        if [from.0, from.1, from.2, to.0, to.1, to.2]
            .iter()
            .any(|coordinate| coordinate.abs() > MAX_WORLD_COORDINATE)
        {
            event.cancelled = true;
            report(
                &self.state,
                &name,
                "BadPackets.WorldBounds",
                "coordinate exceeded the world safety bound",
            );
            return event;
        }

        let dx = horizontal_distance(from, to);
        let dy = (to.1 - from.1).abs();
        if dx > MAX_SINGLE_MOVE || dy > MAX_SINGLE_MOVE {
            event.cancelled = true;
            report(
                &self.state,
                &name,
                "Movement.InvalidDelta",
                "single movement update exceeded the hard displacement bound",
            );
            return event;
        }

        let now = Instant::now();
        let one_second_distance = self
            .state
            .with_player(&name, |player_state| player_state.push_distance(now, dx));

        // This is an alert-only threshold. It deliberately leaves room for
        // sprinting, effects, server lag and protocol translation.
        if one_second_distance > 24.0 {
            report(
                &self.state,
                &name,
                "Movement.Speed",
                "rolling one-second horizontal displacement exceeded the conservative limit",
            );
        }

        // A single unusually large vertical move is worth recording, but not
        // cancelling: vehicles, knockback, bubble columns and server teleports
        // must be excluded by a future prediction/compensation layer.
        if dy > 4.0 {
            report(
                &self.state,
                &name,
                "Movement.VerticalAnomaly",
                "large vertical displacement requires physics-context review",
            );
        }

        event
    }
}

/// Packet-level checks are the foundation for protocol, timer, packet-order and
/// crash checks. Bedrock/Geyser packets are tracked for flood protection but
/// excluded from Java-specific packet assumptions.
pub(crate) struct PacketChecks {
    pub(crate) state: SharedState,
}

impl EventHandler<PacketReceivedEvent> for PacketChecks {
    fn handle(
        &self,
        _server: Server,
        mut event: EventData<PacketReceivedEvent>,
    ) -> EventData<PacketReceivedEvent> {
        if event.cancelled {
            return event;
        }

        let name = event.player.get_name();
        let now = Instant::now();

        if event.raw_payload.len() > MAX_PACKET_PAYLOAD {
            event.cancelled = true;
            report(
                &self.state,
                &name,
                "Crash.OversizedPacket",
                "serverbound payload exceeded 1 MiB",
            );
            return event;
        }

        let (packet_count, is_bedrock) = self.state.with_player(&name, |state| {
            let count = PlayerState::push_time(&mut state.packet_times, now);
            let bedrock = matches!(&event.packet, ServerboundPacket::Bedrock(_));
            if bedrock {
                state.is_bedrock = true;
            }
            (count, state.is_bedrock)
        });

        if packet_count > MAX_PACKETS_PER_SECOND {
            report(
                &self.state,
                &name,
                "Crash.PacketFlood",
                "more than 300 incoming packets in a rolling second",
            );
            if packet_count > MAX_PACKETS_PER_SECOND * 2 {
                event.cancelled = true;
                return event;
            }
        }

        if is_bedrock {
            return event;
        }

        match &event.packet {
            ServerboundPacket::Java(JavaServerboundPacket::SPlayerPosition(packet)) => {
                self.finish_client_tick_checks(&name);
                self.state.with_player(&name, |state| {
                    state.no_position_ticks = 0;
                });
                self.check_timer(&name, now);
                if self.check_position(&name, packet.position, packet.collision, None) {
                    event.cancelled = true;
                }
                self.check_ground_claim(
                    &event.player,
                    packet.position,
                    packet.collision & 0b01 != 0,
                    &mut event.cancelled,
                );
                self.track_movement_rate(&name, now);
            }
            ServerboundPacket::Java(JavaServerboundPacket::SPlayerPositionRotation(packet)) => {
                self.finish_client_tick_checks(&name);
                self.state.with_player(&name, |state| {
                    state.no_position_ticks = 0;
                });
                self.check_timer(&name, now);
                if self.check_position(
                    &name,
                    packet.position,
                    packet.collision,
                    Some((packet.yaw, packet.pitch)),
                ) {
                    event.cancelled = true;
                }
                if valid_rotation(packet.yaw, packet.pitch) {
                    self.check_aim_rotation(&event.player, &name, packet.yaw, packet.pitch);
                }
                self.check_ground_claim(
                    &event.player,
                    packet.position,
                    packet.collision & 0b01 != 0,
                    &mut event.cancelled,
                );
                self.track_movement_rate(&name, now);
            }
            ServerboundPacket::Java(JavaServerboundPacket::SPlayerRotation(packet)) => {
                self.finish_client_tick_checks(&name);
                let in_vehicle = event.player.as_entity().get_vehicle().is_some();
                let no_position_ticks = self.state.with_player(&name, |state| {
                    if in_vehicle {
                        state.no_position_ticks = 0;
                    } else {
                        state.no_position_ticks = state.no_position_ticks.saturating_add(1);
                    }
                    state.no_position_ticks
                });
                if no_position_ticks > 20 {
                    report(
                        &self.state,
                        &name,
                        "BadPackets.InvalidPosition",
                        "sent more than 20 rotation-only movement updates without a position update",
                    );
                }
                self.check_timer(&name, now);
                if !valid_rotation(packet.yaw, packet.pitch) {
                    event.cancelled = true;
                    report(
                        &self.state,
                        &name,
                        "BadPackets.InvalidRotation",
                        "rotation contained invalid pitch or non-finite angles",
                    );
                } else {
                    self.check_aim_rotation(&event.player, &name, packet.yaw, packet.pitch);
                }
                self.check_ground_claim(
                    &event.player,
                    event.player.get_position(),
                    packet.ground,
                    &mut event.cancelled,
                );
                self.track_movement_rate(&name, now);
            }
            ServerboundPacket::Java(JavaServerboundPacket::SInteract(packet)) => {
                self.check_entity_target(&event.player, packet.entity_id, &name);
                if !(0..=2).contains(&packet.r_type) {
                    event.cancelled = true;
                    report(
                        &self.state,
                        &name,
                        "BadPackets.InvalidInteract",
                        "entity interaction type was outside the protocol enum",
                    );
                }
                if let Some((x, y, z)) = packet.target_position {
                    if !x.is_finite()
                        || !y.is_finite()
                        || !z.is_finite()
                        || !(-0.1..=1.1).contains(&x)
                        || !(-0.1..=1.1).contains(&y)
                        || !(-0.1..=1.1).contains(&z)
                    {
                        event.cancelled = true;
                        report(
                            &self.state,
                            &name,
                            "Combat.InvalidInteractCursor",
                            "interact-at cursor was outside the target bounding box",
                        );
                    }
                }
                if packet.r_type == 1 {
                    self.track_attack(&name, now);
                }
            }
            ServerboundPacket::Java(JavaServerboundPacket::SAttack(packet)) => {
                self.check_entity_target(&event.player, packet.entity_id, &name);
                self.track_attack(&name, now);
            }

            ServerboundPacket::Java(JavaServerboundPacket::SSetHeldItem(packet)) => {
                if !(0..=8).contains(&packet.slot) {
                    event.cancelled = true;
                    report(
                        &self.state,
                        &name,
                        "BadPackets.OOBSlot",
                        "held hotbar slot was outside the protocol range 0..=8",
                    );
                    return event;
                }

                let duplicate = self.state.with_player(&name, |state| {
                    let duplicate = state.last_held_slot == Some(packet.slot);
                    state.last_held_slot = Some(packet.slot);
                    duplicate
                });
                if duplicate {
                    report(
                        &self.state,
                        &name,
                        "BadPackets.DuplicateSlot",
                        "sent the same held hotbar slot more than once",
                    );
                }
            }
            ServerboundPacket::Java(JavaServerboundPacket::SPlayerCommand(packet)) => {
                use pumpkin_plugin_api::java_packets::Action;

                let own_entity_id = event.player.as_entity().get_id() as i32;
                if packet.entity_id != own_entity_id {
                    event.cancelled = true;
                    report(
                        &self.state,
                        &name,
                        "BadPackets.EntityActionId",
                        "player-command packet referenced an entity other than the sender",
                    );
                    return event;
                }

                let starts_horse_jump = packet.action == Action::StartHorseJump;
                if !(-100..=100).contains(&packet.jump_boost)
                    || (!starts_horse_jump && packet.jump_boost != 0)
                {
                    event.cancelled = true;
                    report(
                        &self.state,
                        &name,
                        "BadPackets.InvalidHorseJump",
                        "horse jump boost was out of range or attached to a non-jump action",
                    );
                    return event;
                }

                match packet.action {
                    Action::LeaveBed
                        if event.player.as_entity().get_pose() != EntityPose::Sleeping =>
                    {
                        report(
                            &self.state,
                            &name,
                            "BadPackets.WakeNotSleeping",
                            "attempted to leave a bed while the player was not sleeping",
                        );
                    }
                    Action::StartSprinting | Action::StopSprinting => {
                        let sprinting = matches!(packet.action, Action::StartSprinting);
                        let (duplicate_state, duplicate_action) =
                            self.state.with_player(&name, |state| {
                                let duplicate_state = state.observe_sprint_state(sprinting);
                                let duplicate_action = state.sprint_action_seen;
                                state.sprint_action_seen = true;
                                (duplicate_state, duplicate_action)
                            });
                        if duplicate_state {
                            report(
                                &self.state,
                                &name,
                                "BadPackets.DuplicateSprint",
                                "sent a sprint state transition that repeated the current state",
                            );
                        }
                        if duplicate_action {
                            report(
                                &self.state,
                                &name,
                                "BadPackets.ExtraSprintAction",
                                "sent multiple sprint actions before the next movement update",
                            );
                        }
                    }
                    Action::StartSneaking | Action::StopSneaking => {
                        let sneaking = matches!(packet.action, Action::StartSneaking);
                        let (duplicate_state, duplicate_action) =
                            self.state.with_player(&name, |state| {
                                let duplicate_state = state.observe_sneak_state(sneaking);
                                let duplicate_action = state.sneak_action_seen;
                                state.sneak_action_seen = true;
                                (duplicate_state, duplicate_action)
                            });
                        if duplicate_state {
                            report(
                                &self.state,
                                &name,
                                "BadPackets.DuplicateSneak",
                                "sent a sneak state transition that repeated the current state",
                            );
                        }
                        if duplicate_action {
                            report(
                                &self.state,
                                &name,
                                "BadPackets.ExtraSneakAction",
                                "sent multiple sneak actions before the next movement update",
                            );
                        }
                    }
                    _ => {}
                }
            }
            ServerboundPacket::Java(JavaServerboundPacket::SPlayerAbilities(packet)) => {
                let claims_flying = packet.flags & 0x02 != 0;
                let may_fly = event.player.get_abilities().allow_flying;
                if claims_flying && !may_fly {
                    event.cancelled = true;
                    report(
                        &self.state,
                        &name,
                        "BadPackets.SpoofedAbilities",
                        "client claimed to be flying while the server does not allow flight",
                    );
                }
            }
            ServerboundPacket::Java(JavaServerboundPacket::SSpectateEntity(_)) => {
                if event.player.get_gamemode() != GameMode::Spectator {
                    event.cancelled = true;
                    report(
                        &self.state,
                        &name,
                        "BadPackets.InvalidSpectate",
                        "sent a spectate packet while not in spectator mode",
                    );
                }
            }
            ServerboundPacket::Java(JavaServerboundPacket::SPlayerAction(packet)) => {
                match packet.status {
                    0 | 2 => self.check_sequence(&name, packet.sequence, &mut event.cancelled),
                    1 if packet.sequence != 0 => {
                        event.cancelled = true;
                        report(
                            &self.state,
                            &name,
                            "BadPackets.UnexpectedSequence",
                            "cancelled-digging packet used a non-zero sequence ID",
                        );
                    }
                    _ => {}
                }
                self.check_dig_action(
                    &name,
                    packet.status,
                    packet.position,
                    packet.face,
                    packet.sequence,
                    now,
                    &mut event.cancelled,
                );
            }
            ServerboundPacket::Java(JavaServerboundPacket::SUseItem(packet)) => {
                self.check_sequence(&name, packet.sequence, &mut event.cancelled);
                if !(0..=1).contains(&packet.hand) || !valid_rotation(packet.yaw, packet.pitch) {
                    event.cancelled = true;
                    report(
                        &self.state,
                        &name,
                        "BadPackets.InvalidUseItem",
                        "use-item packet contained an invalid hand or rotation",
                    );
                } else {
                    let rotation_mismatch = self.state.with_player(&name, |state| {
                        state.item_use_rotation_mismatch(packet.yaw, packet.pitch, now)
                    });
                    if rotation_mismatch {
                        report(
                            &self.state,
                            &name,
                            "BadPackets.UseItemRotationMismatch",
                            "use-item packet rotation differed from the movement rotation in the same tick",
                        );
                    }
                }
                self.state.with_player(&name, |state| {
                    state.using_item = true;
                    state.using_item_since = Some(now);
                });
            }
            ServerboundPacket::Java(JavaServerboundPacket::SUseItemOn(packet)) => {
                self.check_sequence(&name, packet.sequence, &mut event.cancelled);
                let clicked_position = BlockPos {
                    x: packet.position.0,
                    y: packet.position.1,
                    z: packet.position.2,
                };
                let clicked_block = event.player.get_world().get_block_state(clicked_position);
                let is_extended = clicked_block.block_name == "minecraft:lectern"
                    || clicked_block.collision_shapes.iter().any(|shape| {
                        shape.max.0 > 1.001
                            || shape.max.1 > 1.001
                            || shape.max.2 > 1.001
                            || shape.min.0 < -0.001
                            || shape.min.1 < -0.001
                            || shape.min.2 < -0.001
                    });
                let max_bound = if is_extended { 1.5 } else { 1.0 };
                if !clicked_block.collision_shapes.is_empty()
                    && !clicked_block.collision_shapes.iter().any(|shape| {
                        cursor_hits_selected_face(
                            packet.cursor_pos,
                            packet.face,
                            shape.min,
                            shape.max,
                        )
                    })
                {
                    report(
                        &self.state,
                        &name,
                        "Scaffolding.PositionPlace",
                        "cursor point did not lie on the selected face of any block collision shape",
                    );
                }

                // PositionPlace and RotationPlace both have to account for the
                // player already intersecting the clicked block. In that case the
                // server may legitimately accept an interaction through its shape.
                let entity = event.player.as_entity();
                if clicked_block.block_name != "minecraft:scaffolding"
                    && entity.get_vehicle().is_none()
                {
                    let eye = entity.get_eye_position();
                    let block_min = (
                        f64::from(clicked_position.x),
                        f64::from(clicked_position.y),
                        f64::from(clicked_position.z),
                    );
                    let block_max = (block_min.0 + 1.0, block_min.1 + 1.0, block_min.2 + 1.0);
                    let eye_inside = eye.0 >= block_min.0
                        && eye.0 <= block_max.0
                        && eye.1 >= block_min.1
                        && eye.1 <= block_max.1
                        && eye.2 >= block_min.2
                        && eye.2 <= block_max.2;

                    if !eye_inside {
                        let current_rotation = (event.player.get_yaw(), event.player.get_pitch());
                        let previous_rotation =
                            self.state.with_player(&name, |state| state.last_rotation);
                        let mut rotations = vec![current_rotation];
                        if let Some(previous) = previous_rotation {
                            if previous != current_rotation {
                                rotations.push(previous);
                            }
                        }

                        let reach = entity
                            .as_living()
                            .map(|living| {
                                living.get_attribute_value(Attribute::BlockInteractionRange)
                            })
                            .filter(|value| value.is_finite() && *value > 0.0)
                            .unwrap_or(4.5);
                        let rotation_hit = rotations.into_iter().any(|(yaw, pitch)| {
                            let direction = look_direction(yaw, pitch);
                            ray_box_intersection_distance(eye, direction, block_min, block_max)
                                .is_some_and(|distance| distance <= reach + 0.15)
                        });

                        if !rotation_hit {
                            report(
                                &self.state,
                                &name,
                                "Scaffolding.RotationPlace",
                                "neither the current nor previous client rotation intersected the target block",
                            );
                        }
                    }
                }

                if !(0..=1).contains(&packet.hand)
                    || !(0..=5).contains(&packet.face)
                    || !valid_place_cursor(max_bound, packet.cursor_pos)
                {
                    event.cancelled = true;
                    report(
                        &self.state,
                        &name,
                        "Scaffolding.FabricatedPlace",
                        "block-use face or cursor position was outside the block's valid shape bounds",
                    );
                }
            }
            ServerboundPacket::Java(JavaServerboundPacket::SClientTickEnd) => {
                self.finish_client_tick_checks(&name);
            }
            ServerboundPacket::Java(JavaServerboundPacket::SKeepAlive(packet)) => {
                let confirmation = self.state.with_player(&name, |state| {
                    if !state.keepalive_tracking_started {
                        return Some(true);
                    }
                    state.confirm_world_transaction(packet.keep_alive_id)
                });
                match confirmation {
                    Some(true) => {}
                    Some(false) => report(
                        &self.state,
                        &name,
                        "PacketOrder.KeepAlive",
                        "keep-alive acknowledgement arrived out of send order",
                    ),
                    None => report(
                        &self.state,
                        &name,
                        "PacketOrder.KeepAlive",
                        "received a keep-alive response that was not outstanding",
                    ),
                }
            }
            _ => {}
        }

        event
    }
}

impl PacketChecks {
    fn check_entity_target(&self, player: &Player, target_id: i32, player_name: &str) {
        let world = player.get_world();
        let exists = world
            .get_entities()
            .iter()
            .any(|entity| entity.get_id() as i32 == target_id);

        if !exists {
            report(
                &self.state,
                player_name,
                "BadPackets.InvalidEntityTarget",
                "attack or interact packet referenced an entity absent from the current server world",
            );
        }
    }

    fn finish_client_tick_checks(&self, player: &str) {
        let no_swing = self
            .state
            .with_player(player, |state| state.finish_client_tick());
        if no_swing {
            report(
                &self.state,
                player,
                "Breaking.NoSwingBreak",
                "a server-confirmed block break occurred without a swing animation in the client tick",
            );
        }
    }

    fn check_sequence(&self, player: &str, sequence: i32, cancelled: &mut bool) {
        let mismatch = self
            .state
            .with_player(player, |state| state.observe_sequence(sequence));
        if mismatch == Some(true) {
            *cancelled = true;
            report(
                &self.state,
                player,
                "BadPackets.UnexpectedSequence",
                "block or item action sequence ID was not the next expected value",
            );
        }
    }

    fn check_aim_rotation(&self, player: &Player, name: &str, yaw: f32, pitch: f32) {
        let now = Instant::now();
        let in_vehicle = player.as_entity().get_vehicle().is_some();
        let (duplicate, modulo_360) = self.state.with_player(name, |state| {
            state.observe_rotation(yaw, pitch, now, in_vehicle)
        });

        if duplicate {
            report(
                &self.state,
                name,
                "Aim.DuplicateLook",
                "rotation packet did not change yaw or pitch",
            );
        }
        if modulo_360 {
            report(
                &self.state,
                name,
                "Aim.Modulo360",
                "sent a yaw snap above 320 degrees after a small prior yaw delta",
            );
        }
    }

    fn check_timer(&self, player: &str, now: Instant) {
        let observation = self
            .state
            .with_player(player, |state| state.observe_movement_packet(now));
        if let Some((balance, drift_limit)) = observation {
            if balance > drift_limit {
                report(
                    &self.state,
                    player,
                    "Timer.Timer",
                    "movement packet clock exceeded the latency-adjusted real-time budget",
                );
            }
        }
    }

    fn check_ground_claim(
        &self,
        player: &Player,
        position: Position,
        claimed_on_ground: bool,
        cancelled: &mut bool,
    ) {
        if !claimed_on_ground {
            self.state.with_player(&player.get_name(), |state| {
                state.unsupported_ground_claims = 0;
            });
            return;
        }

        let name = player.get_name();
        if self.state.is_bedrock(&name) {
            return;
        }

        let Some(has_support) = has_ground_support(player, position) else {
            return;
        };

        if has_support {
            self.state.with_player(&name, |state| {
                state.unsupported_ground_claims = 0;
            });
            return;
        }

        let count = self.state.with_player(&name, |state| {
            state.unsupported_ground_claims = state.unsupported_ground_claims.saturating_add(1);
            state.unsupported_ground_claims
        });

        report(
            &self.state,
            &name,
            "GroundSpoof.NoFall",
            "client claimed on-ground without a supporting collision shape below its feet",
        );

        // Require two consecutive unsupported claims before cancelling. This
        // leaves room for a just-changed block to be observed by the next packet.
        if count >= 2 {
            *cancelled = true;
        }
    }

    fn check_dig_action(
        &self,
        player: &str,
        status: i32,
        position: (i32, i32, i32),
        face: u8,
        sequence: i32,
        now: Instant,
        cancelled: &mut bool,
    ) {
        // Pumpkin exposes the Java player-action status ordinal and the decoded
        // position/face/sequence fields. Digging and destroy-direction actions may
        // address a block; drop/release/swap actions use the protocol's zero target.
        let is_digging = matches!(status, 0 | 1 | 2);
        let is_direction_change = status == 8;
        let invalid_face = if is_digging || is_direction_change {
            face > 5
        } else {
            face != 0
        };
        let invalid_non_dig_target =
            !is_digging && !is_direction_change && (position != (0, 0, 0) || sequence != 0);
        let invalid_cancel_sequence = status == 1 && sequence != 0;

        if invalid_face || invalid_non_dig_target || invalid_cancel_sequence {
            *cancelled = true;
            report(
                &self.state,
                player,
                "BadPackets.InvalidDig",
                "player-action packet contained an invalid face, target position, or sequence",
            );
            return;
        }

        match status {
            // StartedDigging.
            0 => self.state.with_player(player, |state| {
                state.active_dig = Some((position, now));
            }),
            // CancelledDigging.
            1 => {
                let previous = self
                    .state
                    .with_player(player, |state| state.active_dig.take());
                if previous.is_some_and(|(started_at, _)| started_at != position) {
                    report(
                        &self.state,
                        player,
                        "PacketOrder.DigCancelMismatch",
                        "cancelled-digging position did not match the active dig target",
                    );
                }
            }
            // FinishedDigging.
            2 => {
                let previous = self
                    .state
                    .with_player(player, |state| state.active_dig.take());
                if let Some((started_at, started_time)) = previous {
                    if started_at != position {
                        report(
                            &self.state,
                            player,
                            "Breaking.WrongBreak",
                            "finished-digging target differed from the active dig target",
                        );
                    } else if now.saturating_duration_since(started_time)
                        < std::time::Duration::from_millis(35)
                    {
                        // This remains alert-only: exact break speed depends on block hardness,
                        // tool, effects, game mode and client protocol version.
                        report(
                            &self.state,
                            player,
                            "Breaking.FastBreak",
                            "start/finish digging interval was below 35 ms",
                        );
                    }
                }
            }
            // 26.3 ChangeDestroyDirection.
            5 => self.state.with_player(player, |state| {
                state.using_item = false;
                state.using_item_since = None;
            }),
            8 => {
                let matches_active = self.state.with_player(player, |state| {
                    state
                        .active_dig
                        .is_some_and(|(started_at, _)| started_at == position)
                });
                if !matches_active {
                    report(
                        &self.state,
                        player,
                        "PacketOrder.DigDirection",
                        "change-destroy-direction did not match an active dig",
                    );
                }
            }
            // Drop, use-item release, swap, spear jab: not digging state transitions.
            _ => {}
        }
    }

    fn check_position(
        &self,
        player: &str,
        position: Position,
        collision: u8,
        rotation: Option<(f32, f32)>,
    ) -> bool {
        let mut invalid = false;
        if !finite_position(position)
            || [position.0, position.1, position.2]
                .iter()
                .any(|coordinate| coordinate.abs() > MAX_WORLD_COORDINATE)
        {
            invalid = true;
            report(
                &self.state,
                player,
                "BadPackets.InvalidPosition",
                "movement packet contained an invalid coordinate",
            );
        }
        // Pumpkin's v0.1 WIT describes two known collision bits:
        // bit 0 = on-ground, bit 1 = in-wall.
        if collision & !0b11 != 0 {
            invalid = true;
            report(
                &self.state,
                player,
                "BadPackets.InvalidCollisionFlags",
                "movement packet contained reserved collision flag bits",
            );
        }
        if let Some((yaw, pitch)) = rotation {
            if !valid_rotation(yaw, pitch) {
                invalid = true;
                report(
                    &self.state,
                    player,
                    "BadPackets.InvalidRotation",
                    "movement packet contained invalid rotation",
                );
            }
        }
        invalid
    }

    fn track_movement_rate(&self, player: &str, now: Instant) {
        let count = self.state.with_player(player, |state| {
            PlayerState::push_time(&mut state.movement_packet_times, now)
        });
        if count > MAX_MOVEMENT_PACKETS_PER_SECOND {
            report(
                &self.state,
                player,
                "Timer.MovementPacketRate",
                "movement packet rate exceeded 45 per second",
            );
        }
    }

    fn track_attack(&self, player: &str, now: Instant) {
        let count = self.state.with_player(player, |state| {
            PlayerState::push_time(&mut state.attack_times, now)
        });
        if count > MAX_ATTACKS_PER_SECOND {
            report(
                &self.state,
                player,
                "Combat.MultiActions",
                "attack packet rate exceeded 25 per second",
            );
        }
    }
}

fn has_ground_support(player: &Player, position: Position) -> Option<bool> {
    if !finite_position(position) || position.1 < -2048.0 || position.1 > 4096.0 {
        return None;
    }

    let entity = player.as_entity();
    if player.is_flying() || entity.get_vehicle().is_some() || !entity.has_gravity() {
        return None;
    }

    let width = f64::from(entity.get_width());
    if !width.is_finite() || width <= 0.0 || width > 4.0 {
        return None;
    }

    let half_width = width * 0.5;
    let min_x = position.0 - half_width;
    let max_x = position.0 + half_width;
    let min_z = position.2 - half_width;
    let max_z = position.2 + half_width;

    let start_x = min_x.floor() as i32;
    let end_x = max_x.floor() as i32;
    let start_z = min_z.floor() as i32;
    let end_z = max_z.floor() as i32;
    let start_y = (position.1 - 0.12).floor() as i32;
    let end_y = position.1.floor() as i32;

    let world = entity.get_world();
    for x in start_x..=end_x {
        for z in start_z..=end_z {
            if world
                .get_chunk(x.div_euclid(16), z.div_euclid(16))
                .is_none()
            {
                return None;
            }

            for y in start_y..=end_y {
                let block_state = world.get_block_state(BlockPos { x, y, z });
                for shape in block_state.collision_shapes {
                    if collision_shape_supports_feet(
                        (x, y, z),
                        shape.min,
                        shape.max,
                        position,
                        half_width,
                    ) {
                        return Some(true);
                    }
                }
            }
        }
    }

    Some(false)
}

fn collision_shape_supports_feet(
    block: (i32, i32, i32),
    shape_min: Position,
    shape_max: Position,
    feet: Position,
    half_width: f64,
) -> bool {
    let block_x = f64::from(block.0);
    let block_y = f64::from(block.1);
    let block_z = f64::from(block.2);

    let world_min_x = block_x + shape_min.0;
    let world_max_x = block_x + shape_max.0;
    let world_min_z = block_z + shape_min.2;
    let world_max_z = block_z + shape_max.2;
    let world_top = block_y + shape_max.1;

    let overlaps_x =
        world_max_x > feet.0 - half_width + 1.0e-5 && world_min_x < feet.0 + half_width - 1.0e-5;
    let overlaps_z =
        world_max_z > feet.2 - half_width + 1.0e-5 && world_min_z < feet.2 + half_width - 1.0e-5;
    let vertical_gap = feet.1 - world_top;

    overlaps_x && overlaps_z && (-0.001..=0.12).contains(&vertical_gap)
}

fn valid_rotation(yaw: f32, pitch: f32) -> bool {
    yaw.is_finite() && pitch.is_finite() && pitch.abs() <= 90.0
}

fn parse_input_bits(input: &str) -> Option<u8> {
    let input = input.trim();
    if input.is_empty() || input.len() > 8 || !input.bytes().all(|bit| bit == b'0' || bit == b'1') {
        return None;
    }
    let bits = u8::from_str_radix(input, 2).ok()?;
    (bits & 0b1000_0000 == 0).then_some(bits)
}

pub(crate) struct PlayerInputChecks {
    pub(crate) state: SharedState,
}

impl EventHandler<PlayerInputEvent> for PlayerInputChecks {
    fn handle(
        &self,
        _server: Server,
        mut event: EventData<PlayerInputEvent>,
    ) -> EventData<PlayerInputEvent> {
        if event.cancelled {
            return event;
        }

        let name = event.player.get_name();
        let duplicate = self.state.with_player(&name, |state| {
            let duplicate = state.player_input_seen;
            state.player_input_seen = true;
            duplicate
        });
        if duplicate {
            event.cancelled = true;
            report(
                &self.state,
                &name,
                "BadPackets.DuplicatePlayerInput",
                "sent more than one player-input update before the next movement packet",
            );
            return event;
        }

        match parse_input_bits(&event.input) {
            Some(bits) => self.state.with_player(&name, |state| {
                state.input_bits = bits;
                state.last_input_at = Some(Instant::now());
            }),
            None => {
                event.cancelled = true;
                report(
                    &self.state,
                    &name,
                    "BadPackets.InvalidPlayerInput",
                    "player input event contained a malformed or reserved bit mask",
                );
            }
        }
        event
    }
}

/// Observe outbound keep-alives so the inbound handler can detect responses
/// that do not match an outstanding transaction.
pub(crate) struct PacketOrderChecks {
    pub(crate) state: SharedState,
}

impl EventHandler<PacketSentEvent> for PacketOrderChecks {
    fn handle(
        &self,
        _server: Server,
        event: EventData<PacketSentEvent>,
    ) -> EventData<PacketSentEvent> {
        let name = event.player.get_name();
        if let ClientboundPacket::Java(JavaClientboundPacket::CBlockUpdate(packet)) = &event.packet
        {
            self.state.with_player(&name, |state| {
                state.stage_world_update(WorldUpdate::Block {
                    position: packet.location,
                    state_id: packet.state_id,
                });
            });
        }

        if let ClientboundPacket::Java(JavaClientboundPacket::CUnloadChunk(packet)) = &event.packet
        {
            self.state.with_player(&name, |state| {
                state.stage_world_update(WorldUpdate::UnloadChunk {
                    x: packet.x,
                    z: packet.z,
                });
            });
        }

        if let ClientboundPacket::Java(JavaClientboundPacket::CKeepAlive(packet)) = &event.packet {
            self.state.with_player(&name, |state| {
                state.checkpoint_world_updates(packet.keep_alive_id);
            });
        }
        event
    }
}

pub(crate) struct AnimationChecks {
    pub(crate) state: SharedState,
}

impl EventHandler<PlayerAnimationEvent> for AnimationChecks {
    fn handle(
        &self,
        _server: Server,
        event: EventData<PlayerAnimationEvent>,
    ) -> EventData<PlayerAnimationEvent> {
        let animation = event.animation_type.to_ascii_lowercase();
        if animation.contains("swing") {
            let name = event.player.get_name();
            if !self.state.is_bedrock(&name) {
                let swings = self.state.with_player(&name, |state| {
                    state.record_swing();
                    PlayerState::push_time(&mut state.swing_times, Instant::now())
                });
                if swings > MAX_SWINGS_PER_SECOND {
                    report(
                        &self.state,
                        &name,
                        "Combat.AutoClicker",
                        "swing-animation rate exceeded 30 per second",
                    );
                }
            }
        }
        event
    }
}

/// Reach and target validation. This is intentionally alert-only: Pumpkin's
/// current API exposes a ray trace but not Grim's per-client historical hitbox
/// and latency-compensated entity replica.
pub(crate) struct CombatChecks {
    pub(crate) state: SharedState,
}

impl EventHandler<PlayerInteractEntityEvent> for CombatChecks {
    fn handle(
        &self,
        _server: Server,
        mut event: EventData<PlayerInteractEntityEvent>,
    ) -> EventData<PlayerInteractEntityEvent> {
        if event.cancelled || event.action != EntityInteractionAction::Attack {
            return event;
        }

        let name = event.player.get_name();
        if self.state.is_bedrock(&name) {
            return event;
        }

        let player_entity = event.player.as_entity();
        if player_entity.get_id() as i32 == event.entity_id {
            event.cancelled = true;
            report(
                &self.state,
                &name,
                "Combat.SelfInteract",
                "player attempted to interact with its own entity id",
            );
            return event;
        }

        let world = event.player.get_world();
        let Some(target) = world
            .get_entities()
            .into_iter()
            .find(|entity| entity.get_id() as i32 == event.entity_id)
        else {
            // The packet-level BadPacketsW check also records missing targets. Do not
            // cancel here: an entity can leave the live world between client and server ticks.
            return event;
        };

        let eye = player_entity.get_eye_position();
        let direction = look_direction(event.player.get_yaw(), event.player.get_pitch());
        let target_box = target.get_bounding_box();
        let Some(hit_distance) =
            ray_box_intersection_distance(eye, direction, target_box.min, target_box.max)
        else {
            return event;
        };

        let end = (
            eye.0 + direction.0 * hit_distance,
            eye.1 + direction.1 * hit_distance,
            eye.2 + direction.2 * hit_distance,
        );
        if let Some(block_hit) = world.ray_trace_blocks(eye, end) {
            if distance(eye, block_hit) + 0.01 < hit_distance {
                report(
                    &self.state,
                    &name,
                    "Combat.WallHit",
                    "a block collision was closer than the target hitbox",
                );
                return event;
            }
        }

        let reach_limit = if event.player.get_gamemode() == GameMode::Creative {
            5.0
        } else {
            3.0
        };
        if hit_distance > reach_limit {
            event.cancelled = true;
            report(
                &self.state,
                &name,
                "Combat.Reach",
                "view ray intersected the target hitbox beyond the game-mode reach limit",
            );
        }

        event
    }
}

/// Place-distance and rapid-place checks. Only impossible distances are cancelled;
/// high placement rates are logged without assuming a specific bridging style.
pub(crate) struct BlockPlaceChecks {
    pub(crate) state: SharedState,
}

impl EventHandler<BlockPlaceEvent> for BlockPlaceChecks {
    fn handle(
        &self,
        _server: Server,
        mut event: EventData<BlockPlaceEvent>,
    ) -> EventData<BlockPlaceEvent> {
        if event.cancelled || !event.can_build {
            return event;
        }

        let name = event.player.get_name();
        if self.state.is_bedrock(&name) {
            return event;
        }

        let position = event.player.get_position();
        let target = (
            f64::from(event.block_pos.x) + 0.5,
            f64::from(event.block_pos.y) + 0.5,
            f64::from(event.block_pos.z) + 0.5,
        );
        if !finite_position(position) || distance(position, target) > MAX_BLOCK_PLACE_DISTANCE {
            event.cancelled = true;
            report(
                &self.state,
                &name,
                "Scaffolding.FarPlace",
                "block placement was outside the conservative reach bound",
            );
            return event;
        }

        let count = self.state.with_player(&name, |state| {
            PlayerState::push_time(&mut state.place_times, Instant::now())
        });
        if count > MAX_BLOCK_PLACES_PER_SECOND {
            report(
                &self.state,
                &name,
                "Scaffolding.MultiPlace",
                "block placement rate exceeded 24 per second",
            );
        }
        event
    }
}

pub(crate) struct BlockBreakChecks {
    pub(crate) state: SharedState,
}

impl EventHandler<BlockBreakEvent> for BlockBreakChecks {
    fn handle(
        &self,
        _server: Server,
        mut event: EventData<BlockBreakEvent>,
    ) -> EventData<BlockBreakEvent> {
        if let Some(player) = event.player.as_ref() {
            let name = player.get_name();
            if !self.state.is_bedrock(&name) {
                let player_entity = player.as_entity();
                let eye = player_entity.get_eye_position();
                let world = player.get_world();
                let block_state = world.get_block_state(event.block_pos);
                let base = (
                    f64::from(event.block_pos.x),
                    f64::from(event.block_pos.y),
                    f64::from(event.block_pos.z),
                );

                let mut closest_distance = f64::INFINITY;
                for shape in &block_state.collision_shapes {
                    let min = (
                        base.0 + shape.min.0,
                        base.1 + shape.min.1,
                        base.2 + shape.min.2,
                    );
                    let max = (
                        base.0 + shape.max.0,
                        base.1 + shape.max.1,
                        base.2 + shape.max.2,
                    );
                    closest_distance = closest_distance.min(point_aabb_distance(eye, min, max));
                }

                // Non-solid blocks can have no collision shapes but remain breakable.
                if !closest_distance.is_finite() {
                    closest_distance =
                        point_aabb_distance(eye, base, (base.0 + 1.0, base.1 + 1.0, base.2 + 1.0));
                }

                let reach = player_entity
                    .as_living()
                    .map(|living| living.get_attribute_value(Attribute::BlockInteractionRange))
                    .filter(|value| value.is_finite() && *value > 0.0)
                    .unwrap_or(4.5);
                if closest_distance > reach + 0.15 {
                    event.cancelled = true;
                    report(
                        &self.state,
                        &name,
                        "Breaking.FarBreak",
                        "block break was beyond the player's server interaction range",
                    );
                    return event;
                }

                let multi_break = self.state.with_player(&name, |state| {
                    state.record_block_break((
                        event.block_pos.x,
                        event.block_pos.y,
                        event.block_pos.z,
                    ))
                });
                if multi_break {
                    report(
                        &self.state,
                        &name,
                        "Breaking.MultiBreak",
                        "different block positions were successfully broken in the same client tick",
                    );
                }

                let count = self.state.with_player(&name, |state| {
                    PlayerState::push_time(&mut state.break_times, Instant::now())
                });
                if count > MAX_BLOCK_BREAKS_PER_SECOND {
                    report(
                        &self.state,
                        &name,
                        "Breaking.MultiBreak",
                        "block-break event rate exceeded 22 per second",
                    );
                }
            }
        }
        event
    }
}

pub(crate) struct ChatChecks {
    pub(crate) state: SharedState,
}

impl EventHandler<PlayerChatEvent> for ChatChecks {
    fn handle(
        &self,
        _server: Server,
        mut event: EventData<PlayerChatEvent>,
    ) -> EventData<PlayerChatEvent> {
        if event.cancelled {
            return event;
        }
        let name = event.player.get_name();
        let count = self.state.with_player(&name, |state| {
            PlayerState::push_time(&mut state.chat_times, Instant::now())
        });
        if count > MAX_CHAT_MESSAGES_PER_SECOND {
            report(
                &self.state,
                &name,
                "Chat.Rate",
                "chat rate exceeded 6 messages per second",
            );
        }
        if count > MAX_CHAT_MESSAGES_PER_SECOND * 2 {
            event.cancelled = true;
        }
        event
    }
}

/// Inventory sanity checks are event based because Pumpkin exposes
/// click contents/cursor as typed item-stack handles.
fn valid_place_cursor(max_bound: f64, cursor: Position) -> bool {
    const DOUBLE_ROUNDING_ERROR: f64 = 7.450_580_596_923_828e-9;
    const FLOAT_STEP_AT_ONE: f64 = 1.192_092_895_507_812_5e-7;

    if !finite_position(cursor) {
        return false;
    }

    let min_bound = 1.0 - max_bound;
    cursor.0 >= min_bound - DOUBLE_ROUNDING_ERROR
        && cursor.1 >= min_bound - DOUBLE_ROUNDING_ERROR
        && cursor.2 >= min_bound - DOUBLE_ROUNDING_ERROR
        && cursor.0 <= max_bound + FLOAT_STEP_AT_ONE
        && cursor.1 <= max_bound + FLOAT_STEP_AT_ONE
        && cursor.2 <= max_bound + FLOAT_STEP_AT_ONE
}

fn valid_hotbar_button(click_type: ClickType, hotbar_button: i32) -> bool {
    match click_type {
        ClickType::NumberKey => (0..=8).contains(&hotbar_button),
        ClickType::Unknown => false,
        _ => hotbar_button == -1,
    }
}

pub(crate) struct InventoryChecks {
    pub(crate) state: SharedState,
}

impl EventHandler<InventoryClickEvent> for InventoryChecks {
    fn handle(
        &self,
        _server: Server,
        mut event: EventData<InventoryClickEvent>,
    ) -> EventData<InventoryClickEvent> {
        if event.cancelled {
            return event;
        }

        let name = event.player.get_name();
        if self.state.is_bedrock(&name) {
            return event;
        }

        if event.slot < -999
            || event.raw_slot < -999
            || !valid_hotbar_button(event.click_type, event.hotbar_button)
        {
            event.cancelled = true;
            report(
                &self.state,
                &name,
                "Inventory.InvalidClick",
                "inventory click contained an invalid slot or hotbar button",
            );
            return event;
        }

        let invalid_clicked_stack = event.clicked_item.as_ref().is_some_and(|item| {
            let count = item.get_count();
            let maximum = item.get_max_count();
            count > maximum || maximum == 0
        });
        let invalid_cursor_stack = event.cursor.as_ref().is_some_and(|item| {
            let count = item.get_count();
            let maximum = item.get_max_count();
            count > maximum || maximum == 0
        });
        if invalid_clicked_stack || invalid_cursor_stack {
            event.cancelled = true;
            report(
                &self.state,
                &name,
                "Inventory.InvalidStack",
                "inventory click exposed a stack whose count exceeds its max count",
            );
            return event;
        }

        let click_count = self.state.with_player(&name, |state| {
            PlayerState::push_time(&mut state.inventory_click_times, Instant::now())
        });
        if click_count > 80 {
            report(
                &self.state,
                &name,
                "Inventory.ClickRate",
                "inventory click rate exceeded 80 actions per second",
            );
        }
        if click_count > 160 {
            event.cancelled = true;
        }

        event
    }
}

pub(crate) struct SprintChecks {
    pub(crate) state: SharedState,
}

impl EventHandler<PlayerToggleSprintEvent> for SprintChecks {
    fn handle(
        &self,
        _server: Server,
        event: EventData<PlayerToggleSprintEvent>,
    ) -> EventData<PlayerToggleSprintEvent> {
        let name = event.player.get_name();
        let count = self.state.with_player(&name, |state| {
            PlayerState::push_time(&mut state.sprint_toggle_times, Instant::now())
        });
        if count > 12 {
            report(
                &self.state,
                &name,
                "Sprint.ToggleRate",
                "sprint state changed more than 12 times in one second",
            );
        }
        event
    }
}

/// Resets the prediction velocity when the server applies a knockback or
/// another authoritative player-velocity change.
/// Firework boosts are external authoritative impulses. Pause gliding
/// prediction briefly and re-seed from the server's post-boost position/velocity.
pub(crate) struct ElytraBoostCompensation {
    pub(crate) state: SharedState,
}

impl EventHandler<PlayerElytraBoostEvent> for ElytraBoostCompensation {
    fn handle(
        &self,
        _server: Server,
        event: EventData<PlayerElytraBoostEvent>,
    ) -> EventData<PlayerElytraBoostEvent> {
        if event.cancelled {
            return event;
        }

        let name = event.player.get_name();
        let now = Instant::now();
        let position = event.player.get_position();
        let velocity = event.player.as_entity().get_velocity();
        self.state.with_player(&name, |state| {
            state.elytra_boost_until = Some(now + Duration::from_millis(900));
            state.physics_position = Some(position);
            state.physics_velocity = Some(velocity);
            state.physics_last_at = Some(now);
            state.physics_mismatch_streak = 0;
        });
        event
    }
}

pub(crate) struct VelocityCompensation {
    pub(crate) state: SharedState,
}

impl EventHandler<PlayerVelocityEvent> for VelocityCompensation {
    fn handle(
        &self,
        _server: Server,
        event: EventData<PlayerVelocityEvent>,
    ) -> EventData<PlayerVelocityEvent> {
        if event.cancelled {
            return event;
        }

        let name = event.player.get_name();
        let now = Instant::now();
        let position = event.player.get_position();
        self.state.with_player(&name, |state| {
            state.physics_velocity = Some(event.velocity);
            state.physics_position = Some(position);
            state.physics_last_at = Some(now);
            state.physics_mismatch_streak = 0;
        });
        event
    }
}

pub(crate) struct TeleportReset {
    pub(crate) state: SharedState,
}

impl EventHandler<PlayerTeleportEvent> for TeleportReset {
    fn handle(
        &self,
        _server: Server,
        event: EventData<PlayerTeleportEvent>,
    ) -> EventData<PlayerTeleportEvent> {
        if !event.cancelled {
            let name = event.player.get_name();
            self.state
                .with_player(&name, PlayerState::reset_motion_windows);
        }
        event
    }
}

pub(crate) struct PlayerCleanup {
    pub(crate) state: SharedState,
}

impl EventHandler<PlayerLeaveEvent> for PlayerCleanup {
    fn handle(
        &self,
        _server: Server,
        event: EventData<PlayerLeaveEvent>,
    ) -> EventData<PlayerLeaveEvent> {
        self.state.remove_player(&event.player.get_name());
        event
    }
}

#[cfg(test)]
mod reach_geometry_tests {
    use super::{look_direction, ray_box_intersection_distance};

    #[test]
    fn ray_hits_ahead_axis_aligned_box() {
        let direction = look_direction(0.0, 0.0);
        let hit = ray_box_intersection_distance(
            (0.0, 1.0, 0.0),
            direction,
            (-0.5, 0.0, 3.0),
            (0.5, 2.0, 4.0),
        );
        assert_eq!(hit, Some(3.0));
    }

    #[test]
    fn ray_misses_box_outside_its_horizontal_extent() {
        let direction = look_direction(0.0, 0.0);
        let hit = ray_box_intersection_distance(
            (0.0, 1.0, 0.0),
            direction,
            (1.0, 0.0, 3.0),
            (2.0, 2.0, 4.0),
        );
        assert_eq!(hit, None);
    }

    #[test]
    fn ray_starting_inside_box_returns_zero() {
        let direction = look_direction(0.0, 0.0);
        let hit = ray_box_intersection_distance(
            (0.0, 1.0, 3.5),
            direction,
            (-0.5, 0.0, 3.0),
            (0.5, 2.0, 4.0),
        );
        assert_eq!(hit, Some(0.0));
    }
}

#[cfg(test)]
mod fast_break_tests {
    use super::{
        expected_break_delay_ms, material_tool_speed, preferred_tool_for_block,
    };

    #[test]
    fn block_tool_categories_match_common_vanilla_materials() {
        assert_eq!(preferred_tool_for_block("minecraft:diamond_ore"), Some("pickaxe"));
        assert_eq!(preferred_tool_for_block("minecraft:oak_log"), Some("axe"));
        assert_eq!(preferred_tool_for_block("minecraft:gravel"), Some("shovel"));
        assert_eq!(preferred_tool_for_block("minecraft:oak_leaves"), Some("shears"));
        assert_eq!(preferred_tool_for_block("minecraft:glass"), None);
    }

    #[test]
    fn tool_tier_speeds_follow_vanilla_tool_materials() {
        assert_eq!(material_tool_speed("minecraft:wooden_pickaxe", "pickaxe"), 2.0);
        assert_eq!(material_tool_speed("minecraft:iron_pickaxe", "pickaxe"), 6.0);
        assert_eq!(material_tool_speed("minecraft:netherite_pickaxe", "pickaxe"), 9.0);
        assert_eq!(material_tool_speed("minecraft:diamond_axe", "pickaxe"), 1.0);
    }

    #[test]
    fn efficiency_and_haste_reduce_predicted_break_time() {
        let base = expected_break_delay_ms(3.0, 6.0, true, true, 0, None, None, 1.0, 0.0, false, false, true).unwrap();
        let enchanted = expected_break_delay_ms(3.0, 6.0, true, true, 3, Some(1), None, 1.0, 0.0, false, false, true).unwrap();
        assert!(enchanted < base);
    }

    #[test]
    fn tool_required_blocks_use_the_slow_rate_without_a_valid_tool() {
        let wrong_tool = expected_break_delay_ms(3.0, 1.0, true, false, 5, None, None, 1.0, 0.0, false, false, true).unwrap();
        let correct_tool = expected_break_delay_ms(3.0, 6.0, true, true, 0, None, None, 1.0, 0.0, false, false, true).unwrap();
        assert!(wrong_tool > correct_tool);
    }

    #[test]
    fn water_and_airborne_penalties_increase_expected_break_time() {
        let grounded = expected_break_delay_ms(3.0, 6.0, true, true, 0, None, None, 1.0, 0.0, false, false, true).unwrap();
        let waterlogged = expected_break_delay_ms(3.0, 6.0, true, true, 0, None, None, 1.0, 0.0, true, false, true).unwrap();
        let airborne = expected_break_delay_ms(3.0, 6.0, true, true, 0, None, None, 1.0, 0.0, false, false, false).unwrap();
        assert!(waterlogged > grounded);
        assert!(airborne > grounded);
    }
}

#[cfg(test)]
mod placement_geometry_tests {
    use super::cursor_hits_selected_face;

    #[test]
    fn cursor_matches_each_standard_block_face() {
        let min = (0.0, 0.0, 0.0);
        let max = (1.0, 1.0, 1.0);
        assert!(cursor_hits_selected_face((0.5, 0.0, 0.5), 0, min, max));
        assert!(cursor_hits_selected_face((0.5, 1.0, 0.5), 1, min, max));
        assert!(cursor_hits_selected_face((0.5, 0.5, 0.0), 2, min, max));
        assert!(cursor_hits_selected_face((0.5, 0.5, 1.0), 3, min, max));
        assert!(cursor_hits_selected_face((0.0, 0.5, 0.5), 4, min, max));
        assert!(cursor_hits_selected_face((1.0, 0.5, 0.5), 5, min, max));
    }

    #[test]
    fn cursor_must_lie_on_selected_face_and_inside_shape() {
        let min = (0.0, 0.0, 0.0);
        let max = (1.0, 0.5, 1.0);
        assert!(cursor_hits_selected_face((0.5, 0.5, 0.5), 1, min, max));
        assert!(!cursor_hits_selected_face((0.5, 1.0, 0.5), 1, min, max));
        assert!(!cursor_hits_selected_face((1.0, 0.4, 0.5), 4, min, max));
    }

    #[test]
    fn unknown_faces_never_match() {
        assert!(!cursor_hits_selected_face(
            (0.5, 0.0, 0.5),
            255,
            (0.0, 0.0, 0.0),
            (1.0, 1.0, 1.0)
        ));
    }
}

#[cfg(test)]
mod breaking_geometry_tests {
    use super::point_aabb_distance;

    #[test]
    fn point_inside_block_has_zero_distance() {
        assert_eq!(
            point_aabb_distance((0.5, 0.5, 0.5), (0.0, 0.0, 0.0), (1.0, 1.0, 1.0)),
            0.0
        );
    }

    #[test]
    fn point_outside_block_uses_nearest_aabb_point() {
        assert!(
            (point_aabb_distance((2.0, 0.5, 0.5), (0.0, 0.0, 0.0), (1.0, 1.0, 1.0)) - 1.0).abs()
                < 1.0e-9
        );
        assert!(
            (point_aabb_distance((2.0, 2.0, 2.0), (0.0, 0.0, 0.0), (1.0, 1.0, 1.0))
                - 3.0_f64.sqrt())
            .abs()
                < 1.0e-9
        );
    }
}

#[cfg(test)]
mod fabricated_place_tests {
    use super::valid_place_cursor;

    #[test]
    fn ordinary_block_cursor_is_strictly_inside_unit_cube() {
        assert!(valid_place_cursor(1.0, (0.0, 0.5, 1.0)));
        assert!(valid_place_cursor(1.0, (0.2, 0.5, 0.8)));
        assert!(!valid_place_cursor(1.0, (-0.01, 0.5, 0.5)));
        assert!(!valid_place_cursor(1.0, (1.01, 0.5, 0.5)));
    }

    #[test]
    fn extended_shape_allows_the_one_and_a_half_block_cursor_bounds() {
        assert!(valid_place_cursor(1.5, (-0.5, 1.5, 1.5)));
        assert!(!valid_place_cursor(1.5, (-0.51, 0.5, 0.5)));
        assert!(!valid_place_cursor(1.5, (1.5001, 0.5, 0.5)));
    }

    #[test]
    fn non_finite_cursor_is_never_valid() {
        assert!(!valid_place_cursor(1.0, (f64::NAN, 0.5, 0.5)));
        assert!(!valid_place_cursor(1.0, (0.5, f64::INFINITY, 0.5)));
    }
}

#[cfg(test)]
mod inventory_tests {
    use pumpkin_plugin_api::common::ClickType;

    use super::valid_hotbar_button;

    #[test]
    fn number_key_click_requires_a_valid_hotbar_index() {
        assert!(valid_hotbar_button(ClickType::NumberKey, 0));
        assert!(valid_hotbar_button(ClickType::NumberKey, 8));
        assert!(!valid_hotbar_button(ClickType::NumberKey, -1));
        assert!(!valid_hotbar_button(ClickType::NumberKey, 9));
    }

    #[test]
    fn non_number_click_must_not_carry_a_hotbar_index() {
        assert!(valid_hotbar_button(ClickType::Left, -1));
        assert!(valid_hotbar_button(ClickType::ShiftRight, -1));
        assert!(!valid_hotbar_button(ClickType::Left, 2));
        assert!(!valid_hotbar_button(ClickType::Unknown, -1));
    }
}

#[cfg(test)]
mod collision_tests {
    use super::{collision_shape_supports_feet, parse_input_bits};

    #[test]
    fn full_block_supports_player_at_its_top_face() {
        assert!(collision_shape_supports_feet(
            (0, 63, 0),
            (0.0, 0.0, 0.0),
            (1.0, 1.0, 1.0),
            (0.5, 64.0, 0.5),
            0.3,
        ));
    }

    #[test]
    fn slab_supports_player_at_half_block_height() {
        assert!(collision_shape_supports_feet(
            (0, 63, 0),
            (0.0, 0.0, 0.0),
            (1.0, 0.5, 1.0),
            (0.5, 63.5, 0.5),
            0.3,
        ));
    }

    #[test]
    fn collision_away_from_player_does_not_count_as_support() {
        assert!(!collision_shape_supports_feet(
            (0, 63, 0),
            (0.0, 0.0, 0.0),
            (0.2, 1.0, 1.0),
            (0.8, 64.0, 0.5),
            0.2,
        ));
    }

    #[test]
    fn collision_far_below_player_does_not_count_as_support() {
        assert!(!collision_shape_supports_feet(
            (0, 62, 0),
            (0.0, 0.0, 0.0),
            (1.0, 1.0, 1.0),
            (0.5, 64.0, 0.5),
            0.3,
        ));
    }
    #[test]
    fn parses_pumpkin_binary_player_input() {
        assert_eq!(parse_input_bits("100000"), Some(32));
        assert_eq!(parse_input_bits("1000001"), Some(65));
        assert_eq!(parse_input_bits("0"), Some(0));
    }

    #[test]
    fn rejects_reserved_player_input_bit() {
        assert_eq!(parse_input_bits("10000000"), None);
    }

    #[test]
    fn rejects_non_binary_player_input() {
        assert_eq!(parse_input_bits("10x01"), None);
    }
}
