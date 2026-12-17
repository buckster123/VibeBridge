//! GPU WGSL liquid-mirror orb renderer (`egui_wgpu::Callback`) + zero-GPU pure-`egui` vector fallback.

use crate::state::{OrbUniforms, OverlayPhase, OverlaySnapshot};
use eframe::egui::{self, Color32, Pos2, Rect, Stroke, Vec2};
use eframe::egui_wgpu::{
    self, CallbackResources, CallbackTrait, RenderState, ScreenDescriptor, wgpu,
};
use std::borrow::Cow;

/// Embedded WGSL source for the 60fps audio-reactive liquid-mirror orb (`shaders/orb.wgsl`).
pub const ORB_WGSL_SOURCE: &str = include_str!("shaders/orb.wgsl");

/// Persistent GPU pipeline resources stored once in `egui_wgpu`'s `CallbackResources`.
pub struct OrbWgpuPipeline {
    pipeline: wgpu::RenderPipeline,
    bind_group: wgpu::BindGroup,
    uniform_buffer: wgpu::Buffer,
}

impl OrbWgpuPipeline {
    /// Compiles `orb.wgsl` and registers the pipeline inside `render_state.renderer`'s resources.
    pub fn register(render_state: &RenderState) {
        let device = &render_state.device;
        let target_format = render_state.target_format;

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("vibebridge_orb_wgsl"),
            source: wgpu::ShaderSource::Wgsl(Cow::Borrowed(ORB_WGSL_SOURCE)),
        });

        let uniform_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("vibebridge_orb_uniforms"),
            size: std::mem::size_of::<OrbUniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("vibebridge_orb_bgl"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: wgpu::BufferSize::new(
                        std::mem::size_of::<OrbUniforms>() as u64
                    ),
                },
                count: None,
            }],
        });

        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("vibebridge_orb_bg"),
            layout: &bind_group_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: uniform_buffer.as_entire_binding(),
            }],
        });

        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("vibebridge_orb_pipeline_layout"),
            bind_group_layouts: &[&bind_group_layout],
            push_constant_ranges: &[],
        });

        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("vibebridge_orb_pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                buffers: &[],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                targets: &[Some(wgpu::ColorTargetState {
                    format: target_format,
                    blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview: None,
            cache: None,
        });

        tracing::debug!(format = ?target_format, "compiled VibeBridge WGSL orb pipeline");
        render_state
            .renderer
            .write()
            .callback_resources
            .insert(Self {
                pipeline,
                bind_group,
                uniform_buffer,
            });
    }
}

/// Per-frame `egui_wgpu` paint callback uploading `OrbUniforms` and rendering the orb quad.
pub struct OrbPaintCallback {
    pub uniforms: OrbUniforms,
}

impl CallbackTrait for OrbPaintCallback {
    fn prepare(
        &self,
        _device: &wgpu::Device,
        queue: &wgpu::Queue,
        _screen_descriptor: &ScreenDescriptor,
        _egui_encoder: &mut wgpu::CommandEncoder,
        callback_resources: &mut CallbackResources,
    ) -> Vec<wgpu::CommandBuffer> {
        if let Some(res) = callback_resources.get::<OrbWgpuPipeline>() {
            queue.write_buffer(&res.uniform_buffer, 0, bytemuck::bytes_of(&self.uniforms));
        }
        Vec::new()
    }

    fn paint(
        &self,
        _info: egui::PaintCallbackInfo,
        render_pass: &mut wgpu::RenderPass<'static>,
        callback_resources: &CallbackResources,
    ) {
        if let Some(res) = callback_resources.get::<OrbWgpuPipeline>() {
            render_pass.set_pipeline(&res.pipeline);
            render_pass.set_bind_group(0, &res.bind_group, &[]);
            render_pass.draw(0..3, 0..1);
        }
    }
}

/// Renders either the 60fps WGSL shader orb (`shader_enabled == true` and wgpu active)
/// OR the lightweight zero-GPU pure-`egui` vector orb fallback.
#[allow(clippy::too_many_arguments)]
pub fn paint_orb(
    ui: &mut egui::Ui,
    rect: Rect,
    snap: &OverlaySnapshot,
    time_secs: f32,
    hover: f32,
    flash: f32,
    shader_enabled: bool,
    has_wgpu_pipeline: bool,
) {
    if shader_enabled && has_wgpu_pipeline {
        let uniforms =
            OrbUniforms::from_snapshot(snap, time_secs, rect.width(), rect.height(), hover, flash);
        let cb = egui_wgpu::Callback::new_paint_callback(rect, OrbPaintCallback { uniforms });
        ui.painter().add(cb);
    } else {
        paint_vector_orb(ui.painter(), rect, snap, time_secs, hover, flash);
    }

    // Subtle crisp center icon overlay when muted or during worker cooking so state is unmistakable!
    if snap.mic_muted {
        let c = rect.center();
        let r = rect.width().min(rect.height()) * 0.16;
        let stroke = Stroke::new(2.2_f32, Color32::from_rgba_unmultiplied(240, 244, 255, 220));
        ui.painter()
            .line_segment([c - Vec2::splat(r), c + Vec2::splat(r)], stroke);
    }
}

/// Lightweight zero-GPU pure-`egui` vector orb fallback (`--no-shader` or drawer Shader OFF).
pub fn paint_vector_orb(
    painter: &egui::Painter,
    rect: Rect,
    snap: &OverlaySnapshot,
    time_secs: f32,
    hover: f32,
    flash: f32,
) {
    let center = rect.center();
    let min_dim = rect.width().min(rect.height());
    let energy = snap
        .mic_rms_smooth
        .max(snap.coach_rms_smooth)
        .clamp(0.0, 1.0);
    let phase = if flash > 0.25 {
        OverlayPhase::Interrupting
    } else {
        snap.phase
    };
    let [r, g, b] = if snap.mic_muted {
        [105, 114, 134]
    } else {
        phase.accent_rgb()
    };

    let breath = (time_secs * 2.1).sin() * 0.025;
    let base_r = min_dim * (0.31 + breath + energy * 0.065 + hover * 0.018);

    // Outer ambient glow rings
    painter.circle_filled(
        center,
        base_r * 1.38,
        Color32::from_rgba_unmultiplied(r, g, b, (28.0 + energy * 52.0) as u8),
    );
    painter.circle_filled(
        center,
        base_r * 1.16,
        Color32::from_rgba_unmultiplied(r, g, b, (58.0 + energy * 72.0) as u8),
    );

    // Dark glass sphere interior + bright luminous rim
    painter.circle_filled(
        center,
        base_r,
        Color32::from_rgba_unmultiplied(14, 18, 30, 238),
    );
    painter.circle_filled(
        center,
        base_r * (0.58 + energy * 0.34),
        Color32::from_rgba_unmultiplied(r, g, b, (110.0 + energy * 120.0) as u8),
    );
    painter.circle_stroke(
        center,
        base_r,
        Stroke::new(
            2.2 + hover * 1.0,
            Color32::from_rgba_unmultiplied(r, g, b, 235),
        ),
    );

    // Specular mirror glint (top-left)
    let glint = center + Vec2::new(-base_r * 0.32, -base_r * 0.34);
    painter.circle_filled(
        glint,
        base_r * 0.16,
        Color32::from_rgba_unmultiplied(240, 248, 255, 120),
    );

    // Staging 1.2s draining amber countdown arc (clockwise from 12 o'clock)
    let prog = snap.staging_progress();
    if prog > 0.01 {
        let arc_r = base_r * 1.24;
        let steps = ((prog * 40.0).ceil() as usize).max(2);
        let mut pts = Vec::with_capacity(steps + 1);
        for i in 0..=steps {
            let frac = (i as f32 / steps as f32) * prog;
            let theta = -std::f32::consts::FRAC_PI_2 + frac * std::f32::consts::TAU;
            pts.push(Pos2::new(
                center.x + arc_r * theta.cos(),
                center.y + arc_r * theta.sin(),
            ));
        }
        painter.add(egui::Shape::line(
            pts,
            Stroke::new(3.2_f32, Color32::from_rgb(255, 200, 72)),
        ));
    }

    // Barge-in shockwave ring
    if flash > 0.02 {
        let shock_r = base_r * (1.05 + (1.0 - flash) * 0.55);
        painter.circle_stroke(
            center,
            shock_r,
            Stroke::new(
                2.5 * flash,
                Color32::from_rgba_unmultiplied(255, 84, 112, (flash * 230.0) as u8),
            ),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_wgsl_shader_declares_required_entry_points_and_uniform_struct() {
        assert!(ORB_WGSL_SOURCE.contains("struct OrbUniforms"));
        assert!(ORB_WGSL_SOURCE.contains("@vertex"));
        assert!(ORB_WGSL_SOURCE.contains("fn vs_main"));
        assert!(ORB_WGSL_SOURCE.contains("@fragment"));
        assert!(ORB_WGSL_SOURCE.contains("fn fs_main"));
        assert!(ORB_WGSL_SOURCE.contains("var<uniform> u: OrbUniforms"));
    }
}
