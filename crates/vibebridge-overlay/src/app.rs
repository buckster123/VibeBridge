//! Frameless transparent always-on-top `eframe` floating orb & expandable Boomer Control Drawer.

use crate::shader_widget::{OrbWgpuPipeline, paint_orb};
use crate::state::{OverlayAction, OverlayPhase, OverlaySnapshot};
use anyhow::Result;
use eframe::egui::{
    self, Align, Color32, CornerRadius, Frame, Key, Layout, Margin, RichText, Sense, Stroke, Vec2,
    ViewportBuilder, ViewportCommand, WindowLevel,
};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use vibebridge_core::config::ProxyMode;

const ORB_COMPACT_SIZE: Vec2 = Vec2::new(118.0, 118.0);
const ORB_TOAST_SIZE: Vec2 = Vec2::new(372.0, 118.0);
const DRAWER_EXPANDED_SIZE: Vec2 = Vec2::new(372.0, 540.0);
const MIRROR_TOAST_DURATION: Duration = Duration::from_secs(7);

/// Startup configuration for the floating overlay window.
#[derive(Debug, Clone)]
pub struct OverlayLaunchConfig {
    /// Start with the 60fps WGSL shader orb enabled (`false` = zero-GPU vector orb).
    pub shader_enabled: bool,
    /// Open directly into the expanded Boomer Control Drawer instead of compact orb.
    pub start_expanded: bool,
    /// Open directly onto the `⚙ Setup` onboarding tab (`vibebridge setup --gui`).
    pub start_in_setup: bool,
    /// Automatically expand drawer on orb hover (also toggleable live inside the drawer).
    pub hover_expand: bool,
    /// Keep window pinned above all other desktop apps.
    pub always_on_top: bool,
    /// Window title (visible in taskbar/switcher).
    pub title: String,
}

impl Default for OverlayLaunchConfig {
    fn default() -> Self {
        Self {
            shader_enabled: true,
            start_expanded: false,
            start_in_setup: false,
            hover_expand: false,
            always_on_top: true,
            title: "VibeBridge Voice".into(),
        }
    }
}

/// Interactive floating overlay app implementing `eframe::App`.
pub struct VibeBridgeOverlayApp {
    snapshot: Arc<Mutex<OverlaySnapshot>>,
    action_tx: mpsc::Sender<OverlayAction>,
    shader_enabled: bool,
    has_wgpu_pipeline: bool,
    expanded: bool,
    pinned_open: bool,
    hover_expand: bool,
    show_setup_tab: bool,
    start_time: Instant,
    hover_level: f32,
    hover_since: Option<Instant>,
    last_window_size: Vec2,
    last_mirror_rev: u64,
    mirror_toast_until: Option<Instant>,
    last_flash_rev: u64,
    flash_until: Option<Instant>,
    prompt_draft: String,
    gemini_key_draft: String,
    xai_key_draft: String,
    quit_sent: bool,
}

impl VibeBridgeOverlayApp {
    /// Constructs the app and registers the WGSL orb pipeline if `wgpu` render state is available.
    #[must_use]
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        snapshot: Arc<Mutex<OverlaySnapshot>>,
        action_tx: mpsc::Sender<OverlayAction>,
        config: OverlayLaunchConfig,
    ) -> Self {
        let has_wgpu_pipeline = if let Some(render_state) = cc.wgpu_render_state.as_ref() {
            OrbWgpuPipeline::register(render_state);
            true
        } else {
            false
        };

        configure_dark_glass_theme(&cc.egui_ctx);

        let start_expanded = config.start_expanded || config.start_in_setup;
        let initial_size = if start_expanded {
            DRAWER_EXPANDED_SIZE
        } else {
            ORB_COMPACT_SIZE
        };

        Self {
            snapshot,
            action_tx,
            shader_enabled: config.shader_enabled,
            has_wgpu_pipeline,
            expanded: start_expanded,
            pinned_open: start_expanded,
            hover_expand: config.hover_expand,
            show_setup_tab: config.start_in_setup,
            start_time: Instant::now(),
            hover_level: 0.0,
            hover_since: None,
            last_window_size: initial_size,
            last_mirror_rev: 0,
            mirror_toast_until: None,
            last_flash_rev: 0,
            flash_until: None,
            prompt_draft: String::new(),
            gemini_key_draft: String::new(),
            xai_key_draft: String::new(),
            quit_sent: false,
        }
    }

    fn send_action(&mut self, action: OverlayAction) {
        if matches!(action, OverlayAction::Quit) {
            self.quit_sent = true;
        }
        let _ = self.action_tx.try_send(action);
    }

    fn sync_window_size(&mut self, ctx: &egui::Context, target: Vec2) {
        if (self.last_window_size.x - target.x).abs() > 1.0
            || (self.last_window_size.y - target.y).abs() > 1.0
        {
            self.last_window_size = target;
            ctx.send_viewport_cmd(ViewportCommand::InnerSize(target));
        }
    }

    fn handle_global_hotkeys(&mut self, ctx: &egui::Context) {
        // Skip global single-letter hotkeys while typing inside the quick-prompt TextEdit!
        if ctx.wants_keyboard_input() {
            return;
        }
        ctx.input(|i| {
            if i.key_pressed(Key::Space) {
                let _ = self.action_tx.try_send(OverlayAction::SpaceInterruptOrMute);
            } else if i.key_pressed(Key::Enter) {
                let _ = self.action_tx.try_send(OverlayAction::EnterDispatchNow);
            } else if i.key_pressed(Key::Escape) {
                let _ = self.action_tx.try_send(OverlayAction::EscCancelAll);
            } else if i.key_pressed(Key::U) {
                let _ = self.action_tx.try_send(OverlayAction::UndoCheckpoint);
            } else if i.key_pressed(Key::M) {
                let _ = self.action_tx.try_send(OverlayAction::CycleMode);
            } else if i.key_pressed(Key::Y) {
                let _ = self.action_tx.try_send(OverlayAction::ApprovePermission);
            } else if i.key_pressed(Key::N) {
                let _ = self.action_tx.try_send(OverlayAction::DenyPermission);
            }
        });
    }
}

impl eframe::App for VibeBridgeOverlayApp {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        // Pure transparent clear so the floating orb has zero boxy desktop border!
        [0.0, 0.0, 0.0, 0.0]
    }

    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let now = Instant::now();
        let snap = self.snapshot.lock().map(|g| g.clone()).unwrap_or_default();

        if snap.session_ended {
            ctx.send_viewport_cmd(ViewportCommand::Close);
            return;
        }

        if snap.mirror_revision != self.last_mirror_rev {
            self.last_mirror_rev = snap.mirror_revision;
            if !snap.last_live_mirror.is_empty() {
                self.mirror_toast_until = Some(now + MIRROR_TOAST_DURATION);
            }
        }
        if snap.flash_revision != self.last_flash_rev {
            self.last_flash_rev = snap.flash_revision;
            self.flash_until = Some(now + Duration::from_millis(420));
        }

        // Auto-expand immediately if the coding worker needs interactive permission!
        if snap.pending_permission.is_some() && !self.expanded {
            self.expanded = true;
        }

        self.handle_global_hotkeys(ctx);

        let toast_active = self.mirror_toast_until.is_some_and(|until| now < until)
            && !snap.last_live_mirror.is_empty();
        let flash = self
            .flash_until
            .map(|until| {
                if now >= until {
                    0.0
                } else {
                    (until - now).as_secs_f32() / 0.42
                }
            })
            .unwrap_or(0.0);

        let target_size = if self.expanded {
            DRAWER_EXPANDED_SIZE
        } else if toast_active {
            ORB_TOAST_SIZE
        } else {
            ORB_COMPACT_SIZE
        };
        self.sync_window_size(ctx, target_size);

        let time_secs = self.start_time.elapsed().as_secs_f32();
        let [ar, ag, ab] = snap.phase.accent_rgb();
        let accent = Color32::from_rgb(ar, ag, ab);

        egui::CentralPanel::default()
            .frame(Frame::NONE.fill(Color32::TRANSPARENT))
            .show(ctx, |ui| {
                if !self.expanded {
                    self.render_compact_orb(ui, ctx, &snap, time_secs, flash, toast_active, accent);
                } else {
                    self.render_boomer_drawer(ui, ctx, &snap, time_secs, flash, accent);
                }
            });

        // 60fps while voice/shader/toast is active; calm 20fps when quietly idle to save battery!
        let active_motion = snap.phase != OverlayPhase::Idle
            || snap.mic_rms_smooth > 0.03
            || snap.coach_rms_smooth > 0.02
            || flash > 0.0
            || self.hover_level > 0.02;
        let delay = if active_motion {
            Duration::from_millis(16)
        } else {
            Duration::from_millis(50)
        };
        ctx.request_repaint_after(delay);
    }

    fn on_exit(&mut self) {
        if !self.quit_sent {
            self.send_action(OverlayAction::Quit);
        }
    }
}

impl VibeBridgeOverlayApp {
    #[allow(clippy::too_many_arguments)]
    fn render_compact_orb(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        snap: &OverlaySnapshot,
        time_secs: f32,
        flash: f32,
        toast_active: bool,
        accent: Color32,
    ) {
        ui.horizontal_centered(|ui| {
            ui.spacing_mut().item_spacing = Vec2::new(8.0, 0.0);

            let (orb_rect, orb_resp) =
                ui.allocate_exact_size(Vec2::splat(112.0), Sense::click_and_drag());

            let is_hovered = orb_resp.hovered();
            let target_hover = if is_hovered { 1.0 } else { 0.0 };
            self.hover_level += (target_hover - self.hover_level) * 0.22;

            // Smooth drag-anywhere on the orb (native Wayland + X11 window move!)
            if orb_resp.drag_started_by(egui::PointerButton::Primary) {
                self.hover_since = None;
                ctx.send_viewport_cmd(ViewportCommand::StartDrag);
            }

            // Click or right-click opens the Boomer Control Drawer!
            if orb_resp.clicked() || orb_resp.secondary_clicked() {
                self.expanded = true;
                self.hover_since = None;
            } else if self.hover_expand && is_hovered && !orb_resp.dragged() {
                let started = *self.hover_since.get_or_insert_with(Instant::now);
                if started.elapsed() >= Duration::from_millis(220) {
                    self.expanded = true;
                    self.hover_since = None;
                }
            } else if !is_hovered {
                self.hover_since = None;
            }

            paint_orb(
                ui,
                orb_rect,
                snap,
                time_secs,
                self.hover_level,
                flash,
                self.shader_enabled,
                self.has_wgpu_pipeline,
            );

            // Crisp floating phase micro-pill tucked along the bottom rim of the orb
            let badge_pos = egui::pos2(orb_rect.center().x, orb_rect.bottom() - 12.0);
            let badge_text = if snap.mic_muted {
                "MUTED"
            } else {
                snap.phase.label()
            };
            ui.painter().rect_filled(
                egui::Rect::from_center_size(badge_pos, Vec2::new(66.0, 16.0)),
                CornerRadius::same(8),
                Color32::from_rgba_unmultiplied(12, 15, 24, 215),
            );
            ui.painter().text(
                badge_pos,
                egui::Align2::CENTER_CENTER,
                badge_text,
                egui::FontId::proportional(9.5),
                if snap.mic_muted {
                    Color32::from_rgb(175, 182, 198)
                } else {
                    accent
                },
            );

            // Transient frosted-glass 1-line Live Mirror toast right next to the orb!
            if toast_active {
                Frame::NONE
                    .fill(Color32::from_rgba_unmultiplied(15, 19, 30, 234))
                    .stroke(Stroke::new(1.2_f32, accent.gamma_multiply(0.75)))
                    .corner_radius(CornerRadius::same(14))
                    .inner_margin(Margin::symmetric(12, 10))
                    .show(ui, |ui| {
                        ui.set_width(226.0);
                        ui.set_max_height(96.0);
                        ui.label(
                            RichText::new("🪞 LIVE MIRROR")
                                .size(10.0)
                                .strong()
                                .color(accent),
                        );
                        ui.add_space(2.0);
                        ui.label(
                            RichText::new(&snap.last_live_mirror)
                                .size(12.5)
                                .color(Color32::from_rgb(236, 242, 255)),
                        );
                    });
            }
        });
    }

    fn render_boomer_drawer(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        snap: &OverlaySnapshot,
        time_secs: f32,
        flash: f32,
        accent: Color32,
    ) {
        let card_frame = Frame::NONE
            .fill(Color32::from_rgba_unmultiplied(14, 17, 27, 242))
            .stroke(Stroke::new(1.4_f32, accent.gamma_multiply(0.65)))
            .corner_radius(CornerRadius::same(18))
            .inner_margin(Margin::same(14));

        let card_resp = card_frame.show(ui, |ui| {
            ui.set_width(340.0);

            // ── 1. Header: Draggable mini-orb + live telemetry + Pin/Hover/Shader/Collapse ──
            ui.horizontal(|ui| {
                let (mini_rect, mini_resp) =
                    ui.allocate_exact_size(Vec2::splat(56.0), Sense::click_and_drag());
                if mini_resp.drag_started_by(egui::PointerButton::Primary) {
                    ctx.send_viewport_cmd(ViewportCommand::StartDrag);
                }
                if mini_resp.clicked() {
                    self.expanded = false;
                    self.pinned_open = false;
                }
                paint_orb(
                    ui,
                    mini_rect,
                    snap,
                    time_secs,
                    if mini_resp.hovered() { 1.0 } else { 0.2 },
                    flash,
                    self.shader_enabled,
                    self.has_wgpu_pipeline,
                );

                ui.vertical(|ui| {
                    // Drag handle on title text too!
                    let title_resp = ui.add(
                        egui::Label::new(
                            RichText::new("🪞 VibeBridge")
                                .size(15.0)
                                .strong()
                                .color(Color32::from_rgb(242, 246, 255)),
                        )
                        .sense(Sense::drag()),
                    );
                    if title_resp.drag_started_by(egui::PointerButton::Primary) {
                        ctx.send_viewport_cmd(ViewportCommand::StartDrag);
                    }
                    ui.label(
                        RichText::new(&snap.lane_label)
                            .size(11.0)
                            .color(Color32::from_rgb(156, 170, 198)),
                    );
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(snap.phase.label())
                                .size(10.5)
                                .strong()
                                .color(accent),
                        );
                        ui.label(
                            RichText::new(format!(
                                "{:.0} dB · vad {:.0}%",
                                snap.mic_dbfs,
                                snap.vad_prob * 100.0
                            ))
                            .size(10.5)
                            .color(Color32::from_rgb(138, 152, 178)),
                        );
                    });
                });

                ui.with_layout(Layout::right_to_left(Align::TOP), |ui| {
                    if ui
                        .small_button("—")
                        .on_hover_text("Collapse back to floating orb")
                        .clicked()
                    {
                        self.expanded = false;
                        self.pinned_open = false;
                    }
                    let pin_label = if self.pinned_open { "📌" } else { "📍" };
                    if ui
                        .selectable_label(self.pinned_open, pin_label)
                        .on_hover_text("Pin panel open")
                        .clicked()
                    {
                        self.pinned_open = !self.pinned_open;
                    }
                    if ui
                        .selectable_label(self.show_setup_tab, "⚙")
                        .on_hover_text("Boomer Setup: API keys, mic health, Zed & desktop launcher")
                        .clicked()
                    {
                        self.show_setup_tab = !self.show_setup_tab;
                    }
                });
            });

            ui.add_space(6.0);

            if self.show_setup_tab {
                egui::ScrollArea::vertical()
                    .max_height(412.0)
                    .show(ui, |ui| {
                        self.render_setup_tab(ui, snap, accent);
                    });
                ui.add_space(8.0);
            } else {
                // ── 2. Inline Worker Permission Card (highest priority when active!) ──
            if let Some(ref title) = snap.pending_permission {
                Frame::NONE
                    .fill(Color32::from_rgba_unmultiplied(68, 46, 12, 230))
                    .stroke(Stroke::new(1.2_f32, Color32::from_rgb(255, 196, 64)))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::same(10))
                    .show(ui, |ui| {
                        ui.label(
                            RichText::new(format!("🔐 Worker requests: {title}"))
                                .size(12.0)
                                .strong()
                                .color(Color32::from_rgb(255, 236, 179)),
                        );
                        ui.add_space(6.0);
                        ui.columns(2, |cols| {
                            if cols[0]
                                .add_sized(
                                    Vec2::new(cols[0].available_width(), 30.0),
                                    egui::Button::new(
                                        RichText::new("✓ Allow [y]")
                                            .strong()
                                            .color(Color32::from_rgb(14, 24, 18)),
                                    )
                                    .fill(Color32::from_rgb(74, 222, 128)),
                                )
                                .clicked()
                            {
                                self.send_action(OverlayAction::ApprovePermission);
                            }
                            if cols[1]
                                .add_sized(
                                    Vec2::new(cols[1].available_width(), 30.0),
                                    egui::Button::new(
                                        RichText::new("✕ Deny [n]")
                                            .strong()
                                            .color(Color32::WHITE),
                                    )
                                    .fill(Color32::from_rgb(220, 62, 82)),
                                )
                                .clicked()
                            {
                                self.send_action(OverlayAction::DenyPermission);
                            }
                        });
                    });
                ui.add_space(8.0);
            }

            // ── 3. Staging Grace Countdown Bar (when active) ──
            if let Some(ref staged) = snap.staging_text
                && snap.staging_remaining_ms > 0
            {
                Frame::NONE
                    .fill(Color32::from_rgba_unmultiplied(54, 40, 14, 210))
                    .stroke(Stroke::new(1.0_f32, Color32::from_rgb(255, 188, 66)))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::same(8))
                    .show(ui, |ui| {
                        ui.label(
                            RichText::new(format!(
                                "⏳ Sending in {}ms (speak to amend/cancel):",
                                snap.staging_remaining_ms
                            ))
                            .size(10.5)
                            .color(Color32::from_rgb(255, 214, 112)),
                        );
                        ui.label(
                            RichText::new(staged)
                                .size(12.0)
                                .color(Color32::from_rgb(250, 245, 232)),
                        );
                    });
                ui.add_space(6.0);
            }

            // ── 4. Big 2×2 Boomer Action Buttons (exact 1:1 parity with TUI hotkeys!) ──
            let space_label = if snap.speaker_active {
                "🔇 Cut Coach  [Space]"
            } else if snap.mic_muted {
                "🎙️ Unmute Mic  [Space]"
            } else {
                "🎙️ Mute Mic  [Space]"
            };
            let space_fill = if snap.speaker_active {
                Color32::from_rgb(196, 68, 92)
            } else if snap.mic_muted {
                Color32::from_rgb(56, 132, 204)
            } else {
                Color32::from_rgb(30, 38, 56)
            };

            ui.columns(2, |cols| {
                if cols[0]
                    .add_sized(
                        Vec2::new(cols[0].available_width(), 36.0),
                        egui::Button::new(RichText::new(space_label).size(12.0).strong())
                            .fill(space_fill)
                            .corner_radius(CornerRadius::same(10)),
                    )
                    .clicked()
                {
                    self.send_action(OverlayAction::SpaceInterruptOrMute);
                }
                if cols[1]
                    .add_sized(
                        Vec2::new(cols[1].available_width(), 36.0),
                        egui::Button::new(RichText::new("🚀 Send Now  [Enter]").size(12.0).strong())
                            .fill(Color32::from_rgb(32, 62, 78))
                            .corner_radius(CornerRadius::same(10)),
                    )
                    .clicked()
                {
                    self.send_action(OverlayAction::EnterDispatchNow);
                }
            });
            ui.add_space(6.0);
            ui.columns(2, |cols| {
                let stop_fill = if snap.worker_busy {
                    Color32::from_rgb(186, 46, 66)
                } else {
                    Color32::from_rgb(48, 28, 38)
                };
                if cols[0]
                    .add_sized(
                        Vec2::new(cols[0].available_width(), 36.0),
                        egui::Button::new(RichText::new("🛑 Stop Worker  [Esc]").size(12.0).strong())
                            .fill(stop_fill)
                            .corner_radius(CornerRadius::same(10)),
                    )
                    .clicked()
                {
                    self.send_action(OverlayAction::EscCancelAll);
                }
                if cols[1]
                    .add_sized(
                        Vec2::new(cols[1].available_width(), 36.0),
                        egui::Button::new(RichText::new("⏪ Undo  [u]").size(12.0).strong())
                            .fill(Color32::from_rgb(56, 44, 24))
                            .corner_radius(CornerRadius::same(10)),
                    )
                    .clicked()
                {
                    self.send_action(OverlayAction::UndoCheckpoint);
                }
            });

            ui.add_space(10.0);

            // ── 5. Mode Switcher (Coach | Ghost | Direct) ──
            ui.columns(3, |cols| {
                for (idx, (mode, label)) in [
                    (ProxyMode::Coach, "🪞 Coach"),
                    (ProxyMode::Ghost, "👻 Ghost"),
                    (ProxyMode::Direct, "⚡ Direct"),
                ]
                .into_iter()
                .enumerate()
                {
                    let selected = snap.mode == mode;
                    let fill = if selected {
                        accent.gamma_multiply(0.32)
                    } else {
                        Color32::from_rgb(24, 29, 44)
                    };
                    let stroke = if selected {
                        Stroke::new(1.2_f32, accent)
                    } else {
                        Stroke::new(1.0_f32, Color32::from_rgb(44, 52, 74))
                    };
                    if cols[idx]
                        .add_sized(
                            Vec2::new(cols[idx].available_width(), 28.0),
                            egui::Button::new(RichText::new(label).size(11.5).strong())
                                .fill(fill)
                                .stroke(stroke)
                                .corner_radius(CornerRadius::same(8)),
                        )
                        .clicked()
                    {
                        self.send_action(OverlayAction::SetMode(mode));
                    }
                }
            });

            ui.add_space(10.0);

            // ── 6. Live Mirror & Conversation Box ──
            Frame::NONE
                .fill(Color32::from_rgba_unmultiplied(10, 12, 20, 210))
                .stroke(Stroke::new(1.0_f32, Color32::from_rgb(36, 44, 64)))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::same(10))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.set_min_height(108.0);
                    egui::ScrollArea::vertical()
                        .max_height(120.0)
                        .stick_to_bottom(true)
                        .show(ui, |ui| {
                            if !snap.last_live_mirror.is_empty() {
                                ui.label(
                                    RichText::new(format!("🪞 {}", snap.last_live_mirror))
                                        .size(12.0)
                                        .strong()
                                        .color(accent),
                                );
                                ui.add_space(4.0);
                            }
                            if !snap.last_user_text.is_empty() {
                                ui.label(
                                    RichText::new(format!("🗣️ {}", snap.last_user_text))
                                        .size(11.5)
                                        .color(Color32::from_rgb(224, 232, 248)),
                                );
                            }
                            if !snap.last_coach_text.is_empty() {
                                ui.label(
                                    RichText::new(format!("🔊 {}", snap.last_coach_text))
                                        .size(11.5)
                                        .color(Color32::from_rgb(156, 238, 224)),
                                );
                            }
                            if !snap.last_worker_tool.is_empty() {
                                ui.label(
                                    RichText::new(format!("⚙️ {}", snap.last_worker_tool))
                                        .size(11.0)
                                        .color(Color32::from_rgb(132, 224, 168)),
                                );
                            }
                            if snap.last_live_mirror.is_empty()
                                && snap.last_user_text.is_empty()
                                && snap.last_coach_text.is_empty()
                            {
                                ui.label(
                                    RichText::new(&snap.status_line)
                                        .size(11.5)
                                        .color(Color32::from_rgb(148, 160, 186)),
                                );
                            }
                        });
                });

            ui.add_space(8.0);

            // ── 7. Hybrid Quick-Type Input ──
            ui.horizontal(|ui| {
                let edit = ui.add_sized(
                    Vec2::new(264.0, 28.0),
                    egui::TextEdit::singleline(&mut self.prompt_draft)
                        .hint_text("⌨️ Type prompt or /undo, /peek..."),
                );
                let submit_enter = edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                let submit_btn = ui
                    .add_sized(
                        Vec2::new(66.0, 28.0),
                        egui::Button::new(RichText::new("Send").size(12.0).strong())
                            .fill(Color32::from_rgb(42, 68, 112))
                            .corner_radius(CornerRadius::same(8)),
                    )
                    .clicked();

                if (submit_enter || submit_btn) && !self.prompt_draft.trim().is_empty() {
                    let msg = self.prompt_draft.trim().to_string();
                    self.prompt_draft.clear();
                    self.send_action(OverlayAction::TypedPrompt(msg));
                }
            });

            ui.add_space(8.0);
            } // end Controls tab

            // ── 8. Visual & Audio Settings Footer + Quit ──
            ui.horizontal(|ui| {
                let shader_label = if self.shader_enabled {
                    "✨ Shader: ON"
                } else {
                    "✨ Shader: OFF"
                };
                if ui
                    .selectable_label(self.shader_enabled, RichText::new(shader_label).size(10.5))
                    .on_hover_text("Toggle 60fps WGSL GPU orb vs zero-GPU vector fallback")
                    .clicked()
                {
                    self.shader_enabled = !self.shader_enabled;
                }

                let audio_label = if snap.headphones {
                    "🎧 Open"
                } else {
                    "🔊 Guard"
                };
                if ui
                    .selectable_label(snap.headphones, RichText::new(audio_label).size(10.5))
                    .on_hover_text(
                        "Toggle Headphones (open simultaneous talk-over) vs Speakers (bare-laptop echo guard)",
                    )
                    .clicked()
                {
                    self.send_action(OverlayAction::ToggleHeadphones);
                }

                if ui
                    .selectable_label(self.hover_expand, RichText::new("🖱 Hover").size(10.5))
                    .on_hover_text("Auto-expand drawer when hovering over the compact orb")
                    .clicked()
                {
                    self.hover_expand = !self.hover_expand;
                }

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .add(
                            egui::Button::new(
                                RichText::new("Quit")
                                    .size(10.5)
                                    .color(Color32::from_rgb(255, 148, 160)),
                            )
                            .fill(Color32::from_rgb(46, 22, 30)),
                        )
                        .clicked()
                    {
                        self.send_action(OverlayAction::Quit);
                        ctx.send_viewport_cmd(ViewportCommand::Close);
                    }
                });
            });
        });

        // If Hover-Expand is enabled and user is NOT pinned open, collapse smoothly when pointer leaves card!
        if self.hover_expand
            && !self.pinned_open
            && !self.show_setup_tab
            && snap.pending_permission.is_none()
            && !ctx.wants_keyboard_input()
            && !card_resp.response.contains_pointer()
        {
            // Collapse gently on leave when no pointer is inside viewport.
            if ctx.input(|i| i.pointer.hover_pos().is_none()) {
                self.expanded = false;
            }
        }
    }

    fn render_setup_tab(&mut self, ui: &mut egui::Ui, snap: &OverlaySnapshot, accent: Color32) {
        let setup = &snap.setup;

        // 1. Detected Harnesses & Mic Health Card
        Frame::NONE
            .fill(Color32::from_rgba_unmultiplied(10, 13, 22, 220))
            .stroke(Stroke::new(1.0_f32, Color32::from_rgb(38, 46, 68)))
            .corner_radius(CornerRadius::same(10))
            .inner_margin(Margin::same(10))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(
                    RichText::new("🩺 Environment & Harnesses")
                        .size(11.5)
                        .strong()
                        .color(accent),
                );
                ui.add_space(4.0);
                if setup.harnesses.is_empty() {
                    ui.label(
                        RichText::new("Scanning installed coding agents...")
                            .size(11.0)
                            .color(Color32::from_rgb(156, 170, 196)),
                    );
                } else {
                    for (name, installed) in setup.harnesses.iter().take(4) {
                        let icon = if *installed { "✅" } else { "○" };
                        let col = if *installed {
                            Color32::from_rgb(136, 238, 172)
                        } else {
                            Color32::from_rgb(112, 122, 146)
                        };
                        ui.label(
                            RichText::new(format!("{icon} {name}"))
                                .size(11.0)
                                .color(col),
                        );
                    }
                }
                if !setup.mic_health.is_empty() {
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(format!("🎤 {}", setup.mic_health))
                            .size(10.5)
                            .color(Color32::from_rgb(196, 210, 234)),
                    );
                }
                if !setup.recommended_lane.is_empty() {
                    ui.label(
                        RichText::new(format!("⚡ Best lane: {}", setup.recommended_lane))
                            .size(10.5)
                            .color(Color32::from_rgb(156, 222, 248)),
                    );
                }
            });

        ui.add_space(8.0);

        // 2. Voice API Keys (saved strictly chmod 0600 to ~/.config/vibebridge/env!)
        Frame::NONE
            .fill(Color32::from_rgba_unmultiplied(10, 13, 22, 220))
            .stroke(Stroke::new(1.0_f32, Color32::from_rgb(38, 46, 68)))
            .corner_radius(CornerRadius::same(10))
            .inner_margin(Margin::same(10))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(
                    RichText::new("🔑 Voice Keys (saved private chmod 0600)")
                        .size(11.5)
                        .strong()
                        .color(Color32::from_rgb(236, 242, 255)),
                );
                ui.add_space(4.0);

                // Google Gemini Live (Default)
                let gem_badge = if setup.has_gemini_key {
                    "Google Gemini Live ✅ (aistudio.google.com/apikey)"
                } else {
                    "Google Gemini Live — Recommended (aistudio.google.com/apikey)"
                };
                ui.label(
                    RichText::new(gem_badge)
                        .size(10.5)
                        .color(Color32::from_rgb(176, 204, 244)),
                );
                ui.horizontal(|ui| {
                    ui.add_sized(
                        Vec2::new(244.0, 26.0),
                        egui::TextEdit::singleline(&mut self.gemini_key_draft)
                            .password(true)
                            .hint_text("Paste GEMINI_API_KEY..."),
                    );
                    if ui
                        .add_sized(
                            Vec2::new(66.0, 26.0),
                            egui::Button::new(RichText::new("Save").size(11.5).strong())
                                .fill(Color32::from_rgb(38, 92, 136))
                                .corner_radius(CornerRadius::same(7)),
                        )
                        .clicked()
                        && !self.gemini_key_draft.trim().is_empty()
                    {
                        let val = self.gemini_key_draft.trim().to_string();
                        self.gemini_key_draft.clear();
                        self.send_action(OverlayAction::SaveApiKey {
                            env_key: "GEMINI_API_KEY".into(),
                            value: val,
                        });
                    }
                });

                ui.add_space(6.0);

                // xAI Grok Voice (Alt)
                let xai_badge = if setup.has_xai_key {
                    "xAI Grok Voice ✅ (console.x.ai)"
                } else {
                    "xAI Grok Voice — Alt (console.x.ai)"
                };
                ui.label(
                    RichText::new(xai_badge)
                        .size(10.5)
                        .color(Color32::from_rgb(176, 190, 220)),
                );
                ui.horizontal(|ui| {
                    ui.add_sized(
                        Vec2::new(244.0, 26.0),
                        egui::TextEdit::singleline(&mut self.xai_key_draft)
                            .password(true)
                            .hint_text("Paste XAI_API_KEY..."),
                    );
                    if ui
                        .add_sized(
                            Vec2::new(66.0, 26.0),
                            egui::Button::new(RichText::new("Save").size(11.5).strong())
                                .fill(Color32::from_rgb(56, 48, 96))
                                .corner_radius(CornerRadius::same(7)),
                        )
                        .clicked()
                        && !self.xai_key_draft.trim().is_empty()
                    {
                        let val = self.xai_key_draft.trim().to_string();
                        self.xai_key_draft.clear();
                        self.send_action(OverlayAction::SaveApiKey {
                            env_key: "XAI_API_KEY".into(),
                            value: val,
                        });
                    }
                });
            });

        ui.add_space(8.0);

        // 3. One-Click Boomer Integrations (Zed + Linux App Menu Icon)
        ui.columns(2, |cols| {
            let zed_label = if setup.zed_detected {
                "🔌 Wire into Zed"
            } else {
                "🔌 Write Zed Config"
            };
            if cols[0]
                .add_sized(
                    Vec2::new(cols[0].available_width(), 32.0),
                    egui::Button::new(RichText::new(zed_label).size(11.5).strong())
                        .fill(Color32::from_rgb(34, 66, 78))
                        .corner_radius(CornerRadius::same(8)),
                )
                .clicked()
            {
                self.send_action(OverlayAction::WireZed);
            }
            if cols[1]
                .add_sized(
                    Vec2::new(cols[1].available_width(), 32.0),
                    egui::Button::new(RichText::new("🖥 Add App Icon").size(11.5).strong())
                        .fill(Color32::from_rgb(44, 58, 94))
                        .corner_radius(CornerRadius::same(8)),
                )
                .clicked()
            {
                self.send_action(OverlayAction::InstallDesktopLauncher);
            }
        });

        if !setup.feedback.is_empty() {
            ui.add_space(6.0);
            ui.label(
                RichText::new(&setup.feedback)
                    .size(11.0)
                    .color(Color32::from_rgb(138, 238, 178)),
            );
        }
        if !setup.launch_hint.is_empty() {
            ui.add_space(4.0);
            ui.label(
                RichText::new(format!("Run: {}", setup.launch_hint))
                    .size(10.0)
                    .color(Color32::from_rgb(148, 162, 192)),
            );
        }
    }
}

fn configure_dark_glass_theme(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::dark();
    visuals.window_fill = Color32::TRANSPARENT;
    visuals.panel_fill = Color32::TRANSPARENT;
    visuals.widgets.noninteractive.fg_stroke =
        Stroke::new(1.0_f32, Color32::from_rgb(226, 234, 248));
    visuals.widgets.inactive.bg_fill = Color32::from_rgb(24, 30, 44);
    visuals.widgets.hovered.bg_fill = Color32::from_rgb(38, 48, 70);
    visuals.widgets.active.bg_fill = Color32::from_rgb(50, 64, 94);
    ctx.set_visuals(visuals);
}

/// Runs the native floating always-on-top `eframe` overlay on the **OS main thread**.
///
/// Blocks until the user closes the overlay or `snapshot.session_ended` becomes true.
pub fn run_overlay_native(
    snapshot: Arc<Mutex<OverlaySnapshot>>,
    action_tx: mpsc::Sender<OverlayAction>,
    config: OverlayLaunchConfig,
) -> Result<()> {
    let start_expanded = config.start_expanded || config.start_in_setup;
    let initial_size = if start_expanded {
        DRAWER_EXPANDED_SIZE
    } else {
        ORB_COMPACT_SIZE
    };

    let mut viewport = ViewportBuilder::default()
        .with_title(config.title.clone())
        .with_inner_size(initial_size)
        .with_min_inner_size(ORB_COMPACT_SIZE)
        .with_decorations(false)
        .with_transparent(true)
        .with_resizable(false)
        .with_taskbar(true);

    if config.always_on_top {
        viewport = viewport.with_window_level(WindowLevel::AlwaysOnTop);
    }

    let options = eframe::NativeOptions {
        viewport,
        renderer: eframe::Renderer::Wgpu,
        ..Default::default()
    };

    let title = config.title.clone();
    eframe::run_native(
        &title,
        options,
        Box::new(move |cc| {
            Ok(Box::new(VibeBridgeOverlayApp::new(
                cc, snapshot, action_tx, config,
            )))
        }),
    )
    .map_err(|err| anyhow::anyhow!("VibeBridge floating overlay exited with error: {err}"))
}
