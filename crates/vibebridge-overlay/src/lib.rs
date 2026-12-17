//! Floating always-on-top audio-reactive WGSL shader orb and expandable Boomer Control HUD (`S7`).
//!
//! Built cleanly on `eframe` (`wgpu` + Wayland + X11) with a zero-GPU pure-`egui` vector fallback,
//! keeping GUI dependencies isolated from `vibebridge-core` and `vibebridge-voice`.

pub mod app;
pub mod shader_widget;
pub mod state;

pub use app::{OverlayLaunchConfig, VibeBridgeOverlayApp, run_overlay_native};
pub use state::{OrbUniforms, OverlayAction, OverlayPhase, OverlaySetupInfo, OverlaySnapshot};
