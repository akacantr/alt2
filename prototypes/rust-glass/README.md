# Alt2 rust-glass prototype

This is a standalone UI experiment using [`rust-glass`](https://github.com/MasterKPG/rust-glass) 0.4.0. It is intentionally kept outside the main Cargo workspace so the existing Slint application and its dependency graph remain unchanged.

## Run

```powershell
cargo run --release --manifest-path prototypes/rust-glass/Cargo.toml
```

The sample demonstrates the GPU-rendered glass panel, adaptive material, controls, progress indicator and animated tab bar with Alt2-oriented content.

## Integration notes

`rust-glass` owns its window and event loop through `winit` and `wgpu`. It cannot currently be embedded as a Slint theme or renderer. A production migration would need to move the UI and window lifecycle to `rust-glass` while keeping the existing download/core services behind an application-state boundary. The crate is early-stage and currently requires Rust 1.90+ plus a Vulkan, DirectX 12 or Metal capable GPU.
