# LightningGrim — PumpkinMC Rust port

This directory contains a native Rust/WASM port intended for PumpkinMC. It is separate from the
original Java Bukkit/Paper/Folia/Fabric implementation and does not modify those modules.

**Status: active porting work, not feature-complete yet.** The current build is a multi-subsystem
anti-cheat baseline. It must not be described as a complete GrimAC replacement.

## Implemented in this milestone

| Grim subsystem | Current Pumpkin implementation |
|---|---|
| BadPackets | finite/world-bound movement coordinates, rotation/pitch checks, reserved collision bits, interact enum/cursor and dig-face validation |
| Crash | incoming payload cap and packet-rate flood guard |
| Timer | movement packet rate window (not transaction-clock prediction) |
| Movement | invalid movement cancellation, rolling speed budget, vertical anomaly alerts and normal-ground prediction using input bits, yaw, attributes and collision shapes |
| Water/Lava | separate swimming and lava movement envelopes using fluid drag, gravity, look-pitch, water movement efficiency and sprint variants |
| Elytra | dedicated glide lift/dive/turn model with an external firework-boost compensation window |
| PacketOrder | keep-alive sequencing, acknowledged block-update/unload queue, dig start/cancel/finish target consistency and destroy-direction tracking |
| Combat | self-interact guard, ray-traced reach check, attack CPS and animation-event swing CPS |
| Scaffolding | place cursor/face validation, placement reach and rapid-place alert |
| Breaking | rapid block-break event alert and start/finish digging interval check (FastBreak alert-only) |
| Chat | chat-rate alert and flood cancellation |
| Sprint | sprint-toggle rate tracking |
| NoFall | ground claims cross-checked against the player's current-position AABB and Pumpkin block collision shapes; two consecutive unsupported claims required before cancelling |

Bedrock/Geyser packets are tracked for packet-flood protection but excluded from Java-specific checks.

## Build

The plugin pins the released Pumpkin source commit
`eda69440e6369c5f8a05c3f69fc809c40dab93a6` (`pumpkin-plugin-api 0.2.2+26.3-26.60`).
Important version detail: that release's SDK generates bindings from
`pumpkin-plugin-wit/v0.1`; the newer `v0.2` schema present on Pumpkin's current branch is not
the ABI selected by this pinned release.

Requirements: Rust 1.97+ and the WASI Preview 2 target.

```sh
rustup target add wasm32-wasip2

# Host-side unit tests for the platform-independent state/threshold helpers.
cargo test --target x86_64-unknown-linux-gnu

# Build the Pumpkin component.
cargo build --release
```

The generated component is
`target/wasm32-wasip2/release/lightninggrim_pumpkin.wasm`.

## Remaining port work

The current milestone is not complete GrimAC parity. The following original subsystems still need
dedicated Rust implementations and compatibility testing:

- **Movement prediction:** ordinary ground, water, lava and an initial elytra model are present.
  Full vanilla physics still needs webs, ladders, slime/honey, vehicles, effects, version-specific
  movement transforms, 0.03 tick handling, potion and depth-strider history, uncertainty/knockback,
  and setback/rewind.
- **World replication and latency compensation:** full per-player chunk palettes/entity snapshots,
  delayed multi-block/chunk updates, transaction clocks, knockback/explosion tracking and inventory
  state. The current release exposes block update/unload packets and keep-alives, which are queued
  until their acknowledgement; it does not expose a typed chunk-data clientbound variant, so full
  chunk palette replication and historical collision reconstruction are still missing.
- **Combat:** complete Reach/Hitboxes/WallHit/EntityPierce/MultiInteract family using historical
  hitboxes and latency-compensated entity state.
- **Packet checks:** remaining BadPackets A-Z, PacketOrder A-P, transaction sequencing, protocol
  state transitions, duplicate and multi-action checks.
- **Breaking/placing/inventory:** FastBreak, NoSwing, InvalidBreak, multi-break, fabricated/far/rotation
  place, ghost blocks and all inventory compensation checks.
- **Elytra, vehicle, sprint, NoSlow, NoFall, aim and timer:** full per-client prediction and state
  machines, not just event-rate heuristics.
- **Configuration and punishment parity:** Grim's config schema, violation decay, exemptions,
  setbacks, command/API integration, alert routing and punishment manager.

These checks are deliberately conservative where Pumpkin's current API does not expose Grim's
historical packet, block and entity replica. The current build logs violations but does not silently
ban players or claim that all false positives have been eliminated. Test on a staging server before
production use.
