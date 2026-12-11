# LightningGrim — PumpkinMC adapter (experimental)

This directory contains a separate Rust/WebAssembly plugin for PumpkinMC. It does not replace
or alter the existing Bukkit/Paper/Folia/Fabric modules.

## Current implementation

The first porting step is intentionally small and conservative:

- listens to Pumpkin's blocking `PlayerMoveEvent`;
- cancels movement updates containing NaN/infinite coordinates;
- cancels coordinates outside the conservative world-coordinate safety bound;
- cancels a single move event that jumps more than 32 blocks horizontally or vertically;
- rate-limits duplicate alerts per player and clears that state on disconnect.

The check does **not** automatically ban or kick players.

## Build

The plugin is pinned to Pumpkin `0.2.2+26.3-26.60` (WIT plugin ABI v0.2) by commit SHA.
This is deliberate: the published crates.io `pumpkin-plugin-api 0.2.1` package still contains
the older v0.1 API, while the pinned Pumpkin release exposes the v0.2 event model.

Requirements: Rust 1.97 or newer and the WASI Preview 2 target.

```sh
rustup target add wasm32-wasip2

# Run the pure movement-check unit tests on the host.
cargo test --target x86_64-unknown-linux-gnu

# Build the Pumpkin component.
cargo build --release
```

The generated component is:

```
target/wasm32-wasip2/release/lightninggrim_pumpkin.wasm
```

Copy that `.wasm` component into the Pumpkin server's plugin directory. Make sure plugin loading
is enabled in `pumpkin.toml` and grant any requested permissions; this plugin currently requests
none.

## Important limitations

This is a working integration scaffold, **not a full GrimAC port**. The original Grim core is Java
and relies on PacketEvents, Netty, version translation, replicated world state, and a detailed
client-physics prediction engine. Those systems are not available inside a Pumpkin WASM plugin as
drop-in Java libraries.

The current adapter does not yet implement Grim's Speed/Fly prediction, collision simulation,
Reach/KillAura, AutoClicker, packet-order analysis, velocity compensation, or inventory
compensation. Those require separate Rust implementations using Pumpkin's packet, player, world,
and entity APIs. The 32-block threshold is intentionally conservative and should be tested on a
staging server before production use.
