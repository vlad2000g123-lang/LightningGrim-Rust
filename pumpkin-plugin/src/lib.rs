//! LightningGrim anti-cheat adapter for PumpkinMC.
//!
//! This is an ongoing native Rust port. It uses Pumpkin's blocking event and
//! packet APIs; it does not embed the original Java/Netty runtime.

mod checks;
mod physics;
mod state;

use pumpkin_plugin_api::{
    Context, Plugin, PluginMetadata, Result,
    events::{
        BlockBreakEvent, BlockPlaceEvent, EventPriority, InventoryClickEvent, PacketReceivedEvent,
        PacketSentEvent, PlayerAnimationEvent, PlayerChatEvent, PlayerElytraBoostEvent,
        PlayerInputEvent, PlayerInteractEntityEvent, PlayerLeaveEvent, PlayerMoveEvent,
        PlayerTeleportEvent, PlayerToggleSprintEvent, PlayerVelocityEvent,
    },
    register_plugin,
};

use checks::{
    AnimationChecks, BlockBreakChecks, BlockPlaceChecks, ChatChecks, CombatChecks,
    ElytraBoostCompensation, InventoryChecks, MovementChecks, PacketChecks, PacketOrderChecks,
    PlayerCleanup, PlayerInputChecks, SprintChecks, TeleportReset, VelocityCompensation,
};
use physics::PhysicsMovementChecks;
use state::SharedState;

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
            description: "Rust port of LightningGrim checks for PumpkinMC.".into(),
            dependencies: Vec::new(),
            permissions: Vec::new(),
        }
    }

    fn on_load(&self, context: Context) -> Result<()> {
        let state = SharedState::default();

        // Packet-level checks run before Pumpkin processes the packet. They are
        // blocking so malformed and flood packets can be cancelled at ingress.
        context.register_event_handler::<PacketReceivedEvent, _>(
            PacketChecks {
                state: state.clone(),
            },
            EventPriority::Highest,
            true,
        )?;
        context.register_event_handler::<PacketSentEvent, _>(
            PacketOrderChecks {
                state: state.clone(),
            },
            EventPriority::Normal,
            false,
        )?;

        context.register_event_handler::<PlayerMoveEvent, _>(
            MovementChecks {
                state: state.clone(),
            },
            EventPriority::High,
            true,
        )?;
        context.register_event_handler::<PlayerMoveEvent, _>(
            PhysicsMovementChecks {
                state: state.clone(),
            },
            EventPriority::Normal,
            false,
        )?;
        context.register_event_handler::<PlayerInteractEntityEvent, _>(
            CombatChecks {
                state: state.clone(),
            },
            EventPriority::High,
            true,
        )?;
        context.register_event_handler::<InventoryClickEvent, _>(
            InventoryChecks {
                state: state.clone(),
            },
            EventPriority::High,
            true,
        )?;
        context.register_event_handler::<PlayerElytraBoostEvent, _>(
            ElytraBoostCompensation {
                state: state.clone(),
            },
            EventPriority::Normal,
            false,
        )?;
        context.register_event_handler::<PlayerVelocityEvent, _>(
            VelocityCompensation {
                state: state.clone(),
            },
            EventPriority::Normal,
            false,
        )?;
        context.register_event_handler::<PlayerInputEvent, _>(
            PlayerInputChecks {
                state: state.clone(),
            },
            EventPriority::High,
            true,
        )?;
        context.register_event_handler::<PlayerAnimationEvent, _>(
            AnimationChecks {
                state: state.clone(),
            },
            EventPriority::Normal,
            false,
        )?;
        context.register_event_handler::<BlockPlaceEvent, _>(
            BlockPlaceChecks {
                state: state.clone(),
            },
            EventPriority::High,
            true,
        )?;
        context.register_event_handler::<BlockBreakEvent, _>(
            BlockBreakChecks {
                state: state.clone(),
            },
            EventPriority::Normal,
            false,
        )?;
        context.register_event_handler::<PlayerChatEvent, _>(
            ChatChecks {
                state: state.clone(),
            },
            EventPriority::High,
            true,
        )?;
        context.register_event_handler::<PlayerToggleSprintEvent, _>(
            SprintChecks {
                state: state.clone(),
            },
            EventPriority::Normal,
            false,
        )?;
        context.register_event_handler::<PlayerTeleportEvent, _>(
            TeleportReset {
                state: state.clone(),
            },
            EventPriority::Normal,
            false,
        )?;
        context.register_event_handler::<PlayerLeaveEvent, _>(
            PlayerCleanup { state },
            EventPriority::Normal,
            false,
        )?;

        tracing::info!(
            "LightningGrim Pumpkin port loaded: movement, packet, timer, combat, scaffold,              breaking, chat and sprint checks active"
        );
        Ok(())
    }
}

register_plugin!(LightningGrimPumpkin);
