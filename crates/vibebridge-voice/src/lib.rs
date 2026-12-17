//! Pure-Rust full-duplex voice layer for VibeBridge (`S6`).
//!
//! Keeps all voice state machines, hardware compute scanning, `0600` credential onboarding,
//! PipeWire/ALSA audio transport, and pluggable WebSocket/local engines cleanly modularized.

pub mod audio;
pub mod denoise;
pub mod duplex;
pub mod engine;
pub mod env;
pub mod gemini_live;
pub mod hardware;
pub mod local_cascade;
pub mod realtime_ws;
