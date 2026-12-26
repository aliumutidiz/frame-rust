//! Stage S2 + S3 layered Wallpaper Engine scene renderer backed by `wgpu` and
//! `we_shader` (clean-room WE shader -> GLSL 450 -> `naga` -> WGSL translation).
//!
//! Supports:
//! - Multi-layer orthographic compositing with transforms, parent chains, parallax, and blending.
//! - Multi-pass `effects[]` shader graphs (`effects/shine`, `effects/foliagesway`,
//!   `effects/waterwaves`, `effects/blur`, Workshop effects, etc.) with pre-allocated ping-pong
//!   and scaled FBO render targets (`_rt_HalfCompoBuffer*`, `previous`, `_rt_FullFrameBuffer`).
//! - Fullscreen composition/post-processing layers with scene framebuffer capture.
//! - Deterministic off-screen PNG export (`render_to_png`) and live multi-monitor
//!   DX12 DirectComposition swapchains (`SceneMonitorSurface`).

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::mem::size_of;
use std::path::Path;
use std::sync::Arc;

use frame_audio::{
    AudioSpectrumSnapshot, MediaCover, MediaMetadataSnapshot, SoundLayerSpec, SoundPlaybackMode,
};
use frame_pkg::{MdlFile, TEX_FLAG_CLAMP_UVS, TexFile};
use frame_scene::{
    CameraPathsFile, DynamicValue, EffectDefinition, MaterialDefinition, MaterialPass,
    ModelDefinition, SceneDocument, SceneEffect, SceneObject, SceneObjectKind, parse_vec2_str,
    parse_vec3_str,
};
use frame_script::{
    CursorEvent, CursorHit, LAYER_KEY_SEPARATOR, SceneScriptEngine, ScriptCamera, ScriptHandle,
    ScriptLayerChanges, ScriptLayerInfo, ScriptLayerOp, ScriptParallax, ScriptPose, ScriptSoundOp,
    ScriptTarget, ScriptTimeline, ScriptValue, ScriptedEffect, is_obfuscated,
};
use serde_json::Value;

use crate::assets::SceneAssetSource;
use crate::context::GpuContext;
use crate::error::{RenderError, Result, SurfaceAcquireFailure};
use crate::particles::{ParticleFrameContext, ParticleLayer};
use crate::puppet::PuppetRig;
use crate::spritesheet::{ShownSize, SpriteSheet, frame_duration};
use crate::text::TextQuadRenderer;
use crate::texture::GpuTexture;
use crate::timeline::{TimelineMode, TimelineTrack};
use crate::video_tex::VideoTexturePlayer;
use crate::we_shader::{
    ReflectedSampler, ReflectedUniform, SamplerAnnotation, TranslatedShader,
    extract_sampler_annotations, shader_module_label, translate_we_shader_pair,
};

/// Internal off-screen render target format for ping-pong and FBO passes.
const OFFSCREEN_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
/// Maximum offscreen render target dimension (supports native 1440p / ultrawide / 4K sharpness
/// at 100% render scale while still bounding extreme oversized layers).
const MAX_RT_DIM: u32 = 4096;

/// Depth buffer format allocated on-demand ONLY for scenes with 3D `.mdl` meshes.
const DEPTH_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;

/// Aspect-ratio framing mode for projecting a scene onto the display viewport.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SceneAlignment {
    /// Fill the entire monitor while preserving aspect ratio (crops overflow, WE default).
    #[default]
    Cover,
    /// Fit the entire scene inside the monitor without cropping (letterbox/pillarbox).
    Contain,
    /// Stretch the scene to exact monitor dimensions (ignores aspect ratio).
    Stretch,
    /// Render at native 1:1 orthographic units centered on the monitor.
    Center,
}

impl SceneAlignment {
    /// Parses a persisted or CLI alignment string (`cover|fill`, `contain|fit`, `stretch`, `center`).
    #[must_use]
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "contain" | "fit" => Self::Contain,
            "stretch" => Self::Stretch,
            "center" | "unscaled" => Self::Center,
            _ => Self::Cover,
        }
    }
}

/// Per-wallpaper GPU color & tone adjustments applied in the final scene composite pass (#11).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ColorAdjustments {
    /// Saturation multiplier (`0.0..=2.0`, default `1.0`; `0.0` = grayscale).
    pub saturation: f32,
    /// Hue rotation in degrees (`-180.0..=180.0`, default `0.0`).
    pub hue_deg: f32,
    /// Brightness multiplier (`0.0..=2.0`, default `1.0`).
    pub brightness: f32,
    /// Contrast multiplier (`0.0..=2.0`, default `1.0`).
    pub contrast: f32,
    /// Gamma exponent (`0.25..=2.5`, default `1.0`).
    pub gamma: f32,
    /// Mirror output horizontally (#93).
    pub flip_x: bool,
    /// Mirror output vertically (#93).
    pub flip_y: bool,
}

impl Default for ColorAdjustments {
    fn default() -> Self {
        Self {
            saturation: 1.0,
            hue_deg: 0.0,
            brightness: 1.0,
            contrast: 1.0,
            gamma: 1.0,
            flip_x: false,
            flip_y: false,
        }
    }
}

impl ColorAdjustments {
    /// Constructs color adjustments from a persistent [`frame_scene::WallpaperDisplayOverride`].
    #[must_use]
    pub fn from_display_override(d: &frame_scene::WallpaperDisplayOverride) -> Self {
        Self {
            saturation: d.saturation.clamp(0.0, 2.0),
            hue_deg: d.hue.clamp(-180.0, 180.0),
            brightness: d.brightness.clamp(0.0, 2.0),
            contrast: d.contrast.clamp(0.0, 2.0),
            gamma: d.gamma.clamp(0.25, 2.5),
            flip_x: d.flip_x,
            flip_y: d.flip_y,
        }
    }

    /// Returns `true` when all parameters and flip flags are neutral (zero-cost bypass).
    #[must_use]
    pub fn is_identity(&self) -> bool {
        !self.flip_x && !self.flip_y && self.is_color_identity()
    }

    fn is_color_identity(&self) -> bool {
        (self.saturation - 1.0).abs() <= 1e-3
            && self.hue_deg.abs() <= 0.1
            && (self.brightness - 1.0).abs() <= 1e-3
            && (self.contrast - 1.0).abs() <= 1e-3
            && (self.gamma - 1.0).abs() <= 1e-3
    }

    fn to_uniform_f32s(self) -> [f32; 8] {
        [
            self.brightness.clamp(0.0, 2.0),
            self.contrast.clamp(0.0, 2.0),
            self.saturation.clamp(0.0, 2.0),
            self.hue_deg.clamp(-180.0, 180.0).to_radians(),
            self.gamma.clamp(0.25, 2.5),
            if self.is_color_identity() { 0.0 } else { 1.0 },
            if self.flip_x { 1.0 } else { 0.0 },
            if self.flip_y { 1.0 } else { 0.0 },
        ]
    }
}

/// User-configurable graphics quality knobs applied when loading a [`SceneRenderer`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SceneQualityConfig {
    /// Off-screen render target & uncompressed texture resolution scale percentage (`50..=100`).
    pub render_scale_percent: u8,
    /// Particle maximum count & emission rate percentage (`25..=100`).
    pub particle_density_percent: u8,
    /// Enable scene-wide post-processing bloom (`general.bloom`).
    pub bloom_enabled: bool,
    /// Per-light 3D shadow map tile resolution (`0` = disabled, `512` = medium, `1024` = high).
    pub shadow_tile_dim: u32,
    /// Enable planar 3D floor reflections (`_rt_Reflection`).
    pub reflections_enabled: bool,
    /// Enable on-demand half-resolution screen-space ambient occlusion (`SCENESSAO`).
    pub ssao_enabled: bool,
    /// Aspect-ratio alignment mode (`Cover`, `Contain`, `Stretch`, `Center`).
    pub alignment: SceneAlignment,
    /// Which part stays in view when `Cover` cuts the scene, from `0.0` (left or top edge) to `1.0`.
    pub position: [f32; 2],
    /// Omit `SceneNode::Text` layers during rendering (used for static desktop/lock-screen stills
    /// so clocks, dates, and live readouts do not freeze at capture time).
    pub skip_text: bool,
    /// Optional per-wallpaper GPU color & tone adjustments (`Default` = zero-cost identity).
    pub color: ColorAdjustments,
}

impl Default for SceneQualityConfig {
    fn default() -> Self {
        Self {
            render_scale_percent: 100,
            particle_density_percent: 100,
            bloom_enabled: true,
            shadow_tile_dim: SHADOW_TILE_DIM,
            reflections_enabled: true,
            ssao_enabled: true,
            alignment: SceneAlignment::Cover,
            position: [0.5; 2],
            skip_text: false,
            color: ColorAdjustments::default(),
        }
    }
}

impl SceneQualityConfig {
    /// Derives scene rendering quality knobs from persistent [`frame_scene::AppSettings`].
    #[must_use]
    pub fn from_settings(s: &frame_scene::AppSettings) -> Self {
        let shadow_tile_dim = match s.shadow_quality.to_ascii_lowercase().as_str() {
            "off" => 0,
            "medium" => 512,
            _ => SHADOW_TILE_DIM,
        };
        Self {
            render_scale_percent: s.render_scale_percent.clamp(50, 100),
            particle_density_percent: s.particle_density_percent.clamp(25, 100),
            bloom_enabled: s.bloom_enabled,
            shadow_tile_dim,
            reflections_enabled: s.reflections_enabled,
            ssao_enabled: s.ssao_enabled,
            alignment: SceneAlignment::Cover,
            position: [0.5; 2],
            skip_text: false,
            color: ColorAdjustments::default(),
        }
    }
}

/// Built-in clean-room 3D lit fallback WE shader used when a 3D `.mdl` material's shader
/// is unavailable on disk (e.g. synthetic unit tests without a Steam WE installation).
const FALLBACK_MODEL3D_VERT_WE: &str = r#"
uniform mat4 g_ModelViewProjectionMatrix;
uniform mat4 g_ModelMatrix;
uniform mat3 g_NormalModelMatrix;
#if SKINNING
uniform mat4x3 g_Bones[BONECOUNT];
#endif
attribute vec3 a_Position;
attribute vec3 a_Normal;
attribute vec2 a_TexCoord;
#if SKINNING
attribute uvec4 a_BlendIndices;
attribute vec4 a_BlendWeights;
#endif
varying vec2 v_TexCoord;
varying vec3 v_WorldNormal;
varying vec3 v_WorldPos;

void main() {
    vec3 localPos = a_Position;
#if SKINNING
    localPos = mul(vec4(localPos, 1.0),
        g_Bones[a_BlendIndices.x] * a_BlendWeights.x +
        g_Bones[a_BlendIndices.y] * a_BlendWeights.y +
        g_Bones[a_BlendIndices.z] * a_BlendWeights.z +
        g_Bones[a_BlendIndices.w] * a_BlendWeights.w);
#endif
    vec4 wp = mul(vec4(localPos, 1.0), g_ModelMatrix);
    v_WorldPos = wp.xyz;
    v_WorldNormal = normalize(mul(a_Normal, g_NormalModelMatrix));
    gl_Position = mul(vec4(localPos, 1.0), g_ModelViewProjectionMatrix);
    v_TexCoord = a_TexCoord;
}
"#;

const FALLBACK_MODEL3D_FRAG_WE: &str = r#"
uniform sampler2D g_Texture0;
uniform vec4 g_Color4;
uniform vec3 g_LightAmbientColor;
varying vec2 v_TexCoord;
varying vec3 v_WorldNormal;
varying vec3 v_WorldPos;

void main() {
    vec4 tex = texSample2D(g_Texture0, v_TexCoord) * g_Color4;
    vec3 n = normalize(v_WorldNormal);
    float ndl = max(dot(n, normalize(vec3(0.4, 0.8, 0.5))), 0.0);
    vec3 lit = tex.rgb * (max(g_LightAmbientColor, vec3(0.35)) + vec3(0.65) * ndl);
    gl_FragColor = vec4(lit, tex.a);
}
"#;

/// Clean-room shader that captures the underlying `scene_rt` sub-rectangle directly behind
/// a local `config.passthrough == true` composition layer (`models/util/composelayer.json`).
const LOCAL_COMPOSE_CAPTURE_VERT_WE: &str = r#"
uniform mat4 g_ModelViewProjectionMatrix;
attribute vec3 a_Position;
attribute vec2 a_TexCoord;
varying vec3 v_ScreenCoord;

void main() {
    v_ScreenCoord = mul(vec4(a_Position, 1.0), g_ModelViewProjectionMatrix).xyw;
    vec2 ndc = vec2(a_TexCoord.x * 2.0 - 1.0, (1.0 - a_TexCoord.y) * 2.0 - 1.0);
    gl_Position = vec4(ndc, 0.0, 1.0);
}
"#;

const LOCAL_COMPOSE_CAPTURE_FRAG_WE: &str = r#"
uniform sampler2D g_Texture0;
varying vec3 v_ScreenCoord;

void main() {
    vec2 ndc = v_ScreenCoord.xy / v_ScreenCoord.z;
    vec2 uv = vec2(ndc.x * 0.5 + 0.5, 0.5 - ndc.y * 0.5);
    gl_FragColor = vec4(texSample2D(g_Texture0, uv).rgb, 1.0);
}
"#;

/// Blends a finished layer over a copy of the scene below it, for the blend modes that GPU blend
/// states cannot express. `BLENDMODE` selects the formula in the stock `common_blending.h`.
const LAYER_BLEND_VERT_WE: &str = r#"
uniform mat4 g_ModelViewProjectionMatrix;
attribute vec3 a_Position;
attribute vec2 a_TexCoord;
varying vec2 v_TexCoord;
varying vec3 v_ScreenCoord;

void main() {
    gl_Position = mul(vec4(a_Position, 1.0), g_ModelViewProjectionMatrix);
    v_ScreenCoord = gl_Position.xyw;
    v_TexCoord = a_TexCoord;
}
"#;

const LAYER_BLEND_FRAG_WE: &str = r#"
#include "common_blending.h"

uniform sampler2D g_Texture0;
uniform sampler2D g_Texture1;
varying vec2 v_TexCoord;
varying vec3 v_ScreenCoord;

void main() {
    vec2 ndc = v_ScreenCoord.xy / v_ScreenCoord.z;
    vec4 scene = texSample2D(g_Texture1, vec2(ndc.x * 0.5 + 0.5, 0.5 - ndc.y * 0.5));
    vec4 layer = texSample2D(g_Texture0, v_TexCoord);
    gl_FragColor = vec4(ApplyBlending(BLENDMODE, scene.rgb, layer.rgb, layer.a), scene.a);
}
"#;

/// Built-in fallback clean-room WE sprite shader used when a scene references a shader
/// unavailable on disk (e.g., synthetic tests without a local Steam WE installation).
const FALLBACK_SPRITE_VERT_WE: &str = r#"
uniform mat4 g_ModelViewProjectionMatrix;
#if SKINNING
uniform mat4x3 g_Bones[BONECOUNT];
#endif
attribute vec3 a_Position;
attribute vec2 a_TexCoord;
#if SKINNING
attribute uvec4 a_BlendIndices;
attribute vec4 a_BlendWeights;
#endif
varying vec2 v_TexCoord;

void main() {
    vec3 localPos = a_Position;
#if SKINNING
    localPos = mul(vec4(localPos, 1.0),
        g_Bones[a_BlendIndices.x] * a_BlendWeights.x +
        g_Bones[a_BlendIndices.y] * a_BlendWeights.y +
        g_Bones[a_BlendIndices.z] * a_BlendWeights.z +
        g_Bones[a_BlendIndices.w] * a_BlendWeights.w);
#endif
    gl_Position = mul(vec4(localPos, 1.0), g_ModelViewProjectionMatrix);
    v_TexCoord = a_TexCoord;
}
"#;

const FALLBACK_SPRITE_FRAG_WE: &str = r#"
uniform sampler2D g_Texture0;
uniform vec4 g_Color4;
varying vec2 v_TexCoord;

void main() {
    gl_FragColor = texSample2D(g_Texture0, v_TexCoord) * g_Color4;
}
"#;

/// Applies the opacity of a text layer before its effects. Its texture already has the color.
const TEXT_OPACITY_FRAG_WE: &str = r#"
uniform sampler2D g_Texture0;
uniform vec4 g_Color4;
varying vec2 v_TexCoord;

void main() {
    gl_FragColor = texSample2D(g_Texture0, v_TexCoord) * vec4(1.0, 1.0, 1.0, g_Color4.a);
}
"#;

/// Copies a layer's image unchanged, in place of an effect that is hidden.
const LAYER_COPY_FRAG_WE: &str = r#"
uniform sampler2D g_Texture0;
varying vec2 v_TexCoord;

void main() {
    gl_FragColor = texSample2D(g_Texture0, v_TexCoord);
}
"#;

/// Lightweight quarter-res separable bloom shader used only when `scene.json` `general.bloom == true`.
const SCENE_BLOOM_WGSL: &str = r#"
struct BloomParams {
    dir_step: vec2<f32>,
    threshold: f32,
    strength: f32,
    tint: vec4<f32>,
};

@group(0) @binding(0) var src_tex: texture_2d<f32>;
@group(0) @binding(1) var src_smp: sampler;
@group(0) @binding(2) var<uniform> params: BloomParams;

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) idx: u32) -> VsOut {
    var positions = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -3.0),
        vec2<f32>(-1.0,  1.0),
        vec2<f32>( 3.0,  1.0),
    );
    let p = positions[idx];
    var out: VsOut;
    out.pos = vec4<f32>(p, 0.0, 1.0);
    out.uv = vec2<f32>(p.x * 0.5 + 0.5, 0.5 - p.y * 0.5);
    return out;
}

fn bright_sample(uv: vec2<f32>, thresh: f32) -> vec3<f32> {
    let c = textureSample(src_tex, src_smp, uv).rgb;
    let lum = dot(c, vec3<f32>(0.2126, 0.7152, 0.0722));
    let knee = 0.25;
    let soft = clamp((lum - thresh + knee) / (2.0 * knee), 0.0, 1.0);
    let contrib = max(lum - thresh, soft * soft * knee) / max(lum, 1e-4);
    return c * contrib;
}

@fragment
fn fs_extract_h(in: VsOut) -> @location(0) vec4<f32> {
    let step = params.dir_step;
    let th = params.threshold;
    var acc = bright_sample(in.uv, th) * 0.227027;
    acc += (bright_sample(in.uv + step * 1.384615, th) + bright_sample(in.uv - step * 1.384615, th)) * 0.316216;
    acc += (bright_sample(in.uv + step * 3.230769, th) + bright_sample(in.uv - step * 3.230769, th)) * 0.070270;
    return vec4<f32>(acc, 1.0);
}

@fragment
fn fs_blur_v_add(in: VsOut) -> @location(0) vec4<f32> {
    let step = params.dir_step;
    var acc = textureSample(src_tex, src_smp, in.uv).rgb * 0.227027;
    acc += (textureSample(src_tex, src_smp, in.uv + step * 1.384615).rgb
          + textureSample(src_tex, src_smp, in.uv - step * 1.384615).rgb) * 0.316216;
    acc += (textureSample(src_tex, src_smp, in.uv + step * 3.230769).rgb
          + textureSample(src_tex, src_smp, in.uv - step * 3.230769).rgb) * 0.070270;
    return vec4<f32>(acc * params.tint.rgb * params.strength, 0.0);
}
"#;

/// Minimal depth-recording shader for on-demand 3D shadow maps (`1024×1024` `Rgba16Float`).
const SHADOW_DEPTH_WGSL: &str = r#"
struct ShadowUniforms {
    mvp: mat4x4<f32>,
};

@group(0) @binding(0) var<uniform> u_shadow: ShadowUniforms;

struct VsIn {
    @location(0) pos: vec3<f32>,
};

struct VsOut {
    @builtin(position) clip_pos: vec4<f32>,
};

@vertex
fn vs_main(in: VsIn) -> VsOut {
    var out: VsOut;
    out.clip_pos = u_shadow.mvp * vec4<f32>(in.pos, 1.0);
    return out;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    return vec4<f32>(in.clip_pos.z, 0.0, 0.0, 1.0);
}
"#;

const SHADOW_TILE_DIM: u32 = 1024;
const SHADOW_MAX_DRAWS: usize = 256;
const SHADOW_UBO_STRIDE: u64 = 256;

/// Depth-only clip-space `w` pre-pass used exclusively when `SCENESSAO` is active on a 3D scene.
const SSAO_DEPTH_WGSL: &str = r#"
struct SsaoDepthUniforms {
    mvp: mat4x4<f32>,
};

@group(0) @binding(0) var<uniform> u_sd: SsaoDepthUniforms;

struct VsIn {
    @location(0) pos: vec3<f32>,
};

struct VsOut {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) clip_w: f32,
};

@vertex
fn vs_main(in: VsIn) -> VsOut {
    let cp = u_sd.mvp * vec4<f32>(in.pos, 1.0);
    var out: VsOut;
    out.clip_pos = cp;
    out.clip_w = max(cp.w, 0.0001);
    return out;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    return vec4<f32>(in.clip_w, 0.0, 0.0, 1.0);
}
"#;

/// Clean-room half-resolution 8-tap spiral SSAO shader emitting `(visibility, sqrt(clip_w))`
/// in `.rg` to match Wallpaper Engine's `common_scene_ssao.h` bilateral upsample contract.
const SSAO_COMPUTE_WGSL: &str = r#"
struct SsaoParams {
    texel_size: vec2<f32>,
    strength: f32,
    radius_px: f32,
    bias: f32,
    _pad0: f32,
    _pad1: f32,
    _pad2: f32,
};

@group(0) @binding(0) var depth_tex: texture_2d<f32>;
@group(0) @binding(1) var depth_smp: sampler;
@group(0) @binding(2) var<uniform> params: SsaoParams;

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) idx: u32) -> VsOut {
    var positions = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -3.0),
        vec2<f32>(-1.0,  1.0),
        vec2<f32>( 3.0,  1.0),
    );
    let p = positions[idx];
    var out: VsOut;
    out.pos = vec4<f32>(p, 0.0, 1.0);
    out.uv = vec2<f32>(p.x * 0.5 + 0.5, 0.5 - p.y * 0.5);
    return out;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let center_w = textureSampleLevel(depth_tex, depth_smp, in.uv, 0.0).r;
    if (center_w <= 0.0001 || center_w >= 99990.0) {
        return vec4<f32>(1.0, 0.0, 0.0, 1.0);
    }
    let dirs = array<vec2<f32>, 8>(
        vec2<f32>( 1.0,  0.0),
        vec2<f32>(-1.0,  0.0),
        vec2<f32>( 0.0,  1.0),
        vec2<f32>( 0.0, -1.0),
        vec2<f32>( 0.7071,  0.7071),
        vec2<f32>(-0.7071,  0.7071),
        vec2<f32>( 0.7071, -0.7071),
        vec2<f32>(-0.7071, -0.7071),
    );
    let range = max(center_w * 0.12, 0.5);
    var occ: f32 = 0.0;
    for (var i: u32 = 0u; i < 8u; i = i + 1u) {
        let scale = select(1.0, 0.5, (i & 1u) == 1u);
        let suv = clamp(in.uv + dirs[i] * params.texel_size * params.radius_px * scale, vec2<f32>(0.0), vec2<f32>(1.0));
        let sw = textureSampleLevel(depth_tex, depth_smp, suv, 0.0).r;
        if (sw > 0.0001 && sw < 99990.0) {
            let delta = center_w - sw;
            if (delta > params.bias) {
                let falloff = clamp(1.0 - (delta / range), 0.0, 1.0);
                occ = occ + falloff;
            }
        }
    }
    let visibility = clamp(1.0 - (occ / 8.0) * params.strength, 0.0, 1.0);
    return vec4<f32>(visibility, sqrt(center_w), 0.0, 1.0);
}
"#;

/// Fullscreen blit shader used when composition layers or color adjustments require a
/// `scene_rt` -> `target_view` pass.
const SCENE_BLIT_WGSL: &str = r#"
struct BlitColorUniform {
    // x = brightness, y = contrast, z = saturation, w = hue_rad
    bcsh: vec4<f32>,
    // x = gamma, y = color_enabled (> 0.5), z = flip_x (> 0.5), w = flip_y (> 0.5)
    gp: vec4<f32>,
};

@group(0) @binding(0) var src_tex: texture_2d<f32>;
@group(0) @binding(1) var src_smp: sampler;
@group(0) @binding(2) var<uniform> u_color: BlitColorUniform;

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) idx: u32) -> VsOut {
    var positions = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -3.0),
        vec2<f32>(-1.0,  1.0),
        vec2<f32>( 3.0,  1.0),
    );
    let p = positions[idx];
    var out: VsOut;
    out.pos = vec4<f32>(p, 0.0, 1.0);
    out.uv = vec2<f32>(p.x * 0.5 + 0.5, 0.5 - p.y * 0.5);
    return out;
}

fn apply_color_grade(rgb_in: vec3<f32>) -> vec3<f32> {
    if (u_color.gp.y < 0.5) {
        return rgb_in;
    }
    var rgb = max(rgb_in, vec3<f32>(0.0));
    let inv_gamma = 1.0 / max(u_color.gp.x, 0.05);
    rgb = pow(rgb, vec3<f32>(inv_gamma));
    rgb = rgb * u_color.bcsh.x;
    rgb = (rgb - vec3<f32>(0.5)) * u_color.bcsh.y + vec3<f32>(0.5);
    let luma = dot(rgb, vec3<f32>(0.2126, 0.7152, 0.0722));
    rgb = mix(vec3<f32>(luma), rgb, u_color.bcsh.z);
    let angle = u_color.bcsh.w;
    if (abs(angle) > 1e-4) {
        let k = vec3<f32>(0.57735027);
        let c = cos(angle);
        let s = sin(angle);
        rgb = rgb * c + cross(k, rgb) * s + k * dot(k, rgb) * (1.0 - c);
    }
    return clamp(rgb, vec3<f32>(0.0), vec3<f32>(1.0));
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let uv = vec2<f32>(
        select(in.uv.x, 1.0 - in.uv.x, u_color.gp.z > 0.5),
        select(in.uv.y, 1.0 - in.uv.y, u_color.gp.w > 0.5),
    );
    let c = textureSample(src_tex, src_smp, uv);
    return vec4<f32>(apply_color_grade(c.rgb), 1.0);
}
"#;

#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct SceneVertex {
    pos: [f32; 3],
    uv: [f32; 2],
    normal: [f32; 3],
    color: [f32; 4],
    blend_indices: [u32; 4],
    blend_weights: [f32; 4],
    tangent: [f32; 4],
    uv4: [f32; 4],
}

/// Copy of a puppet mesh whose vertices follow the morph targets of its clips.
struct PuppetMorphMesh {
    /// `(vertex, slot in the morph targets)`.
    slots: Vec<(u32, u32)>,
    /// Position of every vertex without morphs.
    rest: Vec<[f32; 3]>,
    vertices: RefCell<Vec<SceneVertex>>,
    /// Weights the vertex buffer was last written with.
    weights: RefCell<Vec<f32>>,
}

impl PuppetMorphMesh {
    /// Moves the mesh to its shape at `time_sec`, before its bones do.
    fn pose(
        &self,
        gpu: &GpuContext,
        vertex_buffer: &wgpu::Buffer,
        rig: &PuppetRig,
        time_sec: f32,
        blend_overrides: &[Option<f32>],
    ) {
        let mut weights = Vec::new();
        rig.evaluate_morph_weights(time_sec, blend_overrides, &mut weights);
        if *self.weights.borrow() == weights {
            return;
        }
        let mut vertices = self.vertices.borrow_mut();
        for &(vertex, slot) in &self.slots {
            let vertex = vertex as usize;
            let offset = rig.morph_offset(&weights, slot);
            vertices[vertex].pos = std::array::from_fn(|i| self.rest[vertex][i] + offset[i]);
        }
        gpu.queue()
            .write_buffer(vertex_buffer, 0, SceneVertex::slice_as_bytes(&vertices));
        self.weights.replace(weights);
    }
}

impl SceneVertex {
    fn build_attributes(attr_locations: &BTreeMap<String, u32>) -> Vec<wgpu::VertexAttribute> {
        let mut attrs = Vec::with_capacity(attr_locations.len().max(2));
        for (name, &loc) in attr_locations {
            let (format, offset) = match name.as_str() {
                "a_Position" => (wgpu::VertexFormat::Float32x3, 0),
                "a_TexCoord" => (wgpu::VertexFormat::Float32x2, 12),
                "a_Normal" => (wgpu::VertexFormat::Float32x3, 20),
                "a_BlendIndices" => (wgpu::VertexFormat::Uint32x4, 48),
                "a_BlendWeights" => (wgpu::VertexFormat::Float32x4, 64),
                "a_Tangent4" => (wgpu::VertexFormat::Float32x4, 80),
                "a_TexCoordVec4" => (wgpu::VertexFormat::Float32x4, 96),
                _ => (wgpu::VertexFormat::Float32x4, 32),
            };
            attrs.push(wgpu::VertexAttribute {
                format,
                offset,
                shader_location: loc,
            });
        }
        if attrs.is_empty() {
            attrs.push(wgpu::VertexAttribute {
                format: wgpu::VertexFormat::Float32x3,
                offset: 0,
                shader_location: 0,
            });
            attrs.push(wgpu::VertexAttribute {
                format: wgpu::VertexFormat::Float32x2,
                offset: 12,
                shader_location: 1,
            });
        }
        attrs
    }

    fn slice_as_bytes(verts: &[Self]) -> &[u8] {
        // SAFETY: `SceneVertex` is `#[repr(C)]` containing strictly `[f32; N]` fields
        // with no padding bytes or uninitialized memory.
        unsafe {
            std::slice::from_raw_parts(verts.as_ptr().cast::<u8>(), std::mem::size_of_val(verts))
        }
    }
}

/// Minimal column-major 4×4 matrix matching GLSL `mat4` (`std140`) layout.
#[derive(Debug, Clone, Copy)]
struct Mat4([f32; 16]);

impl Mat4 {
    const fn identity() -> Self {
        Self([
            1.0, 0.0, 0.0, 0.0, // col 0
            0.0, 1.0, 0.0, 0.0, // col 1
            0.0, 0.0, 1.0, 0.0, // col 2
            0.0, 0.0, 0.0, 1.0, // col 3
        ])
    }

    fn mul(a: Self, b: Self) -> Self {
        let mut out = [0.0f32; 16];
        for col in 0..4 {
            for row in 0..4 {
                let mut sum = 0.0f32;
                for k in 0..4 {
                    sum += a.0[k * 4 + row] * b.0[col * 4 + k];
                }
                out[col * 4 + row] = sum;
            }
        }
        Self(out)
    }

    fn translate(x: f32, y: f32, z: f32) -> Self {
        Self([
            1.0, 0.0, 0.0, 0.0, //
            0.0, 1.0, 0.0, 0.0, //
            0.0, 0.0, 1.0, 0.0, //
            x, y, z, 1.0, //
        ])
    }

    fn scale(x: f32, y: f32, z: f32) -> Self {
        Self([
            x, 0.0, 0.0, 0.0, //
            0.0, y, 0.0, 0.0, //
            0.0, 0.0, z, 0.0, //
            0.0, 0.0, 0.0, 1.0, //
        ])
    }

    /// Builds an XYZ Euler rotation matrix (radians).
    fn rotate_euler_xyz(rx: f32, ry: f32, rz: f32) -> Self {
        let (sx, cx) = rx.sin_cos();
        let (sy, cy) = ry.sin_cos();
        let (sz, cz) = rz.sin_cos();

        let rot_x = Self([
            1.0, 0.0, 0.0, 0.0, //
            0.0, cx, sx, 0.0, //
            0.0, -sx, cx, 0.0, //
            0.0, 0.0, 0.0, 1.0, //
        ]);
        let rot_y = Self([
            cy, 0.0, -sy, 0.0, //
            0.0, 1.0, 0.0, 0.0, //
            sy, 0.0, cy, 0.0, //
            0.0, 0.0, 0.0, 1.0, //
        ]);
        let rot_z = Self([
            cz, sz, 0.0, 0.0, //
            -sz, cz, 0.0, 0.0, //
            0.0, 0.0, 1.0, 0.0, //
            0.0, 0.0, 0.0, 1.0, //
        ]);
        Self::mul(Self::mul(rot_z, rot_y), rot_x)
    }

    /// Where a point ends up, if the matrix has no perspective.
    fn transform(&self, [x, y, z]: [f32; 3]) -> [f32; 3] {
        let m = &self.0;
        std::array::from_fn(|row| m[row] * x + m[4 + row] * y + m[8 + row] * z + m[12 + row])
    }

    /// Computes the general 4×4 matrix inverse (returning `None` for singular matrices).
    fn invert(&self) -> Option<Self> {
        let m = &self.0;
        let mut inv = [0.0f32; 16];

        inv[0] = m[5] * m[10] * m[15] - m[5] * m[11] * m[14] - m[9] * m[6] * m[15]
            + m[9] * m[7] * m[14]
            + m[13] * m[6] * m[11]
            - m[13] * m[7] * m[10];
        inv[4] = -m[4] * m[10] * m[15] + m[4] * m[11] * m[14] + m[8] * m[6] * m[15]
            - m[8] * m[7] * m[14]
            - m[12] * m[6] * m[11]
            + m[12] * m[7] * m[10];
        inv[8] = m[4] * m[9] * m[15] - m[4] * m[11] * m[13] - m[8] * m[5] * m[15]
            + m[8] * m[7] * m[13]
            + m[12] * m[5] * m[11]
            - m[12] * m[7] * m[9];
        inv[12] = -m[4] * m[9] * m[14] + m[4] * m[10] * m[13] + m[8] * m[5] * m[14]
            - m[8] * m[6] * m[13]
            - m[12] * m[5] * m[10]
            + m[12] * m[6] * m[9];

        inv[1] = -m[1] * m[10] * m[15] + m[1] * m[11] * m[14] + m[9] * m[2] * m[15]
            - m[9] * m[3] * m[14]
            - m[13] * m[2] * m[11]
            + m[13] * m[3] * m[10];
        inv[5] = m[0] * m[10] * m[15] - m[0] * m[11] * m[14] - m[8] * m[2] * m[15]
            + m[8] * m[3] * m[14]
            + m[12] * m[2] * m[11]
            - m[12] * m[3] * m[10];
        inv[9] = -m[0] * m[9] * m[15] + m[0] * m[11] * m[13] + m[8] * m[1] * m[15]
            - m[8] * m[3] * m[13]
            - m[12] * m[1] * m[11]
            + m[12] * m[3] * m[9];
        inv[13] = m[0] * m[9] * m[14] - m[0] * m[10] * m[13] - m[8] * m[1] * m[14]
            + m[8] * m[2] * m[13]
            + m[12] * m[1] * m[10]
            - m[12] * m[2] * m[9];

        inv[2] = m[1] * m[6] * m[15] - m[1] * m[7] * m[14] - m[5] * m[2] * m[15]
            + m[5] * m[3] * m[14]
            + m[13] * m[2] * m[7]
            - m[13] * m[3] * m[6];
        inv[6] = -m[0] * m[6] * m[15] + m[0] * m[7] * m[14] + m[4] * m[2] * m[15]
            - m[4] * m[3] * m[14]
            - m[12] * m[2] * m[7]
            + m[12] * m[3] * m[6];
        inv[10] = m[0] * m[5] * m[15] - m[0] * m[7] * m[13] - m[4] * m[1] * m[15]
            + m[4] * m[3] * m[13]
            + m[12] * m[1] * m[7]
            - m[12] * m[3] * m[5];
        inv[14] = -m[0] * m[5] * m[14] + m[0] * m[6] * m[13] + m[4] * m[1] * m[14]
            - m[4] * m[2] * m[13]
            - m[12] * m[1] * m[6]
            + m[12] * m[2] * m[5];

        inv[3] = -m[1] * m[6] * m[11] + m[1] * m[7] * m[10] + m[5] * m[2] * m[11]
            - m[5] * m[3] * m[10]
            - m[9] * m[2] * m[7]
            + m[9] * m[3] * m[6];
        inv[7] = m[0] * m[6] * m[11] - m[0] * m[7] * m[10] - m[4] * m[2] * m[11]
            + m[4] * m[3] * m[10]
            + m[8] * m[2] * m[7]
            - m[8] * m[3] * m[6];
        inv[11] = -m[0] * m[5] * m[11] + m[0] * m[7] * m[9] + m[4] * m[1] * m[11]
            - m[4] * m[3] * m[9]
            - m[8] * m[1] * m[7]
            + m[8] * m[3] * m[5];
        inv[15] = m[0] * m[5] * m[10] - m[0] * m[6] * m[9] - m[4] * m[1] * m[10]
            + m[4] * m[2] * m[9]
            + m[8] * m[1] * m[6]
            - m[8] * m[2] * m[5];

        let det = m[0] * inv[0] + m[1] * inv[4] + m[2] * inv[8] + m[3] * inv[12];
        if det.abs() <= 1e-12 || !det.is_finite() {
            return None;
        }
        let inv_det = 1.0 / det;
        for v in &mut inv {
            *v *= inv_det;
        }
        Some(Self(inv))
    }

    /// Orthographic projection mapping `[left, right] × [bottom, top] × [near, far]`
    /// into `wgpu` clip space `[-1, 1] × [-1, 1] × [0, 1]`.
    fn ortho_wgpu(left: f32, right: f32, bottom: f32, top: f32, near: f32, far: f32) -> Self {
        let rl = (right - left).max(1e-5);
        let tb = (top - bottom).max(1e-5);
        let fn_d = (far - near).max(1e-5);
        Self([
            2.0 / rl,
            0.0,
            0.0,
            0.0,
            0.0,
            2.0 / tb,
            0.0,
            0.0,
            0.0,
            0.0,
            -1.0 / fn_d,
            0.0,
            -(right + left) / rl,
            -(top + bottom) / tb,
            -near / fn_d,
            1.0,
        ])
    }

    /// Right-handed look-at view matrix mapping world coordinates into camera space.
    fn look_at_rh(eye: [f32; 3], center: [f32; 3], up: [f32; 3]) -> Self {
        let f_raw = [center[0] - eye[0], center[1] - eye[1], center[2] - eye[2]];
        let f_len = (f_raw[0] * f_raw[0] + f_raw[1] * f_raw[1] + f_raw[2] * f_raw[2]).sqrt();
        let f = if f_len > 1e-6 {
            [f_raw[0] / f_len, f_raw[1] / f_len, f_raw[2] / f_len]
        } else {
            [0.0, 0.0, -1.0]
        };
        let s_raw = [
            f[1] * up[2] - f[2] * up[1],
            f[2] * up[0] - f[0] * up[2],
            f[0] * up[1] - f[1] * up[0],
        ];
        let s_len = (s_raw[0] * s_raw[0] + s_raw[1] * s_raw[1] + s_raw[2] * s_raw[2]).sqrt();
        let s = if s_len > 1e-6 {
            [s_raw[0] / s_len, s_raw[1] / s_len, s_raw[2] / s_len]
        } else {
            [1.0, 0.0, 0.0]
        };
        let u = [
            s[1] * f[2] - s[2] * f[1],
            s[2] * f[0] - s[0] * f[2],
            s[0] * f[1] - s[1] * f[0],
        ];
        let tx = -(s[0] * eye[0] + s[1] * eye[1] + s[2] * eye[2]);
        let ty = -(u[0] * eye[0] + u[1] * eye[1] + u[2] * eye[2]);
        let tz = f[0] * eye[0] + f[1] * eye[1] + f[2] * eye[2];
        Self([
            s[0], u[0], -f[0], 0.0, // col 0
            s[1], u[1], -f[1], 0.0, // col 1
            s[2], u[2], -f[2], 0.0, // col 2
            tx, ty, tz, 1.0, // col 3
        ])
    }

    /// Right-handed perspective projection mapping `z in [-near, -far]` into `wgpu` NDC `[0, 1]`.
    fn perspective_wgpu_rh(fov_y_rad: f32, aspect: f32, near: f32, far: f32) -> Self {
        let half_fov = (fov_y_rad * 0.5).clamp(0.02, std::f32::consts::FRAC_PI_2 - 0.02);
        let f = 1.0 / half_fov.tan();
        let asp = aspect.max(1e-4);
        let n = near.max(1e-4);
        let fa = far.max(n + 1.0);
        let nf = 1.0 / (n - fa);
        Self([
            f / asp,
            0.0,
            0.0,
            0.0, // col 0
            0.0,
            f,
            0.0,
            0.0, // col 1
            0.0,
            0.0,
            fa * nf,
            -1.0, // col 2
            0.0,
            0.0,
            (n * fa) * nf,
            0.0, // col 3
        ])
    }

    /// Computes the upper-left 3×3 inverse-transpose normal matrix packed as `std140` `mat3`
    /// (three `vec4` columns = 12 floats). Falls back to upper-left 3×3 if singular.
    fn normal_mat3_std140(&self) -> [f32; 12] {
        let m00 = self.0[0];
        let m10 = self.0[1];
        let m20 = self.0[2];
        let m01 = self.0[4];
        let m11 = self.0[5];
        let m21 = self.0[6];
        let m02 = self.0[8];
        let m12 = self.0[9];
        let m22 = self.0[10];

        let c00 = m11 * m22 - m12 * m21;
        let c10 = -(m01 * m22 - m02 * m21);
        let c20 = m01 * m12 - m02 * m11;
        let det = m00 * c00 + m10 * c10 + m20 * c20;
        if det.abs() < 1e-8 {
            return [
                m00, m10, m20, 0.0, // col 0
                m01, m11, m21, 0.0, // col 1
                m02, m12, m22, 0.0, // col 2
            ];
        }
        let inv_det = 1.0 / det;
        let c01 = -(m10 * m22 - m12 * m20);
        let c11 = m00 * m22 - m02 * m20;
        let c21 = -(m00 * m12 - m02 * m10);
        let c02 = m10 * m21 - m11 * m20;
        let c12 = -(m00 * m21 - m01 * m20);
        let c22 = m00 * m11 - m01 * m10;
        [
            c00 * inv_det,
            c10 * inv_det,
            c20 * inv_det,
            0.0, // col 0
            c01 * inv_det,
            c11 * inv_det,
            c21 * inv_det,
            0.0, // col 1
            c02 * inv_det,
            c12 * inv_det,
            c22 * inv_det,
            0.0, // col 2
        ]
    }

    fn as_bytes(&self) -> &[u8] {
        // SAFETY: `Mat4` wraps `[f32; 16]` with no padding bytes.
        unsafe { std::slice::from_raw_parts(self.0.as_ptr().cast::<u8>(), size_of::<Self>()) }
    }
}

/// Summary produced when loading a scene into [`SceneRenderer`].
#[derive(Debug, Clone)]
pub struct SceneLoadReport {
    /// Logical scene canvas dimensions `(width, height)`.
    pub ortho_size: (u32, u32),
    /// Number of visible drawable layers prepared for rendering.
    pub rendered_layers: usize,
    /// Number of layers skipped (with reasons: invisible, text, particles, sound, light, etc.).
    pub skipped_layers: Vec<String>,
    /// Number of unique textures uploaded directly as hardware BC1/BC2/BC3 blocks.
    pub bc_textures: usize,
    /// Number of unique textures uploaded as uncompressed RGBA8/RG8/R8.
    pub uncompressed_textures: usize,
    /// Number of shaders compiled from real WE shader sources vs fallback sprite shader.
    pub we_shaders_compiled: usize,
    /// Number of passes that fell back to the built-in sprite shader.
    pub fallback_shaders_used: usize,
    /// Number of layer/composition effects loaded and compiled into multi-pass pipelines.
    pub effects_loaded: usize,
    /// Total compiled effect shader passes across all layers.
    pub effect_passes_compiled: usize,
    /// Number of active particle emitter layers loaded.
    pub particles_loaded: usize,
    /// Number of `.mdl` puppet mesh layers loaded (Stage S5).
    pub puppets_loaded: usize,
    /// Number of 3D `.mdl` mesh objects (`objects[].model`) loaded with depth testing.
    pub models_3d_loaded: usize,
    /// Number of `Text` layers loaded and rasterized via `fontdue`.
    pub texts_loaded: usize,
    /// Number of SceneScript property scripts compiled and active.
    pub scripts_loaded: usize,
    /// Number of ambient `kind=Sound` audio layers extracted from the scene.
    pub sounds_loaded: usize,
    /// Number of dynamic `kind=Light` objects loaded for lighting uniforms.
    pub lights_loaded: usize,
    /// Any effects that could not be loaded/compiled (reported explicitly, never silent).
    pub effects_skipped: Vec<String>,
}

#[derive(Clone)]
enum PassTarget {
    /// Draw into a named or ping-pong off-screen render target (clears to transparent first).
    Offscreen(Arc<GpuTexture>),
    /// Draw into the active scene framebuffer (`scene_rt` or direct swapchain view).
    SceneOutput,
    /// Draw directly into the final presentation `target_view` (eliminates `scene_blit`).
    FinalSwapchain,
}

#[derive(Debug, Clone, Copy)]
enum SceneCameraMode {
    Ortho,
    Perspective {
        fov_deg: f32,
        near_z: f32,
        far_z: f32,
    },
}

#[derive(Debug, Clone, Copy)]
struct SceneLight {
    position: [f32; 3],
    angles: [f32; 3],
    color: [f32; 3],
    intensity: f32,
    radius: f32,
    cast_shadow: bool,
}

#[derive(Debug, Clone)]
struct CompiledCameraKeyframe {
    timestamp: f32,
    eye: [f32; 3],
    center: [f32; 3],
    up: [f32; 3],
}

#[derive(Debug, Clone)]
struct CompiledCameraTrack {
    duration: f32,
    keyframes: Vec<CompiledCameraKeyframe>,
}

#[derive(Debug, Clone)]
struct CompiledCameraPath {
    tracks: Vec<CompiledCameraTrack>,
    total_duration: f32,
}

impl CompiledCameraPath {
    fn load(assets: &SceneAssetSource, path_files: &[String]) -> Option<Self> {
        let mut tracks = Vec::new();
        for rel in path_files {
            let Some(txt) = assets.read_text(rel) else {
                continue;
            };
            let Ok(parsed) = serde_json::from_str::<CameraPathsFile>(&txt) else {
                continue;
            };
            for tr in parsed.paths {
                let mut keyframes: Vec<CompiledCameraKeyframe> = tr
                    .transforms
                    .iter()
                    .filter_map(|kf| {
                        Some(CompiledCameraKeyframe {
                            timestamp: kf.timestamp,
                            eye: parse_vec3_str(&kf.eye)?,
                            center: parse_vec3_str(&kf.center)?,
                            up: parse_vec3_str(&kf.up).unwrap_or([0.0, 1.0, 0.0]),
                        })
                    })
                    .collect();
                if keyframes.is_empty() {
                    continue;
                }
                keyframes.sort_by(|a, b| a.timestamp.total_cmp(&b.timestamp));
                let last_ts = keyframes.last().map_or(0.0, |k| k.timestamp);
                let dur = if tr.duration > 1e-3 {
                    tr.duration
                } else {
                    last_ts.max(1.0)
                };
                tracks.push(CompiledCameraTrack {
                    duration: dur,
                    keyframes,
                });
            }
        }
        if tracks.is_empty() {
            return None;
        }
        let total_duration: f32 = tracks.iter().map(|t| t.duration).sum();
        Some(Self {
            tracks,
            total_duration: total_duration.max(1.0),
        })
    }

    fn evaluate(&self, time_sec: f32) -> ([f32; 3], [f32; 3], [f32; 3]) {
        let mut t = time_sec.rem_euclid(self.total_duration);
        let mut chosen = &self.tracks[0];
        for tr in &self.tracks {
            if t <= tr.duration {
                chosen = tr;
                break;
            }
            t -= tr.duration;
        }
        let kfs = &chosen.keyframes;
        if kfs.len() == 1 || t <= kfs[0].timestamp {
            return (kfs[0].eye, kfs[0].center, normalize_vec3(kfs[0].up));
        }
        let last = &kfs[kfs.len() - 1];
        if t >= last.timestamp {
            return (last.eye, last.center, normalize_vec3(last.up));
        }
        for pair in kfs.windows(2) {
            let (a, b) = (&pair[0], &pair[1]);
            if t >= a.timestamp && t <= b.timestamp {
                let span = (b.timestamp - a.timestamp).max(1e-5);
                let raw_u = ((t - a.timestamp) / span).clamp(0.0, 1.0);
                // Smooth ease-in-out between track keyframes for fluid camera motion.
                let u = raw_u * raw_u * (3.0 - 2.0 * raw_u);
                let lerp3 = |p: [f32; 3], q: [f32; 3]| -> [f32; 3] {
                    [
                        p[0] + (q[0] - p[0]) * u,
                        p[1] + (q[1] - p[1]) * u,
                        p[2] + (q[2] - p[2]) * u,
                    ]
                };
                return (
                    lerp3(a.eye, b.eye),
                    lerp3(a.center, b.center),
                    normalize_vec3(lerp3(a.up, b.up)),
                );
            }
        }
        (last.eye, last.center, normalize_vec3(last.up))
    }
}

fn normalize_vec3(v: [f32; 3]) -> [f32; 3] {
    let len = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    if len > 1e-6 {
        [v[0] / len, v[1] / len, v[2] / len]
    } else {
        [0.0, 1.0, 0.0]
    }
}

/// Projection and eye of an orthographic scene that shows `visible` units around `center`.
fn ortho_view(center: [f32; 2], visible: [f32; 2]) -> (Mat4, [f32; 3]) {
    let [cx, cy] = center;
    let [width, height] = visible;
    let projection = Mat4::ortho_wgpu(
        cx - width * 0.5,
        cx + width * 0.5,
        cy - height * 0.5,
        cy + height * 0.5,
        -10000.0,
        10000.0,
    );
    (projection, [cx, cy, 1000.0])
}

/// Converts a Wallpaper Engine 3D camera object's `origin` + Euler `angles` (`[pitch, yaw, roll]`
/// in radians) into `(eye, center, up)` for `Mat4::look_at_rh` using the exact same right-handed
/// `Mat4::rotate_euler_xyz` rotation matrix used for all 3D scene objects.
fn camera_object_look_at(origin: [f32; 3], angles: [f32; 3]) -> ([f32; 3], [f32; 3], [f32; 3]) {
    let rot = Mat4::rotate_euler_xyz(angles[0], angles[1], angles[2]);
    // Local camera forward = (0, 0, -1) -> -column 2 of `rot`.
    let forward = normalize_vec3([-rot.0[8], -rot.0[9], -rot.0[10]]);
    // Local camera up = (0, 1, 0) -> column 1 of `rot`.
    let up = normalize_vec3([rot.0[4], rot.0[5], rot.0[6]]);
    let center = [
        origin[0] + forward[0],
        origin[1] + forward[1],
        origin[2] + forward[2],
    ];
    (origin, center, up)
}

/// Part of a layer's quad, as triangles.
#[derive(Clone)]
struct QuadRegion {
    vertices: wgpu::Buffer,
    count: u32,
}

/// Which cells of a grid over the image of a layer its mesh takes something from.
#[derive(Clone, PartialEq)]
struct UsedCells(Vec<bool>);

impl UsedCells {
    const SIDE: usize = 64;

    fn of_mesh(vertices: &[SceneVertex], indices: &[u16]) -> Self {
        let side = Self::SIDE as f32;
        let mut cells = vec![false; Self::SIDE * Self::SIDE];
        for triangle in indices.as_chunks::<3>().0 {
            let corner = |index: u16| vertices.get(usize::from(index));
            let [Some(a), Some(b), Some(c)] = triangle.map(corner) else {
                continue;
            };
            // Past the edge, the image repeats its last pixels.
            let [a, b, c] = [a, b, c].map(|v| v.uv.map(|axis| axis.clamp(0.0, 1.0) * side));
            let turn = (b[0] - a[0]) * (c[1] - a[1]) - (c[0] - a[0]) * (b[1] - a[1]);
            let range = |axis: usize| {
                let low = a[axis].min(b[axis]).min(c[axis]) as usize;
                let high = a[axis].max(b[axis]).max(c[axis]) as usize;
                low.min(Self::SIDE - 1)..=high.min(Self::SIDE - 1)
            };
            for y in range(1) {
                for x in range(0) {
                    // Out if one side of the triangle leaves the whole cell on its other side.
                    let outside = [(a, b), (b, c), (c, a)].into_iter().any(|(from, to)| {
                        let (dx, dy) = (to[0] - from[0], to[1] - from[1]);
                        (0..4).all(|corner| {
                            let px = (x + (corner & 1)) as f32 - from[0];
                            let py = (y + (corner >> 1)) as f32 - from[1];
                            (dx * py - dy * px) * turn < 0.0
                        })
                    });
                    cells[y * Self::SIDE + x] |= !outside;
                }
            }
        }
        Self(cells)
    }

    /// With the cells at `margin` or less, as a fraction of the size of the image, and one more.
    fn grown(&self, margin: f32) -> Self {
        let by = (margin * Self::SIDE as f32).ceil() as usize + 1;
        let along = |cells: &[bool], step: usize, line: usize| {
            let mut out = vec![false; cells.len()];
            for first in (0..Self::SIDE).map(|n| n * line) {
                for at in (0..Self::SIDE).filter(|at| cells[first + at * step]) {
                    for near in at.saturating_sub(by)..=(at + by).min(Self::SIDE - 1) {
                        out[first + near * step] = true;
                    }
                }
            }
            out
        };
        Self(along(&along(&self.0, 1, Self::SIDE), Self::SIDE, 1))
    }

    fn share(&self) -> f32 {
        self.0.iter().filter(|used| **used).count() as f32 / self.0.len() as f32
    }

    /// The used part of `quad`, whose image goes from 0 to 1 in `whole`.
    fn cut(&self, quad: &[SceneVertex], whole: &[SceneVertex]) -> Option<Vec<SceneVertex>> {
        let corner = |uv: [f32; 2]| {
            let near = |v: &SceneVertex| (0..2).all(|axis| (v.uv[axis] - uv[axis]).abs() < 1e-4);
            whole.iter().position(near).map(|at| quad[at])
        };
        let origin = corner([0.0, 0.0])?;
        let (right, down) = (corner([1.0, 0.0])?, corner([0.0, 1.0])?);
        let at = |x: usize, y: usize| {
            let [u, v] = [x, y].map(|cell| cell as f32 / Self::SIDE as f32);
            let mut vertex = origin;
            for axis in 0..3 {
                vertex.pos[axis] += u * (right.pos[axis] - origin.pos[axis])
                    + v * (down.pos[axis] - origin.pos[axis]);
            }
            for axis in 0..2 {
                vertex.uv[axis] +=
                    u * (right.uv[axis] - origin.uv[axis]) + v * (down.uv[axis] - origin.uv[axis]);
            }
            for axis in 0..4 {
                vertex.uv4[axis] += u * (right.uv4[axis] - origin.uv4[axis])
                    + v * (down.uv4[axis] - origin.uv4[axis]);
            }
            vertex
        };
        let mut triangles = Vec::new();
        for (y, row) in self.0.as_chunks::<{ Self::SIDE }>().0.iter().enumerate() {
            let mut x = 0;
            while x < Self::SIDE {
                let run = row[x..].iter().take_while(|used| **used).count();
                if run > 0 {
                    let [a, b] = [at(x, y), at(x + run, y)];
                    let [c, d] = [at(x, y + 1), at(x + run, y + 1)];
                    triangles.extend([a, b, c, c, b, d]);
                }
                x += run.max(1);
            }
        }
        Some(triangles)
    }
}

/// How far from each pixel an effect that writes the image of a layer reads the one before it, as a
/// fraction of its size. `None` for the effects that are not known here.
fn effect_reach(
    shader: &str,
    combos: &BTreeMap<String, i64>,
    pass: &CompiledPass,
    (width, height): (u32, u32),
) -> Option<f32> {
    if !pass.scripted_constants.is_empty() || !pass.animated_constants.is_empty() {
        return None;
    }
    let combo = |name: &str| combos.get(name).copied().unwrap_or(0);
    let number = |name: &str, default: f32| {
        let Some(value) = pass.constants.get(name) else {
            return Some(default);
        };
        value
            .as_f64()
            .map(|number| number as f32)
            .or_else(|| value.as_str()?.trim().parse().ok())
            .map(f32::abs)
    };
    let reach = match shader.strip_prefix("effects/")? {
        "opacity" | "pulse" | "tint" | "xray" => 0.0,
        "shake" => {
            let most = match combo("AUDIOPROCESSING") {
                0 => 1.0,
                _ => 1.0 + number("audioamount", 1.0)?,
            };
            number("strength", 0.1)?.powi(2) * most * 1.01
        }
        "waterwaves" => number("strength", 0.1)?.powi(2),
        "cursorripple_combine" => 0.1 * number("ripplestrength", 1.0)?,
        "foliagesway" if combo("MODE") == 0 => {
            let aspect = width as f32 / height.max(1) as f32 * number("ratio", 1.0)?;
            4.0 * 0.005 * number("strength", 0.4)?.powi(2) * aspect.hypot(1.0 / aspect)
        }
        _ => return None,
    };
    reach.is_finite().then_some(reach)
}

/// Leaves out of `passes`, which draw the image that a mesh takes its pieces from, the parts of it
/// that no piece shows and no later pass reads. Meshes tend to use less than half of their image.
fn draw_only_what_the_mesh_shows(
    gpu: &GpuContext,
    passes: &mut [CompiledPass],
    image_size: (u32, u32),
    used: &UsedCells,
    [quad, unpadded]: &[[SceneVertex; 6]; 2],
) {
    let mut margin = 0.0;
    let mut last: Option<(UsedCells, PassGeometry, Option<QuadRegion>)> = None;
    for pass in passes.iter_mut().rev() {
        let draws_image = matches!(&pass.target, PassTarget::Offscreen(target) if target.texture_size == image_size);
        let vertices = match pass.geometry {
            PassGeometry::LayerQuad if draws_image => Some(quad),
            PassGeometry::LayerQuadUnpadded if draws_image => Some(unpadded),
            _ => None,
        };
        if let Some(vertices) = vertices {
            let cells = used.grown(margin);
            if cells.share() > 0.9 {
                return;
            }
            pass.region = match &last {
                Some((same, geometry, region)) if *same == cells && *geometry == pass.geometry => {
                    region.clone()
                }
                _ => cells
                    .cut(vertices, unpadded)
                    .map(|vertices| quad_region(gpu, &vertices)),
            };
            last = Some((cells, pass.geometry, pass.region.clone()));
        }
        // From here back, everything may be read.
        let Some(reach) = pass.reach else { return };
        margin += reach;
    }
}

fn quad_region(gpu: &GpuContext, vertices: &[SceneVertex]) -> QuadRegion {
    let bytes = SceneVertex::slice_as_bytes(vertices);
    let buffer = gpu.device().create_buffer(&wgpu::BufferDescriptor {
        label: Some("quad-region"),
        size: bytes.len() as u64,
        usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    gpu.queue().write_buffer(&buffer, 0, bytes);
    QuadRegion {
        vertices: buffer,
        count: vertices.len() as u32,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PassGeometry {
    /// Skinned or static `.mdl` puppet triangle mesh (`puppet_vb` + `puppet_ib`).
    PuppetMesh,
    /// Layer's aligned quad with `primary_tex.uv_scale` baked into UVs (for direct base texture sampling).
    LayerQuad,
    /// Layer's aligned quad with unpadded `[0..1]` UVs (for effect passes sampling offscreen RTs).
    LayerQuadUnpadded,
    /// Local passthrough compose capture (`layer.vertex_buffer` with `world_mvp` sampling `scene_rt` into `ping_a`).
    LocalComposeCapture,
    /// Fullscreen clip-space NDC quad (`[-1..+1, -1..+1, 0]`).
    NdcQuad,
}

/// Compact post-compilation uniform layout retained after dropping `glsl_450` / `wgsl` source strings.
struct CompactStageUniforms {
    uniforms: Vec<ReflectedUniform>,
    buffer_size: u32,
}

/// Shared pool of off-screen `Rgba8Unorm` render targets reused sequentially across layers and effects.
///
/// Because scene layers execute strictly sequentially (layer `i` finishes writing to `SceneOutput`
/// before layer `i + 1` starts), sharing `(ping_a, ping_b, fbos...)` across layers slashes RT VRAM/RAM
/// by 5×–8× on multi-effect scenes with zero aliasing.
#[derive(Default)]
struct RenderTargetPool {
    slots: HashMap<TargetSize, Vec<Arc<GpuTexture>>>,
    tinted_images: HashMap<TargetSize, Arc<GpuTexture>>,
}

impl RenderTargetPool {
    fn get_or_alloc(
        &mut self,
        gpu: &GpuContext,
        size: impl Into<TargetSize>,
        slot: usize,
    ) -> Arc<GpuTexture> {
        let size = size.into();
        let entry = self.slots.entry(size).or_default();
        while entry.len() <= slot {
            let label = format!("rt-pool-{}x{}-{}", size.drawn.0, size.drawn.1, entry.len());
            entry.push(size.allocate(gpu, &label));
        }
        Arc::clone(&entry[slot])
    }

    /// Target for the image of a layer with its color and opacity. No effect writes to it.
    fn tinted_image(&mut self, gpu: &GpuContext, size: TargetSize) -> Arc<GpuTexture> {
        let target = self.tinted_images.entry(size).or_insert_with(|| {
            let label = format!("tinted-image-{}x{}", size.drawn.0, size.drawn.1);
            size.allocate(gpu, &label)
        });
        Arc::clone(target)
    }
}

/// Size of an image that effects draw.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct TargetSize {
    drawn: (u32, u32),
    /// Size that shaders take it to have, if it is drawn at the size its layer has on screen. An
    /// effect that measures in pixels then looks the same at any size.
    nominal: Option<(u32, u32)>,
}

impl TargetSize {
    const fn of(target: &GpuTexture) -> Self {
        Self {
            drawn: target.texture_size,
            nominal: target.shader_size,
        }
    }

    fn allocate(self, gpu: &GpuContext, label: &str) -> Arc<GpuTexture> {
        let (width, height) = self.drawn;
        let mut target = GpuTexture::render_target(gpu, width, height, OFFSCREEN_FORMAT, label);
        target.shader_size = self.nominal;
        Arc::new(target)
    }
}

impl From<(u32, u32)> for TargetSize {
    fn from((width, height): (u32, u32)) -> Self {
        Self {
            drawn: (width.max(1), height.max(1)),
            nominal: None,
        }
    }
}

/// Pixels that the images of a layer get for each one that it takes on screen. Every effect samples
/// the image of the previous one, so a long chain of them would blur a layer drawn at its exact size.
const EFFECT_DETAIL: f32 = 2.0;

/// Keeps the images that the effects of a layer draw at the size that the layer has on screen, which
/// changes with the zoom of the scene and the scale of the layer.
#[derive(Debug, Clone)]
struct FittedTargets {
    /// Longest side of the images when a unit of the layer takes a pixel on screen.
    side: f32,
    nominal: (u32, u32),
    /// Shortest and longest that the longest side of the images can be.
    limits: [u32; 2],
    drawn_side: u32,
    /// Longest side that was needed since `checked_at`.
    peak: u32,
    checked_at: f32,
    /// Seconds that images larger than needed are kept.
    patience: f32,
}

impl FittedTargets {
    /// `pixels` is what a unit of the layer takes on screen.
    fn new(side: f32, nominal: (u32, u32), limits: [u32; 2], pixels: f32) -> Self {
        let mut fitted = Self {
            side,
            nominal,
            limits,
            drawn_side: 0,
            peak: 0,
            checked_at: 0.0,
            patience: 1.0,
        };
        fitted.drawn_side = fitted.needed_side(pixels);
        fitted
    }

    fn needed_side(&self, pixels: f32) -> u32 {
        let side = self.side * pixels;
        if side <= self.limits[0] as f32 * 1.01 {
            return self.limits[0];
        }
        // In steps, so that layers of about the same size share their images.
        (((side / 32.0).ceil() * 32.0) as u32).clamp(self.limits[0], self.limits[1])
    }

    fn size(&self) -> TargetSize {
        let (width, height) = self.nominal;
        let scale = self.drawn_side as f32 / width.max(height) as f32;
        let scaled = |side: u32| ((side as f32 * scale).round() as u32).max(1);
        TargetSize {
            drawn: (scaled(width), scaled(height)),
            nominal: Some(self.nominal),
        }
    }

    /// Follows the layer to its current size on screen. Returns whether the images have to change.
    fn follow(&mut self, pixels: f32, time_sec: f32) -> bool {
        let needed = self.needed_side(pixels);
        self.peak = self.peak.max(needed);
        if needed as f32 > self.drawn_side as f32 * 1.15 {
            self.drawn_side = (needed + needed / 8).min(self.limits[1]);
            // A layer that grows after it shrank may keep doing so.
            self.patience = (self.patience * 2.0).min(60.0);
            return true;
        }
        if (time_sec - self.checked_at).abs() < self.patience {
            return false;
        }
        self.checked_at = time_sec;
        let peak = std::mem::replace(&mut self.peak, needed);
        let shrinks = peak as f32 * 1.1 < self.drawn_side as f32
            || (peak == self.limits[0] && peak < self.drawn_side);
        if shrinks {
            self.drawn_side = peak;
        }
        shrinks
    }
}

/// How much a mesh enlarges the most stretched part of its image, whose size in units is `size`.
fn mesh_stretch(mesh: &frame_pkg::MdlSubmesh, size: [f32; 2]) -> f32 {
    let area = |[a, b, c]: [[f32; 2]; 3]| {
        ((b[0] - a[0]) * (c[1] - a[1]) - (c[0] - a[0]) * (b[1] - a[1])).abs()
    };
    let mut largest = 1.0_f32;
    for &[a, b, c] in mesh.indices.as_chunks::<3>().0 {
        let corner = |index: u16| mesh.vertices.get(usize::from(index));
        let (Some(a), Some(b), Some(c)) = (corner(a), corner(b), corner(c)) else {
            continue;
        };
        let shown = area([a, b, c].map(|v| [v.position[0], v.position[1]]));
        let of_image =
            area([a, b, c].map(|v| [v.tex_coord[0] * size[0], v.tex_coord[1] * size[1]]));
        // Slivers say nothing about the detail that the image needs.
        if shown > 8.0 {
            largest = largest.max((shown / of_image).sqrt());
        }
    }
    largest
}

struct SpriteSheetAnim {
    sheet: Arc<SpriteSheet>,
    /// Optional explicit frame index set by SceneScript `getTextureAnimation().setFrame(idx)`.
    frame_override: Cell<Option<usize>>,
}

impl SpriteSheetAnim {
    fn evaluate(&self, time_sec: f32) -> ([f32; 2], [f32; 4], usize) {
        let sheet = &*self.sheet;
        if sheet.frames.is_empty() {
            return ([0.0, 0.0], [1.0, 0.0, 0.0, 1.0], 0);
        }
        let chosen = if let Some(forced) = self.frame_override.get() {
            &sheet.frames[forced.min(sheet.frames.len() - 1)]
        } else {
            let t = if sheet.total_duration > 1e-5 {
                time_sec.rem_euclid(sheet.total_duration)
            } else {
                0.0
            };
            let mut acc = 0.0f32;
            let mut picked = &sheet.frames[0];
            for f in &sheet.frames {
                acc += frame_duration(f);
                if t < acc {
                    picked = f;
                    break;
                }
            }
            picked
        };
        let page_idx = (chosen.image_id as usize).min(sheet.page_sizes.len().saturating_sub(1));
        let (pw, ph) = sheet.page_sizes.get(page_idx).copied().unwrap_or((1, 1));
        let tw = pw.max(1) as f32;
        let th = ph.max(1) as f32;
        let trans = [chosen.x / tw, chosen.y / th];
        let rot = [
            chosen.width / tw,
            chosen.width_y / th,
            chosen.height_x / tw,
            chosen.height / th,
        ];
        (trans, rot, page_idx)
    }
}

/// Timeline animation of a layer property or of a shader constant.
struct BoundTimeline {
    track: TimelineTrack,
    /// Number of the timeline in the script engine, if scripts can play it.
    scripted: Option<usize>,
    /// Whether it stays on its first frame until a script plays it.
    starts_paused: bool,
    /// Frame last written to a layer property.
    written: Cell<Option<f32>>,
}

impl BoundTimeline {
    /// `sibling` finds the timeline of another property of the same object, which this one may
    /// follow.
    fn new<'a>(
        animation: &Value,
        owner: &str,
        property: &str,
        scripted: &ScriptedTimelines,
        sibling: impl Fn(&str) -> Option<&'a Value>,
    ) -> Option<Self> {
        let track = TimelineTrack::from_animation_json(animation)?;
        let leader = track
            .linked_to()
            .and_then(sibling)
            .and_then(TimelineTrack::from_animation_json);
        Some(Self {
            scripted: scripted.number(owner, property),
            starts_paused: leader.as_ref().unwrap_or(&track).starts_paused(),
            written: Cell::default(),
            track,
        })
    }

    /// Seconds that it plays by itself when the scene opens, if it plays once.
    fn opening_sec(&self) -> f32 {
        let plays_once = matches!(self.track.mode(), TimelineMode::Single);
        if plays_once && !self.starts_paused && self.track.fps() > 0.0 {
            self.track.length() / self.track.fps()
        } else {
            0.0
        }
    }

    /// Frame to show: where the scripts left it, or the one that corresponds to `time_sec`.
    fn frame(&self, time_sec: f32, script_frames: &[f32]) -> f32 {
        match self.scripted {
            Some(number) => script_frames.get(number).copied().unwrap_or(0.0),
            None if self.starts_paused => 0.0,
            None => self.track.frame_at(time_sec),
        }
    }

    /// Frame to write to a layer property, if any. Without `script_frames`, only the timelines that
    /// follow the scene clock are due; with them, only the scripted ones. A timeline at rest is
    /// written once, so that scripts can set the property themselves.
    fn frame_due(&self, time_sec: f32, script_frames: Option<&[f32]>) -> Option<f32> {
        if self.scripted.is_some() != script_frames.is_some() {
            return None;
        }
        let frame = self.frame(time_sec, script_frames.unwrap_or_default());
        let last = self.written.replace(Some(frame));
        let can_rest = self.scripted.is_some() || self.starts_paused;
        (!can_rest || last != Some(frame)).then_some(frame)
    }
}

/// Numbers of the timelines scripts can play, by object and property.
#[derive(Default)]
struct ScriptedTimelines(HashMap<(String, String), usize>);

impl ScriptedTimelines {
    fn new(timelines: &[ScriptTimeline]) -> Self {
        let key = |t: &ScriptTimeline| (t.owner.clone(), t.property.clone());
        Self(timelines.iter().map(key).zip(0..).collect())
    }

    fn number(&self, owner: &str, property: &str) -> Option<usize> {
        if self.0.is_empty() {
            return None;
        }
        self.0
            .get(&(owner.to_string(), property.to_string()))
            .copied()
    }
}

/// Shader constant animated by a timeline.
struct AnimatedConstant {
    key: String,
    timeline: BoundTimeline,
    base: [f32; 4],
}

impl AnimatedConstant {
    fn value(&self, time_sec: f32, script_frames: &[f32]) -> [f32; 4] {
        let frame = self.timeline.frame(time_sec, script_frames);
        self.timeline.track.eval_frame(frame, self.base)
    }
}

/// Shader constant computed by a script.
struct ScriptedConstant {
    key: String,
    script: ScriptHandle,
    /// Last value: a number, or a vector for constants such as colors.
    value: RefCell<ScriptValue>,
}

impl ScriptedConstant {
    /// Compiles the script of `raw`, a constant of the object `owner` whose value without the script
    /// is `resolved`.
    #[allow(clippy::too_many_arguments)]
    fn compile(
        se: &mut SceneScriptEngine,
        owner: &str,
        label: &str,
        key: &str,
        raw: &Value,
        resolved: Option<&Value>,
        user_props: &BTreeMap<String, Value>,
        layer_info: &ScriptLayerInfo,
        stats: &mut LoadStats,
    ) -> Option<Self> {
        let source = raw.get("script").and_then(Value::as_str)?;
        let target = ScriptTarget {
            owner,
            property: key,
            effect: None,
        };
        match se.compile_property_of(
            target,
            &format!("{label}.{key}"),
            source,
            raw.get("scriptproperties"),
            user_props,
            &constant_to_script_value(resolved),
            layer_info,
        ) {
            Ok((script, value)) => {
                stats.scripts_loaded += 1;
                Some(Self {
                    key: key.to_string(),
                    script,
                    value: RefCell::new(value),
                })
            }
            Err(err) => {
                tracing::warn!("{err}");
                None
            }
        }
    }

    /// Runs the script. `animated` is the value from the timeline of the constant, if it has one.
    fn step(&self, se: &mut SceneScriptEngine, animated: Option<[f32; 4]>) -> [f32; 4] {
        let mut value = self.value.borrow_mut();
        if let Some([x, y, z, _]) = animated {
            match &mut *value {
                ScriptValue::Float(v) => *v = x,
                ScriptValue::Vec2(v) => *v = [x, y],
                ScriptValue::Vec3(v) => *v = [x, y, z],
                _ => {}
            }
        }
        let next = se.update_value(self.script, &value);
        let components = match next {
            ScriptValue::Float(v) => [v; 4],
            ScriptValue::Vec2([x, y]) => [x, y, 0.0, 0.0],
            ScriptValue::Vec3([x, y, z]) => [x, y, z, 1.0],
            _ => return [0.0; 4],
        };
        if components.iter().all(|c| c.is_finite()) {
            *value = next;
        }
        components
    }
}

/// Initial value of a scripted constant. Its type decides what the script receives and returns.
fn constant_to_script_value(value: Option<&Value>) -> ScriptValue {
    match value {
        Some(Value::Number(n)) => ScriptValue::Float(n.as_f64().unwrap_or(1.0) as f32),
        Some(Value::Bool(b)) => ScriptValue::Float(f32::from(u8::from(*b))),
        Some(Value::String(s)) => {
            let numbers: Vec<f32> = s
                .split(|c: char| c.is_whitespace() || c == ',')
                .filter_map(|n| n.parse().ok())
                .collect();
            match numbers[..] {
                [x] => ScriptValue::Float(x),
                [x, y] => ScriptValue::Vec2([x, y]),
                [x, y, z, ..] => ScriptValue::Vec3([x, y, z]),
                [] => ScriptValue::Float(1.0),
            }
        }
        _ => ScriptValue::Float(1.0),
    }
}

/// Runs a pass only while an effect is shown or, for the copy that stands in for it, hidden.
#[derive(Clone, Copy)]
struct PassSwitch {
    /// Index in [`PreparedLayer::switched_effects`].
    effect: usize,
    when_shown: bool,
}

/// Effect that scripts show and hide: its own, or others through `getEffect()`.
struct SwitchedEffect {
    script: Option<(ScriptHandle, ScriptedEffect)>,
    /// [`SceneEffect::index`].
    index: usize,
    shown: Cell<bool>,
}

/// Texture slot of a material that shows album covers.
struct CoverSlot {
    /// Whether it shows the cover before the current one.
    previous: bool,
    /// Shape of the layer, as width over height. Covers are cropped to it.
    aspect: f32,
    /// What the slot shows while there is no cover.
    placeholder: Arc<GpuTexture>,
    /// What it shows now. No other slot has the same `Arc`: the passes that use it are found by it.
    shown: Arc<GpuTexture>,
}

struct CompiledPass {
    pipeline: wgpu::RenderPipeline,
    vs_uniforms: CompactStageUniforms,
    fs_uniforms: CompactStageUniforms,
    vs_ubo: Option<wgpu::Buffer>,
    fs_ubo: Option<wgpu::Buffer>,
    /// Last uploaded VS UBO bytes so static passes skip redundant per-frame `queue.write_buffer`.
    last_vs_ubo: RefCell<Vec<u8>>,
    /// Last uploaded FS UBO bytes so static passes skip redundant per-frame `queue.write_buffer`.
    last_fs_ubo: RefCell<Vec<u8>>,
    vs_layout: wgpu::BindGroupLayout,
    vs_samplers: Vec<ReflectedSampler>,
    fs_layout: wgpu::BindGroupLayout,
    fs_samplers: Vec<ReflectedSampler>,
    vs_bind_group: wgpu::BindGroup,
    fs_bind_group: wgpu::BindGroup,
    /// Optional per-page fragment bind groups for multi-page `TEXS` spritesheets (`image_id > 0`).
    page_fs_bind_groups: Vec<wgpu::BindGroup>,
    textures: Vec<Arc<GpuTexture>>,
    constants: BTreeMap<String, Value>,
    /// Optional SceneScript-driven `constantshadervalues` overrides evaluated per frame.
    scripted_constants: Vec<ScriptedConstant>,
    /// Optional timeline-keyframe animated `constantshadervalues` overrides evaluated per frame.
    animated_constants: Vec<AnimatedConstant>,
    geometry: PassGeometry,
    target: PassTarget,
    /// Optional GPU texture copies executed immediately before this pass (for explicit
    /// `command: "copy"` steps and read-write hazard snapshots such as `_rt_FullFrameBuffer`).
    pre_copies: Vec<(Arc<GpuTexture>, Arc<GpuTexture>)>,
    /// Set when the pass depends on an effect that a script can hide.
    switch: Option<PassSwitch>,
    /// What the pass reads instead while the layer has a color or an opacity of its own, if it takes
    /// the image of the layer straight from its texture.
    tinted: Option<BoundTextures>,
    /// Draws the image that the passes with `tinted` read. Only needed for them.
    only_tinted: bool,
    /// Set when only effects that scripts can hide come before the pass.
    untouched: Option<UntouchedInput>,
    /// A pass of an effect, whose `g_UserAlpha` is its own setting. In a material it is the
    /// opacity of the layer.
    is_effect: bool,
    /// How far from each pixel it may read the image of the layer, as a fraction of its size.
    /// `None` if it is not known.
    reach: Option<f32>,
    /// The part of the layer's quad to draw, if the rest never shows.
    region: Option<QuadRegion>,
}

/// How a pass does without the effects before its own while all of them are hidden.
struct UntouchedInput {
    /// How many there are.
    effects_before: usize,
    /// What the pass reads then: the image that they would have changed.
    bound: Option<BoundTextures>,
    /// Whether the pass only hands on that image, which the next effect can read by itself.
    is_copy: bool,
}

/// What a pass reads instead of its own textures.
#[derive(Clone, Copy, PartialEq, Eq)]
enum PassInput {
    Own,
    /// [`CompiledPass::tinted`]
    Tinted,
    /// [`CompiledPass::untouched`]
    Untouched,
}

/// Textures of a pass, bound for both shader stages.
struct BoundTextures {
    textures: Vec<Arc<GpuTexture>>,
    vs_bind_group: wgpu::BindGroup,
    fs_bind_group: wgpu::BindGroup,
}

impl CompiledPass {
    fn bind_groups(&self, input: PassInput, page: usize) -> [&wgpu::BindGroup; 2] {
        let untouched = self.untouched.as_ref().and_then(|u| u.bound.as_ref());
        let bound = match input {
            PassInput::Own => None,
            PassInput::Tinted => self.tinted.as_ref(),
            PassInput::Untouched => untouched,
        };
        match bound {
            Some(bound) => [&bound.vs_bind_group, &bound.fs_bind_group],
            None => {
                let of_page = self.page_fs_bind_groups.get(page);
                [&self.vs_bind_group, of_page.unwrap_or(&self.fs_bind_group)]
            }
        }
    }

    /// Binds `textures` with `new` in every slot that has `old`, or `None` if there is none.
    fn bind_replacing(
        &self,
        device: &wgpu::Device,
        textures: &[Arc<GpuTexture>],
        old: &Arc<GpuTexture>,
        new: &Arc<GpuTexture>,
        fallback_white: &Arc<GpuTexture>,
    ) -> Option<BoundTextures> {
        if !textures.iter().any(|texture| Arc::ptr_eq(texture, old)) {
            return None;
        }
        let textures: Vec<_> = textures
            .iter()
            .map(|texture| {
                Arc::clone(if Arc::ptr_eq(texture, old) {
                    new
                } else {
                    texture
                })
            })
            .collect();
        let bind = |layout, samplers, ubo: &Option<wgpu::Buffer>| {
            let ubo = ubo.as_ref();
            create_stage_bind_group_with_layout(
                device,
                layout,
                samplers,
                ubo,
                &textures,
                fallback_white,
            )
        };
        Some(BoundTextures {
            vs_bind_group: if self.vs_samplers.is_empty() {
                self.vs_bind_group.clone()
            } else {
                bind(&self.vs_layout, &self.vs_samplers, &self.vs_ubo)
            },
            fs_bind_group: bind(&self.fs_layout, &self.fs_samplers, &self.fs_ubo),
            textures,
        })
    }

    /// Samples `new` in every slot that sampled `old`.
    fn replace_texture(
        &mut self,
        device: &wgpu::Device,
        old: &Arc<GpuTexture>,
        new: &Arc<GpuTexture>,
        fallback_white: &Arc<GpuTexture>,
    ) {
        let bind = |textures: &[_]| self.bind_replacing(device, textures, old, new, fallback_white);
        let tinted = self.tinted.as_ref().and_then(|bound| bind(&bound.textures));
        let untouched = self.untouched.as_ref().and_then(|u| u.bound.as_ref());
        let untouched = untouched.and_then(|bound| bind(&bound.textures));
        if let Some(bound) = bind(&self.textures) {
            self.textures = bound.textures;
            self.vs_bind_group = bound.vs_bind_group;
            self.fs_bind_group = bound.fs_bind_group;
        }
        if tinted.is_some() {
            self.tinted = tinted;
        }
        if let (Some(input), Some(bound)) = (&mut self.untouched, untouched) {
            input.bound = Some(bound);
        }
    }

    /// Every texture that it can read, once for each slot.
    fn all_textures(&self) -> impl Iterator<Item = &Arc<GpuTexture>> {
        let untouched = self.untouched.as_ref().and_then(|u| u.bound.as_ref());
        let others = self.tinted.iter().chain(untouched);
        self.textures
            .iter()
            .chain(others.flat_map(|bound| &bound.textures))
    }
}

struct ScriptedF32 {
    handle: ScriptHandle,
    current: Cell<f32>,
}

struct ScriptedBool {
    handle: ScriptHandle,
    current: Cell<bool>,
}

struct ScriptedVec3 {
    handle: ScriptHandle,
    current: Cell<[f32; 3]>,
}

struct ScriptedString {
    handle: ScriptHandle,
    current: RefCell<String>,
}

#[derive(Default)]
struct LayerScripts {
    visible: Option<ScriptedBool>,
    alpha: Option<ScriptedF32>,
    color: Option<ScriptedVec3>,
    origin: Option<ScriptedVec3>,
    scale: Option<ScriptedVec3>,
    angles: Option<ScriptedVec3>,
    text: Option<ScriptedString>,
    /// `(rig_layer_index, scripted_blend)` overrides for puppet `animationlayers[].blend`.
    puppet_blends: Vec<(usize, ScriptedF32)>,
    /// Scripted `animationlayers[].rate`.
    puppet_rates: Vec<ScriptedRate>,
    /// Constants of effects that are never drawn. Their scripts can still feed the other ones.
    hidden_constants: Vec<ScriptedConstant>,
}

impl LayerScripts {
    /// Values that `init()` of the scripts gave to the properties of the layer.
    fn take_started(&self, se: &mut SceneScriptEngine) -> ScriptLayerChanges {
        let mut take = |script: Option<ScriptHandle>| script.and_then(|s| se.take_started(s));
        let mut vector = |script: &Option<ScriptedVec3>| match take(script.as_ref()?.handle.into())
        {
            Some(ScriptValue::Vec3(value)) => Some(value),
            _ => None,
        };
        let [color, origin, scale, angles] =
            [&self.color, &self.origin, &self.scale, &self.angles].map(&mut vector);
        ScriptLayerChanges {
            visible: match take(self.visible.as_ref().map(|s| s.handle)) {
                Some(ScriptValue::Bool(value)) => Some(value),
                _ => None,
            },
            alpha: match take(self.alpha.as_ref().map(|s| s.handle)) {
                Some(ScriptValue::Float(value)) => Some(value),
                _ => None,
            },
            text: match take(self.text.as_ref().map(|s| s.handle)) {
                Some(ScriptValue::String(value)) => Some(value),
                _ => None,
            },
            color,
            origin,
            scale,
            angles,
            ..Default::default()
        }
    }
}

/// Playback speed of a puppet animation layer, driven by a script (dances that follow the music).
struct ScriptedRate {
    rig_layer: usize,
    script: ScriptedF32,
    /// `(scene time, playback position)` at the last step.
    position: Cell<Option<(f32, f32)>>,
}

impl LayerScripts {
    /// Runs the speed scripts and advances their animations.
    fn step_puppet_rates(
        &self,
        rig: Option<&PuppetRig>,
        se: &mut SceneScriptEngine,
        time_sec: f32,
    ) {
        let Some(rig) = rig else {
            return;
        };
        for rate in &self.puppet_rates {
            let speed = se.update_f32(rate.script.handle, rate.script.current.get());
            rate.script.current.set(speed);
            let position = match rate.position.get() {
                Some((last, position)) => position + (time_sec - last).max(0.0) * speed,
                None => time_sec * speed,
            };
            rate.position.set(Some((time_sec, position)));
            rig.set_layer_time(rate.rig_layer, position);
        }
    }
}

#[derive(Default)]
struct LayerTimelines {
    visible: Option<(BoundTimeline, bool)>,
    alpha: Option<(BoundTimeline, f32)>,
    color: Option<(BoundTimeline, [f32; 3])>,
    origin: Option<(BoundTimeline, [f32; 3])>,
    scale: Option<(BoundTimeline, [f32; 3])>,
    angles: Option<(BoundTimeline, [f32; 3])>,
}

/// Identifies one pass of an effect of `layer` as the owner of timelines.
fn effect_owner(layer: &str, effect: &SceneEffect, pass: usize) -> String {
    let id = effect.id.unwrap_or_default();
    format!("{layer}{LAYER_KEY_SEPARATOR}{id}.{pass}")
}

/// Every timeline of the scene, for scripts to play. Empty if no script asks for one.
fn collect_script_timelines(objects: &[SceneObject]) -> Vec<ScriptTimeline> {
    let mut out: Vec<ScriptTimeline> = Vec::new();
    let asks = |source: &str| {
        script_mentions(source, "getAnimation") || script_mentions(source, "animationEvent")
    };
    if !any_script(objects, asks) {
        return out;
    }
    let mut add = |layer: &str, owner: &str, animations: Vec<(&str, &Value)>| {
        let first = out.len();
        let mut links = Vec::new();
        for (property, animation) in animations {
            let Some(track) = TimelineTrack::from_animation_json(animation) else {
                continue;
            };
            links.push(track.linked_to().map(str::to_string));
            out.push(ScriptTimeline {
                owner: owner.to_string(),
                layer: layer.to_string(),
                property: property.to_string(),
                name: track.name().to_string(),
                fps: track.fps(),
                length: track.length(),
                mode: match track.mode() {
                    TimelineMode::Loop => "loop",
                    TimelineMode::Mirror => "mirror",
                    TimelineMode::Single => "single",
                },
                starts_paused: track.starts_paused(),
                leader: out.len(),
                events: track.events().to_vec(),
            });
        }
        for (index, link) in links.into_iter().enumerate() {
            let leader = link.and_then(|key| out[first..].iter().position(|t| t.property == key));
            if let Some(leader) = leader {
                out[first + index].leader = first + leader;
            }
        }
    };
    for obj in objects.iter().filter(|obj| !obj.name.is_empty()) {
        let layer = layer_properties(obj)
            .into_iter()
            .filter_map(|(property, value)| Some((property, value?.animation_json()?)))
            .collect();
        add(&obj.name, &obj.name, layer);
        for effect in &obj.effects {
            for (index, pass) in effect.passes.iter().enumerate() {
                let constants = pass
                    .constantshadervalues
                    .iter()
                    .filter_map(|(key, value)| Some((key.as_str(), value.get("animation")?)))
                    .collect();
                add(
                    &obj.name,
                    &effect_owner(&obj.name, effect, index),
                    constants,
                );
            }
        }
    }
    out
}

impl LayerTimelines {
    /// `owner` is the name scripts know the layer by.
    #[allow(clippy::too_many_arguments)]
    fn from_object(
        obj: &SceneObject,
        owner: &str,
        scripted: &ScriptedTimelines,
        initial_visible: bool,
        origin: [f32; 3],
        scale: [f32; 3],
        angles: [f32; 3],
        color: [f32; 3],
        alpha: f32,
    ) -> Self {
        let animation_of = |property: &str| {
            layer_properties(obj)
                .into_iter()
                .find(|(name, _)| *name == property)
                .and_then(|(_, value)| value?.animation_json())
        };
        let bind = |property: &str| {
            let animation = animation_of(property)?;
            BoundTimeline::new(animation, owner, property, scripted, animation_of)
        };
        Self {
            visible: bind("visible").map(|t| (t, initial_visible)),
            alpha: bind("alpha").map(|t| (t, alpha)),
            color: bind("color").map(|t| (t, color)),
            origin: bind("origin").map(|t| (t, origin)),
            scale: bind("scale").map(|t| (t, scale)),
            angles: bind("angles").map(|t| (t, angles)),
        }
    }

    /// Seconds until the timelines that only play when the scene opens are over.
    fn opening_sec(&self) -> f32 {
        let vectors = [&self.color, &self.origin, &self.scale, &self.angles];
        let vectors = vectors.into_iter().flatten().map(|(timeline, _)| timeline);
        self.visible
            .iter()
            .map(|(timeline, _)| timeline)
            .chain(self.alpha.iter().map(|(timeline, _)| timeline))
            .chain(vectors)
            .map(BoundTimeline::opening_sec)
            .fold(0.0, f32::max)
    }

    const fn has_any(&self) -> bool {
        self.visible.is_some()
            || self.alpha.is_some()
            || self.color.is_some()
            || self.origin.is_some()
            || self.scale.is_some()
            || self.angles.is_some()
    }

    /// Writes the timelines that are due, see [`BoundTimeline::frame_due`].
    #[allow(clippy::too_many_arguments)]
    fn apply_to(
        &self,
        time_sec: f32,
        script_frames: Option<&[f32]>,
        visible: &Visibility,
        alpha: &Cell<f32>,
        color: &Cell<[f32; 3]>,
        origin: &Cell<[f32; 3]>,
        scale: &Cell<[f32; 3]>,
        angles: &Cell<[f32; 3]>,
    ) {
        if let Some((timeline, base)) = &self.visible
            && let Some(frame) = timeline.frame_due(time_sec, script_frames)
        {
            let base = f32::from(u8::from(*base));
            visible.set(timeline.track.eval_frame(frame, [base])[0] >= 0.5);
        }
        if let Some((timeline, base)) = &self.alpha
            && let Some(frame) = timeline.frame_due(time_sec, script_frames)
        {
            alpha.set(timeline.track.eval_frame(frame, [*base])[0].clamp(0.0, 1.0));
        }
        for (property, cell) in [
            (&self.color, color),
            (&self.origin, origin),
            (&self.scale, scale),
            (&self.angles, angles),
        ] {
            if let Some((timeline, base)) = property
                && let Some(frame) = timeline.frame_due(time_sec, script_frames)
            {
                cell.set(timeline.track.eval_frame(frame, *base));
            }
        }
    }
}

/// Whether a layer is drawn. A hidden layer also hides its children, but scripts and timelines only
/// deal with the setting of the layer itself.
struct Visibility {
    own: Cell<bool>,
    parents: Cell<bool>,
}

impl Visibility {
    const fn new(own: bool) -> Self {
        Self {
            own: Cell::new(own),
            parents: Cell::new(true),
        }
    }

    const fn get(&self) -> bool {
        self.own.get()
    }

    fn set(&self, visible: bool) {
        self.own.set(visible);
    }

    const fn is_shown(&self) -> bool {
        self.own.get() && self.parents.get()
    }
}

struct PreparedParticleNode {
    name: String,
    visible: Visibility,
    origin: Cell<[f32; 3]>,
    scale: Cell<[f32; 3]>,
    angles: Cell<[f32; 3]>,
    parent_transform: Cell<Mat4>,
    color: Cell<[f32; 3]>,
    alpha: Cell<f32>,
    timelines: LayerTimelines,
    scripts: LayerScripts,
    layer: Box<ParticleLayer>,
}

/// Zero-GPU-allocation controller node for hidden (`visible: false`) scene objects that execute
/// SceneScripts or timeline animations driving `shared.*` state or timers.
struct PreparedScriptController {
    name: String,
    parent_transform: Cell<Mat4>,
    parallax_depth: [f32; 2],
    visible: Visibility,
    origin: Cell<[f32; 3]>,
    scale: Cell<[f32; 3]>,
    angles: Cell<[f32; 3]>,
    color: Cell<[f32; 3]>,
    alpha: Cell<f32>,
    timelines: LayerTimelines,
    scripts: LayerScripts,
}

struct PreparedTextLayer {
    name: String,
    visible: Visibility,
    origin: Cell<[f32; 3]>,
    scale: Cell<[f32; 3]>,
    angles: Cell<[f32; 3]>,
    parent_transform: Cell<Mat4>,
    parallax_depth: [f32; 2],
    color: Cell<[f32; 3]>,
    brightness: f32,
    alpha: Cell<f32>,
    runtime_text: RefCell<Option<String>>,
    renderer: TextQuadRenderer,
    timelines: LayerTimelines,
    scripts: LayerScripts,
}

struct PreparedPuppetChannelmap {
    submesh: PreparedModelSubmesh,
    target_rt: Arc<GpuTexture>,
    ortho: Mat4,
}

struct PreparedLayer {
    name: String,
    /// A parent is hidden and nothing can show it, whatever this layer's own scripts say.
    group_hidden: bool,
    /// Size of the layer's quad and its center as a fraction of that size.
    quad: ([f32; 2], [f32; 2]),
    /// How far a script moved the quad by changing the layer's `alignment`.
    alignment_shift: Cell<[f32; 2]>,
    visible: Visibility,
    origin: Cell<[f32; 3]>,
    scale: Cell<[f32; 3]>,
    angles: Cell<[f32; 3]>,
    parent_transform: Cell<Mat4>,
    local_ortho: Mat4,
    parallax_depth: [f32; 2],
    color: Cell<[f32; 3]>,
    brightness: f32,
    alpha: Cell<f32>,
    fullscreen: bool,
    /// A composition layer: its image is the scene below it.
    is_compose: bool,
    /// True for `"sprite"` billboard objects (camera-facing world quad, e.g. `billboard4` sun flare).
    is_billboard_sprite: bool,
    /// True when `"camerarelative": true` offsets this layer's world origin by `eye_position`.
    camera_relative: bool,
    /// True for non-fullscreen audio visualizer compose layers (e.g. `Simple_Audio_Bars`) that can
    /// be skipped cleanly when audio is silent.
    skip_when_silent: bool,
    /// If `Some(rt)`, copy the current `scene_rt` into `rt` before executing this layer's passes.
    capture_scene_into: Option<Arc<GpuTexture>>,
    /// If `Some((rt, color))`, clear `rt` to `color` before executing this non-fullscreen compose layer's passes.
    clear_rt_before_passes: Option<(Arc<GpuTexture>, wgpu::Color)>,
    /// If `Some((rt, shared))`, this layer is never drawn: copy its finished image from the pooled
    /// `rt` into `shared`, which other layers sample as `_rt_imageLayerComposite_<id>`.
    composite_into: Option<(Arc<GpuTexture>, Arc<GpuTexture>)>,
    vertex_buffer: wgpu::Buffer,
    /// Optional unpadded `[0..1]` UV quad matching `vertex_buffer`'s pixel bounds (allocated only
    /// when `primary_tex.uv_scale != [1.0, 1.0]` so downstream effect passes never re-apply padding).
    unpadded_vertex_buffer: Option<wgpu::Buffer>,
    /// Full un-downscaled layer RT resolution `[rt_w, rt_h]` for `g_TexelSize` on downscaled FBO passes.
    rt_size: [f32; 2],
    /// Set if the images of its effects follow the size of the layer on screen.
    fitted: Option<FittedTargets>,
    /// Optional `.mdl` puppet mesh vertex/index buffers and skeletal rig evaluator (Stage S5).
    puppet_vb: Option<wgpu::Buffer>,
    puppet_ib: Option<wgpu::Buffer>,
    puppet_index_count: u32,
    puppet_rig: Option<PuppetRig>,
    puppet_morph: Option<PuppetMorphMesh>,
    /// Optional secondary `.mdl` puppet channelmap overlays (`puppettexturechannels`)
    /// rendered in texture space onto `ping_a` right after the base atlas pass.
    secondary_puppets: Vec<PreparedPuppetChannelmap>,
    /// Optional `TEXS` animated spritesheet frames & multi-page atlas metadata.
    spritesheet: Option<SpriteSheetAnim>,
    /// Optional live `Text` rasterizer backing an effect-bearing `Text` layer (`obj.effects` non-empty).
    text_source: Option<(TextQuadRenderer, RefCell<Option<String>>)>,
    timelines: LayerTimelines,
    scripts: LayerScripts,
    passes: Vec<CompiledPass>,
    /// Effects that scripts show and hide.
    switched_effects: Vec<SwitchedEffect>,
}

impl PreparedLayer {
    /// Whether `pass` is drawn, given the effects that are shown now and if the layer is `tinted`.
    fn runs(&self, pass: &CompiledPass, tinted: bool) -> bool {
        let is_switched_on = pass.switch.is_none_or(|switch| {
            self.switched_effects[switch.effect].shown.get() == switch.when_shown
        });
        let is_spare_copy = pass.untouched.as_ref().is_some_and(|input| input.is_copy)
            && self.input_of(pass, tinted) == PassInput::Untouched;
        is_switched_on && (tinted || !pass.only_tinted) && !is_spare_copy
    }

    fn input_of(&self, pass: &CompiledPass, tinted: bool) -> PassInput {
        let effects_before = pass.untouched.as_ref().map(|input| input.effects_before);
        let are_hidden = |count| {
            let effects: &[SwitchedEffect] = &self.switched_effects[..count];
            effects.iter().all(|effect| !effect.shown.get())
        };
        if tinted {
            PassInput::Tinted
        } else if effects_before.is_some_and(are_hidden) {
            PassInput::Untouched
        } else {
            PassInput::Own
        }
    }

    fn all_passes_mut(&mut self) -> impl Iterator<Item = &mut CompiledPass> {
        let of_puppets = self.secondary_puppets.iter_mut();
        self.passes
            .iter_mut()
            .chain(of_puppets.map(|puppet| &mut puppet.submesh.pass))
    }

    /// Images that follow the size of the layer on screen, see [`FittedTargets`].
    fn fitted_targets(&self) -> Vec<Arc<GpuTexture>> {
        let of_puppets = self.secondary_puppets.iter();
        let mut targets: Vec<Arc<GpuTexture>> = Vec::new();
        for pass in self
            .passes
            .iter()
            .chain(of_puppets.map(|puppet| &puppet.submesh.pass))
        {
            let drawn = match &pass.target {
                PassTarget::Offscreen(target) => Some(target),
                PassTarget::SceneOutput | PassTarget::FinalSwapchain => None,
            };
            let copied = pass.pre_copies.iter().flat_map(|(from, to)| [from, to]);
            for target in drawn.into_iter().chain(copied) {
                if target.shader_size.is_some()
                    && !targets.iter().any(|known| Arc::ptr_eq(known, target))
                {
                    targets.push(Arc::clone(target));
                }
            }
        }
        targets
    }

    /// Draws `new` instead of `old`, and samples it wherever `old` was sampled.
    fn replace_target(
        &mut self,
        device: &wgpu::Device,
        old: &Arc<GpuTexture>,
        new: &Arc<GpuTexture>,
        fallback_white: &Arc<GpuTexture>,
    ) {
        let replace = |target: &mut Arc<GpuTexture>| {
            if Arc::ptr_eq(target, old) {
                *target = Arc::clone(new);
            }
        };
        for puppet in &mut self.secondary_puppets {
            replace(&mut puppet.target_rt);
        }
        for pass in self.all_passes_mut() {
            pass.replace_texture(device, old, new, fallback_white);
            if let PassTarget::Offscreen(target) = &mut pass.target {
                replace(target);
            }
            for (from, to) in &mut pass.pre_copies {
                replace(from);
                replace(to);
            }
        }
    }

    /// Whether the layer has a color, a brightness or an opacity of its own.
    fn is_tinted(&self) -> bool {
        let [r, g, b] = self.color.get();
        [r, g, b, self.brightness, self.alpha.get()]
            .into_iter()
            .any(|v| (v - 1.0).abs() >= 1e-3)
    }
}

struct SceneBlitPass {
    pipeline: wgpu::RenderPipeline,
    bind_group: wgpu::BindGroup,
    _color_buffer: wgpu::Buffer,
}

struct SceneBloomPass {
    bloom_rt: Arc<GpuTexture>,
    extract_h_pipeline: wgpu::RenderPipeline,
    extract_h_bg: wgpu::BindGroup,
    blur_v_add_pipeline: wgpu::RenderPipeline,
    blur_v_add_bg: wgpu::BindGroup,
}

struct PreparedModelSubmesh {
    vertex_buffer: wgpu::Buffer,
    index_buffer: wgpu::Buffer,
    index_count: u32,
    pass: CompiledPass,
}

struct PreparedModel3D {
    name: String,
    visible: Visibility,
    origin: Cell<[f32; 3]>,
    scale: Cell<[f32; 3]>,
    angles: Cell<[f32; 3]>,
    parent_transform: Cell<Mat4>,
    parallax_depth: [f32; 2],
    color: Cell<[f32; 3]>,
    brightness: f32,
    alpha: Cell<f32>,
    reflected: bool,
    cast_shadow: bool,
    puppet_rig: Option<PuppetRig>,
    timelines: LayerTimelines,
    scripts: LayerScripts,
    submeshes: Vec<PreparedModelSubmesh>,
}

struct DepthTarget {
    size: (u32, u32),
    _texture: wgpu::Texture,
    view: wgpu::TextureView,
}

struct ShadowMapPass {
    atlas_dim: u32,
    tile_dim: u32,
    depth_tex: Arc<GpuTexture>,
    depth_attach: DepthTarget,
    pipeline: wgpu::RenderPipeline,
    ubo: wgpu::Buffer,
    bind_group: wgpu::BindGroup,
}

/// On-demand half-resolution screen-space ambient occlusion pass (`SCENESSAO`).
struct SsaoPass {
    size: (u32, u32),
    depth_tex: Arc<GpuTexture>,
    depth_attach: DepthTarget,
    depth_pipeline: wgpu::RenderPipeline,
    depth_ubo: wgpu::Buffer,
    depth_bg: wgpu::BindGroup,
    ao_tex: Arc<GpuTexture>,
    ao_pipeline: wgpu::RenderPipeline,
    ao_bg: wgpu::BindGroup,
}

struct DynamicImageTemplate {
    vertex_buffer: wgpu::Buffer,
    /// Size of the quad in `vertex_buffer`, which is centered.
    quad_size: [f32; 2],
    fallback_white: Arc<GpuTexture>,
    spritesheet: Option<SpriteSheetAnim>,
    pass: CompiledPass,
}

enum DynamicAssetTemplate {
    Image(Box<DynamicImageTemplate>),
    Particle(Box<ParticleLayer>),
}

struct DynamicImageInstance {
    name: String,
    template_key: String,
    sort_index: Option<usize>,
    visible: bool,
    origin: [f32; 3],
    scale: [f32; 3],
    angles: [f32; 3],
    color: [f32; 3],
    alpha: f32,
    /// Center of the quad as a fraction of its size, from the script's `alignment`.
    pivot: [f32; 2],
    vs_ubo: Option<wgpu::Buffer>,
    vs_bind_group: Option<wgpu::BindGroup>,
    /// Own fragment uniforms, so that every instance keeps its color.
    fs_uniforms: Option<(wgpu::Buffer, wgpu::BindGroup)>,
}

struct DynamicParticleInstance {
    name: String,
    sort_index: Option<usize>,
    visible: bool,
    layer: Box<ParticleLayer>,
}

enum DynamicSceneNode {
    Image(DynamicImageInstance),
    Particle(DynamicParticleInstance),
}

impl DynamicSceneNode {
    fn name(&self) -> &str {
        match self {
            Self::Image(i) => &i.name,
            Self::Particle(p) => &p.name,
        }
    }

    fn sort_index(&self) -> Option<usize> {
        match self {
            Self::Image(i) => i.sort_index,
            Self::Particle(p) => p.sort_index,
        }
    }

    fn set_sort_index(&mut self, idx: usize) {
        match self {
            Self::Image(i) => i.sort_index = Some(idx),
            Self::Particle(p) => p.sort_index = Some(idx),
        }
    }
}

enum SceneNode {
    Image(Box<PreparedLayer>),
    Model3D(Box<PreparedModel3D>),
    Particle(Box<PreparedParticleNode>),
    Text(Box<PreparedTextLayer>),
    ScriptController(Box<PreparedScriptController>),
}

/// A layer that listens to the cursor or stops clicks.
struct CursorTarget {
    node: usize,
    /// Left, right, bottom and top of the layer in its own units. Texts change theirs. `None` if it
    /// is not known what it covers on the screen, as in 3D: the cursor is always over it.
    bounds: Option<[f32; 4]>,
    /// Whether it gets events and stops clicks. Scripts can change it.
    is_solid: Cell<bool>,
    stops_clicks: bool,
}

/// What the cursor is doing. Layers are numbers of [`CursorTarget`]s.
#[derive(Default)]
struct CursorState {
    /// Where it was last, in the scene.
    world: [f32; 3],
    /// Layers it is over.
    over: Vec<usize>,
    /// Layers where the button was pressed, until it is released.
    pressed: Option<Vec<usize>>,
}

/// What every kind of layer has.
struct CommonProperties<'a> {
    name: &'a str,
    visible: &'a Visibility,
    alpha: &'a Cell<f32>,
    color: &'a Cell<[f32; 3]>,
    origin: &'a Cell<[f32; 3]>,
    scale: &'a Cell<[f32; 3]>,
    /// In radians.
    angles: &'a Cell<[f32; 3]>,
    timelines: &'a LayerTimelines,
    scripts: &'a LayerScripts,
}

impl CommonProperties<'_> {
    /// Current value of the properties that timelines animate, as scripts read them.
    fn animated_values(&self) -> ScriptLayerChanges {
        let LayerTimelines {
            visible,
            alpha,
            color,
            origin,
            scale,
            angles,
        } = self.timelines;
        ScriptLayerChanges {
            visible: visible.as_ref().map(|_| self.visible.get()),
            alpha: alpha.as_ref().map(|_| self.alpha.get()),
            color: color.as_ref().map(|_| self.color.get()),
            origin: origin.as_ref().map(|_| self.origin.get()),
            scale: scale.as_ref().map(|_| self.scale.get()),
            angles: angles
                .as_ref()
                .map(|_| self.angles.get().map(f32::to_degrees)),
            ..Default::default()
        }
    }
}

impl SceneNode {
    fn text(&self) -> Option<&TextQuadRenderer> {
        match self {
            Self::Text(layer) => Some(&layer.renderer),
            Self::Image(layer) => layer.text_source.as_ref().map(|(text, _)| text),
            _ => None,
        }
    }

    fn puppet_rig(&self) -> Option<&PuppetRig> {
        match self {
            Self::Image(layer) => layer.puppet_rig.as_ref(),
            Self::Model3D(model) => model.puppet_rig.as_ref(),
            _ => None,
        }
    }

    fn common(&self) -> CommonProperties<'_> {
        macro_rules! common {
            ($layer:ident) => {
                CommonProperties {
                    name: &$layer.name,
                    visible: &$layer.visible,
                    alpha: &$layer.alpha,
                    color: &$layer.color,
                    origin: &$layer.origin,
                    scale: &$layer.scale,
                    angles: &$layer.angles,
                    timelines: &$layer.timelines,
                    scripts: &$layer.scripts,
                }
            };
        }
        match self {
            Self::Image(layer) => common!(layer),
            Self::Model3D(layer) => common!(layer),
            Self::Particle(layer) => common!(layer),
            Self::Text(layer) => common!(layer),
            Self::ScriptController(layer) => common!(layer),
        }
    }
}

/// Transform hierarchy entry for a scene object with an `id`, enabling live per-frame
/// parent-child and `.mdl` `MDAT` puppet-attachment transform resolution.
struct SceneTransformEntry {
    parent_id: Option<u64>,
    attachment: Option<String>,
    node_index: Option<usize>,
    parallax_depth: [f32; 2],
    static_local: Mat4,
    static_visible: bool,
    /// Applied to the children of a composition layer that holds them; see [`content_warp`].
    content_warp: Option<Mat4>,
}

struct TransformEvalScratch {
    world_mats: Vec<Mat4>,
    visit_state: Vec<u8>,
    blend_overrides: Vec<Option<f32>>,
}

/// Multi-layer, multi-pass, 3D mesh, particle, puppet, text, light, sound, and SceneScript Wallpaper Engine scene renderer.
pub struct SceneRenderer {
    ortho_width: f32,
    ortho_height: f32,
    alignment: SceneAlignment,
    position: [f32; 2],
    /// How far `position` moves the view from the middle, in scene units.
    position_shift: Cell<[f32; 2]>,
    skip_text: bool,
    camera_mode: SceneCameraMode,
    camera_path: Option<CompiledCameraPath>,
    zoom: Cell<f32>,
    zoom_timeline: Option<(BoundTimeline, f32)>,
    zoom_script: Option<ScriptedF32>,
    camera_origin_script: Option<ScriptedVec3>,
    /// Layers that listen to the cursor or stop clicks, from bottom to top.
    cursor_targets: Vec<CursorTarget>,
    cursor: RefCell<CursorState>,
    /// The parallax of the last frame.
    parallax_shift: Cell<ParallaxShift>,
    /// Layers with timelines, and the values of them that scripts already know.
    animated_values: RefCell<Vec<(usize, ScriptLayerChanges)>>,
    /// Layers with a puppet whose bones scripts read.
    read_puppets: RefCell<Vec<usize>>,
    /// Texts, and the sizes of them that scripts already know. Empty if no script asks for sizes.
    text_sizes: RefCell<Vec<(usize, [f32; 2])>>,
    /// The view while there is no camera layer, which scripts can change. If there is one, its view.
    static_camera: Cell<ScriptCamera>,
    has_camera_layer: bool,
    /// How far a camera layer moves the view of an orthographic scene from the center of the scene.
    camera_offset: Cell<[f32; 2]>,
    camera_origin_timeline: Option<(BoundTimeline, [f32; 3])>,
    /// Size of the part of an orthographic scene that the last frame showed.
    visible_size: Cell<[f32; 2]>,
    /// Screen pixels that a unit of the scene takes without zoom. Infinite if it depends on the depth.
    pixels_per_unit: f32,
    clear_color: wgpu::Color,
    clear_enabled: bool,
    ambient_color: [f32; 3],
    skylight_color: [f32; 3],
    fog_distance_color: [f32; 3],
    fog_distance_params: [f32; 4],
    lights: Vec<SceneLight>,
    parallax: Cell<ScriptParallax>,
    /// Where the cursor has taken the parallax, from the center of the screen and upwards.
    parallax_cursor: Cell<[f32; 2]>,
    target_format: wgpu::TextureFormat,
    has_depth: bool,
    depth_target: RefCell<Option<DepthTarget>>,
    reflection_target: Option<(Arc<GpuTexture>, DepthTarget)>,
    shadow_map: Option<ShadowMapPass>,
    ssao_pass: Option<SsaoPass>,
    video_textures: Vec<(Arc<GpuTexture>, VideoTexturePlayer)>,
    ndc_quad_vb: wgpu::Buffer,
    scene_rt: Option<Arc<GpuTexture>>,
    refract_bg_rt: Option<Arc<GpuTexture>>,
    scene_blit: Option<SceneBlitPass>,
    scene_bloom: Option<SceneBloomPass>,
    nodes: Vec<SceneNode>,
    node_doc_indices: Vec<usize>,
    transform_entries: Vec<SceneTransformEntry>,
    transform_by_id: HashMap<u64, usize>,
    node_parents: Vec<Option<(u64, Option<String>)>>,
    has_parented_nodes: bool,
    transform_scratch: RefCell<TransformEvalScratch>,
    dynamic_templates: HashMap<String, DynamicAssetTemplate>,
    dynamic_nodes: RefCell<Vec<DynamicSceneNode>>,
    pending_layer_ops: RefCell<Vec<ScriptLayerOp>>,
    /// What scripts set on the layers that are still to be created.
    pending_layer_changes: RefCell<HashMap<String, ScriptLayerChanges>>,
    pending_sound_ops: RefCell<Vec<ScriptSoundOp>>,
    /// Scripts on the `volume` of sound layers, by layer name.
    sound_volume_scripts: Vec<(String, ScriptedF32)>,
    dyn_seed_counter: Cell<u64>,
    sound_specs: Vec<SoundLayerSpec>,
    uses_audio: bool,
    uses_media: bool,
    uses_pointer_buttons: bool,
    uses_pointer_position: bool,
    audio_spectrum: RefCell<AudioSpectrumSnapshot>,
    script_engine: Option<RefCell<SceneScriptEngine>>,
    last_time_sec: Cell<Option<f32>>,
    last_pointer: Cell<Option<[f32; 2]>>,
    pointer_state: Cell<[f32; 4]>,
    ubo_scratch: RefCell<Vec<u8>>,
    /// Where scripts left the timelines they can play, by number.
    timeline_frames: RefCell<Vec<f32>>,
    /// Cover of the track that is playing, and the one before.
    cover: Option<Arc<MediaCover>>,
    previous_cover: Option<Arc<MediaCover>>,
    cover_slots: Vec<CoverSlot>,
    fallback_white: Arc<GpuTexture>,
    report: SceneLoadReport,
}

impl SceneRenderer {
    /// Convenience constructor for headless off-screen rendering (`Rgba8Unorm`).
    pub fn load_offscreen(gpu: &GpuContext, assets: &SceneAssetSource) -> Result<Self> {
        Self::load_offscreen_for_viewport(gpu, assets, None)
    }

    /// Headless off-screen loader (`Rgba8Unorm`) sized to a known target viewport so `scene_rt`
    /// matches the final output resolution and aspect ratio cleanly.
    pub fn load_offscreen_for_viewport(
        gpu: &GpuContext,
        assets: &SceneAssetSource,
        max_viewport: Option<(u32, u32)>,
    ) -> Result<Self> {
        Self::load_offscreen_for_viewport_with_quality(
            gpu,
            assets,
            max_viewport,
            SceneQualityConfig::default(),
        )
    }

    /// Headless off-screen loader (`Rgba8Unorm`) with explicit [`SceneQualityConfig`] (e.g.
    /// `skip_text: true` for static Windows desktop/lock-screen still exports).
    pub fn load_offscreen_for_viewport_with_quality(
        gpu: &GpuContext,
        assets: &SceneAssetSource,
        max_viewport: Option<(u32, u32)>,
        quality: SceneQualityConfig,
    ) -> Result<Self> {
        let mut renderer = Self::load_for_viewport_with_quality(
            gpu,
            assets,
            wgpu::TextureFormat::Rgba8Unorm,
            max_viewport,
            quality,
        )?;
        // Headless PNG export never plays ambient audio; release encoded track bytes immediately.
        renderer.sound_specs.clear();
        renderer.sound_specs.shrink_to_fit();
        Ok(renderer)
    }

    /// Loads `scene.json`, models, materials, textures, effects, and WE shaders from `assets`
    /// and prepares all GPU pipelines, render targets, and bind groups for `target_format`.
    pub fn load(
        gpu: &GpuContext,
        assets: &SceneAssetSource,
        target_format: wgpu::TextureFormat,
    ) -> Result<Self> {
        Self::load_for_viewport(gpu, assets, target_format, None)
    }

    /// Loads a scene sized to `max_viewport` with default (`100%`) quality settings.
    pub fn load_for_viewport(
        gpu: &GpuContext,
        assets: &SceneAssetSource,
        target_format: wgpu::TextureFormat,
        max_viewport: Option<(u32, u32)>,
    ) -> Result<Self> {
        Self::load_for_viewport_with_quality(
            gpu,
            assets,
            target_format,
            max_viewport,
            SceneQualityConfig::default(),
        )
    }

    /// Loads a scene sized to `max_viewport` while honoring [`SceneQualityConfig`] knobs
    /// (render resolution scale, particle density, bloom, 3D shadow resolution, reflections, SSAO).
    pub fn load_for_viewport_with_quality(
        gpu: &GpuContext,
        assets: &SceneAssetSource,
        target_format: wgpu::TextureFormat,
        max_viewport: Option<(u32, u32)>,
        quality: SceneQualityConfig,
    ) -> Result<Self> {
        let _shared_pipelines = SharedPipelines::begin();
        let scale_f = f32::from(quality.render_scale_percent.clamp(50, 100)) / 100.0;
        let scaled_viewport = max_viewport.map(|(w, h)| {
            (
                ((w as f32 * scale_f).round() as u32).max(256),
                ((h as f32 * scale_f).round() as u32).max(144),
            )
        });
        let rt_max_dim = scaled_viewport.map_or(
            ((MAX_RT_DIM as f32 * scale_f).round() as u32).clamp(256, MAX_RT_DIM),
            |(w, h)| w.max(h).clamp(256, MAX_RT_DIM),
        );
        // Keep static uncompressed textures at full native resolution (up to `MAX_RT_DIM = 4096`)
        // at 100% render scale so zoomed-in character layers (e.g. 2474x2560 at scale 1.95 on a
        // 1080p screen) are never crushed before scaling up, while keeping embedded `.tex` video
        // decode capped to the monitor's scaled viewport for low VRAM usage.
        let max_video_tex_dim =
            scaled_viewport.map(|(w, h)| w.max(h).max((1920.0 * scale_f).round() as u32));
        let max_uncompressed_tex_dim = if quality.render_scale_percent >= 100 {
            scaled_viewport.map(|(w, h)| w.max(h).max(MAX_RT_DIM))
        } else {
            max_video_tex_dim
        };
        let particle_density_scale =
            f32::from(quality.particle_density_percent.clamp(25, 100)) / 100.0;
        let scene_text = assets
            .read_scene_json()
            .ok_or_else(|| RenderError::SceneAsset("scene.json not found".to_string()))?;
        let mut doc = SceneDocument::parse_str(&scene_text)
            .map_err(|e| RenderError::SceneAsset(format!("parse scene.json: {e}")))?;
        let user_props = assets.load_user_property_defaults();
        make_layer_names_unique(&mut doc.objects);
        mark_switched_effects(&mut doc.objects);
        let composite_sources = insert_composite_sources(&mut doc, &user_props);
        let doc = doc;
        let scripts_tint_layers = any_script(&doc.objects, |source| {
            script_assigns(source, ".alpha") || script_assigns(source, ".color")
        });
        let scripted_timelines = ScriptedTimelines::new(&collect_script_timelines(&doc.objects));

        let (ortho_w, ortho_h) = match doc.general.orthogonalprojection.as_ref() {
            Some(o) if o.width > 0 && o.height > 0 => (o.width, o.height),
            // `"auto": true` scenes (Wallpaper Engine's GIF template) can omit both dimensions.
            Some(_) => largest_image_size(&doc.objects, |obj| image_layer_size(assets, obj))
                .unwrap_or((1920, 1080)),
            None => (1920, 1080),
        };
        let active_cam_obj = doc
            .objects
            .iter()
            .find(|o| o.camera.as_deref() == Some("default"))
            .or_else(|| doc.objects.iter().find(|o| o.camera.is_some()))
            .filter(|o| obj_is_visible(o, &user_props));

        let mut camera_path_files: Vec<String> = Vec::new();
        if let Some(cam_obj) = active_cam_obj
            && let Some(ref p) = cam_obj.path
            && !p.trim().is_empty()
        {
            camera_path_files.push(p.clone());
        }
        for p in &doc.camera.paths {
            if !p.trim().is_empty() && !camera_path_files.iter().any(|existing| existing == p) {
                camera_path_files.push(p.clone());
            }
        }
        let camera_path = CompiledCameraPath::load(assets, &camera_path_files);

        let (camera_mode, [eye, center, up]) = if doc.general.orthogonalprojection.is_some() {
            let look = [[0.0, 0.0, 1.0], [0.0; 3], [0.0, 1.0, 0.0]];
            (SceneCameraMode::Ortho, look)
        } else if let Some(cam_obj) = active_cam_obj {
            let cam_origin = cam_obj
                .origin
                .as_ref()
                .and_then(|d| dynamic_to_vec3(d, &user_props))
                .or_else(|| doc.camera.eye.as_deref().and_then(parse_vec3_str))
                .unwrap_or([0.0, 0.0, 100.0]);
            let cam_angles = cam_obj
                .angles
                .as_ref()
                .and_then(|d| dynamic_to_vec3(d, &user_props))
                .unwrap_or([0.0, 0.0, 0.0]);
            let (eye, center, up) = camera_object_look_at(cam_origin, cam_angles);
            let mode = SceneCameraMode::Perspective {
                fov_deg: cam_obj
                    .fov
                    .or(doc.general.fov)
                    .unwrap_or(50.0)
                    .clamp(5.0, 160.0),
                near_z: doc.general.nearz.unwrap_or(0.01).max(1e-4),
                far_z: doc.general.farz.unwrap_or(10000.0),
            };
            (mode, [eye, center, up])
        } else {
            let eye = doc
                .camera
                .eye
                .as_deref()
                .and_then(parse_vec3_str)
                .unwrap_or([0.0, 0.0, 100.0]);
            let center = doc
                .camera
                .center
                .as_deref()
                .and_then(parse_vec3_str)
                .unwrap_or([0.0, 0.0, 0.0]);
            let up = doc
                .camera
                .up
                .as_deref()
                .and_then(parse_vec3_str)
                .unwrap_or([0.0, 1.0, 0.0]);
            let mode = SceneCameraMode::Perspective {
                fov_deg: doc.general.fov.unwrap_or(50.0).clamp(5.0, 160.0),
                near_z: doc.general.nearz.unwrap_or(0.01).max(1e-4),
                far_z: doc.general.farz.unwrap_or(10000.0),
            };
            (mode, [eye, center, up])
        };
        let zoom_value = active_cam_obj
            .and_then(|o| o.zoom.as_ref())
            .or(doc.general.zoom.as_ref());
        let zoom = zoom_value
            .and_then(|d| dynamic_to_f32(d, &user_props))
            .unwrap_or(1.0)
            .max(MIN_ZOOM);
        let camera_timeline = |property: &str| {
            let animation_of = |property: &str| match property {
                "zoom" => zoom_value?.animation_json(),
                "origin" => active_cam_obj?.origin.as_ref()?.animation_json(),
                _ => None,
            };
            let owner = active_cam_obj.map_or("", |o| o.name.as_str());
            BoundTimeline::new(
                animation_of(property)?,
                owner,
                property,
                &scripted_timelines,
                animation_of,
            )
        };
        let zoom_timeline = camera_timeline("zoom");
        let zoom_moves =
            zoom_timeline.is_some() || zoom_value.is_some_and(|zoom| zoom.has_script());
        let largest_zoom = zoom_timeline
            .as_ref()
            .map_or(zoom, |timeline| timeline.track.largest_f32(zoom).max(zoom));
        let resting_zoom = zoom_timeline.as_ref().map_or(zoom, |timeline| {
            timeline.track.resting_f32(zoom).unwrap_or(largest_zoom)
        });
        // Textures reduced to the size of the screen would be blurred by the zoom.
        let max_uncompressed_tex_dim = max_uncompressed_tex_dim.map(|side| {
            let zoomed = (side as f32 * largest_zoom.max(1.0)) as u32;
            zoomed.min(MAX_RT_DIM).max(side)
        });
        // A camera object pans an orthographic scene from its center. The `camera` block of the file
        // does not: there it only holds the last view of the editor.
        let camera_origin = active_cam_obj
            .and_then(|o| o.origin.as_ref())
            .and_then(|d| dynamic_to_vec3(d, &user_props))
            .unwrap_or_default();
        let camera_origin_timeline = camera_timeline("origin").map(|t| (t, camera_origin));
        let ambient_color = doc
            .general
            .ambientcolor
            .as_ref()
            .and_then(|d| dynamic_to_vec3(d, &user_props))
            .unwrap_or([0.5, 0.5, 0.5]);
        let skylight_color = doc
            .general
            .skylightcolor
            .as_ref()
            .and_then(|d| dynamic_to_vec3(d, &user_props))
            .unwrap_or([0.5, 0.5, 0.5]);
        let fog_distance_enabled = doc.general.fogdistance.unwrap_or(false);
        let fog_distance_color = doc
            .general
            .fogdistancecolor
            .as_ref()
            .and_then(|d| dynamic_to_vec3(d, &user_props))
            .unwrap_or([0.0, 0.0, 0.0]);
        let fog_start = doc.general.fogdistancestart.unwrap_or(0.0);
        let fog_end = doc.general.fogdistanceend.unwrap_or(500.0);
        let fog_start_density = doc.general.fogdistancestartdensity.unwrap_or(0.0);
        let fog_end_density = doc.general.fogdistanceenddensity.unwrap_or(1.0);
        let fog_distance_params = [
            fog_start,
            (fog_end - fog_start).max(1e-3),
            fog_start_density,
            fog_end_density - fog_start_density,
        ];
        let has_depth = doc
            .objects
            .iter()
            .any(|o| o.kind() == SceneObjectKind::Model3D);
        let clear_rgb = doc
            .general
            .clearcolor
            .as_ref()
            .and_then(|d| dynamic_to_vec3(d, &user_props))
            .unwrap_or([0.0, 0.0, 0.0]);
        let clear_color = wgpu::Color {
            r: f64::from(clear_rgb[0]),
            g: f64::from(clear_rgb[1]),
            b: f64::from(clear_rgb[2]),
            a: 1.0,
        };
        let clear_enabled = doc.general.clearenabled.unwrap_or(true);
        let general = &doc.general;
        let number = |value: &Option<DynamicValue>, default: f32| {
            let value = value.as_ref().and_then(|d| dynamic_to_f32(d, &user_props));
            value.unwrap_or(default)
        };
        let mut parallax = ScriptParallax {
            enabled: general
                .cameraparallax
                .as_ref()
                .and_then(|d| dynamic_to_bool(d, &user_props))
                .unwrap_or(false),
            amount: number(&general.cameraparallaxamount, 0.5),
            delay: number(&general.cameraparallaxdelay, 0.1).clamp(0.0, 2.0),
            mouse_influence: number(&general.cameraparallaxmouseinfluence, 0.5),
        };

        let ndc_verts = build_ndc_quad();
        let ndc_quad_vb = gpu.device().create_buffer(&wgpu::BufferDescriptor {
            label: Some("scene-ndc-quad-vb"),
            size: (ndc_verts.len() * size_of::<SceneVertex>()) as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        gpu.queue()
            .write_buffer(&ndc_quad_vb, 0, SceneVertex::slice_as_bytes(&ndc_verts));

        let bloom_enabled = doc
            .general
            .bloom
            .as_ref()
            .and_then(|d| dynamic_to_bool(d, &user_props))
            .unwrap_or(false);
        let bloom_strength = doc
            .general
            .bloomstrength
            .as_ref()
            .and_then(|d| dynamic_to_f32(d, &user_props))
            .unwrap_or(0.0)
            .clamp(0.0, 4.0);
        let bloom_threshold = doc
            .general
            .bloomthreshold
            .as_ref()
            .and_then(|d| dynamic_to_f32(d, &user_props))
            .unwrap_or(0.65)
            .clamp(0.0, 2.0);
        let bloom_tint = doc
            .general
            .bloomtint
            .as_ref()
            .and_then(|d| dynamic_to_vec3(d, &user_props))
            .unwrap_or([1.0, 1.0, 1.0]);
        let active_bloom = quality.bloom_enabled && bloom_enabled && bloom_strength > 0.01;

        let needs_reflection = quality.reflections_enabled
            && doc
                .objects
                .iter()
                .any(|o| o.kind() == SceneObjectKind::Model3D && o.reflected == Some(true));

        let needs_refract_particles = doc.objects.iter().any(|obj| {
            let visible = obj
                .visible
                .as_ref()
                .and_then(|d| dynamic_to_bool(d, &user_props))
                .unwrap_or(true);
            if !visible || obj.kind() != SceneObjectKind::Particle {
                return false;
            }
            obj.particle
                .as_deref()
                .and_then(|p| assets.read_text(p))
                .and_then(|txt| frame_scene::ParticleDefinition::parse_str(&txt).ok())
                .and_then(|def| def.material)
                .and_then(|m| assets.read_text(&m))
                .and_then(|txt| MaterialDefinition::parse_str(&txt).ok())
                .and_then(|mat| mat.passes.into_iter().next())
                .is_some_and(|pass| {
                    pass.combos.iter().any(|(k, v)| {
                        k.eq_ignore_ascii_case("REFRACT")
                            && match v {
                                Value::Number(n) => n.as_i64().unwrap_or(0) != 0,
                                Value::Bool(b) => *b,
                                Value::String(s) => s.trim().parse::<i64>().unwrap_or(0) != 0,
                                _ => false,
                            }
                    })
                })
        });

        let has_color_adjust = !quality.color.is_identity();
        // Determine if any visible fullscreen composition layer (or scene bloom / color grading / planar reflection / refractive particle) requires `scene_rt`.
        let needs_scene_rt = active_bloom
            || has_color_adjust
            || needs_reflection
            || needs_refract_particles
            || doc.objects.iter().any(|obj| {
                let visible = obj
                    .visible
                    .as_ref()
                    .and_then(|d| dynamic_to_bool(d, &user_props))
                    .unwrap_or(true);
                if !visible || obj.kind() != SceneObjectKind::ImageOrModel {
                    return false;
                }
                if shader_blend_mode(obj, ortho_w, ortho_h).is_some() {
                    return true;
                }
                let has_visible_effects = obj
                    .effects
                    .iter()
                    .any(|effect| effect_is_used(effect, &user_props));
                let reads_scene = is_fullscreen_compose_object(obj, ortho_w, ortho_h)
                    || (is_compose_object(obj) && copies_background(obj));
                reads_scene && has_visible_effects
            });

        let (scene_rt, scene_draw_format) = if needs_scene_rt {
            // Size `scene_rt` to match the target viewport aspect ratio rather than ultrawide
            // multi-monitor scene canvases (e.g. `5760x1080` on a `16:9` monitor) so `scene_blit`
            // never squishes circular particles/geometry horizontally.
            let (rt_w, rt_h) = if let Some((mw, mh)) = scaled_viewport {
                cap_rt_dimensions_to(mw, mh, rt_max_dim)
            } else if (ortho_w as f32 / ortho_h.max(1) as f32) > 2.4 {
                let target_w = ((ortho_h as f32) * (16.0 / 9.0)).round() as u32;
                cap_rt_dimensions_to(target_w.max(64), ortho_h, rt_max_dim)
            } else {
                cap_rt_dimensions_to(ortho_w, ortho_h, rt_max_dim)
            };
            let rt = Arc::new(GpuTexture::render_target(
                gpu,
                rt_w,
                rt_h,
                OFFSCREEN_FORMAT,
                "scene-full-framebuffer",
            ));
            (Some(rt), OFFSCREEN_FORMAT)
        } else {
            (None, target_format)
        };

        let refract_bg_rt = if needs_refract_particles && let Some(ref rt) = scene_rt {
            Some(Arc::new(GpuTexture::render_target(
                gpu,
                rt.texture_size.0,
                rt.texture_size.1,
                OFFSCREEN_FORMAT,
                "scene-refract-bg-snapshot",
            )))
        } else {
            None
        };

        // On-demand half-res planar floor reflection target (allocated ONLY for scenes with `"reflected": true` 3D meshes).
        let reflection_target = if needs_reflection && let Some(ref rt) = scene_rt {
            let rw = (rt.texture_size.0 / 2).max(256);
            let rh = (rt.texture_size.1 / 2).max(144);
            let ref_rt = Arc::new(GpuTexture::render_target(
                gpu,
                rw,
                rh,
                OFFSCREEN_FORMAT,
                "scene-planar-reflection",
            ));
            let depth_tex = gpu.device().create_texture(&wgpu::TextureDescriptor {
                label: Some("scene-reflection-depth"),
                size: wgpu::Extent3d {
                    width: rw,
                    height: rh,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: DEPTH_FORMAT,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                view_formats: &[],
                texture_binding_view_dimension: None,
            });
            let depth_view = depth_tex.create_view(&wgpu::TextureViewDescriptor::default());
            Some((
                ref_rt,
                DepthTarget {
                    size: (rw, rh),
                    _texture: depth_tex,
                    view: depth_view,
                },
            ))
        } else {
            None
        };

        let shadow_light_count = doc
            .objects
            .iter()
            .filter(|o| o.kind() == SceneObjectKind::Light && o.castshadow == Some(true))
            .count();
        let shadow_map = if has_depth && shadow_light_count > 0 && quality.shadow_tile_dim > 0 {
            Some(create_shadow_map_pass(
                gpu,
                shadow_light_count,
                quality.shadow_tile_dim,
            ))
        } else {
            None
        };

        let ssao_enabled = has_depth
            && quality.ssao_enabled
            && doc
                .general
                .ssao
                .as_ref()
                .and_then(|d| dynamic_to_bool(d, &user_props))
                .unwrap_or(false);
        let ssao_pass = if ssao_enabled {
            let (base_w, base_h) = scaled_viewport.unwrap_or((ortho_w, ortho_h));
            let ao_w = (base_w / 2).clamp(64, 960);
            let ao_h = (base_h / 2).clamp(64, 540);
            let strength = doc
                .general
                .ssaostrength
                .as_ref()
                .and_then(|d| dynamic_to_f32(d, &user_props))
                .unwrap_or(1.0)
                .clamp(0.0, 4.0);
            let radius_px = doc
                .general
                .ssaoradius
                .as_ref()
                .and_then(|d| dynamic_to_f32(d, &user_props))
                .map(|r| (r * 0.25).clamp(4.0, 24.0))
                .unwrap_or(12.0);
            let bias = doc
                .general
                .ssaobias
                .as_ref()
                .and_then(|d| dynamic_to_f32(d, &user_props))
                .unwrap_or(0.02)
                .clamp(0.001, 1.0);
            Some(create_ssao_pass(
                gpu,
                (ao_w, ao_h),
                strength,
                radius_px,
                bias,
            ))
        } else {
            None
        };

        let has_dynamic_layer_scripts = scene_has_dynamic_layer_scripts(&doc);

        // Index objects by ID so parent-child transform and visibility chains can be resolved cleanly.
        let obj_by_id: HashMap<u64, &SceneObject> = doc
            .objects
            .iter()
            .filter_map(|o| o.id.map(|id| (id, o)))
            .collect();

        // Identify the last visible drawable object index so a trailing unconditional fullscreen
        // compose layer can target `PassTarget::FinalSwapchain` directly and skip `scene_blit`.
        let last_drawable_idx = doc.objects.iter().enumerate().rev().find_map(|(i, obj)| {
            let vis = has_dynamic_layer_scripts || obj_can_be_shown(obj, &obj_by_id, &user_props);
            if !vis {
                return None;
            }
            match obj.kind() {
                SceneObjectKind::ImageOrModel
                | SceneObjectKind::Model3D
                | SceneObjectKind::Particle
                | SceneObjectKind::Text => Some(i),
                SceneObjectKind::Sound
                | SceneObjectKind::Light
                | SceneObjectKind::Camera
                | SceneObjectKind::Other => None,
            }
        });

        let mut rt_pool = RenderTargetPool::default();

        let fallback_white = Arc::new(GpuTexture::solid_rgba(
            gpu,
            [255, 255, 255, 255],
            "we-fallback-white",
        ));
        let fallback_particle = Arc::new(GpuTexture::soft_radial_glow(
            gpu,
            64,
            "we-fallback-particle",
        ));
        let fallback_transparent = Arc::new(GpuTexture::solid_rgba(
            gpu,
            [0, 0, 0, 0],
            "we-fallback-transparent",
        ));
        // Screen pixels that a unit of the scene takes, if the scene file decides how large its
        // layers are.
        let layers_can_grow = any_script(&doc.objects, |source| {
            script_assigns(source, ".scale") || source.contains("createLayer")
        });
        let fitted_viewport =
            scaled_viewport.filter(|_| doc.general.orthogonalprojection.is_some());
        let pixels_per_unit = fitted_viewport.map_or(f32::INFINITY, |(w, h)| {
            let to_fill = (w as f32 / ortho_w as f32).max(h as f32 / ortho_h as f32);
            // A centered scene is not reduced to fit, so its layers need at least their own size.
            if quality.alignment == SceneAlignment::Center {
                to_fill.max(1.0)
            } else {
                to_fill
            }
        });
        let largest_pixels_per_unit = if layers_can_grow {
            f32::INFINITY
        } else {
            pixels_per_unit * largest_zoom
        };
        let mut tex_cache: HashMap<String, Arc<GpuTexture>> = HashMap::new();
        let mut stats = LoadStats {
            max_video_tex_dim,
            ..LoadStats::default()
        };
        preload_scene_textures_parallel(
            gpu,
            assets,
            &doc,
            &obj_by_id,
            &user_props,
            has_dynamic_layer_scripts,
            max_uncompressed_tex_dim,
            largest_pixels_per_unit,
            &mut tex_cache,
            &mut stats,
        );
        let mut skipped_layers = Vec::new();
        let mut nodes: Vec<SceneNode> = Vec::new();
        let mut node_doc_indices: Vec<usize> = Vec::new();
        // `scene.json` object index of each node. `node_doc_indices` counts only named objects
        // (dynamic-layer ordering), so it cannot be used to look objects up.
        let mut node_obj_indices: Vec<usize> = Vec::new();
        let mut lights: Vec<SceneLight> = Vec::new();
        let mut sound_specs: Vec<SoundLayerSpec> = Vec::new();
        let mut sound_volume_scripts: Vec<(String, ScriptedF32)> = Vec::new();
        let mut script_engine: Option<SceneScriptEngine> = None;
        let mut static_camera = ScriptCamera {
            eye,
            center,
            up,
            zoom,
        };
        if any_script(&doc.objects, |_| true)
            && let Some(engine) = ensure_script_engine(
                &mut script_engine,
                (ortho_w, ortho_h),
                &user_props,
                &doc.objects,
            )
        {
            engine.set_camera(&static_camera);
        }
        let mut used_direct_swapchain_final = false;
        let mut named_layer_cursor = 0usize;

        for (idx, obj) in doc.objects.iter().enumerate() {
            let doc_layer_idx = named_layer_cursor;
            if !obj.name.is_empty() {
                named_layer_cursor += 1;
            }
            let composite_source = composite_sources.get(&idx);
            let initial_visible = composite_source.is_some() || obj_is_visible(obj, &user_props);
            let starts_shown = composite_source.is_some()
                || std::iter::once(obj)
                    .chain(parents_of(obj, &obj_by_id))
                    .all(|obj| obj_is_visible(obj, &user_props));
            // Groups and "code" layers draw nothing, but their scripts feed the other layers, and
            // scripts can move and hide a whole group.
            let draws_nothing =
                obj.kind() == SceneObjectKind::Other || is_empty_group(obj, &user_props);
            let is_code_only =
                draws_nothing && (obj_has_any_script(obj) || has_dynamic_layer_scripts);
            if !starts_shown || is_code_only {
                let keep_drawable = !draws_nothing
                    && (has_dynamic_layer_scripts
                        || obj_can_be_shown(obj, &obj_by_id, &user_props))
                    && matches!(
                        obj.kind(),
                        SceneObjectKind::ImageOrModel
                            | SceneObjectKind::Text
                            | SceneObjectKind::Model3D
                            | SceneObjectKind::Particle
                    );
                if !keep_drawable {
                    if is_code_only || obj_has_any_script(obj) {
                        node_doc_indices.push(doc_layer_idx);
                        node_obj_indices.push(idx);
                        nodes.push(build_script_controller(
                            &mut script_engine,
                            (ortho_w, ortho_h),
                            &user_props,
                            &doc.objects,
                            obj,
                            initial_visible,
                            &scripted_timelines,
                            &mut stats,
                        ));
                    } else {
                        skipped_layers.push(format!("[{idx}] {:?} (visible=false)", obj.name));
                    }
                    continue;
                }
            }
            if obj.kind() == SceneObjectKind::Model3D {
                let Some(mdl_path) = obj.model.as_deref() else {
                    skipped_layers.push(format!("[{idx}] {:?} (missing model path)", obj.name));
                    continue;
                };
                let Some(bytes) = assets.read_bytes(mdl_path) else {
                    skipped_layers.push(format!(
                        "[{idx}] {:?} (3D model `{mdl_path}` not found)",
                        obj.name
                    ));
                    continue;
                };
                let mdl = match MdlFile::from_bytes(&bytes) {
                    Ok(m) => m,
                    Err(err) => {
                        skipped_layers.push(format!(
                            "[{idx}] {:?} (3D model `{mdl_path}` parse error: {err})",
                            obj.name
                        ));
                        continue;
                    }
                };

                let origin = obj
                    .origin
                    .as_ref()
                    .and_then(|d| dynamic_to_vec3(d, &user_props))
                    .unwrap_or([0.0, 0.0, 0.0]);
                let scale = obj
                    .scale
                    .as_ref()
                    .and_then(|d| dynamic_to_scale(d, &user_props))
                    .unwrap_or([1.0, 1.0, 1.0]);
                let angles = obj
                    .angles
                    .as_ref()
                    .and_then(|d| dynamic_to_vec3(d, &user_props))
                    .unwrap_or([0.0, 0.0, 0.0]);
                let parent_transform =
                    compute_parent_transform(obj.parent, &obj_by_id, &user_props);
                let parallax_depth = parallax_depth_of(obj, &user_props);
                let color = obj
                    .color
                    .as_ref()
                    .and_then(|d| dynamic_to_vec3(d, &user_props))
                    .unwrap_or([1.0, 1.0, 1.0]);
                let brightness = obj
                    .brightness
                    .as_ref()
                    .and_then(|d| dynamic_to_f32(d, &user_props))
                    .unwrap_or(1.0);
                let alpha = obj
                    .alpha
                    .as_ref()
                    .and_then(|d| dynamic_to_f32(d, &user_props))
                    .unwrap_or(1.0);

                let any_skinned = mdl
                    .submeshes
                    .iter()
                    .any(|s| s.submesh_kind == 0 && s.is_skinned());
                let rig = if any_skinned || !mdl.attachments.is_empty() {
                    PuppetRig::from_mdl(&mdl, &obj.animationlayers, &user_props)
                } else {
                    None
                };

                let model_layer_info = ScriptLayerInfo {
                    name: obj.name.clone(),
                    origin,
                    scale,
                    angles: [
                        angles[0].to_degrees(),
                        angles[1].to_degrees(),
                        angles[2].to_degrees(),
                    ],
                    alpha,
                    visible: initial_visible,
                    color,
                    text: String::new(),
                    tex_frame: None,
                    alignment: obj.alignment.clone(),
                    ..Default::default()
                };

                let mut submeshes = Vec::new();
                for (sub_idx, sub) in mdl.submeshes.iter().enumerate() {
                    if sub.submesh_kind != 0 || sub.vertices.is_empty() || sub.indices.is_empty() {
                        continue;
                    }
                    let mat_pass = assets
                        .read_text(&sub.material_path)
                        .and_then(|txt| MaterialDefinition::parse_str(&txt).ok())
                        .and_then(|mat| mat.passes.into_iter().next())
                        .unwrap_or_default();

                    let mut sub_textures: Vec<Arc<GpuTexture>> = Vec::new();
                    for tex_slot in &mat_pass.textures {
                        if let Some(tex_ref) = tex_slot {
                            if tex_ref.eq_ignore_ascii_case("_rt_Reflection")
                                && let Some((ref ref_rt, _)) = reflection_target
                            {
                                sub_textures.push(Arc::clone(ref_rt));
                                continue;
                            }
                            sub_textures.push(load_or_cache_texture(
                                gpu,
                                assets,
                                tex_ref,
                                &mut tex_cache,
                                &fallback_white,
                                max_uncompressed_tex_dim,
                                &mut stats,
                            ));
                        } else {
                            sub_textures.push(Arc::clone(&fallback_white));
                        }
                    }
                    if sub_textures.is_empty() {
                        sub_textures.push(Arc::clone(&fallback_white));
                    }

                    let uv_scale = sub_textures[0].uv_scale;
                    let verts: Vec<SceneVertex> = sub
                        .vertices
                        .iter()
                        .map(|v| SceneVertex {
                            pos: v.position,
                            uv: [v.tex_coord[0] * uv_scale[0], v.tex_coord[1] * uv_scale[1]],
                            normal: v.normal,
                            color: [1.0, 1.0, 1.0, 1.0],
                            blend_indices: v.blend_indices,
                            blend_weights: v.blend_weights,
                            tangent: v.tangent,
                            uv4: [
                                v.tex_coord[0] * uv_scale[0],
                                v.tex_coord[1] * uv_scale[1],
                                v.tex_coord_extra[0],
                                v.tex_coord_extra[1],
                            ],
                        })
                        .collect();

                    let vb = gpu.device().create_buffer(&wgpu::BufferDescriptor {
                        label: Some(&format!("mdl3d-vb-{}-{sub_idx}", obj.name)),
                        size: (verts.len() * size_of::<SceneVertex>()) as u64,
                        usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                        mapped_at_creation: false,
                    });
                    gpu.queue()
                        .write_buffer(&vb, 0, SceneVertex::slice_as_bytes(&verts));

                    let mut padded_indices = sub.indices.clone();
                    if padded_indices.len() % 2 != 0 {
                        padded_indices.push(0);
                    }
                    let ib_bytes: Vec<u8> = padded_indices
                        .iter()
                        .flat_map(|i| i.to_le_bytes())
                        .collect();
                    let ib = gpu.device().create_buffer(&wgpu::BufferDescriptor {
                        label: Some(&format!("mdl3d-ib-{}-{sub_idx}", obj.name)),
                        size: ib_bytes.len() as u64,
                        usage: wgpu::BufferUsages::INDEX | wgpu::BufferUsages::COPY_DST,
                        mapped_at_creation: false,
                    });
                    gpu.queue().write_buffer(&ib, 0, &ib_bytes);

                    if let Some(ref sm) = shadow_map {
                        while sub_textures.len() <= 7 {
                            sub_textures.push(Arc::clone(&fallback_white));
                        }
                        sub_textures[7] = Arc::clone(&sm.depth_tex);
                    }
                    if let Some(ref ssao) = ssao_pass {
                        while sub_textures.len() <= 8 {
                            sub_textures.push(Arc::clone(&fallback_white));
                        }
                        sub_textures[8] = Arc::clone(&ssao.ao_tex);
                    }

                    match compile_model3d_submesh_pass(
                        gpu,
                        assets,
                        &format!("mdl3d-{}-{sub_idx}", obj.name),
                        &mat_pass,
                        sub_textures,
                        &user_props,
                        &doc.objects,
                        (ortho_w, ortho_h),
                        &model_layer_info,
                        &mut script_engine,
                        scene_draw_format,
                        has_depth,
                        fog_distance_enabled,
                        shadow_map.is_some(),
                        ssao_pass.is_some(),
                        if sub.is_skinned() { rig.as_ref() } else { None },
                        &fallback_white,
                        &mut stats,
                    ) {
                        Ok(pass) => submeshes.push(PreparedModelSubmesh {
                            vertex_buffer: vb,
                            index_buffer: ib,
                            index_count: sub.indices.len() as u32,
                            pass,
                        }),
                        Err(err) => {
                            tracing::warn!(
                                layer = %obj.name,
                                submesh = sub_idx,
                                material = %sub.material_path,
                                error = %err,
                                "failed to compile 3D model submesh pass"
                            );
                        }
                    }
                }

                if submeshes.is_empty() {
                    skipped_layers.push(format!(
                        "[{idx}] {:?} (3D model `{mdl_path}` had 0 renderable submeshes)",
                        obj.name
                    ));
                    continue;
                }

                let scripts = compile_layer_scripts(
                    &mut script_engine,
                    (ortho_w, ortho_h),
                    &user_props,
                    &doc.objects,
                    obj,
                    initial_visible,
                    origin,
                    scale,
                    angles,
                    color,
                    alpha,
                    "",
                    rig.as_ref(),
                    &mut stats,
                );
                let init_vis = scripts
                    .visible
                    .as_ref()
                    .map_or(initial_visible, |s| s.current.get());
                let timelines = LayerTimelines::from_object(
                    obj,
                    &obj.name,
                    &scripted_timelines,
                    init_vis,
                    origin,
                    scale,
                    angles,
                    color,
                    alpha,
                );
                stats.models_3d_loaded += 1;
                node_doc_indices.push(doc_layer_idx);
                node_obj_indices.push(idx);
                nodes.push(SceneNode::Model3D(Box::new(PreparedModel3D {
                    name: obj.name.clone(),
                    visible: Visibility::new(init_vis),
                    origin: Cell::new(origin),
                    scale: Cell::new(scale),
                    angles: Cell::new(angles),
                    parent_transform: Cell::new(parent_transform),
                    parallax_depth,
                    color: Cell::new(color),
                    brightness,
                    alpha: Cell::new(alpha),
                    reflected: obj.reflected == Some(true),
                    cast_shadow: obj.castshadow.unwrap_or(true),
                    puppet_rig: rig,
                    timelines,
                    scripts,
                    submeshes,
                })));
                continue;
            }
            if obj.kind() == SceneObjectKind::Particle {
                let Some(particle_path) = obj.particle.as_deref() else {
                    skipped_layers.push(format!("[{idx}] {:?} (missing particle path)", obj.name));
                    continue;
                };
                let origin = obj
                    .origin
                    .as_ref()
                    .and_then(|d| dynamic_to_vec3(d, &user_props))
                    .unwrap_or_else(|| default_object_origin(obj, ortho_w as f32, ortho_h as f32));
                let scale = obj
                    .scale
                    .as_ref()
                    .and_then(|d| dynamic_to_scale(d, &user_props))
                    .unwrap_or([1.0, 1.0, 1.0]);
                let angles = obj
                    .angles
                    .as_ref()
                    .and_then(|d| dynamic_to_vec3(d, &user_props))
                    .unwrap_or([0.0, 0.0, 0.0]);
                let parent_transform =
                    compute_parent_transform(obj.parent, &obj_by_id, &user_props);
                let parallax_depth = parallax_depth_of(obj, &user_props);
                let color = obj
                    .color
                    .as_ref()
                    .and_then(|d| dynamic_to_vec3(d, &user_props))
                    .unwrap_or([1.0, 1.0, 1.0]);
                let brightness = obj
                    .brightness
                    .as_ref()
                    .and_then(|d| dynamic_to_f32(d, &user_props))
                    .unwrap_or(1.0);
                let alpha = obj
                    .alpha
                    .as_ref()
                    .and_then(|d| dynamic_to_f32(d, &user_props))
                    .unwrap_or(1.0);
                let seed = obj.id.unwrap_or(idx as u64 + 1);
                let perspective_fov_deg = doc
                    .general
                    .perspectiveoverridefov
                    .or(doc.general.fov)
                    .unwrap_or(50.0)
                    .clamp(10.0, 160.0);
                if let Some((pl, used_bc)) = ParticleLayer::load(
                    gpu,
                    assets,
                    obj.name.clone(),
                    particle_path,
                    origin,
                    scale,
                    angles,
                    parent_transform.0,
                    parallax_depth,
                    color,
                    brightness,
                    alpha,
                    obj.instanceoverride.as_ref(),
                    &user_props,
                    ortho_h as f32,
                    perspective_fov_deg,
                    scene_draw_format,
                    make_depth_stencil(has_depth, false, wgpu::CompareFunction::LessEqual),
                    &fallback_white,
                    &fallback_particle,
                    &mut tex_cache,
                    max_uncompressed_tex_dim,
                    refract_bg_rt.as_ref(),
                    particle_density_scale,
                    seed,
                ) {
                    stats.particles_loaded += 1;
                    if used_bc {
                        stats.bc_textures += 1;
                    } else {
                        stats.uncompressed_textures += 1;
                    }
                    let scripts = compile_layer_scripts(
                        &mut script_engine,
                        (ortho_w, ortho_h),
                        &user_props,
                        &doc.objects,
                        obj,
                        initial_visible,
                        origin,
                        scale,
                        angles,
                        color,
                        alpha,
                        "",
                        None,
                        &mut stats,
                    );
                    let init_vis = scripts
                        .visible
                        .as_ref()
                        .map_or(initial_visible, |s| s.current.get());
                    let timelines = LayerTimelines::from_object(
                        obj,
                        &obj.name,
                        &scripted_timelines,
                        init_vis,
                        origin,
                        scale,
                        angles,
                        color,
                        alpha,
                    );
                    node_doc_indices.push(doc_layer_idx);
                    node_obj_indices.push(idx);
                    nodes.push(SceneNode::Particle(Box::new(PreparedParticleNode {
                        name: obj.name.clone(),
                        visible: Visibility::new(init_vis),
                        origin: Cell::new(origin),
                        scale: Cell::new(scale),
                        angles: Cell::new(angles),
                        parent_transform: Cell::new(parent_transform),
                        color: Cell::new(color),
                        alpha: Cell::new(alpha),
                        timelines,
                        scripts,
                        layer: Box::new(pl),
                    })));
                } else {
                    skipped_layers.push(format!(
                        "[{idx}] {:?} (particle preset `{particle_path}` unavailable or empty)",
                        obj.name
                    ));
                }
                continue;
            }
            if obj.kind() == SceneObjectKind::Text {
                let origin = obj
                    .origin
                    .as_ref()
                    .and_then(|d| dynamic_to_vec3(d, &user_props))
                    .unwrap_or_else(|| default_object_origin(obj, ortho_w as f32, ortho_h as f32));
                let scale = obj
                    .scale
                    .as_ref()
                    .and_then(|d| dynamic_to_scale(d, &user_props))
                    .unwrap_or([1.0, 1.0, 1.0]);
                let angles = obj
                    .angles
                    .as_ref()
                    .and_then(|d| dynamic_to_vec3(d, &user_props))
                    .unwrap_or([0.0, 0.0, 0.0]);
                let parent_transform =
                    compute_parent_transform(obj.parent, &obj_by_id, &user_props);
                let parallax_depth = parallax_depth_of(obj, &user_props);
                let color = obj
                    .color
                    .as_ref()
                    .and_then(|d| dynamic_to_vec3(d, &user_props))
                    .unwrap_or([1.0, 1.0, 1.0]);
                let brightness = obj
                    .brightness
                    .as_ref()
                    .and_then(|d| dynamic_to_f32(d, &user_props))
                    .unwrap_or(1.0);
                let alpha = obj
                    .alpha
                    .as_ref()
                    .and_then(|d| dynamic_to_f32(d, &user_props))
                    .unwrap_or(1.0);
                let initial_text = obj
                    .text
                    .as_ref()
                    .and_then(|d| d.resolve_value(&user_props))
                    .and_then(|v| match v {
                        Value::String(s) => Some(s),
                        Value::Number(n) => Some(n.to_string()),
                        _ => None,
                    })
                    .unwrap_or_default();

                let scripts = compile_layer_scripts(
                    &mut script_engine,
                    (ortho_w, ortho_h),
                    &user_props,
                    &doc.objects,
                    obj,
                    initial_visible,
                    origin,
                    scale,
                    angles,
                    color,
                    alpha,
                    &initial_text,
                    None,
                    &mut stats,
                );
                let init_vis = scripts
                    .visible
                    .as_ref()
                    .map_or(initial_visible, |s| s.current.get());
                let mut effective_text = scripts
                    .text
                    .as_ref()
                    .map(|s| s.current.borrow().clone())
                    .unwrap_or(initial_text);

                let visible_text_effects: Vec<&frame_scene::SceneEffect> = obj
                    .effects
                    .iter()
                    .filter(|effect| effect_is_used(effect, &user_props))
                    .collect();

                if !visible_text_effects.is_empty() {
                    // Run an initial `update()` evaluation for scripted effect-bearing Text layers
                    // so dynamic date/clock strings (`| T U E S D A Y |`, `22 DEC 2026`) size the
                    // backing effect texture accurately on frame 0 instead of wrapping inside the
                    // placeholder editor box (#93).
                    if let (Some(s), Some(se)) = (scripts.text.as_ref(), script_engine.as_mut()) {
                        let evaluated = se.update_string(s.handle, &effective_text);
                        if !evaluated.is_empty() {
                            *s.current.borrow_mut() = evaluated.clone();
                            effective_text = evaluated;
                        }
                    }
                    match TextQuadRenderer::new_for_effects(
                        gpu,
                        scene_draw_format,
                        make_depth_stencil(has_depth, false, wgpu::CompareFunction::LessEqual),
                        assets,
                        obj,
                        effective_text.clone(),
                        &user_props,
                    ) {
                        Ok(renderer) => {
                            let init_tint = [
                                color[0] * brightness,
                                color[1] * brightness,
                                color[2] * brightness,
                            ];
                            let _ = renderer.sync_text_tinted_if_changed(
                                gpu,
                                &effective_text,
                                init_tint,
                            );
                            let text_tex = renderer.gpu_texture();
                            let (x0, x1, y0, y1) = renderer.quad_bounds();
                            let (rt_w, rt_h) = cap_rt_dimensions_to(
                                text_tex.texture_size.0,
                                text_tex.texture_size.1,
                                rt_max_dim,
                            );
                            let ping_a = rt_pool.get_or_alloc(gpu, (rt_w, rt_h), 0);
                            let ping_b = rt_pool.get_or_alloc(gpu, (rt_w, rt_h), 1);
                            let eff_layer_info = ScriptLayerInfo {
                                name: obj.name.clone(),
                                origin,
                                scale,
                                angles,
                                alpha,
                                visible: init_vis,
                                color,
                                text: effective_text,
                                tex_frame: None,
                                alignment: obj.alignment.clone(),
                                ..Default::default()
                            };
                            // The effects read the text itself unless its opacity is not always full.
                            let is_always_opaque = (alpha - 1.0).abs() < 1e-3
                                && !scripts_tint_layers
                                && !obj.alpha.as_ref().is_some_and(|value| {
                                    value.has_script() || value.has_animation()
                                });
                            let opacity_pass = if is_always_opaque {
                                None
                            } else {
                                let (vs_meta, fs_meta) = translate_we_shader_pair(
                                    FALLBACK_SPRITE_VERT_WE,
                                    TEXT_OPACITY_FRAG_WE,
                                    &BTreeMap::new(),
                                    |_| None,
                                )
                                .map_err(|err| RenderError::ShaderCompile(err.to_string()))?;
                                Some(build_compiled_pass(
                                    gpu.device(),
                                    &format!("text-opacity-{}", obj.name),
                                    vs_meta,
                                    fs_meta,
                                    vec![Arc::clone(&text_tex)],
                                    &[],
                                    BTreeMap::new(),
                                    Vec::new(),
                                    Vec::new(),
                                    OFFSCREEN_FORMAT,
                                    wgpu::BlendState::REPLACE,
                                    wgpu::ColorWrites::ALL,
                                    None,
                                    Some("nocull"),
                                    PassGeometry::LayerQuad,
                                    PassTarget::Offscreen(Arc::clone(&ping_a)),
                                    Vec::new(),
                                    &fallback_white,
                                )?)
                            };
                            let mut switched_effects = Vec::new();
                            let (eff_passes, _final_rt, _used_direct) = build_layer_effect_passes(
                                gpu,
                                assets,
                                &obj.name,
                                &visible_text_effects,
                                &ping_a,
                                &ping_b,
                                opacity_pass.is_none().then_some(&text_tex),
                                &mut rt_pool,
                                rt_max_dim,
                                scene_rt.as_ref(),
                                (rt_w, rt_h),
                                PassTarget::SceneOutput,
                                scene_draw_format,
                                make_depth_stencil(
                                    has_depth,
                                    false,
                                    wgpu::CompareFunction::LessEqual,
                                ),
                                Some("translucent"),
                                false,
                                false,
                                &user_props,
                                &doc.objects,
                                (ortho_w, ortho_h),
                                &eff_layer_info,
                                &scripted_timelines,
                                &mut script_engine,
                                &mut tex_cache,
                                &fallback_white,
                                max_uncompressed_tex_dim,
                                &mut switched_effects,
                                &mut stats,
                            );
                            if !eff_passes.is_empty() {
                                let quad_verts = build_quad_from_bounds(x0, x1, y0, y1, [1.0, 1.0]);
                                let vertex_buffer =
                                    gpu.device().create_buffer(&wgpu::BufferDescriptor {
                                        label: Some(&format!("text-eff-vb-{}", obj.name)),
                                        size: (quad_verts.len() * size_of::<SceneVertex>()) as u64,
                                        usage: wgpu::BufferUsages::VERTEX
                                            | wgpu::BufferUsages::COPY_DST,
                                        mapped_at_creation: false,
                                    });
                                gpu.queue().write_buffer(
                                    &vertex_buffer,
                                    0,
                                    SceneVertex::slice_as_bytes(&quad_verts),
                                );
                                let local_ortho = Mat4::ortho_wgpu(x0, x1, y0, y1, -10.0, 10.0);
                                let timelines = LayerTimelines::from_object(
                                    obj,
                                    &obj.name,
                                    &scripted_timelines,
                                    init_vis,
                                    origin,
                                    scale,
                                    angles,
                                    color,
                                    alpha,
                                );
                                stats.texts_loaded += 1;
                                node_doc_indices.push(doc_layer_idx);
                                node_obj_indices.push(idx);
                                nodes.push(SceneNode::Image(Box::new(PreparedLayer {
                                    group_hidden: is_group_hidden_for_good(
                                        obj,
                                        &obj_by_id,
                                        &user_props,
                                        &doc.objects,
                                    ),
                                    quad: ([0.0; 2], [0.0; 2]),
                                    alignment_shift: Cell::default(),
                                    name: obj.name.clone(),
                                    visible: Visibility::new(init_vis),
                                    origin: Cell::new(origin),
                                    scale: Cell::new(scale),
                                    angles: Cell::new(angles),
                                    parent_transform: Cell::new(parent_transform),
                                    local_ortho,
                                    parallax_depth,
                                    color: Cell::new(color),
                                    brightness,
                                    alpha: Cell::new(alpha),
                                    fullscreen: false,
                                    is_compose: false,
                                    is_billboard_sprite: false,
                                    camera_relative: obj.camerarelative.unwrap_or(false),
                                    skip_when_silent: false,
                                    capture_scene_into: None,
                                    clear_rt_before_passes: None,
                                    composite_into: None,
                                    vertex_buffer,
                                    unpadded_vertex_buffer: None,
                                    rt_size: [rt_w as f32, rt_h as f32],
                                    fitted: None,
                                    puppet_vb: None,
                                    puppet_ib: None,
                                    puppet_index_count: 0,
                                    puppet_rig: None,
                                    puppet_morph: None,
                                    secondary_puppets: Vec::new(),
                                    spritesheet: None,
                                    text_source: Some((renderer, RefCell::new(None))),
                                    timelines,
                                    scripts,
                                    passes: opacity_pass.into_iter().chain(eff_passes).collect(),
                                    switched_effects,
                                })));
                                continue;
                            }
                            // If all effects failed to compile, fall back gracefully to plain Text draw.
                            let timelines = LayerTimelines::from_object(
                                obj,
                                &obj.name,
                                &scripted_timelines,
                                init_vis,
                                origin,
                                scale,
                                angles,
                                color,
                                alpha,
                            );
                            stats.texts_loaded += 1;
                            node_doc_indices.push(doc_layer_idx);
                            node_obj_indices.push(idx);
                            nodes.push(SceneNode::Text(Box::new(PreparedTextLayer {
                                name: obj.name.clone(),
                                visible: Visibility::new(init_vis),
                                origin: Cell::new(origin),
                                scale: Cell::new(scale),
                                angles: Cell::new(angles),
                                parent_transform: Cell::new(parent_transform),
                                parallax_depth,
                                color: Cell::new(color),
                                brightness,
                                alpha: Cell::new(alpha),
                                runtime_text: RefCell::new(None),
                                renderer,
                                timelines,
                                scripts,
                            })));
                        }
                        Err(err) => {
                            skipped_layers
                                .push(format!("[{idx}] {:?} (Text load failed: {err})", obj.name));
                        }
                    }
                    continue;
                }

                match TextQuadRenderer::new(
                    gpu,
                    scene_draw_format,
                    make_depth_stencil(has_depth, false, wgpu::CompareFunction::LessEqual),
                    assets,
                    obj,
                    effective_text,
                    &user_props,
                ) {
                    Ok(renderer) => {
                        let timelines = LayerTimelines::from_object(
                            obj,
                            &obj.name,
                            &scripted_timelines,
                            init_vis,
                            origin,
                            scale,
                            angles,
                            color,
                            alpha,
                        );
                        stats.texts_loaded += 1;
                        node_doc_indices.push(doc_layer_idx);
                        node_obj_indices.push(idx);
                        nodes.push(SceneNode::Text(Box::new(PreparedTextLayer {
                            name: obj.name.clone(),
                            visible: Visibility::new(init_vis),
                            origin: Cell::new(origin),
                            scale: Cell::new(scale),
                            angles: Cell::new(angles),
                            parent_transform: Cell::new(parent_transform),
                            parallax_depth,
                            color: Cell::new(color),
                            brightness,
                            alpha: Cell::new(alpha),
                            runtime_text: RefCell::new(None),
                            renderer,
                            timelines,
                            scripts,
                        })));
                    }
                    Err(err) => {
                        skipped_layers
                            .push(format!("[{idx}] {:?} (Text load failed: {err})", obj.name));
                    }
                }
                continue;
            }
            // Sounds and lights are not nodes, but their scripts also feed the other layers.
            if matches!(obj.kind(), SceneObjectKind::Sound | SceneObjectKind::Light)
                && obj_has_any_script(obj)
            {
                node_doc_indices.push(doc_layer_idx);
                node_obj_indices.push(idx);
                nodes.push(build_script_controller(
                    &mut script_engine,
                    (ortho_w, ortho_h),
                    &user_props,
                    &doc.objects,
                    obj,
                    initial_visible,
                    &scripted_timelines,
                    &mut stats,
                ));
            }
            if obj.kind() == SceneObjectKind::Sound {
                let mut tracks = Vec::with_capacity(obj.sound.len());
                for path in &obj.sound {
                    if let Some(bytes) = assets.read_bytes(path)
                        && !bytes.is_empty()
                    {
                        tracks.push(bytes);
                    }
                }
                if tracks.is_empty() {
                    skipped_layers.push(format!(
                        "[{idx}] {:?} (Sound files missing in archive)",
                        obj.name
                    ));
                } else {
                    let volume = sound_volume(obj, &user_props);
                    if let Some(script) = compile_sound_volume_script(
                        &mut script_engine,
                        (ortho_w, ortho_h),
                        &user_props,
                        &doc.objects,
                        obj,
                        volume,
                        &mut stats,
                    ) {
                        sound_volume_scripts.push((obj.name.clone(), script));
                    }
                    let mode = SoundPlaybackMode::parse_str(obj.playbackmode.as_deref());
                    let start_silent = obj.startsilent.unwrap_or(false);
                    let min_delay = obj.mintime.unwrap_or(1.0).max(0.0);
                    let max_delay = obj.maxtime.unwrap_or(5.0).max(min_delay);
                    sound_specs.push(SoundLayerSpec {
                        name: obj.name.clone(),
                        tracks,
                        volume,
                        mode,
                        start_silent,
                        delay_range: (min_delay, max_delay),
                    });
                    stats.sounds_loaded += 1;
                }
                continue;
            }
            if obj.kind() == SceneObjectKind::Light {
                let position = obj
                    .origin
                    .as_ref()
                    .and_then(|d| dynamic_to_vec3(d, &user_props))
                    .unwrap_or([0.0, 0.0, 100.0]);
                let color = obj
                    .color
                    .as_ref()
                    .and_then(|d| dynamic_to_vec3(d, &user_props))
                    .unwrap_or([1.0, 1.0, 1.0]);
                let intensity = obj
                    .intensity
                    .as_ref()
                    .and_then(|d| dynamic_to_f32(d, &user_props))
                    .unwrap_or(1.0)
                    .max(0.0);
                let radius = obj
                    .radius
                    .as_ref()
                    .and_then(|d| dynamic_to_f32(d, &user_props))
                    .unwrap_or(500.0)
                    .max(1.0);
                let angles = obj
                    .angles
                    .as_ref()
                    .and_then(|d| dynamic_to_vec3(d, &user_props))
                    .unwrap_or([0.0, 0.0, 0.0]);
                let cast_shadow = obj.castshadow == Some(true);
                if lights.len() < 4 {
                    lights.push(SceneLight {
                        position,
                        angles,
                        color,
                        intensity,
                        radius,
                        cast_shadow,
                    });
                } else if cast_shadow && !lights[0].cast_shadow {
                    lights[0] = SceneLight {
                        position,
                        angles,
                        color,
                        intensity,
                        radius,
                        cast_shadow,
                    };
                }
                stats.lights_loaded += 1;
                continue;
            }
            if obj.kind() == SceneObjectKind::Camera {
                continue;
            }
            if obj.kind() != SceneObjectKind::ImageOrModel {
                skipped_layers.push(format!("[{idx}] {:?} (kind={:?})", obj.name, obj.kind()));
                continue;
            }

            let (model_def, mat_pass) = load_object_model_and_pass(obj, assets);
            let is_compose = is_compose_object(obj)
                || mat_pass
                    .textures
                    .first()
                    .and_then(|t| t.as_deref())
                    .is_some_and(|t| t.starts_with("_rt_") || t.starts_with("_alias_"));
            let is_fullscreen_compose =
                is_compose && is_fullscreen_compose_object(obj, ortho_w, ortho_h);

            // Collect visible effects on this layer.
            let visible_effects: Vec<&frame_scene::SceneEffect> = obj
                .effects
                .iter()
                .filter(|effect| effect_is_used(effect, &user_props))
                .collect();

            // True compose/fullscreen/project layers with zero visible effects must be skipped
            // (never draw a blank fallback quad over the scene). Non-compose custom background
            // models (e.g. `models/cloudsbg.json`) that merely list `_rt_FullFrameBuffer` in slot 0
            // still run their own custom base shader.
            if (is_empty_group(obj, &user_props)
                || is_compose
                    && mat_pass.shader.as_deref().is_none_or(|s| {
                        s.is_empty()
                            || s.eq_ignore_ascii_case("genericimage")
                            || s.eq_ignore_ascii_case("genericimage2")
                            || s.eq_ignore_ascii_case("genericimage3")
                            || s.eq_ignore_ascii_case("genericimage4")
                            || s.eq_ignore_ascii_case("passthrough")
                            || s.eq_ignore_ascii_case("solidlayer")
                    }))
                && visible_effects.is_empty()
            {
                skipped_layers.push(format!(
                    "[{idx}] {:?} (empty composition layer with no active effects)",
                    obj.name
                ));
                continue;
            }

            // Apply per-object `instance` material overrides (`textures`, `combos`, `constantshadervalues`),
            // e.g. Workshop `solid_instance_model` layers that swap `util/white` for a custom icon `.tex`.
            let mut mat_pass = mat_pass;
            if let Some(inst) = obj.instance.as_ref().and_then(Value::as_object) {
                if let Some(tex_arr) = inst.get("textures").and_then(Value::as_array) {
                    if mat_pass.textures.len() < tex_arr.len() {
                        mat_pass.textures.resize(tex_arr.len(), None);
                    }
                    for (slot_idx, tv) in tex_arr.iter().enumerate() {
                        if let Some(s) = tv.as_str()
                            && !s.is_empty()
                        {
                            mat_pass.textures[slot_idx] = Some(s.to_string());
                        }
                    }
                }
                if let Some(combos_obj) = inst.get("combos").and_then(Value::as_object) {
                    for (k, v) in combos_obj {
                        mat_pass.combos.insert(k.clone(), v.clone());
                    }
                }
                if let Some(csv_obj) = inst.get("constantshadervalues").and_then(Value::as_object) {
                    for (k, v) in csv_obj {
                        mat_pass.constantshadervalues.insert(k.clone(), v.clone());
                    }
                }
            }
            let layer_user_textures = [
                user_textures(&mat_pass.unknown_fields),
                obj.instance
                    .as_ref()
                    .and_then(|instance| instance.get("usertextures"))
                    .and_then(Value::as_array)
                    .map_or(&[][..], Vec::as_slice),
            ];
            let slots = layer_user_textures.iter().map(|t| t.len()).max();
            if mat_pass.textures.len() < slots.unwrap_or(0) {
                mat_pass.textures.resize(slots.unwrap_or(0), None);
            }
            let first_cover = stats.cover_slots.len();
            let mut base_textures: Vec<Arc<GpuTexture>> = Vec::new();
            let mut spritesheet_anim: Option<SpriteSheetAnim> = None;
            let mut spritesheet_pages: Vec<Arc<GpuTexture>> = Vec::new();
            for (slot_idx, tex_slot) in mat_pass.textures.iter().enumerate() {
                if let Some(previous) = cover_in_slot(&layer_user_textures, slot_idx) {
                    let placeholder = tex_slot.as_deref();
                    base_textures.push(stats.add_cover_slot(
                        gpu,
                        assets,
                        previous,
                        placeholder,
                        1.0,
                    ));
                } else if let Some(tex_ref) = tex_slot {
                    if slot_idx == 0
                        && !is_compose
                        && spritesheet_combo_enabled(&mat_pass.combos, &user_props)
                        && let Some(sheet) = load_or_cache_sheet(gpu, assets, tex_ref, &mut stats)
                    {
                        base_textures.push(Arc::clone(&sheet.pages[0]));
                        mat_pass
                            .combos
                            .insert("SPRITESHEET".to_string(), Value::from(1));
                        spritesheet_pages = sheet.pages.clone();
                        spritesheet_anim = Some(SpriteSheetAnim {
                            sheet,
                            frame_override: Cell::new(None),
                        });
                        continue;
                    }
                    base_textures.push(load_or_cache_texture(
                        gpu,
                        assets,
                        tex_ref,
                        &mut tex_cache,
                        &fallback_white,
                        max_uncompressed_tex_dim,
                        &mut stats,
                    ));
                } else {
                    base_textures.push(Arc::clone(&fallback_white));
                }
            }
            let is_procedural_quad = obj
                .shape
                .as_deref()
                .is_some_and(|s| s.eq_ignore_ascii_case("quad"))
                && obj.image.is_none()
                && obj.sprite.is_none()
                && obj.solid != Some(true);
            if base_textures.is_empty() {
                if is_procedural_quad {
                    base_textures.push(Arc::clone(&fallback_transparent));
                } else {
                    base_textures.push(Arc::clone(&fallback_white));
                }
            }

            let primary_tex = &base_textures[0];
            let quad_size = if is_fullscreen_compose {
                [ortho_w as f32, ortho_h as f32]
            } else if let Some(ref ss) = spritesheet_anim {
                // If `scene.json` / `models/*.json` didn't give explicit size, use frame dimensions
                // rather than the entire packed spritesheet atlas dimensions.
                if let Some(sz) = obj
                    .size
                    .as_deref()
                    .and_then(parse_vec2_str)
                    .filter(|s| s[0] > 0.0 && s[1] > 0.0)
                {
                    sz
                } else if let Some(m) = model_def.as_ref()
                    && let (Some(w), Some(h)) = (m.width, m.height)
                    && w > 0.0
                    && h > 0.0
                {
                    [w as f32, h as f32]
                } else {
                    ss.sheet.frame_size
                }
            } else {
                resolve_layer_size(obj, model_def.as_ref(), primary_tex, ortho_w, ortho_h)
            };
            for slot in &mut stats.cover_slots[first_cover..] {
                slot.aspect = quad_size[0] / quad_size[1].max(1.0);
            }
            let (x0, x1, y0, y1) =
                aligned_bounds(quad_size[0], quad_size[1], obj.alignment.as_deref());
            let local_ortho = Mat4::ortho_wgpu(x0, x1, y0, y1, -1000.0, 1000.0);
            // Spritesheet layers transform normalized `[0..1]` UVs via `g_Texture0Translation` / `g_Texture0Rotation`.
            let quad_uv_scale = if spritesheet_anim.is_some() {
                [1.0, 1.0]
            } else {
                primary_tex.uv_scale
            };
            let quad_verts = build_quad_from_bounds(x0, x1, y0, y1, quad_uv_scale);
            let layer_quads = [
                quad_verts,
                build_quad_from_bounds(x0, x1, y0, y1, [1.0, 1.0]),
            ];
            let vertex_buffer = gpu.device().create_buffer(&wgpu::BufferDescriptor {
                label: Some(&format!("layer-vb-{}", obj.name)),
                size: (quad_verts.len() * size_of::<SceneVertex>()) as u64,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            gpu.queue()
                .write_buffer(&vertex_buffer, 0, SceneVertex::slice_as_bytes(&quad_verts));
            let unpadded_vertex_buffer =
                if (quad_uv_scale[0] - 1.0).abs() > 1e-4 || (quad_uv_scale[1] - 1.0).abs() > 1e-4 {
                    let uverts = build_quad_from_bounds(x0, x1, y0, y1, [1.0, 1.0]);
                    let uvb = gpu.device().create_buffer(&wgpu::BufferDescriptor {
                        label: Some(&format!("layer-vb-unpadded-{}", obj.name)),
                        size: (uverts.len() * size_of::<SceneVertex>()) as u64,
                        usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                        mapped_at_creation: false,
                    });
                    gpu.queue()
                        .write_buffer(&uvb, 0, SceneVertex::slice_as_bytes(&uverts));
                    Some(uvb)
                } else {
                    None
                };

            // Load optional `.mdl` puppet mesh & skeletal rig (Stage S5).
            let loaded_puppet = if !is_compose
                && let Some(mdl_path) = model_def.as_ref().and_then(|m| m.puppet.as_deref())
            {
                assets
                    .read_bytes(mdl_path)
                    .and_then(|bytes| match MdlFile::from_bytes(&bytes) {
                        Ok(mdl) => {
                            let sub = mdl.primary_submesh()?.clone();
                            if sub.vertices.is_empty() || sub.indices.is_empty() {
                                None
                            } else {
                                let rig = if sub.is_skinned() || !mdl.attachments.is_empty() {
                                    PuppetRig::from_mdl(&mdl, &obj.animationlayers, &user_props)
                                } else {
                                    None
                                };
                                let extras: Vec<frame_pkg::MdlSubmesh> = mdl
                                    .submeshes
                                    .iter()
                                    .skip(1)
                                    .filter(|s| !s.vertices.is_empty() && !s.indices.is_empty())
                                    .cloned()
                                    .collect();
                                Some((sub, extras, rig))
                            }
                        }
                        Err(err) => {
                            tracing::warn!(
                                layer = %obj.name,
                                mdl = %mdl_path,
                                error = %err,
                                "failed to parse .mdl puppet mesh; falling back to flat quad"
                            );
                            None
                        }
                    })
            } else {
                None
            };
            // A composite source is the layer's flat image, before any puppet deformation.
            let loaded_puppet = loaded_puppet.filter(|_| composite_source.is_none());
            let has_puppet = loaded_puppet.is_some();
            let mut composite_output: Option<Arc<GpuTexture>> = None;
            let has_channelmaps = loaded_puppet
                .as_ref()
                .is_some_and(|(_, extra, _)| !extra.is_empty());

            // Attempt to build multi-pass effect graph if the layer has visible effects.
            let (rt_w, rt_h) = if is_fullscreen_compose {
                scene_rt.as_ref().map_or_else(
                    || cap_rt_dimensions_to(ortho_w, ortho_h, rt_max_dim),
                    |rt| rt.texture_size,
                )
            } else {
                // Multi-part puppet sprite atlases pack small facial/hand regions inside a large
                // texture sheet; preserve up to `MAX_RT_DIM` detail instead of downscaling to a
                // smaller preview viewport before skinning.
                let eff_cap = if has_puppet { MAX_RT_DIM } else { rt_max_dim };
                cap_rt_dimensions_to(
                    quad_size[0].round().max(1.0) as u32,
                    quad_size[1].round().max(1.0) as u32,
                    eff_cap,
                )
            };

            let origin = obj
                .origin
                .as_ref()
                .and_then(|d| dynamic_to_vec3(d, &user_props))
                .unwrap_or_else(|| default_object_origin(obj, ortho_w as f32, ortho_h as f32));
            let scale = obj
                .scale
                .as_ref()
                .and_then(|d| dynamic_to_scale(d, &user_props))
                .unwrap_or([1.0, 1.0, 1.0]);
            let angles = obj
                .angles
                .as_ref()
                .and_then(|d| dynamic_to_vec3(d, &user_props))
                .unwrap_or([0.0, 0.0, 0.0]);
            let parent_transform = compute_parent_transform(obj.parent, &obj_by_id, &user_props);
            let parallax_depth = parallax_depth_of(obj, &user_props);
            let color = obj
                .color
                .as_ref()
                .and_then(|d| dynamic_to_vec3(d, &user_props))
                .unwrap_or([1.0, 1.0, 1.0]);
            let fitted = fitted_viewport
                .filter(|_| !is_compose && composite_source.is_none())
                .filter(|_| has_puppet || zoom_moves)
                .and_then(|(width, height)| {
                    let nominal = rt_w.max(rt_h);
                    let unit = pixels_per_unit * unit_length(&parent_transform, scale);
                    // While the zoom enlarges a layer, only a part of it is on the screen.
                    let while_zoomed = (width.max(height) * 2).min(MAX_RT_DIM);
                    let (pixels_wide, limits) = if let Some((mesh, ..)) = &loaded_puppet {
                        let shown = quad_size[0].max(quad_size[1]) * mesh_stretch(mesh, quad_size);
                        let detailed = shown * EFFECT_DETAIL;
                        let largest = while_zoomed.max((detailed * unit * resting_zoom) as u32);
                        (detailed, [nominal.min(64), nominal.min(largest)])
                    } else {
                        let whole = quad_size[0].max(quad_size[1]) as u32;
                        let largest = whole.min(while_zoomed).max(nominal);
                        (nominal as f32 / (unit * resting_zoom), [nominal, largest])
                    };
                    let fitted = FittedTargets::new(pixels_wide, (rt_w, rt_h), limits, unit * zoom);
                    (limits[0] < limits[1]).then_some(fitted)
                });
            let rt_size = fitted
                .as_ref()
                .map_or_else(|| (rt_w, rt_h).into(), FittedTargets::size);
            let brightness = layer_brightness(
                mat_pass.shader.as_deref(),
                obj.brightness
                    .as_ref()
                    .and_then(|d| dynamic_to_f32(d, &user_props)),
            );
            let alpha = obj
                .alpha
                .as_ref()
                .and_then(|d| dynamic_to_f32(d, &user_props))
                .unwrap_or(1.0);

            // Without the stock header, a layer keeps its closest GPU blend state. So do puppets and
            // the hidden copies that other layers sample.
            let layer_blend = shader_blend_mode(obj, ortho_w, ortho_h)
                .filter(|_| !has_puppet && composite_source.is_none())
                .zip(scene_rt.as_ref())
                .and_then(|(mode, scene)| {
                    let combos = BTreeMap::from([("BLENDMODE".to_string(), i64::from(mode))]);
                    translate_we_shader_pair(
                        LAYER_BLEND_VERT_WE,
                        LAYER_BLEND_FRAG_WE,
                        &combos,
                        |inc| assets.read_shader_include(inc),
                    )
                    .map(|shaders| (shaders, Arc::clone(scene)))
                    .map_err(|err| tracing::warn!(layer = %obj.name, mode, "blend mode: {err}"))
                    .ok()
                });
            // The finished image of a layer that `layer_blend` puts on the scene.
            let mut blend_source: Option<Arc<GpuTexture>> = None;

            let mut prepared_passes: Vec<CompiledPass> = Vec::new();
            let mut switched_effects: Vec<SwitchedEffect> = Vec::new();
            let mut capture_scene_into: Option<Arc<GpuTexture>> = None;
            let mut clear_rt_before_passes: Option<(Arc<GpuTexture>, wgpu::Color)> = None;
            let mut puppet_effect_output_rt: Option<Arc<GpuTexture>> = None;
            let mut puppet_channelmap_rt: Option<Arc<GpuTexture>> = None;

            // If this is the very last visible drawable node and is an unconditional fullscreen
            // compose layer (and scene bloom does not need to sample final `scene_rt`), target
            // `PassTarget::FinalSwapchain` directly to eliminate `scene_blit`!
            // Never bypass `scene_blit` if this layer (or an ancestor) starts invisible or can
            // be toggled invisible at runtime via dynamic layer scripts!
            let direct_swapchain_final = scene_rt.is_some()
                && !active_bloom
                && !has_color_adjust
                && starts_shown
                && !has_dynamic_layer_scripts
                && !parents_of(obj, &obj_by_id).any(obj_can_become_visible)
                && last_drawable_idx == Some(idx)
                && is_fullscreen_compose
                && !has_puppet
                && layer_blend.is_none()
                && !obj.visible.as_ref().is_some_and(DynamicValue::has_script)
                && !obj.alpha.as_ref().is_some_and(DynamicValue::has_script);

            if !visible_effects.is_empty() {
                // Reuse shared ping-pong RTs from `rt_pool` instead of allocating fresh per-layer RTs.
                let ping_a = rt_pool.get_or_alloc(gpu, rt_size, 0);
                let ping_b = rt_pool.get_or_alloc(gpu, rt_size, 1);

                let simple_base_shader = mat_pass.shader.as_deref().is_none_or(|s| {
                    s.eq_ignore_ascii_case("genericimage2")
                        || s.eq_ignore_ascii_case("genericimage4")
                });
                let identity_tint = (color[0] - 1.0).abs() < 1e-3
                    && (color[1] - 1.0).abs() < 1e-3
                    && (color[2] - 1.0).abs() < 1e-3
                    && (brightness - 1.0).abs() < 1e-3
                    && (alpha - 1.0).abs() < 1e-3;
                let tint_can_change = scripts_tint_layers
                    || [&obj.color, &obj.alpha]
                        .into_iter()
                        .flatten()
                        .any(|value| value.has_script() || value.has_animation());
                let can_skip_base_pass = !is_compose
                    && !has_channelmaps
                    && spritesheet_anim.is_none()
                    && simple_base_shader
                    && identity_tint
                    && (primary_tex.uv_scale[0] - 1.0).abs() < 1e-4
                    && (primary_tex.uv_scale[1] - 1.0).abs() < 1e-4
                    && mat_pass.constantshadervalues.is_empty();

                let eff_layer_info = ScriptLayerInfo {
                    name: composite_source
                        .map_or(&obj.name, |source| &source.layer_name)
                        .clone(),
                    origin,
                    scale,
                    angles,
                    alpha,
                    visible: true,
                    color,
                    text: String::new(),
                    tex_frame: None,
                    alignment: obj.alignment.clone(),
                    ..Default::default()
                };
                let (eff_final_target, eff_final_format) = if direct_swapchain_final {
                    (PassTarget::FinalSwapchain, target_format)
                } else {
                    (PassTarget::SceneOutput, scene_draw_format)
                };
                let eff_scene_depth = if is_fullscreen_compose {
                    make_depth_stencil(has_depth, false, wgpu::CompareFunction::Always)
                } else {
                    make_depth_stencil(has_depth, false, wgpu::CompareFunction::LessEqual)
                };

                // Compile all valid effects into passes targeting shared ping-pong RTs.
                // - Non-compose layers with identity tint & unpadded UVs sample `primary_tex` directly
                //   in pass 0 (eliminating a full-size copy `base_pass` every frame!).
                // - Multi-pass fullscreen compose layers sample `scene_rt` directly in pass 0
                //   (eliminating a fullscreen `copy_texture_to_texture` copy every frame!).
                let has_directdraw_effect = visible_effects.iter().any(|eff| {
                    eff.passes.iter().any(|p| {
                        p.combos.iter().any(|(k, v)| {
                            k.eq_ignore_ascii_case("DIRECTDRAW")
                                && match v {
                                    Value::Number(n) => n.as_i64().unwrap_or(0) != 0,
                                    Value::Bool(b) => *b,
                                    Value::String(s) => s.trim().parse::<i64>().unwrap_or(0) != 0,
                                    _ => false,
                                }
                        })
                    })
                });
                let eff_composite_blending = if is_procedural_quad
                    && obj.color_blend_mode.is_none()
                    && mat_pass.blending.is_none()
                    && has_directdraw_effect
                {
                    Some("additive")
                } else {
                    effective_we_blending(obj.color_blend_mode, mat_pass.blending.as_deref())
                };
                let (mut eff_passes, final_rt, used_direct_input) = build_layer_effect_passes(
                    gpu,
                    assets,
                    &obj.name,
                    &visible_effects,
                    &ping_a,
                    &ping_b,
                    if can_skip_base_pass {
                        Some(primary_tex)
                    } else {
                        None
                    },
                    &mut rt_pool,
                    rt_max_dim,
                    scene_rt.as_ref(),
                    (rt_w, rt_h),
                    eff_final_target,
                    eff_final_format,
                    eff_scene_depth,
                    eff_composite_blending,
                    is_fullscreen_compose,
                    has_puppet || composite_source.is_some() || layer_blend.is_some(),
                    &user_props,
                    &doc.objects,
                    (ortho_w, ortho_h),
                    &eff_layer_info,
                    &scripted_timelines,
                    &mut script_engine,
                    &mut tex_cache,
                    &fallback_white,
                    max_uncompressed_tex_dim,
                    &mut switched_effects,
                    &mut stats,
                );

                if !eff_passes.is_empty() {
                    if eff_passes
                        .last()
                        .is_some_and(|p| matches!(p.target, PassTarget::FinalSwapchain))
                    {
                        used_direct_swapchain_final = true;
                    }
                    if is_fullscreen_compose {
                        if !used_direct_input {
                            // Single-pass compose layer: snapshot `scene_rt` -> `ping_a` before draw.
                            capture_scene_into = Some(Arc::clone(&ping_a));
                        }
                    } else if is_compose {
                        if copies_background(obj)
                            && let Some(srt) = scene_rt.as_ref()
                            && let Ok((vs_meta, fs_meta)) = translate_we_shader_pair(
                                LOCAL_COMPOSE_CAPTURE_VERT_WE,
                                LOCAL_COMPOSE_CAPTURE_FRAG_WE,
                                &BTreeMap::new(),
                                |_| None,
                            )
                            && let Ok(cap_pass) = build_compiled_pass(
                                gpu.device(),
                                &format!("compose-cap-{}", obj.name),
                                vs_meta,
                                fs_meta,
                                vec![Arc::clone(srt)],
                                &[],
                                BTreeMap::new(),
                                Vec::new(),
                                Vec::new(),
                                OFFSCREEN_FORMAT,
                                wgpu::BlendState::REPLACE,
                                wgpu::ColorWrites::ALL,
                                None,
                                Some("nocull"),
                                PassGeometry::LocalComposeCapture,
                                PassTarget::Offscreen(Arc::clone(&ping_a)),
                                Vec::new(),
                                &fallback_white,
                            )
                        {
                            prepared_passes.push(cap_pass);
                        } else {
                            clear_rt_before_passes =
                                Some((Arc::clone(&ping_a), wgpu::Color::TRANSPARENT));
                        }
                    } else if !used_direct_input {
                        // Draw base layer (unskinned atlas quad) into `ping_a` first.
                        let base_pass = compile_material_pass(
                            gpu,
                            assets,
                            &format!("base-{}", obj.name),
                            &mat_pass,
                            base_textures.clone(),
                            &spritesheet_pages,
                            &user_props,
                            OFFSCREEN_FORMAT,
                            wgpu::BlendState::REPLACE,
                            None,
                            PassTarget::Offscreen(Arc::clone(&ping_a)),
                            None,
                            &mut tex_cache,
                            &fallback_white,
                            &mut stats,
                        )?;
                        prepared_passes.push(base_pass);
                        if has_channelmaps {
                            puppet_channelmap_rt = Some(Arc::clone(&ping_a));
                        }
                    } else if tint_can_change {
                        // The effects read the texture of the layer, unless there is something to
                        // apply to it first.
                        let image = rt_pool.tinted_image(gpu, rt_size);
                        let mut tint_pass = compile_material_pass(
                            gpu,
                            assets,
                            &format!("tint-{}", obj.name),
                            &mat_pass,
                            base_textures.clone(),
                            &spritesheet_pages,
                            &user_props,
                            OFFSCREEN_FORMAT,
                            wgpu::BlendState::REPLACE,
                            None,
                            PassTarget::Offscreen(Arc::clone(&image)),
                            None,
                            &mut tex_cache,
                            &fallback_white,
                            &mut stats,
                        )?;
                        tint_pass.only_tinted = true;
                        prepared_passes.push(tint_pass);
                        for pass in &mut eff_passes {
                            pass.tinted = pass.bind_replacing(
                                gpu.device(),
                                &pass.textures,
                                &base_textures[0],
                                &image,
                                &fallback_white,
                            );
                        }
                    }
                    prepared_passes.append(&mut eff_passes);
                    if has_puppet {
                        puppet_effect_output_rt = Some(final_rt);
                    } else if composite_source.is_some() {
                        composite_output = Some(final_rt);
                    } else if layer_blend.is_some() {
                        blend_source = Some(final_rt);
                    }
                } else if is_compose {
                    skipped_layers.push(format!(
                        "[{idx}] {:?} (composition layer had no compilable effect passes)",
                        obj.name
                    ));
                    continue;
                }
            }

            if let Some(((vs_meta, fs_meta), scene)) = layer_blend {
                let source = if let Some(rt) = blend_source {
                    rt
                } else {
                    let ping_a = rt_pool.get_or_alloc(gpu, rt_size, 0);
                    prepared_passes.push(compile_material_pass(
                        gpu,
                        assets,
                        &format!("base-{}", obj.name),
                        &mat_pass,
                        base_textures.clone(),
                        &spritesheet_pages,
                        &user_props,
                        OFFSCREEN_FORMAT,
                        wgpu::BlendState::REPLACE,
                        None,
                        PassTarget::Offscreen(Arc::clone(&ping_a)),
                        None,
                        &mut tex_cache,
                        &fallback_white,
                        &mut stats,
                    )?);
                    ping_a
                };
                let (w, h) = scene.texture_size;
                let below = (0..)
                    .map(|slot| rt_pool.get_or_alloc(gpu, (w, h), slot))
                    .find(|rt| !Arc::ptr_eq(rt, &source))
                    .expect("the pool has a second target");
                prepared_passes.push(build_compiled_pass(
                    gpu.device(),
                    &format!("blend-{}", obj.name),
                    vs_meta,
                    fs_meta,
                    vec![source, Arc::clone(&below)],
                    &[],
                    BTreeMap::new(),
                    Vec::new(),
                    Vec::new(),
                    scene_draw_format,
                    wgpu::BlendState::REPLACE,
                    wgpu::ColorWrites::ALL,
                    make_depth_stencil(has_depth, false, wgpu::CompareFunction::Always),
                    Some("nocull"),
                    if is_fullscreen_compose {
                        PassGeometry::NdcQuad
                    } else {
                        PassGeometry::LayerQuadUnpadded
                    },
                    PassTarget::SceneOutput,
                    vec![(scene, below)],
                    &fallback_white,
                )?);
            }

            // If this puppet carries texture channelmaps (`submeshes[1..]`) but had no effects
            // (or effects failed to compile), allocate an offscreen atlas RT so channelmaps can
            // composite onto the unskinned base texture before skeletal deformation.
            if has_channelmaps && puppet_channelmap_rt.is_none() {
                let ping_a = rt_pool.get_or_alloc(gpu, rt_size, 0);
                let base_pass = compile_material_pass(
                    gpu,
                    assets,
                    &format!("base-{}", obj.name),
                    &mat_pass,
                    base_textures.clone(),
                    &spritesheet_pages,
                    &user_props,
                    OFFSCREEN_FORMAT,
                    wgpu::BlendState::REPLACE,
                    None,
                    PassTarget::Offscreen(Arc::clone(&ping_a)),
                    None,
                    &mut tex_cache,
                    &fallback_white,
                    &mut stats,
                )?;
                prepared_passes.insert(0, base_pass);
                puppet_channelmap_rt = Some(Arc::clone(&ping_a));
                puppet_effect_output_rt = Some(ping_a);
            }

            // Hand the finished image of this layer to the effects that sample it by layer ID.
            let mut composite_into: Option<(Arc<GpuTexture>, Arc<GpuTexture>)> = None;
            if let Some(CompositeSource { key, .. }) = composite_source {
                let output = match composite_output {
                    Some(rt) => rt,
                    None if is_compose => continue,
                    None => {
                        let ping_a = rt_pool.get_or_alloc(gpu, rt_size, 0);
                        prepared_passes.push(compile_material_pass(
                            gpu,
                            assets,
                            &format!("base-{}", obj.name),
                            &mat_pass,
                            base_textures.clone(),
                            &spritesheet_pages,
                            &user_props,
                            OFFSCREEN_FORMAT,
                            wgpu::BlendState::REPLACE,
                            None,
                            PassTarget::Offscreen(Arc::clone(&ping_a)),
                            None,
                            &mut tex_cache,
                            &fallback_white,
                            &mut stats,
                        )?);
                        ping_a
                    }
                };
                let (w, h) = output.texture_size;
                let shared = Arc::new(GpuTexture::render_target(gpu, w, h, OFFSCREEN_FORMAT, key));
                tex_cache.insert(key.clone(), Arc::clone(&shared));
                composite_into = Some((output, shared));
            }

            let mut puppet_vb: Option<wgpu::Buffer> = None;
            let mut puppet_ib: Option<wgpu::Buffer> = None;
            let mut puppet_index_count: u32 = 0;
            let mut puppet_rig: Option<PuppetRig> = None;
            let mut puppet_morph: Option<PuppetMorphMesh> = None;
            let mut secondary_puppets: Vec<PreparedPuppetChannelmap> = Vec::new();

            if let Some((submesh, extra_submeshes, rig)) = loaded_puppet {
                // If effects ran into an offscreen RT, that RT is already unpadded `[0..1]`;
                // otherwise apply `primary_tex.uv_scale` directly to puppet UVs.
                let uv_scale = if puppet_effect_output_rt.is_some() {
                    [1.0, 1.0]
                } else {
                    primary_tex.uv_scale
                };
                let pverts: Vec<SceneVertex> = submesh
                    .vertices
                    .iter()
                    .map(|v| SceneVertex {
                        pos: v.position,
                        uv: [v.tex_coord[0] * uv_scale[0], v.tex_coord[1] * uv_scale[1]],
                        normal: v.normal,
                        color: [1.0, 1.0, 1.0, 1.0],
                        blend_indices: v.blend_indices,
                        blend_weights: v.blend_weights,
                        tangent: v.tangent,
                        uv4: [
                            v.tex_coord[0] * uv_scale[0],
                            v.tex_coord[1] * uv_scale[1],
                            v.tex_coord_extra[0],
                            v.tex_coord_extra[1],
                        ],
                    })
                    .collect();
                if let Some(image) = &puppet_effect_output_rt
                    && composite_into.is_none()
                {
                    draw_only_what_the_mesh_shows(
                        gpu,
                        &mut prepared_passes,
                        image.texture_size,
                        &UsedCells::of_mesh(&pverts, &submesh.indices),
                        &layer_quads,
                    );
                }

                let pvb = gpu.device().create_buffer(&wgpu::BufferDescriptor {
                    label: Some(&format!("puppet-vb-{}", obj.name)),
                    size: (pverts.len() * size_of::<SceneVertex>()) as u64,
                    usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
                gpu.queue()
                    .write_buffer(&pvb, 0, SceneVertex::slice_as_bytes(&pverts));

                // `wgpu::Queue::write_buffer` requires 4-byte aligned byte slice length.
                let mut padded_indices = submesh.indices.clone();
                if padded_indices.len() % 2 != 0 {
                    padded_indices.push(0);
                }
                let ib_bytes: Vec<u8> = padded_indices
                    .iter()
                    .flat_map(|i| i.to_le_bytes())
                    .collect();
                let pib = gpu.device().create_buffer(&wgpu::BufferDescriptor {
                    label: Some(&format!("puppet-ib-{}", obj.name)),
                    size: ib_bytes.len() as u64,
                    usage: wgpu::BufferUsages::INDEX | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
                gpu.queue().write_buffer(&pib, 0, &ib_bytes);

                let mut puppet_mat = mat_pass.clone();
                puppet_mat.cullmode = Some("nocull".to_string());
                if puppet_effect_output_rt.is_some() {
                    // The base pass already lit the image before its effects.
                    for combo in ["LIGHTING", "REFLECTION"] {
                        puppet_mat.combos.insert(combo.to_string(), Value::from(0));
                    }
                }
                if let Some(ref r) = rig {
                    puppet_mat
                        .combos
                        .insert("SKINNING".to_string(), Value::from(1));
                    puppet_mat
                        .combos
                        .insert("BONECOUNT".to_string(), Value::from(r.bone_count() as u64));
                    if r.has_bone_alpha() {
                        puppet_mat
                            .combos
                            .insert("SKINNING_ALPHA".to_string(), Value::from(1));
                    }
                }

                let base_unskinned_tex = Arc::clone(&base_textures[0]);
                let mut final_puppet_textures = base_textures;
                if let Some(eff_rt) = puppet_effect_output_rt {
                    if final_puppet_textures.is_empty() {
                        final_puppet_textures.push(eff_rt);
                    } else {
                        final_puppet_textures[0] = eff_rt;
                    }
                }
                let base_puppet_tex0 = final_puppet_textures
                    .first()
                    .cloned()
                    .unwrap_or_else(|| Arc::clone(&fallback_white));

                let eff_blending =
                    effective_we_blending(obj.color_blend_mode, mat_pass.blending.as_deref());
                let alpha_mode = alpha_output_mode_for_blending(eff_blending);
                if alpha_mode != 0 {
                    puppet_mat.combos.insert(
                        "FRAME_ALPHA_OUTPUT_MODE".to_string(),
                        Value::from(alpha_mode),
                    );
                }
                let blend = blend_state_from_we(eff_blending);
                let puppet_pass = match compile_material_pass(
                    gpu,
                    assets,
                    &format!("puppet-{}", obj.name),
                    &puppet_mat,
                    final_puppet_textures,
                    &[],
                    &user_props,
                    scene_draw_format,
                    blend,
                    make_depth_stencil(has_depth, false, wgpu::CompareFunction::LessEqual),
                    PassTarget::SceneOutput,
                    Some(PassGeometry::PuppetMesh),
                    &mut tex_cache,
                    &fallback_white,
                    &mut stats,
                ) {
                    Ok(pass) => pass,
                    Err(err) => {
                        tracing::warn!(
                            layer = %obj.name,
                            error = %err,
                            "skipping puppet layer whose material failed to compile"
                        );
                        skipped_layers
                            .push(format!("[{idx}] {:?} (puppet compile: {err})", obj.name));
                        continue;
                    }
                };
                prepared_passes.push(puppet_pass);

                // Compile secondary puppet channelmap submeshes (`puppettexturechannels`)
                // targeting the unskinned texture-space `puppet_channelmap_rt` (`[0..w, 0..h]`).
                let channelmap_ortho =
                    Mat4::ortho_wgpu(0.0, quad_size[0], 0.0, quad_size[1], -1000.0, 1000.0);
                if let Some(ref cm_rt) = puppet_channelmap_rt {
                    for (sub_i, extra_sub) in extra_submeshes.iter().enumerate() {
                        let Some(mat_text) = (!extra_sub.material_path.trim().is_empty())
                            .then(|| assets.read_text(&extra_sub.material_path))
                            .flatten()
                        else {
                            continue;
                        };
                        let Ok(mat_def) = MaterialDefinition::parse_str(&mat_text) else {
                            continue;
                        };
                        let Some(mut extra_mat) = mat_def.passes.into_iter().next() else {
                            continue;
                        };
                        let mut extra_textures: Vec<Arc<GpuTexture>> = Vec::new();
                        for tex_slot in &extra_mat.textures {
                            if let Some(tex_ref) = tex_slot {
                                extra_textures.push(load_or_cache_texture(
                                    gpu,
                                    assets,
                                    tex_ref,
                                    &mut tex_cache,
                                    &fallback_white,
                                    max_uncompressed_tex_dim,
                                    &mut stats,
                                ));
                            } else {
                                extra_textures.push(Arc::clone(&fallback_white));
                            }
                        }
                        if extra_textures.is_empty() {
                            extra_textures.push(Arc::clone(&fallback_white));
                        }
                        if extra_textures.len() < 2 {
                            extra_textures.push(Arc::clone(&base_unskinned_tex));
                        }
                        let extra_uv_scale = extra_textures[0].uv_scale;
                        let everts: Vec<SceneVertex> = extra_sub
                            .vertices
                            .iter()
                            .map(|v| SceneVertex {
                                pos: v.position,
                                uv: [
                                    v.tex_coord[0] * extra_uv_scale[0],
                                    v.tex_coord[1] * extra_uv_scale[1],
                                ],
                                normal: v.normal,
                                color: [1.0, 1.0, 1.0, 1.0],
                                blend_indices: v.blend_indices,
                                blend_weights: v.blend_weights,
                                tangent: v.tangent,
                                uv4: [
                                    v.tex_coord[0] * extra_uv_scale[0],
                                    v.tex_coord[1] * extra_uv_scale[1],
                                    v.tex_coord_extra[0],
                                    v.tex_coord_extra[1],
                                ],
                            })
                            .collect();
                        let evb = gpu.device().create_buffer(&wgpu::BufferDescriptor {
                            label: Some(&format!("puppet-sub-vb-{}-{sub_i}", obj.name)),
                            size: (everts.len() * size_of::<SceneVertex>()) as u64,
                            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                            mapped_at_creation: false,
                        });
                        gpu.queue()
                            .write_buffer(&evb, 0, SceneVertex::slice_as_bytes(&everts));
                        let mut epadded = extra_sub.indices.clone();
                        if epadded.len() % 2 != 0 {
                            epadded.push(0);
                        }
                        let eib_bytes: Vec<u8> =
                            epadded.iter().flat_map(|i| i.to_le_bytes()).collect();
                        let eib = gpu.device().create_buffer(&wgpu::BufferDescriptor {
                            label: Some(&format!("puppet-sub-ib-{}-{sub_i}", obj.name)),
                            size: eib_bytes.len() as u64,
                            usage: wgpu::BufferUsages::INDEX | wgpu::BufferUsages::COPY_DST,
                            mapped_at_creation: false,
                        });
                        gpu.queue().write_buffer(&eib, 0, &eib_bytes);

                        extra_mat.cullmode = Some("nocull".to_string());
                        let extra_blend = blend_state_from_we(extra_mat.blending.as_deref());
                        match compile_material_pass(
                            gpu,
                            assets,
                            &format!("puppet-sub-{}-{sub_i}", obj.name),
                            &extra_mat,
                            extra_textures,
                            &[],
                            &user_props,
                            OFFSCREEN_FORMAT,
                            extra_blend,
                            None,
                            PassTarget::Offscreen(Arc::clone(cm_rt)),
                            Some(PassGeometry::PuppetMesh),
                            &mut tex_cache,
                            &fallback_white,
                            &mut stats,
                        ) {
                            Ok(epass) => secondary_puppets.push(PreparedPuppetChannelmap {
                                submesh: PreparedModelSubmesh {
                                    vertex_buffer: evb,
                                    index_buffer: eib,
                                    index_count: extra_sub.indices.len() as u32,
                                    pass: epass,
                                },
                                target_rt: Arc::clone(cm_rt),
                                ortho: channelmap_ortho,
                            }),
                            Err(err) => {
                                tracing::warn!(
                                    layer = %obj.name,
                                    submesh = sub_i + 1,
                                    material = %extra_sub.material_path,
                                    error = %err,
                                    "failed to compile secondary puppet submesh"
                                );
                            }
                        }
                    }
                }
                let _ = base_puppet_tex0;

                puppet_vb = Some(pvb);
                puppet_morph = (!submesh.morph_slots.is_empty()).then(|| PuppetMorphMesh {
                    slots: submesh.morph_slots.clone(),
                    rest: submesh.vertices.iter().map(|v| v.position).collect(),
                    vertices: RefCell::new(pverts),
                    weights: RefCell::default(),
                });
                puppet_ib = Some(pib);
                puppet_index_count = submesh.indices.len() as u32;
                puppet_rig = rig;
                stats.puppets_loaded += 1;
            } else if prepared_passes.is_empty() {
                // Non-puppet layer with 0 compiled effect passes: draw base quad straight to SceneOutput.
                let eff_blending =
                    effective_we_blending(obj.color_blend_mode, mat_pass.blending.as_deref());
                let alpha_mode = alpha_output_mode_for_blending(eff_blending);
                let mut base_mat_storage = None;
                let base_mat_ref: &MaterialPass = if alpha_mode != 0 {
                    let mut m = mat_pass.clone();
                    m.combos.insert(
                        "FRAME_ALPHA_OUTPUT_MODE".to_string(),
                        Value::from(alpha_mode),
                    );
                    base_mat_storage.insert(m)
                } else {
                    &mat_pass
                };
                let blend = blend_state_from_we(eff_blending);
                let layer_depth = if obj.fullscreen == Some(true)
                    || model_def.as_ref().and_then(|m| m.fullscreen) == Some(true)
                    || is_fullscreen_compose
                    || mat_pass.depthtest.as_deref() == Some("disabled")
                {
                    make_depth_stencil(has_depth, false, wgpu::CompareFunction::Always)
                } else {
                    make_depth_stencil(has_depth, false, wgpu::CompareFunction::LessEqual)
                };
                let base_pass = match compile_material_pass(
                    gpu,
                    assets,
                    &format!("base-{}", obj.name),
                    base_mat_ref,
                    base_textures,
                    &spritesheet_pages,
                    &user_props,
                    scene_draw_format,
                    blend,
                    layer_depth,
                    PassTarget::SceneOutput,
                    None,
                    &mut tex_cache,
                    &fallback_white,
                    &mut stats,
                ) {
                    Ok(pass) => pass,
                    Err(err) => {
                        tracing::warn!(
                            layer = %obj.name,
                            error = %err,
                            "skipping layer whose base material failed to compile"
                        );
                        skipped_layers
                            .push(format!("[{idx}] {:?} (base compile: {err})", obj.name));
                        continue;
                    }
                };
                prepared_passes.push(base_pass);
            }

            let fullscreen = obj.fullscreen.unwrap_or(false)
                || model_def
                    .as_ref()
                    .and_then(|m| m.fullscreen)
                    .unwrap_or(false)
                || is_fullscreen_compose;
            let layer_uses_audio = prepared_passes.iter().any(|p| {
                p.vs_uniforms
                    .uniforms
                    .iter()
                    .chain(p.fs_uniforms.uniforms.iter())
                    .any(|u| u.name.starts_with("g_AudioSpectrum"))
            });
            let skip_when_silent = is_compose && !fullscreen && layer_uses_audio;
            let scripts = if composite_source.is_some() {
                // The original layer already runs them.
                LayerScripts::default()
            } else {
                compile_layer_scripts(
                    &mut script_engine,
                    (ortho_w, ortho_h),
                    &user_props,
                    &doc.objects,
                    obj,
                    initial_visible,
                    origin,
                    scale,
                    angles,
                    color,
                    alpha,
                    "",
                    puppet_rig.as_ref(),
                    &mut stats,
                )
            };
            let init_vis = scripts
                .visible
                .as_ref()
                .map_or(initial_visible, |s| s.current.get());
            let timelines = LayerTimelines::from_object(
                obj,
                composite_source.map_or(&obj.name, |source| &source.layer_name),
                &scripted_timelines,
                init_vis,
                origin,
                scale,
                angles,
                color,
                alpha,
            );
            if let (Some(ss), Some(se)) = (&spritesheet_anim, script_engine.as_mut()) {
                let sheet = &ss.sheet;
                se.set_layer_texture_animation(&obj.name, sheet.frames.len(), sheet.total_duration);
            }

            let pivot = alignment_pivot(obj.alignment.as_deref());
            node_doc_indices.push(doc_layer_idx);
            node_obj_indices.push(idx);
            nodes.push(SceneNode::Image(Box::new(PreparedLayer {
                group_hidden: is_group_hidden_for_good(obj, &obj_by_id, &user_props, &doc.objects),
                // A flat layer's quad holds the alignment in its corners. A puppet brings its own
                // mesh, centred on the image, so the whole layer moves instead.
                quad: (quad_size, if has_puppet { [0.0; 2] } else { pivot }),
                alignment_shift: Cell::new(if has_puppet {
                    std::array::from_fn(|i| pivot[i] * quad_size[i])
                } else {
                    [0.0; 2]
                }),
                name: obj.name.clone(),
                visible: Visibility::new(init_vis),
                origin: Cell::new(origin),
                scale: Cell::new(scale),
                angles: Cell::new(angles),
                parent_transform: Cell::new(parent_transform),
                local_ortho,
                parallax_depth,
                color: Cell::new(color),
                brightness,
                alpha: Cell::new(alpha),
                fullscreen,
                is_compose,
                is_billboard_sprite: obj.sprite.is_some(),
                camera_relative: obj.camerarelative.unwrap_or(false),
                skip_when_silent,
                capture_scene_into,
                clear_rt_before_passes,
                composite_into,
                vertex_buffer,
                unpadded_vertex_buffer,
                rt_size: [rt_w as f32, rt_h as f32],
                fitted,
                puppet_vb,
                puppet_ib,
                puppet_index_count,
                puppet_rig,
                puppet_morph,
                secondary_puppets,
                spritesheet: spritesheet_anim,
                text_source: None,
                timelines,
                scripts,
                passes: prepared_passes,
                switched_effects,
            })));
        }

        // Build live parent-child & `.mdl` `MDAT` puppet-attachment transform graph across all
        // `scene.json` objects with an `id`, linking each entry to its prepared `SceneNode` when present.
        let mut node_index_by_doc_idx: HashMap<usize, usize> =
            HashMap::with_capacity(node_obj_indices.len());
        for (ni, &doc_idx) in node_obj_indices.iter().enumerate() {
            node_index_by_doc_idx.insert(doc_idx, ni);
        }
        let mut transform_entries: Vec<SceneTransformEntry> = Vec::new();
        let mut transform_by_id: HashMap<u64, usize> = HashMap::new();
        for (doc_idx, obj) in doc.objects.iter().enumerate() {
            let Some(id) = obj.id else {
                continue;
            };
            let o = obj
                .origin
                .as_ref()
                .and_then(|d| dynamic_to_vec3(d, &user_props))
                .unwrap_or([0.0; 3]);
            let s = obj
                .scale
                .as_ref()
                .and_then(|d| dynamic_to_scale(d, &user_props))
                .unwrap_or([1.0; 3]);
            let a = obj
                .angles
                .as_ref()
                .and_then(|d| dynamic_to_vec3(d, &user_props))
                .unwrap_or([0.0; 3]);
            let static_local = Mat4::mul(
                Mat4::translate(o[0], o[1], o[2]),
                Mat4::mul(
                    Mat4::rotate_euler_xyz(a[0], a[1], a[2]),
                    Mat4::scale(s[0], s[1], s[2]),
                ),
            );
            let entry_idx = transform_entries.len();
            transform_entries.push(SceneTransformEntry {
                parent_id: obj.parent,
                attachment: obj.attachment.clone(),
                node_index: node_index_by_doc_idx.get(&doc_idx).copied(),
                parallax_depth: parallax_depth_of(obj, &user_props),
                static_local,
                static_visible: obj_is_visible(obj, &user_props),
                content_warp: content_warp(obj),
            });
            transform_by_id.insert(id, entry_idx);
        }
        let node_parents: Vec<Option<(u64, Option<String>)>> = node_obj_indices
            .iter()
            .map(|&doc_idx| {
                doc.objects
                    .get(doc_idx)
                    .and_then(|o| o.parent.map(|pid| (pid, o.attachment.clone())))
            })
            .collect();
        let has_parented_nodes = node_parents.iter().any(Option::is_some);
        let transform_scratch = RefCell::new(TransformEvalScratch {
            world_mats: vec![Mat4::identity(); transform_entries.len()],
            visit_state: vec![0u8; transform_entries.len()],
            blend_overrides: Vec::new(),
        });

        // Place shadow-casting lights first (slots 0..4) so all up to 4 shadow lights fit in the atlas.
        lights.sort_by_key(|l| !l.cast_shadow);

        // Pre-compile any dynamic assets referenced by `engine.registerAsset('...')` so
        // `thisScene.createLayer(...)` spawns coins/sprites/particles at runtime with zero disk I/O
        // and without retaining `.pkg` archive bytes in RAM.
        let mut dynamic_templates: HashMap<String, DynamicAssetTemplate> = HashMap::new();
        for (name, asset_path) in collect_script_assets(&doc, |p| assets.has_bytes(p)) {
            let key = normalize_asset_key(&name);
            if dynamic_templates.contains_key(&key) {
                continue;
            }
            if let Some(tpl) = load_dynamic_asset_template(
                gpu,
                assets,
                &asset_path,
                &user_props,
                ortho_w,
                ortho_h,
                doc.general
                    .perspectiveoverridefov
                    .or(doc.general.fov)
                    .unwrap_or(50.0)
                    .clamp(10.0, 160.0),
                scene_draw_format,
                has_depth,
                max_uncompressed_tex_dim,
                &mut tex_cache,
                &fallback_white,
                &fallback_particle,
                &mut stats,
            ) {
                dynamic_templates.insert(key, tpl);
            }
        }

        let zoom_script =
            zoom_value
                .and_then(DynamicValue::script_binding)
                .and_then(|(source, properties)| {
                    let engine = ensure_script_engine(
                        &mut script_engine,
                        (ortho_w, ortho_h),
                        &user_props,
                        &doc.objects,
                    )?;
                    let compiled = engine.compile_property(
                        "scene.zoom",
                        source,
                        properties,
                        &user_props,
                        &ScriptValue::Float(zoom),
                        &ScriptLayerInfo::default(),
                    );
                    match compiled {
                        Ok((handle, _)) => {
                            stats.scripts_loaded += 1;
                            Some(ScriptedF32 {
                                handle,
                                current: Cell::new(zoom),
                            })
                        }
                        Err(err) => {
                            tracing::warn!("{err}");
                            None
                        }
                    }
                });

        // The stored origin of a scripted camera object is only where the editor left it.
        let camera_origin_script = active_cam_obj
            .and_then(|o| o.origin.as_ref())
            .and_then(DynamicValue::script_binding)
            .and_then(|(source, properties)| {
                let engine = ensure_script_engine(
                    &mut script_engine,
                    (ortho_w, ortho_h),
                    &user_props,
                    &doc.objects,
                )?;
                let compiled = engine.compile_property(
                    "camera.origin",
                    source,
                    properties,
                    &user_props,
                    &ScriptValue::Vec3(camera_origin),
                    &ScriptLayerInfo::default(),
                );
                match compiled {
                    Ok((handle, initial)) => {
                        stats.scripts_loaded += 1;
                        let initial = match initial {
                            ScriptValue::Vec3(v) => v,
                            _ => camera_origin,
                        };
                        Some(ScriptedVec3 {
                            handle,
                            current: Cell::new(initial),
                        })
                    }
                    Err(err) => {
                        tracing::warn!("{err}");
                        None
                    }
                }
            });

        // Apply any cross-layer writes made during `init()` / `applyUserProperties()`
        // (e.g. selecting active character/background variants and initializing score labels).
        let mut initial_layer_ops = Vec::new();
        let mut initial_sound_ops = Vec::new();
        let mut initial_layer_changes = HashMap::new();
        let mut read_puppets = Vec::new();
        let mut cursor_targets = Vec::new();
        if let Some(ref mut se) = script_engine {
            let bounds: Vec<Option<[f32; 4]>> = std::iter::zip(&nodes, &node_obj_indices)
                .map(|(node, &index)| layer_bounds(node, &doc.objects[index], (ortho_w, ortho_h)))
                .collect();
            let sizes: Vec<(&str, [f32; 2])> = std::iter::zip(&nodes, &bounds)
                .filter_map(|(node, bounds)| {
                    let [left, right, bottom, top] = (*bounds)?;
                    Some((node.common().name, [right - left, top - bottom]))
                })
                .collect();
            se.set_layer_sizes(&sizes);
            let puppets: Vec<_> = nodes
                .iter()
                .filter_map(|node| Some(node.puppet_rig()?.describe(node.common().name)))
                .collect();
            se.set_puppets(&puppets);
            // From then on, only the ones that they do read.
            if any_script(&doc.objects, |source| script_mentions(source, "Bone")) {
                let pose =
                    |node| script_pose(node, node_matrix(node, ParallaxShift::default()), 0.0);
                let poses: Vec<_> = nodes.iter().filter_map(pose).collect();
                se.set_poses(&poses);
            }
            se.set_parallax(&parallax);
            let listening = se.cursor_layers();
            for (index, bounds) in bounds.into_iter().enumerate() {
                let obj = &doc.objects[node_obj_indices[index]];
                let stops_clicks = obj.disablepropagation == Some(true);
                let is_layer = bounds.is_some() || obj.kind() == SceneObjectKind::Model3D;
                if is_layer && (stops_clicks || listening.contains(&obj.name)) {
                    let is_flat = matches!(camera_mode, SceneCameraMode::Ortho);
                    cursor_targets.push(CursorTarget {
                        node: index,
                        bounds: bounds.filter(|_| is_flat),
                        is_solid: Cell::new(obj.solid.unwrap_or(true)),
                        stops_clicks,
                    });
                }
            }
            se.start_scripts();
            // Before any event, which can change the same properties.
            let mut changes: HashMap<String, ScriptLayerChanges> = nodes
                .iter()
                .map(SceneNode::common)
                .map(|layer| (layer.name.to_string(), layer.scripts.take_started(se)))
                .collect();
            let ops = se.take_scene_ops();
            initial_layer_ops = ops.layer_ops;
            initial_sound_ops = ops.sound_ops;
            if let Some(camera) = ops.camera.filter(|_| active_cam_obj.is_none()) {
                static_camera = camera;
            }
            parallax = ops.parallax.unwrap_or(parallax);
            read_puppets = find_layers(&nodes, &ops.read_puppets.unwrap_or_default());
            for (layer, newer) in se.take_layer_mutations() {
                changes.entry(layer).or_default().update(newer);
            }
            apply_layer_mutations(&nodes, &mut [], &cursor_targets, &changes);
            keep_changes_of_new_layers(&initial_layer_ops, changes, &mut initial_layer_changes);
        }

        let is_animated = |node: &SceneNode| node.common().timelines.has_any();
        let animated_values = (0..nodes.len())
            .filter(|&index| is_animated(&nodes[index]))
            .map(|index| (index, ScriptLayerChanges::default()))
            .collect();

        let asks_for_sizes = any_script(&doc.objects, |source| script_mentions(source, ".size"));
        let text_sizes = (0..nodes.len())
            .filter(|&index| asks_for_sizes && nodes[index].text().is_some())
            .map(|index| (index, [0.0; 2]))
            .collect();

        // Flush any remaining texture/buffer uploads and wait once so `wgpu` reclaims load-time staging buffers.
        gpu.flush_uploads();

        // Only allocate `scene_blit` if `scene_rt` is active AND no trailing fullscreen compose
        // pass wrote directly to `PassTarget::FinalSwapchain`.
        let scene_blit = if !used_direct_swapchain_final && let Some(rt) = &scene_rt {
            Some(create_scene_blit_pass(
                gpu.device(),
                rt,
                target_format,
                quality.color,
            ))
        } else {
            None
        };
        let scene_bloom = if active_bloom && let Some(rt) = &scene_rt {
            Some(create_scene_bloom_pass(
                gpu,
                rt,
                target_format,
                bloom_threshold,
                bloom_strength,
                bloom_tint,
            ))
        } else {
            None
        };

        #[cfg(not(any(windows, target_os = "linux")))]
        if let Some(error) = stats.unsupported_video_texture {
            return Err(RenderError::TextureUpload(error));
        }

        let report = SceneLoadReport {
            ortho_size: (ortho_w, ortho_h),
            rendered_layers: nodes.len(),
            skipped_layers,
            bc_textures: stats.bc_textures,
            uncompressed_textures: stats.uncompressed_textures,
            we_shaders_compiled: stats.we_shaders_compiled,
            fallback_shaders_used: stats.fallback_shaders_used,
            effects_loaded: stats.effects_loaded,
            effect_passes_compiled: stats.effect_passes_compiled,
            particles_loaded: stats.particles_loaded,
            puppets_loaded: stats.puppets_loaded,
            models_3d_loaded: stats.models_3d_loaded,
            texts_loaded: stats.texts_loaded,
            scripts_loaded: stats.scripts_loaded,
            sounds_loaded: stats.sounds_loaded,
            lights_loaded: stats.lights_loaded,
            effects_skipped: stats.effects_skipped,
        };

        let shader_uses_audio = nodes.iter().any(|n| match n {
            SceneNode::Image(layer) => layer.passes.iter().any(|p| {
                p.vs_uniforms
                    .uniforms
                    .iter()
                    .chain(p.fs_uniforms.uniforms.iter())
                    .any(|u| u.name.starts_with("g_AudioSpectrum"))
            }),
            SceneNode::Model3D(m3d) => m3d.submeshes.iter().any(|s| {
                s.pass
                    .vs_uniforms
                    .uniforms
                    .iter()
                    .chain(s.pass.fs_uniforms.uniforms.iter())
                    .any(|u| u.name.starts_with("g_AudioSpectrum"))
            }),
            SceneNode::Particle(_) | SceneNode::Text(_) | SceneNode::ScriptController(_) => false,
        });
        let script_uses_audio = script_engine
            .as_ref()
            .is_some_and(SceneScriptEngine::uses_audio);
        let uses_audio = shader_uses_audio || script_uses_audio;
        let uses_media = !stats.cover_slots.is_empty()
            || script_engine
                .as_ref()
                .is_some_and(SceneScriptEngine::uses_media);
        let uses_pointer_buttons = nodes.iter().any(|n| match n {
            SceneNode::Image(layer) => layer.passes.iter().any(|p| {
                p.vs_uniforms
                    .uniforms
                    .iter()
                    .chain(p.fs_uniforms.uniforms.iter())
                    .any(|u| u.name == "g_PointerState")
            }),
            SceneNode::Model3D(m3d) => m3d.submeshes.iter().any(|s| {
                s.pass
                    .vs_uniforms
                    .uniforms
                    .iter()
                    .chain(s.pass.fs_uniforms.uniforms.iter())
                    .any(|u| u.name == "g_PointerState")
            }),
            SceneNode::Particle(_) | SceneNode::Text(_) | SceneNode::ScriptController(_) => false,
        });

        let uses_pointer_position = nodes.iter().any(|n| match n {
            SceneNode::Image(layer) => layer.passes.iter().any(|p| {
                p.vs_uniforms
                    .uniforms
                    .iter()
                    .chain(p.fs_uniforms.uniforms.iter())
                    .any(|u| u.name == "g_PointerPosition" || u.name == "g_PointerPositionLast")
            }),
            SceneNode::Model3D(m3d) => m3d.submeshes.iter().any(|s| {
                s.pass
                    .vs_uniforms
                    .uniforms
                    .iter()
                    .chain(s.pass.fs_uniforms.uniforms.iter())
                    .any(|u| u.name == "g_PointerPosition" || u.name == "g_PointerPositionLast")
            }),
            SceneNode::Particle(pl) => pl.layer.uses_cursor(),
            SceneNode::Text(_) | SceneNode::ScriptController(_) => false,
        });

        Ok(Self {
            ortho_width: ortho_w as f32,
            ortho_height: ortho_h as f32,
            alignment: quality.alignment,
            position: quality.position,
            position_shift: Cell::new([0.0; 2]),
            skip_text: quality.skip_text,
            camera_mode,
            camera_path,
            zoom: Cell::new(static_camera.zoom.max(MIN_ZOOM)),
            cursor_targets,
            cursor: RefCell::default(),
            parallax_shift: Cell::default(),
            animated_values: RefCell::new(animated_values),
            read_puppets: RefCell::new(read_puppets),
            text_sizes: RefCell::new(text_sizes),
            static_camera: Cell::new(static_camera),
            has_camera_layer: active_cam_obj.is_some(),
            zoom_timeline: zoom_timeline.map(|t| (t, zoom)),
            zoom_script,
            camera_offset: Cell::new(camera_origin_script.as_ref().map_or(
                [camera_origin[0], camera_origin[1]],
                |script| {
                    let [x, y, _] = script.current.get();
                    [x, y]
                },
            )),
            camera_origin_script,
            camera_origin_timeline,
            visible_size: Cell::new([ortho_w as f32, ortho_h as f32]),
            pixels_per_unit,
            clear_color,
            clear_enabled,
            ambient_color,
            skylight_color,
            fog_distance_color,
            fog_distance_params,
            lights,
            parallax: Cell::new(parallax),
            parallax_cursor: Cell::default(),
            target_format,
            has_depth,
            depth_target: RefCell::new(None),
            reflection_target,
            shadow_map,
            ssao_pass,
            video_textures: stats.video_textures,
            ndc_quad_vb,
            scene_rt,
            refract_bg_rt,
            scene_blit,
            scene_bloom,
            nodes,
            node_doc_indices,
            transform_entries,
            transform_by_id,
            node_parents,
            has_parented_nodes,
            transform_scratch,
            dynamic_templates,
            dynamic_nodes: RefCell::new(Vec::new()),
            pending_layer_ops: RefCell::new(initial_layer_ops),
            pending_layer_changes: RefCell::new(initial_layer_changes),
            pending_sound_ops: RefCell::new(initial_sound_ops),
            sound_volume_scripts,
            dyn_seed_counter: Cell::new(1),
            sound_specs,
            uses_audio,
            uses_media,
            uses_pointer_buttons,
            uses_pointer_position,
            audio_spectrum: RefCell::new(AudioSpectrumSnapshot::SILENT),
            script_engine: script_engine.map(RefCell::new),
            last_time_sec: Cell::new(None),
            last_pointer: Cell::new(None),
            pointer_state: Cell::new([0.0; 4]),
            ubo_scratch: RefCell::new(Vec::with_capacity(2048)),
            timeline_frames: RefCell::default(),
            cover: None,
            previous_cover: None,
            cover_slots: stats.cover_slots,
            fallback_white,
            report,
        })
    }

    /// Returns `true` if any compiled shader or script in this scene references audio data.
    #[must_use]
    pub const fn uses_audio(&self) -> bool {
        self.uses_audio
    }

    /// Returns `true` if the scene shows album covers or has scripts that listen to media events
    /// (indicating Windows SMTC media monitoring should run).
    #[must_use]
    pub const fn uses_media(&self) -> bool {
        self.uses_media
    }

    /// Returns `true` if any compiled SceneScript exports cursor interaction callbacks
    /// (`cursorDown`, `cursorUp`, `cursorClick`, `cursorMove`, `cursorEnter`, or `cursorLeave`).
    #[must_use]
    pub fn has_cursor_scripts(&self) -> bool {
        self.script_engine
            .as_ref()
            .is_some_and(|se| se.borrow().has_cursor_handlers())
    }

    /// Returns `true` if this scene benefits from hardware-latched primary mouse button tracking
    /// (either interactive SceneScript cursor callbacks or `g_PointerState` shaders such as `cursorripple`).
    #[must_use]
    pub fn needs_pointer_buttons(&self) -> bool {
        self.uses_pointer_buttons || self.has_cursor_scripts()
    }

    /// Returns `true` if this scene reads live cursor position (via scripts, pointer uniforms,
    /// camera parallax, or cursor-locked particle control points). Non-interactive scenes skip
    /// per-frame `GetCursorPos` / `WindowFromPoint` / `GetClassNameW` syscalls completely.
    #[must_use]
    pub fn needs_cursor_tracking(&self) -> bool {
        self.script_engine.is_some()
            || self.uses_pointer_position
            || self.uses_pointer_buttons
            || (self.parallax.get().enabled && self.parallax.get().mouse_influence.abs() > 1e-6)
    }

    /// Triggers an immediate QuickJS GC pass if this scene owns a SceneScript engine.
    pub fn run_script_gc(&self) {
        if let Some(se_cell) = &self.script_engine {
            se_cell.borrow().run_gc();
        }
    }

    /// Whether something on screen samples this video. Scenes with several versions stack them and
    /// leave all but one fully transparent; decoding those is wasted work.
    fn is_video_shown(&self, video: &Arc<GpuTexture>) -> bool {
        // `video` itself, and one for each image layer slot that samples it.
        let mut known_holders = 1;
        for node in &self.nodes {
            let SceneNode::Image(layer) = node else {
                continue;
            };
            let slots = layer
                .passes
                .iter()
                .flat_map(CompiledPass::all_textures)
                .filter(|t| Arc::ptr_eq(t, video))
                .count();
            if slots == 0 {
                continue;
            }
            if layer.visible.is_shown()
                && (layer.fullscreen || layer.passes.len() > 1 || layer.alpha.get() > 1e-4)
            {
                return true;
            }
            known_holders += slots;
        }
        // Also held by a particle system, a model or a layer that scripts create: assume that is
        // visible.
        known_holders == 1 || Arc::strong_count(video) > known_holders
    }

    /// Conservatively returns `true` only when the scene has no scripts, video textures,
    /// parallax, camera path, audio/media/pointer reactivity, 3D/particle/text nodes,
    /// puppets, spritesheets, timelines, multi-pass effects, or time/pointer uniforms.
    /// When `true`, painting a single frame is identical to continuous rendering.
    #[must_use]
    pub fn is_strictly_static(&self) -> bool {
        if self.script_engine.is_some()
            || !self.video_textures.is_empty()
            || !self.dynamic_nodes.borrow().is_empty()
            || self.parallax.get().enabled
            || self.camera_path.is_some()
            || self.zoom_timeline.is_some()
            || self.camera_origin_timeline.is_some()
            || self.uses_audio
            || self.uses_media
            || self.uses_pointer_buttons
            || self.reflection_target.is_some()
            || self.shadow_map.is_some()
            || self.ssao_pass.is_some()
            || self.scene_bloom.is_some()
        {
            return false;
        }
        let is_dynamic_uniform = |name: &str| {
            matches!(
                name,
                "g_Time"
                    | "g_TimeOfDay"
                    | "g_Daytime"
                    | "g_Frametime"
                    | "g_PointerPosition"
                    | "g_PointerPositionLast"
                    | "g_PointerState"
            ) || name.starts_with("g_AudioSpectrum")
        };
        self.nodes.iter().all(|node| {
            let SceneNode::Image(layer) = node else {
                return false;
            };
            if layer.puppet_rig.is_some()
                || !layer.secondary_puppets.is_empty()
                || layer.spritesheet.is_some()
                || layer.text_source.is_some()
                || layer.timelines.has_any()
                || layer.passes.len() > 1
            {
                return false;
            }
            layer.passes.iter().all(|pass| {
                pass.animated_constants.is_empty()
                    && pass.scripted_constants.is_empty()
                    && !pass
                        .vs_uniforms
                        .uniforms
                        .iter()
                        .any(|u| is_dynamic_uniform(&u.name))
                    && !pass
                        .fs_uniforms
                        .uniforms
                        .iter()
                        .any(|u| is_dynamic_uniform(&u.name))
            })
        })
    }

    /// Updates live pointer button state for `g_PointerState` (`[leftDown, rightDown, leftClicked, rightClicked]`).
    pub fn set_pointer_buttons(&self, left_down: bool, left_clicked: bool) {
        let mut st = self.pointer_state.get();
        st[0] = if left_down { 1.0 } else { 0.0 };
        if left_clicked {
            st[2] = 1.0;
        }
        self.pointer_state.set(st);
    }

    /// Drains what SceneScript asked sound layers to do since the last call.
    pub fn take_sound_ops(&self) -> Vec<ScriptSoundOp> {
        std::mem::take(&mut *self.pending_sound_ops.borrow_mut())
    }

    /// Tells a freshly built scene about sounds that kept playing while it was rebuilt. What its
    /// scripts asked for at load is dropped, so the music is not started over.
    pub fn adopt_sound_states(&self, states: &[(String, bool, f32)]) {
        self.pending_sound_ops.borrow_mut().clear();
        if let Some(se_cell) = &self.script_engine {
            let mut se = se_cell.borrow_mut();
            for (name, playing, volume) in states {
                se.set_sound_state(name, *playing, *volume);
            }
        }
    }

    /// Tells scripts that a sound layer started or ended without one of their calls.
    pub fn set_sound_playing(&self, name: &str, playing: bool) {
        if let Some(se_cell) = &self.script_engine {
            se_cell.borrow_mut().set_sound_playing(name, playing);
        }
    }

    /// Shows the view that a script chose. The camera has no effect while a camera layer is active.
    fn change_view(&self, camera: Option<ScriptCamera>, parallax: Option<ScriptParallax>) {
        if let Some(camera) = camera.filter(|_| !self.has_camera_layer) {
            self.zoom.set(camera.zoom.max(MIN_ZOOM));
            self.static_camera.set(camera);
        }
        self.parallax.set(parallax.unwrap_or(self.parallax.get()));
    }

    /// Takes what scripts did between frames. The layers they create, and what they set on them,
    /// wait for the next frame.
    fn collect_script_effects(&self, se: &mut SceneScriptEngine) {
        let ops = se.take_scene_ops();
        self.pending_layer_ops.borrow_mut().extend(ops.layer_ops);
        self.pending_sound_ops.borrow_mut().extend(ops.sound_ops);
        self.change_view(ops.camera, ops.parallax);
        if let Some(names) = ops.read_puppets {
            self.read_puppets.replace(find_layers(&self.nodes, &names));
        }
        let changes = se.take_layer_mutations();
        apply_layer_mutations(
            &self.nodes,
            &mut self.dynamic_nodes.borrow_mut(),
            &self.cursor_targets,
            &changes,
        );
        keep_changes_of_new_layers(
            &self.pending_layer_ops.borrow(),
            changes,
            &mut self.pending_layer_changes.borrow_mut(),
        );
    }

    /// Tells the scene what is playing: shows its cover and notifies the scripts.
    pub fn dispatch_media(&mut self, gpu: &GpuContext, snapshot: &MediaMetadataSnapshot) {
        if self.cover != snapshot.cover {
            self.previous_cover = std::mem::replace(&mut self.cover, snapshot.cover.clone());
            self.show_covers(gpu);
        }
        if let Some(se_cell) = &self.script_engine {
            let mut se = se_cell.borrow_mut();
            se.dispatch_media(snapshot);
            self.collect_script_effects(&mut se);
        }
    }

    /// Puts the current and the previous cover in the slots that show them.
    fn show_covers(&mut self, gpu: &GpuContext) {
        for slot in &mut self.cover_slots {
            let cover = if slot.previous {
                &self.previous_cover
            } else {
                &self.cover
            };
            let texture = Arc::new(match cover {
                Some(cover) => {
                    let (width, height, pixels) = cover.cropped(slot.aspect);
                    GpuTexture::from_rgba_mipmapped(
                        gpu,
                        width,
                        height,
                        pixels,
                        TEX_FLAG_CLAMP_UVS,
                        "cover",
                    )
                }
                None => GpuTexture::clone(&slot.placeholder),
            });
            for node in &mut self.nodes {
                let SceneNode::Image(layer) = node else {
                    continue;
                };
                for pass in layer.all_passes_mut() {
                    pass.replace_texture(gpu.device(), &slot.shown, &texture, &self.fallback_white);
                }
            }
            slot.shown = texture;
        }
    }

    /// Where the clock of the scene goes on when it was loaded again at `time_sec`. Its scripts start
    /// over, so a scene that was still in its opening has to play it from the beginning.
    #[must_use]
    pub fn resume_time(&self, time_sec: f32) -> f32 {
        let camera = [
            self.zoom_timeline.as_ref().map(|(timeline, _)| timeline),
            self.camera_origin_timeline.as_ref().map(|(t, _)| t),
        ];
        let layers = self.nodes.iter().map(|node| node.common().timelines);
        let opening_sec = layers
            .map(LayerTimelines::opening_sec)
            .chain(camera.into_iter().flatten().map(BoundTimeline::opening_sec))
            .fold(0.0, f32::max);
        if self.script_engine.is_some() && time_sec < opening_sec {
            0.0
        } else {
            time_sec
        }
    }

    /// Draws the effects of each layer at the size that the layer has on screen now. Call it before
    /// each frame.
    pub fn fit_effect_targets(&mut self, gpu: &GpuContext, time_sec: f32) {
        self.step_camera_timelines(time_sec, None);
        let pixels = self.pixels_per_unit * self.zoom.get();
        // Layers that share their images still share them after changing to the same size.
        let mut changed: Vec<[Arc<GpuTexture>; 2]> = Vec::new();
        for node in &mut self.nodes {
            let SceneNode::Image(layer) = node else {
                continue;
            };
            let unit = unit_length(&layer.parent_transform.get(), layer.scale.get());
            let Some(fitted) = &mut layer.fitted else {
                continue;
            };
            if !fitted.follow(pixels * unit, time_sec) {
                continue;
            }
            let size = fitted.size();
            for old in layer.fitted_targets() {
                let known = changed
                    .iter()
                    .find(|[from, to]| Arc::ptr_eq(from, &old) && TargetSize::of(to) == size);
                let new = if let Some([_, new]) = known {
                    Arc::clone(new)
                } else {
                    let new = size.allocate(gpu, "rt-fitted");
                    changed.push([Arc::clone(&old), Arc::clone(&new)]);
                    new
                };
                layer.replace_target(gpu.device(), &old, &new, &self.fallback_white);
            }
        }
    }

    /// Point of an orthographic scene at the center of the screen.
    fn view_center(&self) -> [f32; 2] {
        let [x, y] = self.camera_offset.get();
        let [eye_x, eye_y, _] = self.static_camera.get().eye;
        let [shift_x, shift_y] = self.position_shift.get();
        [
            self.ortho_width * 0.5 + x + eye_x + shift_x,
            self.ortho_height * 0.5 + y + eye_y + shift_y,
        ]
    }

    fn cursor_world_pos(&self, norm_x: f32, norm_y: f32) -> [f32; 3] {
        match self.camera_mode {
            SceneCameraMode::Ortho => {
                let [cx, cy] = self.view_center();
                let [width, height] = self.visible_size.get();
                [
                    cx + (norm_x - 0.5) * width,
                    cy + (0.5 - norm_y) * height,
                    0.0,
                ]
            }
            SceneCameraMode::Perspective { .. } => {
                let center = self.static_camera.get().center;
                [
                    center[0] + (norm_x - 0.5) * self.ortho_width,
                    center[1] + (0.5 - norm_y) * self.ortho_height,
                    center[2],
                ]
            }
        }
    }

    /// The main button of the mouse is pressed at a point of the screen.
    pub fn dispatch_cursor_down(&self, norm_x: f32, norm_y: f32) {
        // The same press can be noticed twice.
        if self.cursor.borrow().pressed.is_some() {
            return;
        }
        self.follow_cursor(Some((norm_x, norm_y)));
        let world = self.cursor_world_pos(norm_x, norm_y);
        let hits = self.click_targets_at(world);
        self.cursor.borrow_mut().pressed = Some(hits.iter().map(|(target, _)| *target).collect());
        self.set_cursor_button(true);
        self.send_cursor_event(CursorEvent::Down, world, &hits);
    }

    /// The main button of the mouse is released at a point of the screen.
    pub fn dispatch_cursor_up(&self, norm_x: f32, norm_y: f32) {
        let Some(pressed) = self.cursor.borrow_mut().pressed.take() else {
            return;
        };
        let world = self.cursor_world_pos(norm_x, norm_y);
        let under = self.click_targets_at(world);
        let mut clicked = under.clone();
        clicked.retain(|(target, _)| pressed.contains(target));
        // The layers where the button was pressed notice the release wherever it is.
        let elsewhere = pressed
            .iter()
            .filter(|target| !clicked.iter().any(|(hit, _)| hit == *target))
            .map(|&target| (target, self.point_in_target(target, world)));
        let released: Vec<_> = under.into_iter().chain(elsewhere).collect();
        self.set_cursor_button(false);
        self.send_cursor_event(CursorEvent::Up, world, &released);
        self.send_cursor_event(CursorEvent::Click, world, &clicked);
        self.follow_cursor(Some((norm_x, norm_y)));
    }

    /// The main button of the mouse is released where the wallpaper is not told: no layer is clicked.
    pub fn release_cursor(&self) {
        let Some(pressed) = self.cursor.borrow_mut().pressed.take() else {
            return;
        };
        let world = self.cursor.borrow().world;
        let released: Vec<_> = pressed
            .into_iter()
            .map(|target| (target, self.point_in_target(target, world)))
            .collect();
        self.set_cursor_button(false);
        self.send_cursor_event(CursorEvent::Up, world, &released);
    }

    /// The cursor moves to a point of the screen.
    pub fn dispatch_cursor_move(&self, norm_x: f32, norm_y: f32) {
        self.follow_cursor(Some((norm_x, norm_y)));
        let world = self.cursor_world_pos(norm_x, norm_y);
        self.cursor.borrow_mut().world = world;
        let pressed = self.cursor.borrow().pressed.clone();
        let hits = match pressed {
            // Until the button is released, only the layers where it was pressed are told.
            Some(pressed) => pressed
                .into_iter()
                .map(|target| (target, self.point_in_target(target, world)))
                .collect(),
            None => self.cursor_targets_at(world),
        };
        self.send_cursor_event(CursorEvent::Move, world, &hits);
    }

    /// Tells the layers that the cursor enters or leaves them. Call it in every frame, since layers
    /// also move under a still cursor. `None` if it is not over the wallpaper.
    pub fn follow_cursor(&self, point: Option<(f32, f32)>) {
        if self.cursor_targets.is_empty() || self.cursor.borrow().pressed.is_some() {
            return;
        }
        let world = point.map(|(x, y)| self.cursor_world_pos(x, y));
        let hits = world.map_or_else(Vec::new, |world| self.cursor_targets_at(world));
        let (left, entered, world) = {
            let mut cursor = self.cursor.borrow_mut();
            cursor.world = world.unwrap_or(cursor.world);
            let over = hits.iter().map(|(target, _)| *target).collect();
            let before = std::mem::replace(&mut cursor.over, over);
            let mut entered = hits;
            entered.retain(|(target, _)| !before.contains(target));
            let left: Vec<_> = before
                .into_iter()
                .filter(|target| !cursor.over.contains(target))
                .collect();
            (left, entered, cursor.world)
        };
        let left: Vec<_> = left
            .into_iter()
            .map(|target| (target, self.point_in_target(target, world)))
            .collect();
        self.send_cursor_event(CursorEvent::Leave, world, &left);
        self.send_cursor_event(CursorEvent::Enter, world, &entered);
    }

    /// Names of the layers at a point of the screen that listen to the cursor, from top to bottom.
    #[must_use]
    pub fn layers_under(&self, norm_x: f32, norm_y: f32) -> Vec<&str> {
        let hits = self.cursor_targets_at(self.cursor_world_pos(norm_x, norm_y));
        hits.into_iter()
            .map(|(target, _)| self.nodes[self.cursor_targets[target].node].common().name)
            .collect()
    }

    /// What the scripts share with each other, as JSON.
    #[must_use]
    pub fn shared_values(&self) -> serde_json::Map<String, Value> {
        let engine = self.script_engine.as_ref();
        engine.map_or_else(Default::default, |engine| {
            engine.borrow_mut().shared_values()
        })
    }

    /// Name of each layer with a puppet and the clips that move it at `time_sec`, each one with its
    /// frame and how much it counts.
    #[must_use]
    pub fn active_clips(&self, time_sec: f32) -> Vec<(&str, String)> {
        let puppets = self.nodes.iter();
        puppets
            .filter_map(|node| {
                let clips = node.puppet_rig()?.active_clips(time_sec).into_iter();
                let clips: Vec<_> = clips
                    .map(|(name, frame, weight)| format!("{name} {frame:.0} x{weight:.1}"))
                    .collect();
                Some((node.common().name, clips.join(", ")))
            })
            .collect()
    }

    /// Name of each layer, whether it is shown and where it is, from bottom to top.
    #[must_use]
    pub fn layer_places(&self) -> Vec<(String, bool, [f32; 3])> {
        let layers = self.nodes.iter().map(SceneNode::common);
        layers
            .map(|layer| {
                let place = (layer.visible.is_shown(), layer.origin.get());
                (layer.name.to_string(), place.0, place.1)
            })
            .collect()
    }

    fn set_cursor_button(&self, down: bool) {
        if let Some(engine) = &self.script_engine {
            engine.borrow_mut().set_cursor_button(down);
        }
    }

    fn send_cursor_event(&self, event: CursorEvent, world: [f32; 3], hits: &[(usize, [f32; 2])]) {
        let Some(engine) = self.script_engine.as_ref().filter(|_| !hits.is_empty()) else {
            return;
        };
        let layer_of = |target: usize| self.nodes[self.cursor_targets[target].node].common().name;
        let hits: Vec<CursorHit> = hits
            .iter()
            .map(|&(target, local)| CursorHit {
                layer: layer_of(target).to_string(),
                local,
            })
            .collect();
        let mut engine = engine.borrow_mut();
        engine.send_cursor_event(event, world, &hits);
        self.collect_script_effects(&mut engine);
    }

    /// Like [`Self::cursor_targets_at`], down to the first layer that keeps clicks for itself.
    fn click_targets_at(&self, world: [f32; 3]) -> Vec<(usize, [f32; 2])> {
        let mut hits = self.cursor_targets_at(world);
        let stops = |(target, _): &(usize, [f32; 2])| self.cursor_targets[*target].stops_clicks;
        if let Some(last) = hits.iter().position(stops) {
            hits.truncate(last + 1);
        }
        hits
    }

    /// Targets of the cursor at a point of the scene, from top to bottom, and where that point is from
    /// the top left corner of each. Hidden layers count: scenes use them as buttons, or show them when
    /// the cursor enters.
    fn cursor_targets_at(&self, world: [f32; 3]) -> Vec<(usize, [f32; 2])> {
        (0..self.cursor_targets.len())
            .rev()
            .filter(|&target| self.cursor_targets[target].is_solid.get())
            .filter_map(|target| {
                let [x, y] = self.point_in_target(target, world);
                let is_over =
                    self.target_bounds(target)
                        .is_none_or(|[left, right, bottom, top]| {
                            (0.0..=right - left).contains(&x) && (0.0..=top - bottom).contains(&y)
                        });
                is_over.then_some((target, [x, y]))
            })
            .collect()
    }

    /// Left, right, bottom and top of a target of the cursor in its own units, if they are known.
    fn target_bounds(&self, target: usize) -> Option<[f32; 4]> {
        let target = &self.cursor_targets[target];
        let bounds = target.bounds?;
        Some(self.nodes[target.node].text().map_or(bounds, |text| {
            let (left, right, bottom, top) = text.text_bounds();
            [left, right, bottom, top]
        }))
    }

    /// Where a point of the scene is from the top left corner of a target of the cursor.
    fn point_in_target(&self, target: usize, [x, y, _]: [f32; 3]) -> [f32; 2] {
        let outside = [f32::INFINITY; 2];
        let node = &self.nodes[self.cursor_targets[target].node];
        let Some(to_layer) = self.layer_matrix(node).invert() else {
            return outside;
        };
        // A layer can be turned in space: this is where the line of sight crosses it.
        let at = |z: f32| to_layer.transform([x, y, z]);
        let (near, far) = (at(0.0), at(1.0));
        let step = far[2] - near[2];
        if step.abs() < 1e-6 {
            return outside;
        }
        let distance = -near[2] / step;
        let [local_x, local_y] =
            [0, 1].map(|axis| near[axis] + (far[axis] - near[axis]) * distance);
        let [left, _, _, top] = self.target_bounds(target).unwrap_or_default();
        [local_x - left, top - local_y]
    }

    /// Where a layer is drawn in the scene.
    fn layer_matrix(&self, node: &SceneNode) -> Mat4 {
        if matches!(node, SceneNode::Image(layer) if layer.fullscreen) {
            let [x, y] = self.view_center();
            return Mat4::translate(x, y, 0.0);
        }
        node_matrix(node, self.parallax_shift.get())
    }

    fn apply_layer_ops(&self, gpu: &GpuContext, ops: Vec<ScriptLayerOp>, time_sec: f32) {
        if ops.is_empty() {
            return;
        }
        let mut dyn_nodes = self.dynamic_nodes.borrow_mut();
        for op in ops {
            match op {
                ScriptLayerOp::Create { name, asset } => {
                    let key = normalize_asset_key(&asset);
                    let Some(tpl) = self.dynamic_templates.get(&key) else {
                        continue;
                    };
                    match tpl {
                        DynamicAssetTemplate::Image(img_tpl) => {
                            let (vs_ubo, vs_bind_group) = if img_tpl.pass.vs_samplers.is_empty()
                                && img_tpl.pass.vs_ubo.is_some()
                                && img_tpl.pass.vs_uniforms.buffer_size > 0
                            {
                                let size = u64::from(img_tpl.pass.vs_uniforms.buffer_size.max(16));
                                let ubo = gpu.device().create_buffer(&wgpu::BufferDescriptor {
                                    label: Some(&format!("dyn-vs-ubo-{name}")),
                                    size,
                                    usage: wgpu::BufferUsages::UNIFORM
                                        | wgpu::BufferUsages::COPY_DST,
                                    mapped_at_creation: false,
                                });
                                let bg =
                                    gpu.device().create_bind_group(&wgpu::BindGroupDescriptor {
                                        label: Some(&format!("dyn-vs-bg-{name}")),
                                        layout: &img_tpl.pass.vs_layout,
                                        entries: &[wgpu::BindGroupEntry {
                                            binding: 0,
                                            resource: ubo.as_entire_binding(),
                                        }],
                                    });
                                (Some(ubo), Some(bg))
                            } else {
                                (None, None)
                            };
                            let pass = &img_tpl.pass;
                            let fs_uniforms = pass
                                .fs_ubo
                                .as_ref()
                                .filter(|_| pass.page_fs_bind_groups.is_empty())
                                .map(|shared| {
                                    let ubo = gpu.device().create_buffer(&wgpu::BufferDescriptor {
                                        label: Some(&format!("dyn-fs-ubo-{name}")),
                                        size: shared.size(),
                                        usage: wgpu::BufferUsages::UNIFORM
                                            | wgpu::BufferUsages::COPY_DST,
                                        mapped_at_creation: false,
                                    });
                                    let bind_group = create_stage_bind_group_with_layout(
                                        gpu.device(),
                                        &pass.fs_layout,
                                        &pass.fs_samplers,
                                        Some(&ubo),
                                        &pass.textures,
                                        &img_tpl.fallback_white,
                                    );
                                    (ubo, bind_group)
                                });
                            dyn_nodes.push(DynamicSceneNode::Image(DynamicImageInstance {
                                name,
                                template_key: key,
                                sort_index: None,
                                visible: true,
                                origin: [0.0, 0.0, 0.0],
                                scale: [1.0, 1.0, 1.0],
                                angles: [0.0, 0.0, 0.0],
                                color: [1.0, 1.0, 1.0],
                                alpha: 1.0,
                                pivot: [0.0, 0.0],
                                vs_ubo,
                                vs_bind_group,
                                fs_uniforms,
                            }));
                        }
                        DynamicAssetTemplate::Particle(ptpl) => {
                            let seed = self.dyn_seed_counter.get().wrapping_add(1);
                            self.dyn_seed_counter.set(seed);
                            let inst = ptpl.spawn_instance(gpu, name.clone(), time_sec, seed);
                            dyn_nodes.push(DynamicSceneNode::Particle(DynamicParticleInstance {
                                name,
                                sort_index: None,
                                visible: true,
                                layer: Box::new(inst),
                            }));
                        }
                    }
                }
                ScriptLayerOp::Destroy { name } => {
                    dyn_nodes.retain(|n| n.name() != name);
                }
                ScriptLayerOp::Sort { name, index } => {
                    if let Some(n) = dyn_nodes.iter_mut().find(|n| n.name() == name) {
                        n.set_sort_index(index);
                    }
                }
            }
        }
    }

    /// Tells the scripts the size of the texts that have changed.
    fn share_text_sizes(&self, se: &mut SceneScriptEngine) {
        let mut changed = Vec::new();
        for (node, shared) in self.text_sizes.borrow_mut().iter_mut() {
            let node = &self.nodes[*node];
            if let Some(size) = node.text().map(TextQuadRenderer::text_size)
                && size != *shared
            {
                *shared = size;
                changed.push((node.common().name, size));
            }
        }
        if !changed.is_empty() {
            se.set_layer_sizes(&changed);
        }
    }

    /// Tells the scripts where the bones that they read are in this frame.
    fn share_poses(&self, se: &mut SceneScriptEngine, time_sec: f32) {
        let nodes = self.read_puppets.borrow();
        let nodes = nodes.iter().map(|&index| &self.nodes[index]);
        let poses: Vec<_> = nodes
            .filter_map(|node| script_pose(node, self.layer_matrix(node), time_sec))
            .collect();
        if !poses.is_empty() {
            se.set_poses(&poses);
        }
    }

    /// Tells the scripts the values that timelines gave to the layers in this frame.
    fn share_animated_values(&self, se: &mut SceneScriptEngine) {
        for (node, shared) in self.animated_values.borrow_mut().iter_mut() {
            let layer = self.nodes[*node].common();
            let values = layer.animated_values();
            if values != *shared {
                se.set_layer_values(layer.name, &values);
                *shared = values;
            }
        }
    }

    fn step_camera_timelines(&self, time_sec: f32, script_frames: Option<&[f32]>) {
        if let Some((timeline, base)) = &self.zoom_timeline
            && let Some(frame) = timeline.frame_due(time_sec, script_frames)
        {
            let [zoom] = timeline.track.eval_frame(frame, [*base]);
            self.zoom.set(zoom.max(MIN_ZOOM));
        }
        if let Some((timeline, base)) = &self.camera_origin_timeline
            && let Some(frame) = timeline.frame_due(time_sec, script_frames)
        {
            let [x, y, _] = timeline.track.eval_frame(frame, *base);
            self.camera_offset.set([x, y]);
        }
    }

    fn step_layer_timelines(&self, time_sec: f32, script_frames: Option<&[f32]>) {
        self.step_camera_timelines(time_sec, script_frames);
        for node in &self.nodes {
            match node {
                SceneNode::Image(layer) => layer.timelines.apply_to(
                    time_sec,
                    script_frames,
                    &layer.visible,
                    &layer.alpha,
                    &layer.color,
                    &layer.origin,
                    &layer.scale,
                    &layer.angles,
                ),
                SceneNode::Model3D(m3d) => m3d.timelines.apply_to(
                    time_sec,
                    script_frames,
                    &m3d.visible,
                    &m3d.alpha,
                    &m3d.color,
                    &m3d.origin,
                    &m3d.scale,
                    &m3d.angles,
                ),
                SceneNode::Text(tl) => tl.timelines.apply_to(
                    time_sec,
                    script_frames,
                    &tl.visible,
                    &tl.alpha,
                    &tl.color,
                    &tl.origin,
                    &tl.scale,
                    &tl.angles,
                ),
                SceneNode::Particle(pn) => pn.timelines.apply_to(
                    time_sec,
                    script_frames,
                    &pn.visible,
                    &pn.alpha,
                    &pn.color,
                    &pn.origin,
                    &pn.scale,
                    &pn.angles,
                ),
                SceneNode::ScriptController(sc) => sc.timelines.apply_to(
                    time_sec,
                    script_frames,
                    &sc.visible,
                    &sc.alpha,
                    &sc.color,
                    &sc.origin,
                    &sc.scale,
                    &sc.angles,
                ),
            }
        }
    }

    /// Recomputes live `parent_transform` matrices for every parented node in the scene,
    /// including dynamic parent transforms and `.mdl` `MDAT` animated puppet bone attachments.
    /// Hides the layers whose parents are hidden, and shows them again.
    fn update_parent_visibility(&self) {
        for (node, parent) in self.nodes.iter().zip(&self.node_parents) {
            // Copies of a layer for others to sample are drawn even if the layer is not.
            if matches!(node, SceneNode::Image(layer) if layer.composite_into.is_some()) {
                continue;
            }
            let mut parent_id = parent.as_ref().map(|(id, _)| *id);
            let mut shown = true;
            for _ in 0..MAX_PARENTS {
                let Some(&index) = parent_id.and_then(|id| self.transform_by_id.get(&id)) else {
                    break;
                };
                let entry = &self.transform_entries[index];
                shown = entry.node_index.map_or(entry.static_visible, |index| {
                    self.nodes[index].common().visible.get()
                });
                if !shown {
                    break;
                }
                parent_id = entry.parent_id;
            }
            node.common().visible.parents.set(shown);
        }
    }

    fn update_parent_transforms(&self, time_sec: f32, parallax: ParallaxShift) {
        if !self.has_parented_nodes {
            return;
        }
        self.update_parent_visibility();
        let mut sc = self.transform_scratch.borrow_mut();
        sc.visit_state.fill(0);

        fn eval_attachment(
            nodes: &[SceneNode],
            parent_entry: &SceneTransformEntry,
            att_name: Option<&str>,
            time_sec: f32,
            blend_overrides: &mut Vec<Option<f32>>,
        ) -> Mat4 {
            let Some(name) = att_name else {
                return Mat4::identity();
            };
            let Some(ni) = parent_entry.node_index else {
                return Mat4::identity();
            };
            let (rig, puppet_blends) = match &nodes[ni] {
                SceneNode::Image(layer) => (&layer.puppet_rig, &layer.scripts.puppet_blends),
                SceneNode::Model3D(m3d) => (&m3d.puppet_rig, &m3d.scripts.puppet_blends),
                _ => return Mat4::identity(),
            };
            let Some(rig) = rig.as_ref() else {
                return Mat4::identity();
            };
            if !rig.has_attachments() {
                return Mat4::identity();
            }
            blend_overrides.clear();
            if !puppet_blends.is_empty() {
                blend_overrides.resize(rig.layer_source_indices().len(), None);
                for (rig_idx, s) in puppet_blends {
                    if let Some(slot) = blend_overrides.get_mut(*rig_idx) {
                        *slot = Some(s.current.get());
                    }
                }
            }
            rig.evaluate_attachment_mat4(name, time_sec, blend_overrides)
                .map_or(Mat4::identity(), Mat4)
        }

        fn eval_local(
            nodes: &[SceneNode],
            entry: &SceneTransformEntry,
            parallax: ParallaxShift,
        ) -> Mat4 {
            // The whole group moves as far as the layer at its root does.
            let shift = |origin: [f32; 3]| {
                let [x, y] = parallax.moved(origin, entry.parallax_depth);
                Mat4::translate(x - origin[0], y - origin[1], 0.0)
            };
            let Some(ni) = entry.node_index else {
                let m = &entry.static_local.0;
                return Mat4::mul(shift([m[12], m[13], m[14]]), entry.static_local);
            };
            let layer = nodes[ni].common();
            let (o, s, a) = (layer.origin.get(), layer.scale.get(), layer.angles.get());
            let local = Mat4::mul(
                Mat4::translate(o[0], o[1], o[2]),
                Mat4::mul(
                    Mat4::rotate_euler_xyz(a[0], a[1], a[2]),
                    Mat4::scale(s[0], s[1], s[2]),
                ),
            );
            Mat4::mul(shift(o), local)
        }

        #[allow(clippy::too_many_arguments)]
        fn resolve_world(
            idx: usize,
            entries: &[SceneTransformEntry],
            by_id: &HashMap<u64, usize>,
            nodes: &[SceneNode],
            sc: &mut TransformEvalScratch,
            time_sec: f32,
            parallax: ParallaxShift,
        ) -> Mat4 {
            if sc.visit_state[idx] == 2 {
                return sc.world_mats[idx];
            }
            let local = eval_local(nodes, &entries[idx], parallax);
            if sc.visit_state[idx] == 1 {
                return local;
            }
            sc.visit_state[idx] = 1;
            let world = if let Some(pid) = entries[idx].parent_id
                && let Some(&pidx) = by_id.get(&pid)
                && pidx != idx
            {
                let pw = resolve_world(pidx, entries, by_id, nodes, sc, time_sec, parallax);
                let att = eval_attachment(
                    nodes,
                    &entries[pidx],
                    entries[idx].attachment.as_deref(),
                    time_sec,
                    &mut sc.blend_overrides,
                );
                let pw = entries[pidx]
                    .content_warp
                    .map_or(pw, |warp| Mat4::mul(pw, warp));
                Mat4::mul(Mat4::mul(pw, att), local)
            } else {
                local
            };
            sc.world_mats[idx] = world;
            sc.visit_state[idx] = 2;
            world
        }

        for (ni, parent_spec) in self.node_parents.iter().enumerate() {
            let Some((pid, att_opt)) = parent_spec else {
                continue;
            };
            let Some(&pidx) = self.transform_by_id.get(pid) else {
                continue;
            };
            let pw = resolve_world(
                pidx,
                &self.transform_entries,
                &self.transform_by_id,
                &self.nodes,
                &mut sc,
                time_sec,
                parallax,
            );
            let att = eval_attachment(
                &self.nodes,
                &self.transform_entries[pidx],
                att_opt.as_deref(),
                time_sec,
                &mut sc.blend_overrides,
            );
            let pw = self.transform_entries[pidx]
                .content_warp
                .map_or(pw, |warp| Mat4::mul(pw, warp));
            let pt = Mat4::mul(pw, att);
            match &self.nodes[ni] {
                SceneNode::Image(l) => l.parent_transform.set(pt),
                SceneNode::Model3D(m) => m.parent_transform.set(pt),
                SceneNode::Text(t) => t.parent_transform.set(pt),
                SceneNode::Particle(p) => p.parent_transform.set(pt),
                SceneNode::ScriptController(c) => c.parent_transform.set(pt),
            }
        }
    }

    fn step_layer_scripts(&self, gpu: &GpuContext, se: &mut SceneScriptEngine, time_sec: f32) {
        if let Some(script) = &self.zoom_script {
            let zoom = se.update_f32(script.handle, self.zoom.get());
            if zoom.is_finite() {
                self.zoom.set(zoom.max(MIN_ZOOM));
            }
        }
        if let Some(script) = &self.camera_origin_script {
            let value = se.update_vec3(script.handle, script.current.get());
            script.current.set(value);
            self.camera_offset.set([value[0], value[1]]);
        }
        for (name, script) in &self.sound_volume_scripts {
            let previous = script.current.get();
            let volume = se.update_f32(script.handle, previous).clamp(0.0, 1.0);
            if volume != previous {
                script.current.set(volume);
                self.pending_sound_ops
                    .borrow_mut()
                    .push(ScriptSoundOp::Volume(name.clone(), volume));
            }
        }
        for node in &self.nodes {
            match node {
                SceneNode::Particle(pn) => {
                    if let Some(s) = &pn.scripts.visible {
                        let v = se.update_bool(s.handle, pn.visible.get());
                        s.current.set(v);
                        pn.visible.set(v);
                    }
                    if let Some(s) = &pn.scripts.alpha {
                        let v = se.update_f32(s.handle, pn.alpha.get());
                        s.current.set(v);
                        pn.alpha.set(v);
                    }
                    if let Some(s) = &pn.scripts.color {
                        let v = se.update_vec3(s.handle, pn.color.get());
                        s.current.set(v);
                        pn.color.set(v);
                    }
                    if let Some(s) = &pn.scripts.origin {
                        let v = se.update_vec3(s.handle, pn.origin.get());
                        s.current.set(v);
                        pn.origin.set(v);
                    }
                    if let Some(s) = &pn.scripts.scale {
                        let v = se.update_vec3(s.handle, pn.scale.get());
                        s.current.set(v);
                        pn.scale.set(v);
                    }
                    if let Some(s) = &pn.scripts.angles {
                        let a = pn.angles.get();
                        let cur_deg = [a[0].to_degrees(), a[1].to_degrees(), a[2].to_degrees()];
                        let v = se.update_vec3(s.handle, cur_deg);
                        s.current.set(v);
                        pn.angles
                            .set([v[0].to_radians(), v[1].to_radians(), v[2].to_radians()]);
                    }
                }
                SceneNode::ScriptController(sc) => {
                    if let Some(s) = &sc.scripts.visible {
                        let v = se.update_bool(s.handle, sc.visible.get());
                        s.current.set(v);
                        sc.visible.set(v);
                    }
                    if let Some(s) = &sc.scripts.alpha {
                        let v = se.update_f32(s.handle, sc.alpha.get());
                        s.current.set(v);
                        sc.alpha.set(v);
                    }
                    if let Some(s) = &sc.scripts.color {
                        let v = se.update_vec3(s.handle, sc.color.get());
                        s.current.set(v);
                        sc.color.set(v);
                    }
                    if let Some(s) = &sc.scripts.origin {
                        let v = se.update_vec3(s.handle, sc.origin.get());
                        s.current.set(v);
                        sc.origin.set(v);
                    }
                    if let Some(s) = &sc.scripts.scale {
                        let v = se.update_vec3(s.handle, sc.scale.get());
                        s.current.set(v);
                        sc.scale.set(v);
                    }
                    if let Some(s) = &sc.scripts.angles {
                        let a = sc.angles.get();
                        let cur_deg = [a[0].to_degrees(), a[1].to_degrees(), a[2].to_degrees()];
                        let v = se.update_vec3(s.handle, cur_deg);
                        s.current.set(v);
                        sc.angles
                            .set([v[0].to_radians(), v[1].to_radians(), v[2].to_radians()]);
                    }
                }
                SceneNode::Text(tl) => {
                    if let Some(s) = &tl.scripts.visible {
                        let v = se.update_bool(s.handle, tl.visible.get());
                        s.current.set(v);
                        tl.visible.set(v);
                    }
                    if let Some(s) = &tl.scripts.alpha {
                        let v = se.update_f32(s.handle, tl.alpha.get());
                        s.current.set(v);
                        tl.alpha.set(v);
                    }
                    if let Some(s) = &tl.scripts.color {
                        let v = se.update_vec3(s.handle, tl.color.get());
                        s.current.set(v);
                        tl.color.set(v);
                    }
                    if let Some(s) = &tl.scripts.origin {
                        let v = se.update_vec3(s.handle, tl.origin.get());
                        s.current.set(v);
                        tl.origin.set(v);
                    }
                    if let Some(s) = &tl.scripts.scale {
                        let v = se.update_vec3(s.handle, tl.scale.get());
                        s.current.set(v);
                        tl.scale.set(v);
                    }
                    if let Some(s) = &tl.scripts.angles {
                        let a = tl.angles.get();
                        let cur_deg = [a[0].to_degrees(), a[1].to_degrees(), a[2].to_degrees()];
                        let v = se.update_vec3(s.handle, cur_deg);
                        s.current.set(v);
                        tl.angles
                            .set([v[0].to_radians(), v[1].to_radians(), v[2].to_radians()]);
                    }
                    if let Some(s) = &tl.scripts.text {
                        let cur = tl
                            .runtime_text
                            .borrow()
                            .clone()
                            .unwrap_or_else(|| s.current.borrow().clone());
                        let next = se.update_string(s.handle, &cur);
                        *s.current.borrow_mut() = next.clone();
                        *tl.runtime_text.borrow_mut() = Some(next);
                    }
                }
                SceneNode::Model3D(m3d) => {
                    if let Some(s) = &m3d.scripts.visible {
                        let v = se.update_bool(s.handle, m3d.visible.get());
                        s.current.set(v);
                        m3d.visible.set(v);
                    }
                    if let Some(s) = &m3d.scripts.alpha {
                        let v = se.update_f32(s.handle, m3d.alpha.get());
                        s.current.set(v);
                        m3d.alpha.set(v);
                    }
                    if let Some(s) = &m3d.scripts.color {
                        let v = se.update_vec3(s.handle, m3d.color.get());
                        s.current.set(v);
                        m3d.color.set(v);
                    }
                    if let Some(s) = &m3d.scripts.origin {
                        let v = se.update_vec3(s.handle, m3d.origin.get());
                        s.current.set(v);
                        m3d.origin.set(v);
                    }
                    if let Some(s) = &m3d.scripts.scale {
                        let v = se.update_vec3(s.handle, m3d.scale.get());
                        s.current.set(v);
                        m3d.scale.set(v);
                    }
                    if let Some(s) = &m3d.scripts.angles {
                        let a = m3d.angles.get();
                        let cur_deg = [a[0].to_degrees(), a[1].to_degrees(), a[2].to_degrees()];
                        let v = se.update_vec3(s.handle, cur_deg);
                        s.current.set(v);
                        m3d.angles
                            .set([v[0].to_radians(), v[1].to_radians(), v[2].to_radians()]);
                    }
                    for (_, s) in &m3d.scripts.puppet_blends {
                        let v = se.update_f32(s.handle, s.current.get());
                        s.current.set(v);
                    }
                    m3d.scripts
                        .step_puppet_rates(m3d.puppet_rig.as_ref(), se, time_sec);
                }
                SceneNode::Image(layer) => {
                    for switched in &layer.switched_effects {
                        if let Some((script, effect)) = switched.script {
                            switched.shown.set(se.update_effect(script, effect));
                        }
                    }
                    if let Some(s) = &layer.scripts.visible {
                        let v = se.update_bool(s.handle, layer.visible.get());
                        s.current.set(v);
                        layer.visible.set(v);
                    }
                    if let Some(s) = &layer.scripts.alpha {
                        let v = se.update_f32(s.handle, layer.alpha.get());
                        s.current.set(v);
                        layer.alpha.set(v);
                    }
                    if let Some(s) = &layer.scripts.color {
                        let v = se.update_vec3(s.handle, layer.color.get());
                        s.current.set(v);
                        layer.color.set(v);
                    }
                    if let Some(s) = &layer.scripts.origin {
                        let v = se.update_vec3(s.handle, layer.origin.get());
                        s.current.set(v);
                        layer.origin.set(v);
                    }
                    if let Some(s) = &layer.scripts.scale {
                        let v = se.update_vec3(s.handle, layer.scale.get());
                        s.current.set(v);
                        layer.scale.set(v);
                    }
                    if let Some(s) = &layer.scripts.angles {
                        let a = layer.angles.get();
                        let cur_deg = [a[0].to_degrees(), a[1].to_degrees(), a[2].to_degrees()];
                        let v = se.update_vec3(s.handle, cur_deg);
                        s.current.set(v);
                        layer
                            .angles
                            .set([v[0].to_radians(), v[1].to_radians(), v[2].to_radians()]);
                    }
                    for (_, s) in &layer.scripts.puppet_blends {
                        let v = se.update_f32(s.handle, s.current.get());
                        s.current.set(v);
                    }
                    layer
                        .scripts
                        .step_puppet_rates(layer.puppet_rig.as_ref(), se, time_sec);
                    if let Some(s) = &layer.scripts.text
                        && let Some((_, rt)) = &layer.text_source
                    {
                        let cur = s.current.borrow().clone();
                        let v = se.update_string(s.handle, &cur);
                        *s.current.borrow_mut() = v.clone();
                        *rt.borrow_mut() = Some(v);
                    }
                }
            }
        }
        for node in &self.nodes {
            for constant in &node.common().scripts.hidden_constants {
                constant.step(se, None);
            }
        }
        let ops = se.take_scene_ops();
        let mut all_ops = std::mem::take(&mut *self.pending_layer_ops.borrow_mut());
        all_ops.extend(ops.layer_ops);
        self.pending_sound_ops.borrow_mut().extend(ops.sound_ops);
        self.change_view(ops.camera, ops.parallax);
        if let Some(names) = ops.read_puppets {
            self.read_puppets.replace(find_layers(&self.nodes, &names));
        }
        self.apply_layer_ops(gpu, all_ops, time_sec);
        let mut changes = std::mem::take(&mut *self.pending_layer_changes.borrow_mut());
        for (layer, newer) in se.take_layer_mutations() {
            changes.entry(layer).or_default().update(newer);
        }
        apply_layer_mutations(
            &self.nodes,
            &mut self.dynamic_nodes.borrow_mut(),
            &self.cursor_targets,
            &changes,
        );
    }

    /// Extracts all loaded `kind=Sound` audio specs once for handoff to `SceneSoundPlayer`.
    pub fn take_sound_specs(&mut self) -> Vec<SoundLayerSpec> {
        std::mem::take(&mut self.sound_specs)
    }

    /// Updates the live stereo audio spectrum snapshot consumed by `g_AudioSpectrum*` shader uniforms.
    pub fn set_audio_spectrum(&self, snapshot: AudioSpectrumSnapshot) {
        *self.audio_spectrum.borrow_mut() = snapshot;
    }

    /// Returns the load summary report (layers, textures, compiled effects, skipped items).
    #[must_use]
    pub const fn report(&self) -> &SceneLoadReport {
        &self.report
    }

    /// Returns the `wgpu::TextureFormat` this renderer targets.
    #[must_use]
    pub const fn target_format(&self) -> wgpu::TextureFormat {
        self.target_format
    }

    /// Encodes and submits one full scene frame (including all multi-pass effect graphs) into `target_view`.
    pub fn render_to_view(
        &self,
        gpu: &GpuContext,
        target_view: &wgpu::TextureView,
        viewport_width: u32,
        viewport_height: u32,
        time_sec: f32,
        cursor_norm: Option<(f32, f32)>,
    ) {
        self.step_layer_timelines(time_sec, None);

        let (scene_view, scene_w, scene_h) = if let Some(rt) = &self.scene_rt {
            (&rt.view, rt.texture_size.0, rt.texture_size.1)
        } else {
            (target_view, viewport_width.max(1), viewport_height.max(1))
        };

        let vw = scene_w as f32;
        let vh = scene_h as f32;

        // Compute orthographic framing according to the per-wallpaper alignment mode (`Cover`,
        // `Contain`, `Stretch`, or `Center`) against the final display aspect ratio so blitting
        // `scene_rt` onto any monitor (landscape, portrait, or ultrawide) preserves user intent.
        let scene_aspect = self.ortho_width / self.ortho_height;
        let view_aspect = (viewport_width.max(1) as f32) / (viewport_height.max(1) as f32);
        let (mut vis_w, mut vis_h) = match self.alignment {
            SceneAlignment::Cover => {
                if view_aspect > scene_aspect {
                    (self.ortho_width, self.ortho_width / view_aspect)
                } else {
                    (self.ortho_height * view_aspect, self.ortho_height)
                }
            }
            SceneAlignment::Contain => {
                if view_aspect > scene_aspect {
                    (self.ortho_height * view_aspect, self.ortho_height)
                } else {
                    (self.ortho_width, self.ortho_width / view_aspect)
                }
            }
            SceneAlignment::Stretch => (self.ortho_width, self.ortho_height),
            SceneAlignment::Center => (viewport_width.max(1) as f32, viewport_height.max(1) as f32),
        };
        // Only what `Cover` cuts off can be brought into view. The scene's Y points up.
        let [at_x, at_y] = self.position;
        self.position_shift
            .set(if self.alignment == SceneAlignment::Cover {
                [
                    (at_x - 0.5) * (self.ortho_width - vis_w).max(0.0),
                    (0.5 - at_y) * (self.ortho_height - vis_h).max(0.0),
                ]
            } else {
                [0.0; 2]
            });
        vis_w /= self.zoom.get();
        vis_h /= self.zoom.get();
        self.visible_size.set([vis_w, vis_h]);

        let [cx, cy] = self.view_center();
        let (mouse_x, mouse_y) = cursor_norm.unwrap_or((0.5, 0.5));
        let frametime = match self.last_time_sec.replace(Some(time_sec)) {
            Some(prev) => (time_sec - prev).clamp(1.0 / 240.0, 0.1),
            None => 1.0 / 60.0,
        };
        let cur_ptr = [mouse_x, mouse_y];
        let prev_ptr = self.last_pointer.replace(Some(cur_ptr)).unwrap_or(cur_ptr);
        let ptr_state = self.pointer_state.get();
        if ptr_state[2] != 0.0 || ptr_state[3] != 0.0 {
            self.pointer_state
                .set([ptr_state[0], ptr_state[1], 0.0, 0.0]);
        }
        let parallax = self.parallax.get();
        let is_flat = matches!(self.camera_mode, SceneCameraMode::Ortho);
        let [parallax_x, parallax_y] = if parallax.enabled && is_flat {
            let smooth = if parallax.delay <= 1e-3 {
                1.0
            } else {
                (1.0 - (-frametime / parallax.delay).exp()).clamp(0.01, 1.0)
            };
            // World space points up, the cursor's Y points down. A new influence also comes slowly.
            let target = [mouse_x - 0.5, 0.5 - mouse_y].map(|d| d * parallax.mouse_influence);
            let before = self.parallax_cursor.get();
            std::array::from_fn(|axis| before[axis] + (target[axis] - before[axis]) * smooth)
        } else {
            [0.0; 2]
        };
        self.parallax_cursor.set([parallax_x, parallax_y]);
        let parallax_position = [0.5 + parallax_x, 0.5 + parallax_y];
        // The layers go the opposite way: what is on the side of the cursor comes into view.
        let parallax_dx = -parallax_x * parallax.amount * self.ortho_width;
        let parallax_dy = -parallax_y * parallax.amount * self.ortho_height;
        let parallax_shift = ParallaxShift {
            mouse: [parallax_dx, parallax_dy],
            amount: if parallax.enabled && is_flat {
                parallax.amount
            } else {
                0.0
            },
            centre: [self.ortho_width * 0.5, self.ortho_height * 0.5],
        };
        self.parallax_shift.set(parallax_shift);

        let mut persp_cam_frame = None;
        let (vp, eye_position) = match self.camera_mode {
            SceneCameraMode::Ortho => ortho_view([cx, cy], [vis_w, vis_h]),
            SceneCameraMode::Perspective {
                fov_deg,
                near_z,
                far_z,
            } => {
                let ScriptCamera {
                    eye, center, up, ..
                } = self.static_camera.get();
                let (act_eye, act_center, act_up) = self
                    .camera_path
                    .as_ref()
                    .map_or((eye, center, up), |path| path.evaluate(time_sec));
                let eff_fov = (fov_deg / self.zoom.get()).clamp(5.0, 160.0).to_radians();
                let proj = Mat4::perspective_wgpu_rh(eff_fov, view_aspect, near_z, far_z);
                let view = Mat4::look_at_rh(act_eye, act_center, act_up);
                persp_cam_frame = Some((proj, act_eye, act_center, act_up));
                (Mat4::mul(proj, view), act_eye)
            }
        };

        let (view_right, view_up, view_forward) = if let Some((_, act_eye, act_center, act_up)) =
            persp_cam_frame
        {
            let f_raw = [
                act_center[0] - act_eye[0],
                act_center[1] - act_eye[1],
                act_center[2] - act_eye[2],
            ];
            let f_len = (f_raw[0] * f_raw[0] + f_raw[1] * f_raw[1] + f_raw[2] * f_raw[2]).sqrt();
            let f = if f_len > 1e-6 {
                [f_raw[0] / f_len, f_raw[1] / f_len, f_raw[2] / f_len]
            } else {
                [0.0, 0.0, -1.0]
            };
            let s_raw = [
                f[1] * act_up[2] - f[2] * act_up[1],
                f[2] * act_up[0] - f[0] * act_up[2],
                f[0] * act_up[1] - f[1] * act_up[0],
            ];
            let s_len = (s_raw[0] * s_raw[0] + s_raw[1] * s_raw[1] + s_raw[2] * s_raw[2]).sqrt();
            let s = if s_len > 1e-6 {
                [s_raw[0] / s_len, s_raw[1] / s_len, s_raw[2] / s_len]
            } else {
                [1.0, 0.0, 0.0]
            };
            let u = [
                s[1] * f[2] - s[2] * f[1],
                s[2] * f[0] - s[0] * f[2],
                s[0] * f[1] - s[1] * f[0],
            ];
            (s, u, f)
        } else {
            ([1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, -1.0])
        };

        if self.shadow_map.is_some() || self.ssao_pass.is_some() || self.reflection_target.is_some()
        {
            self.update_parent_transforms(time_sec, parallax_shift);
        }

        // On-demand multi-light 3D shadow atlas pass (up to 4 `castshadow: true` lights;
        // single-light uses 1024x1024, 2-4 lights use a 2x2 2048x2048 atlas in one RenderPass).
        let mut shadow_matrices = [Mat4::identity(); 4];
        let mut shadow_atlas_info = [1.0_f32, 1.0, 0.0, 1.0 / SHADOW_TILE_DIM as f32];
        // Batch shadow, SSAO, and planar reflection passes into one lazy command encoder
        // submitted before the main pass (their UBOs are mutually disjoint, while reflection
        // shares `sub.pass.vs_ubo`/`fs_ubo` with the main pass and therefore stays separate).
        let mut pre_encoder: Option<wgpu::CommandEncoder> = None;
        if let Some(ref sm) = self.shadow_map {
            let focus = persp_cam_frame.map_or([0.0, 0.0, 0.0], |(_, _, c, _)| c);
            let tile_scale = sm.tile_dim as f32 / sm.atlas_dim as f32;
            let mut active_mask: u32 = 0;
            let mut per_light_draws: [Vec<(&PreparedModelSubmesh, u32)>; 4] =
                [Vec::new(), Vec::new(), Vec::new(), Vec::new()];
            let mut slot_cursor: usize = 0;

            for (light_idx, light) in self.lights.iter().take(4).enumerate() {
                if !light.cast_shadow {
                    continue;
                }
                let light_eye = light.position;
                let (s_eye, s_center, s_up) = if light.angles.iter().any(|a| a.abs() > 1e-4) {
                    camera_object_look_at(light_eye, light.angles)
                } else {
                    let to_focus = [
                        focus[0] - light_eye[0],
                        focus[1] - light_eye[1],
                        focus[2] - light_eye[2],
                    ];
                    let up = if to_focus[0].abs() + to_focus[2].abs() < 1e-3 {
                        [0.0, 0.0, 1.0]
                    } else {
                        [0.0, 1.0, 0.0]
                    };
                    (light_eye, focus, up)
                };
                let far_z = (light.radius * 2.5).clamp(25.0, 5000.0);
                let near_z = (far_z * 0.002).clamp(0.05, 2.0);
                let s_proj = Mat4::perspective_wgpu_rh(90.0_f32.to_radians(), 1.0, near_z, far_z);
                let s_view = Mat4::look_at_rh(s_eye, s_center, s_up);
                let light_mat = Mat4::mul(s_proj, s_view);
                shadow_matrices[light_idx] = light_mat;
                active_mask |= 1u32 << light_idx;

                for node in &self.nodes {
                    let SceneNode::Model3D(m3d) = node else {
                        continue;
                    };
                    if !m3d.cast_shadow || !m3d.visible.is_shown() || m3d.alpha.get() <= 1e-4 {
                        continue;
                    }
                    let o = m3d.origin.get();
                    let a = m3d.angles.get();
                    let s = m3d.scale.get();
                    let local = Mat4::mul(
                        Mat4::translate(o[0], o[1], o[2]),
                        Mat4::mul(
                            Mat4::rotate_euler_xyz(a[0], a[1], a[2]),
                            Mat4::scale(s[0], s[1], s[2]),
                        ),
                    );
                    let model = Mat4::mul(m3d.parent_transform.get(), local);
                    let mvp = Mat4::mul(light_mat, model);
                    for sub in &m3d.submeshes {
                        if slot_cursor >= SHADOW_MAX_DRAWS {
                            break;
                        }
                        let offset = (slot_cursor as u64) * SHADOW_UBO_STRIDE;
                        slot_cursor += 1;
                        gpu.queue().write_buffer(&sm.ubo, offset, mvp.as_bytes());
                        per_light_draws[light_idx].push((sub, offset as u32));
                    }
                }
            }

            shadow_atlas_info = [
                tile_scale,
                tile_scale,
                active_mask as f32,
                1.0 / sm.atlas_dim as f32,
            ];

            if active_mask != 0 {
                let s_enc = pre_encoder.get_or_insert_with(|| {
                    gpu.device()
                        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                            label: Some("scene-prepass-encoder"),
                        })
                });
                {
                    let mut rp = s_enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                        label: Some("scene-shadow-map-pass"),
                        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                            view: &sm.depth_tex.view,
                            depth_slice: None,
                            resolve_target: None,
                            ops: wgpu::Operations {
                                load: wgpu::LoadOp::Clear(wgpu::Color {
                                    r: 1.0,
                                    g: 1.0,
                                    b: 1.0,
                                    a: 1.0,
                                }),
                                store: wgpu::StoreOp::Store,
                            },
                        })],
                        depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                            view: &sm.depth_attach.view,
                            depth_ops: Some(wgpu::Operations {
                                load: wgpu::LoadOp::Clear(1.0),
                                store: wgpu::StoreOp::Discard,
                            }),
                            stencil_ops: None,
                        }),
                        timestamp_writes: None,
                        occlusion_query_set: None,
                        multiview_mask: None,
                    });
                    rp.set_pipeline(&sm.pipeline);
                    let td = sm.tile_dim;
                    for (light_idx, draws) in per_light_draws.iter().enumerate() {
                        if (active_mask & (1u32 << light_idx)) == 0 || draws.is_empty() {
                            continue;
                        }
                        let vx = ((light_idx & 1) as u32) * td;
                        let vy = (((light_idx >> 1) & 1) as u32) * td;
                        rp.set_viewport(vx as f32, vy as f32, td as f32, td as f32, 0.0, 1.0);
                        rp.set_scissor_rect(vx, vy, td, td);
                        for (sub, dyn_off) in draws {
                            rp.set_bind_group(0, &sm.bind_group, &[*dyn_off]);
                            rp.set_vertex_buffer(0, sub.vertex_buffer.slice(..));
                            rp.set_index_buffer(
                                sub.index_buffer.slice(..),
                                wgpu::IndexFormat::Uint16,
                            );
                            rp.draw_indexed(0..sub.index_count, 0, 0..1);
                        }
                    }
                }
            }
        }

        // On-demand half-res screen-space ambient occlusion pass (`SCENESSAO=1`, 0 cost when off).
        let ssao_texel = if let Some(ref ssao) = self.ssao_pass {
            let mut ssao_draws: Vec<(&PreparedModelSubmesh, u32)> = Vec::new();
            for node in &self.nodes {
                let SceneNode::Model3D(m3d) = node else {
                    continue;
                };
                if !m3d.visible.is_shown() || m3d.alpha.get() <= 1e-4 {
                    continue;
                }
                let o = m3d.origin.get();
                let a = m3d.angles.get();
                let s = m3d.scale.get();
                let [px, py] = parallax_shift.moved(o, m3d.parallax_depth);
                let local = Mat4::mul(
                    Mat4::translate(px, py, o[2]),
                    Mat4::mul(
                        Mat4::rotate_euler_xyz(a[0], a[1], a[2]),
                        Mat4::scale(s[0], s[1], s[2]),
                    ),
                );
                let model = Mat4::mul(m3d.parent_transform.get(), local);
                let mvp = Mat4::mul(vp, model);
                for sub in &m3d.submeshes {
                    let slot = ssao_draws.len();
                    if slot >= SHADOW_MAX_DRAWS {
                        break;
                    }
                    let offset = (slot as u64) * SHADOW_UBO_STRIDE;
                    gpu.queue()
                        .write_buffer(&ssao.depth_ubo, offset, mvp.as_bytes());
                    ssao_draws.push((sub, offset as u32));
                }
            }
            let ao_enc = pre_encoder.get_or_insert_with(|| {
                gpu.device()
                    .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                        label: Some("scene-prepass-encoder"),
                    })
            });
            {
                let mut rp = ao_enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("scene-ssao-depth-pass"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &ssao.depth_tex.view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color {
                                r: 100000.0,
                                g: 0.0,
                                b: 0.0,
                                a: 1.0,
                            }),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                        view: &ssao.depth_attach.view,
                        depth_ops: Some(wgpu::Operations {
                            load: wgpu::LoadOp::Clear(1.0),
                            store: wgpu::StoreOp::Discard,
                        }),
                        stencil_ops: None,
                    }),
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                rp.set_pipeline(&ssao.depth_pipeline);
                for (sub, dyn_off) in &ssao_draws {
                    rp.set_bind_group(0, &ssao.depth_bg, &[*dyn_off]);
                    rp.set_vertex_buffer(0, sub.vertex_buffer.slice(..));
                    rp.set_index_buffer(sub.index_buffer.slice(..), wgpu::IndexFormat::Uint16);
                    rp.draw_indexed(0..sub.index_count, 0, 0..1);
                }
            }
            {
                // SAFETY: Fullscreen triangle (`0..3`) covers 100% of `ssao.ao_tex` with `REPLACE`.
                let ao_load = wgpu::LoadOp::DontCare(unsafe { wgpu::LoadOpDontCare::enabled() });
                let mut rp = ao_enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("scene-ssao-compute-pass"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &ssao.ao_tex.view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: ao_load,
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                rp.set_pipeline(&ssao.ao_pipeline);
                rp.set_bind_group(0, &ssao.ao_bg, &[]);
                rp.draw(0..3, 0..1);
            }
            let ao_w = ssao.size.0 as f32;
            let ao_h = ssao.size.1 as f32;
            [ao_w, ao_h, vw / ao_w.max(1.0), vh / ao_h.max(1.0)]
        } else {
            [1.0, 1.0, 1.0, 1.0]
        };

        // On-demand planar Y=0 floor reflection pass (only for 3D scenes with `"reflected": true` meshes).
        if let Some((ref ref_rt, ref ref_depth)) = self.reflection_target
            && let Some((proj, act_eye, act_center, act_up)) = persp_cam_frame
        {
            // Flip projection Y so wgpu's top-down texture V matches OpenGL-convention
            // `screenUV = (v_ScreenPos.xy / v_ScreenPos.z) * 0.5 + 0.5` in WE reflection shaders (`grid.frag`),
            // and mirror each reflected object across Y=0 while keeping the camera above the floor.
            let mut ref_proj = proj;
            ref_proj.0[5] = -ref_proj.0[5];
            let ref_vp = Mat4::mul(ref_proj, Mat4::look_at_rh(act_eye, act_center, act_up));
            let mirror_y = Mat4::scale(1.0, -1.0, 1.0);
            let audio_snap_ref = *self.audio_spectrum.borrow();
            let mut ref_ubo_buf = self.ubo_scratch.borrow_mut();
            let ref_encoder = pre_encoder.get_or_insert_with(|| {
                gpu.device()
                    .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                        label: Some("scene-prepass-encoder"),
                    })
            });
            let mut ref_draws: Vec<&PreparedModelSubmesh> = Vec::new();
            for node in &self.nodes {
                let SceneNode::Model3D(m3d) = node else {
                    continue;
                };
                let m3d_alpha = m3d.alpha.get();
                if !m3d.reflected || !m3d.visible.is_shown() || m3d_alpha <= 1e-4 {
                    continue;
                }
                let m3d_origin = m3d.origin.get();
                let m3d_angles = m3d.angles.get();
                let m3d_scale = m3d.scale.get();
                let local = Mat4::mul(
                    Mat4::translate(m3d_origin[0], m3d_origin[1], m3d_origin[2]),
                    Mat4::mul(
                        Mat4::rotate_euler_xyz(m3d_angles[0], m3d_angles[1], m3d_angles[2]),
                        Mat4::scale(m3d_scale[0], m3d_scale[1], m3d_scale[2]),
                    ),
                );
                let model = Mat4::mul(mirror_y, Mat4::mul(m3d.parent_transform.get(), local));
                let normal_mat3 = model.normal_mat3_std140();
                let world_mvp = Mat4::mul(ref_vp, model);
                for sub in &m3d.submeshes {
                    let ctx = UniformEvalContext {
                        mvp: world_mvp,
                        effect_mvp: world_mvp,
                        model,
                        normal_mat3,
                        vp: ref_vp,
                        eye_position: act_eye,
                        view_right,
                        view_up,
                        view_forward,
                        color: m3d.color.get(),
                        brightness: m3d.brightness,
                        alpha: m3d_alpha,
                        effect_alpha: None,
                        time_sec,
                        frametime,
                        viewport: [ref_rt.texture_size.0 as f32, ref_rt.texture_size.1 as f32],
                        texel_viewport: [
                            ref_rt.texture_size.0 as f32,
                            ref_rt.texture_size.1 as f32,
                        ],
                        pointer: cur_ptr,
                        pointer_last: prev_ptr,
                        parallax_position,
                        pointer_state: ptr_state,
                        effect_tex_proj: Mat4::identity(),
                        effect_tex_proj_inv: Mat4::identity(),
                        textures: &sub.pass.textures,
                        constants: &sub.pass.constants,
                        scripted_constants: &[],
                        animated_constants: &[],
                        ambient_color: self.ambient_color,
                        skylight_color: self.skylight_color,
                        fog_distance_color: self.fog_distance_color,
                        fog_distance_params: self.fog_distance_params,
                        tex0_translation: [0.0, 0.0],
                        tex0_rotation: [1.0, 0.0, 0.0, 1.0],
                        lights: &self.lights,
                        shadow_matrices,
                        shadow_atlas_info,
                        ssao_texel,
                        bones_std140: None,
                        bone_alphas: None,
                        blend_weights: &[],
                        audio: &audio_snap_ref,
                    };
                    if let Some(ubo) = &sub.pass.vs_ubo {
                        pack_uniform_buffer_into(
                            &sub.pass.vs_uniforms.uniforms,
                            sub.pass.vs_uniforms.buffer_size,
                            &ctx,
                            &mut ref_ubo_buf,
                        );
                        upload_ubo_if_changed(
                            gpu.queue(),
                            ubo,
                            &sub.pass.last_vs_ubo,
                            &ref_ubo_buf,
                        );
                    }
                    if let Some(ubo) = &sub.pass.fs_ubo {
                        pack_uniform_buffer_into(
                            &sub.pass.fs_uniforms.uniforms,
                            sub.pass.fs_uniforms.buffer_size,
                            &ctx,
                            &mut ref_ubo_buf,
                        );
                        upload_ubo_if_changed(
                            gpu.queue(),
                            ubo,
                            &sub.pass.last_fs_ubo,
                            &ref_ubo_buf,
                        );
                    }
                    ref_draws.push(sub);
                }
            }
            drop(ref_ubo_buf);
            {
                let mut rp = ref_encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("scene-reflection-pass"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &ref_rt.view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(self.clear_color),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                        view: &ref_depth.view,
                        depth_ops: Some(wgpu::Operations {
                            load: wgpu::LoadOp::Clear(1.0),
                            store: wgpu::StoreOp::Discard,
                        }),
                        stencil_ops: None,
                    }),
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                for sub in &ref_draws {
                    rp.set_pipeline(&sub.pass.pipeline);
                    rp.set_bind_group(0, &sub.pass.vs_bind_group, &[]);
                    rp.set_bind_group(1, &sub.pass.fs_bind_group, &[]);
                    rp.set_vertex_buffer(0, sub.vertex_buffer.slice(..));
                    rp.set_index_buffer(sub.index_buffer.slice(..), wgpu::IndexFormat::Uint16);
                    rp.draw_indexed(0..sub.index_count, 0, 0..1);
                }
            }
        }

        if let Some(pre) = pre_encoder {
            gpu.queue().submit(std::iter::once(pre.finish()));
        }

        let mut encoder = gpu
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("scene-render-encoder"),
            });

        // Wake all video texture workers first so multiple streams seek/decode in parallel, then upload.
        for (tex, player) in &self.video_textures {
            if !player.has_started() || self.is_video_shown(tex) {
                player.request_time(time_sec);
            }
        }
        for (tex, player) in &self.video_textures {
            player.upload_ready(gpu, &mut encoder, tex);
        }

        // Advance SceneScript engine once per frame if this scene has active scripts.
        let audio_snap = *self.audio_spectrum.borrow();
        let cursor_world = self.cursor_world_pos(mouse_x, mouse_y);
        if let Some(se_cell) = &self.script_engine {
            let mut se = se_cell.borrow_mut();
            let camera = ScriptCamera {
                zoom: self.zoom.get(),
                ..self.static_camera.get()
            };
            if self.static_camera.replace(camera) != camera {
                se.set_camera(&camera);
            }
            self.share_poses(&mut se, time_sec);
            se.begin_frame(frametime, time_sec, &audio_snap, cursor_world);
            let frames = se.timeline_frames();
            if !frames.is_empty() {
                self.step_layer_timelines(time_sec, Some(&frames));
                self.timeline_frames.replace(frames);
            }
            self.share_animated_values(&mut se);
            self.share_text_sizes(&mut se);
            self.step_layer_scripts(gpu, &mut se, time_sec);
        }
        self.update_parent_transforms(time_sec, parallax_shift);
        // A script of this frame may have moved the camera of an orthographic scene.
        let (vp, eye_position) = if matches!(self.camera_mode, SceneCameraMode::Ortho) {
            ortho_view(self.view_center(), [vis_w, vis_h])
        } else {
            (vp, eye_position)
        };
        let timeline_frames = self.timeline_frames.borrow();

        // Ensure on-demand `Depth32Float` attachment matches `(scene_w, scene_h)` for 3D scenes only.
        if self.has_depth {
            let mut dt = self.depth_target.borrow_mut();
            let needs_alloc = dt
                .as_ref()
                .is_none_or(|d| d.size != (scene_w.max(1), scene_h.max(1)));
            if needs_alloc {
                let w = scene_w.max(1);
                let h = scene_h.max(1);
                let texture = gpu.device().create_texture(&wgpu::TextureDescriptor {
                    label: Some("scene-depth-buffer"),
                    size: wgpu::Extent3d {
                        width: w,
                        height: h,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: DEPTH_FORMAT,
                    usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                    view_formats: &[],
                    texture_binding_view_dimension: None,
                });
                let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
                *dt = Some(DepthTarget {
                    size: (w, h),
                    _texture: texture,
                    view,
                });
            }
        }
        let depth_ref = self.depth_target.borrow();
        let depth_view_opt = if self.has_depth {
            depth_ref.as_ref().map(|d| &d.view)
        } else {
            None
        };

        // Batch consecutive `SceneOutput` draws (direct layers, 3D meshes, particles, text) into ONE `RenderPass`
        // to eliminate redundant color-target load/store flushes on the iGPU.
        enum SceneOutputDraw<'a> {
            Particle {
                layer: &'a ParticleLayer,
                count: u32,
            },
            Text {
                layer: &'a PreparedTextLayer,
            },
            ModelSubmesh {
                submesh: &'a PreparedModelSubmesh,
            },
            ImagePass {
                layer: &'a PreparedLayer,
                pass: &'a CompiledPass,
                input: PassInput,
                fs_page: usize,
            },
            DynamicImage {
                template: &'a DynamicImageTemplate,
                vs_bg: &'a wgpu::BindGroup,
                fs_bg: Option<&'a wgpu::BindGroup>,
                fs_page: usize,
            },
        }

        let mut pending_draws: Vec<SceneOutputDraw<'_>> = Vec::with_capacity(self.nodes.len());
        let mut scene_cleared = !self.clear_enabled;
        let mut depth_cleared = false;
        let mut ubo_buf = self.ubo_scratch.borrow_mut();
        let mut pass_scripted_consts: Vec<(&str, [f32; 4])> = Vec::new();
        let mut pass_anim_consts: Vec<(&str, [f32; 4])> = Vec::new();

        let flush_scene_draws = |draws: &mut Vec<SceneOutputDraw<'_>>,
                                 enc: &mut wgpu::CommandEncoder,
                                 cleared: &mut bool,
                                 d_cleared: &mut bool,
                                 clear_color: wgpu::Color| {
            if draws.is_empty() && *cleared {
                return;
            }
            let load_op = if !*cleared {
                *cleared = true;
                wgpu::LoadOp::Clear(clear_color)
            } else {
                wgpu::LoadOp::Load
            };
            let depth_attachment = depth_view_opt.map(|dview| {
                let d_load = if !*d_cleared {
                    *d_cleared = true;
                    wgpu::LoadOp::Clear(1.0)
                } else {
                    wgpu::LoadOp::Load
                };
                wgpu::RenderPassDepthStencilAttachment {
                    view: dview,
                    depth_ops: Some(wgpu::Operations {
                        load: d_load,
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }
            });
            let mut rpass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("scene-batched-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: scene_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: load_op,
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: depth_attachment,
                occlusion_query_set: None,
                timestamp_writes: None,
                multiview_mask: None,
            });
            for draw in draws.drain(..) {
                match draw {
                    SceneOutputDraw::Particle { layer, count } => {
                        layer.record_draw(&mut rpass, count);
                    }
                    SceneOutputDraw::Text { layer } => {
                        layer.renderer.record_draw(&mut rpass);
                    }
                    SceneOutputDraw::ModelSubmesh { submesh } => {
                        rpass.set_pipeline(&submesh.pass.pipeline);
                        rpass.set_bind_group(0, &submesh.pass.vs_bind_group, &[]);
                        rpass.set_bind_group(1, &submesh.pass.fs_bind_group, &[]);
                        rpass.set_vertex_buffer(0, submesh.vertex_buffer.slice(..));
                        rpass.set_index_buffer(
                            submesh.index_buffer.slice(..),
                            wgpu::IndexFormat::Uint16,
                        );
                        rpass.draw_indexed(0..submesh.index_count, 0, 0..1);
                    }
                    SceneOutputDraw::ImagePass {
                        layer,
                        pass,
                        input,
                        fs_page,
                    } => {
                        let [vs_bg, fs_bg] = pass.bind_groups(input, fs_page);
                        rpass.set_pipeline(&pass.pipeline);
                        rpass.set_bind_group(0, vs_bg, &[]);
                        rpass.set_bind_group(1, fs_bg, &[]);
                        match pass.geometry {
                            PassGeometry::PuppetMesh => {
                                if let (Some(pvb), Some(pib)) = (&layer.puppet_vb, &layer.puppet_ib)
                                {
                                    rpass.set_vertex_buffer(0, pvb.slice(..));
                                    rpass
                                        .set_index_buffer(pib.slice(..), wgpu::IndexFormat::Uint16);
                                    rpass.draw_indexed(0..layer.puppet_index_count, 0, 0..1);
                                }
                            }
                            PassGeometry::LayerQuad | PassGeometry::LocalComposeCapture => {
                                rpass.set_vertex_buffer(0, layer.vertex_buffer.slice(..));
                                rpass.draw(0..6, 0..1);
                            }
                            PassGeometry::LayerQuadUnpadded => {
                                let vb = layer
                                    .unpadded_vertex_buffer
                                    .as_ref()
                                    .unwrap_or(&layer.vertex_buffer);
                                rpass.set_vertex_buffer(0, vb.slice(..));
                                rpass.draw(0..6, 0..1);
                            }
                            PassGeometry::NdcQuad => {
                                rpass.set_vertex_buffer(0, self.ndc_quad_vb.slice(..));
                                rpass.draw(0..6, 0..1);
                            }
                        }
                    }
                    SceneOutputDraw::DynamicImage {
                        template,
                        vs_bg,
                        fs_bg,
                        fs_page,
                    } => {
                        let pass = &template.pass;
                        let fs_bg = fs_bg
                            .or_else(|| pass.page_fs_bind_groups.get(fs_page))
                            .unwrap_or(&pass.fs_bind_group);
                        rpass.set_pipeline(&pass.pipeline);
                        rpass.set_bind_group(0, vs_bg, &[]);
                        rpass.set_bind_group(1, fs_bg, &[]);
                        rpass.set_vertex_buffer(0, template.vertex_buffer.slice(..));
                        rpass.draw(0..6, 0..1);
                    }
                }
            }
        };

        let dyn_nodes_ref = self.dynamic_nodes.borrow();
        let mut dyn_drawn: Vec<bool> = vec![false; dyn_nodes_ref.len()];
        let prepare_dynamic_draw = |di_idx: usize,
                                    ubo_buf: &mut Vec<u8>|
         -> Option<SceneOutputDraw<'_>> {
            match &dyn_nodes_ref[di_idx] {
                DynamicSceneNode::Particle(dp) => {
                    if !dp.visible || dp.layer.alpha <= 1e-4 {
                        return None;
                    }
                    let pl = &dp.layer;
                    let local = Mat4::mul(
                        Mat4::translate(pl.origin[0], pl.origin[1], pl.origin[2]),
                        Mat4::mul(
                            Mat4::rotate_euler_xyz(pl.angles[0], pl.angles[1], pl.angles[2]),
                            Mat4::scale(pl.scale[0], pl.scale[1], pl.scale[2]),
                        ),
                    );
                    let world_mvp = Mat4::mul(vp, local);
                    let p_ctx = ParticleFrameContext {
                        mvp: world_mvp.0,
                        model: local.0,
                        vp: vp.0,
                        eye_position,
                        view_right,
                        view_up,
                        view_forward,
                        cursor_world: cursor_norm.map(|_| cursor_world),
                    };
                    let inst_count = pl.update_and_upload(gpu, &p_ctx, time_sec);
                    (inst_count > 0).then_some(SceneOutputDraw::Particle {
                        layer: pl,
                        count: inst_count,
                    })
                }
                DynamicSceneNode::Image(di) => {
                    if !di.visible || di.alpha <= 1e-4 {
                        return None;
                    }
                    let Some(DynamicAssetTemplate::Image(tpl)) =
                        self.dynamic_templates.get(&di.template_key)
                    else {
                        return None;
                    };
                    let model = Mat4::mul(
                        Mat4::translate(di.origin[0], di.origin[1], di.origin[2]),
                        Mat4::mul(
                            Mat4::rotate_euler_xyz(di.angles[0], di.angles[1], di.angles[2]),
                            Mat4::mul(
                                Mat4::scale(di.scale[0], di.scale[1], di.scale[2]),
                                Mat4::translate(
                                    di.pivot[0] * tpl.quad_size[0],
                                    di.pivot[1] * tpl.quad_size[1],
                                    0.0,
                                ),
                            ),
                        ),
                    );
                    let world_mvp = Mat4::mul(vp, model);
                    let normal_mat3 = model.normal_mat3_std140();
                    let (ss_trans, ss_rot, ss_page) = tpl
                        .spritesheet
                        .as_ref()
                        .map_or(([0.0, 0.0], [1.0, 0.0, 0.0, 1.0], 0), |ss| {
                            ss.evaluate(time_sec)
                        });
                    let ctx = UniformEvalContext {
                        mvp: world_mvp,
                        effect_mvp: world_mvp,
                        model,
                        normal_mat3,
                        vp,
                        eye_position,
                        view_right,
                        view_up,
                        view_forward,
                        color: di.color,
                        brightness: 1.0,
                        alpha: di.alpha,
                        effect_alpha: None,
                        time_sec,
                        frametime,
                        viewport: [vw, vh],
                        texel_viewport: [vw, vh],
                        pointer: cur_ptr,
                        pointer_last: prev_ptr,
                        parallax_position,
                        pointer_state: ptr_state,
                        effect_tex_proj: Mat4::identity(),
                        effect_tex_proj_inv: Mat4::identity(),
                        textures: &tpl.pass.textures,
                        constants: &tpl.pass.constants,
                        scripted_constants: &[],
                        animated_constants: &[],
                        ambient_color: self.ambient_color,
                        skylight_color: self.skylight_color,
                        fog_distance_color: self.fog_distance_color,
                        fog_distance_params: self.fog_distance_params,
                        tex0_translation: ss_trans,
                        tex0_rotation: ss_rot,
                        lights: &self.lights,
                        shadow_matrices,
                        shadow_atlas_info,
                        ssao_texel,
                        bones_std140: None,
                        bone_alphas: None,
                        blend_weights: &[],
                        audio: &audio_snap,
                    };
                    let vs_bg = if let (Some(ubo), Some(bg)) = (&di.vs_ubo, &di.vs_bind_group) {
                        pack_uniform_buffer_into(
                            &tpl.pass.vs_uniforms.uniforms,
                            tpl.pass.vs_uniforms.buffer_size,
                            &ctx,
                            ubo_buf,
                        );
                        gpu.queue().write_buffer(ubo, 0, ubo_buf);
                        bg
                    } else {
                        if let Some(ubo) = &tpl.pass.vs_ubo {
                            pack_uniform_buffer_into(
                                &tpl.pass.vs_uniforms.uniforms,
                                tpl.pass.vs_uniforms.buffer_size,
                                &ctx,
                                ubo_buf,
                            );
                            upload_ubo_if_changed(gpu.queue(), ubo, &tpl.pass.last_vs_ubo, ubo_buf);
                        }
                        &tpl.pass.vs_bind_group
                    };
                    if let Some(shared) = &tpl.pass.fs_ubo {
                        pack_uniform_buffer_into(
                            &tpl.pass.fs_uniforms.uniforms,
                            tpl.pass.fs_uniforms.buffer_size,
                            &ctx,
                            ubo_buf,
                        );
                        if let Some((ubo, _)) = &di.fs_uniforms {
                            gpu.queue().write_buffer(ubo, 0, ubo_buf);
                        } else {
                            let last = &tpl.pass.last_fs_ubo;
                            upload_ubo_if_changed(gpu.queue(), shared, last, ubo_buf);
                        }
                    }
                    Some(SceneOutputDraw::DynamicImage {
                        template: tpl,
                        vs_bg,
                        fs_bg: di.fs_uniforms.as_ref().map(|(_, bind_group)| bind_group),
                        fs_page: ss_page,
                    })
                }
            }
        };

        // Update all pass UBOs and record passes/particles/text in strict scene z-order.
        for (node_idx, node) in self.nodes.iter().enumerate() {
            if !dyn_nodes_ref.is_empty() {
                let doc_i = self
                    .node_doc_indices
                    .get(node_idx)
                    .copied()
                    .unwrap_or(node_idx);
                for (di_idx, dn) in dyn_nodes_ref.iter().enumerate() {
                    if !dyn_drawn[di_idx] && dn.sort_index().is_some_and(|s| s <= doc_i) {
                        dyn_drawn[di_idx] = true;
                        if let Some(draw) = prepare_dynamic_draw(di_idx, &mut ubo_buf) {
                            pending_draws.push(draw);
                        }
                    }
                }
            }
            let layer = match node {
                SceneNode::ScriptController(_) => continue,
                SceneNode::Particle(pn) => {
                    if !pn.visible.is_shown() || pn.alpha.get() <= 1e-4 {
                        continue;
                    }
                    let pl = &pn.layer;
                    if pl.needs_scene_capture()
                        && let (Some(src_rt), Some(dst_rt)) = (&self.scene_rt, &self.refract_bg_rt)
                        && src_rt.texture_size == dst_rt.texture_size
                    {
                        flush_scene_draws(
                            &mut pending_draws,
                            &mut encoder,
                            &mut scene_cleared,
                            &mut depth_cleared,
                            self.clear_color,
                        );
                        encoder.copy_texture_to_texture(
                            wgpu::TexelCopyTextureInfo {
                                texture: &src_rt.texture,
                                mip_level: 0,
                                origin: wgpu::Origin3d::ZERO,
                                aspect: wgpu::TextureAspect::All,
                            },
                            wgpu::TexelCopyTextureInfo {
                                texture: &dst_rt.texture,
                                mip_level: 0,
                                origin: wgpu::Origin3d::ZERO,
                                aspect: wgpu::TextureAspect::All,
                            },
                            wgpu::Extent3d {
                                width: src_rt.texture_size.0,
                                height: src_rt.texture_size.1,
                                depth_or_array_layers: 1,
                            },
                        );
                    }
                    let origin = pn.origin.get();
                    let scale = pn.scale.get();
                    let angles = pn.angles.get();
                    let [px, py] = parallax_shift.moved(origin, pl.parallax_depth);
                    let local = Mat4::mul(
                        Mat4::translate(px, py, origin[2]),
                        Mat4::mul(
                            Mat4::rotate_euler_xyz(angles[0], angles[1], angles[2]),
                            Mat4::scale(scale[0], scale[1], scale[2]),
                        ),
                    );
                    let model = Mat4::mul(pn.parent_transform.get(), local);
                    let world_mvp = Mat4::mul(vp, model);
                    let p_ctx = ParticleFrameContext {
                        mvp: world_mvp.0,
                        model: model.0,
                        vp: vp.0,
                        eye_position,
                        view_right,
                        view_up,
                        view_forward,
                        cursor_world: cursor_norm.map(|_| cursor_world),
                    };
                    let inst_count = pl.update_and_upload(gpu, &p_ctx, time_sec);
                    if inst_count > 0 {
                        pending_draws.push(SceneOutputDraw::Particle {
                            layer: pl,
                            count: inst_count,
                        });
                    }
                    continue;
                }
                SceneNode::Text(tl) => {
                    if self.skip_text {
                        continue;
                    }
                    let visible = tl.visible.is_shown();
                    let alpha = tl.alpha.get();
                    if !visible || alpha <= 1e-4 {
                        continue;
                    }
                    let color = tl.color.get();
                    let origin = tl.origin.get();
                    let scale = tl.scale.get();
                    let angles = tl.angles.get();
                    let runtime_txt = tl.runtime_text.borrow();
                    let has_pixels = match runtime_txt.as_deref() {
                        Some(s) => tl.renderer.sync_text_if_changed(gpu, s),
                        None => tl
                            .renderer
                            .sync_text_if_changed(gpu, tl.renderer.initial_text()),
                    };
                    drop(runtime_txt);
                    if !has_pixels {
                        continue;
                    }

                    let [px, py] = parallax_shift.moved(origin, tl.parallax_depth);
                    let local = Mat4::mul(
                        Mat4::translate(px, py, origin[2]),
                        Mat4::mul(
                            Mat4::rotate_euler_xyz(angles[0], angles[1], angles[2]),
                            Mat4::scale(scale[0], scale[1], scale[2]),
                        ),
                    );
                    let model = Mat4::mul(tl.parent_transform.get(), local);
                    let world_mvp = Mat4::mul(vp, model);
                    tl.renderer
                        .upload_uniforms(gpu, world_mvp.0, color, tl.brightness, alpha);
                    pending_draws.push(SceneOutputDraw::Text { layer: tl });
                    continue;
                }
                SceneNode::Model3D(m3d) => {
                    let visible = m3d.visible.is_shown();
                    let alpha = m3d.alpha.get();
                    if !visible || alpha <= 1e-4 {
                        continue;
                    }
                    let color = m3d.color.get();
                    let origin = m3d.origin.get();
                    let scale = m3d.scale.get();
                    let angles = m3d.angles.get();
                    let mut rig_blends: Vec<Option<f32>> = Vec::new();
                    if !m3d.scripts.puppet_blends.is_empty()
                        && let Some(rig) = &m3d.puppet_rig
                    {
                        rig_blends.resize(rig.layer_source_indices().len(), None);
                        for (rig_idx, s) in &m3d.scripts.puppet_blends {
                            if let Some(slot) = rig_blends.get_mut(*rig_idx) {
                                *slot = Some(s.current.get());
                            }
                        }
                    }

                    let [px, py] = parallax_shift.moved(origin, m3d.parallax_depth);
                    let local = Mat4::mul(
                        Mat4::translate(px, py, origin[2]),
                        Mat4::mul(
                            Mat4::rotate_euler_xyz(angles[0], angles[1], angles[2]),
                            Mat4::scale(scale[0], scale[1], scale[2]),
                        ),
                    );
                    let model = Mat4::mul(m3d.parent_transform.get(), local);
                    let world_mvp = Mat4::mul(vp, model);
                    let normal_mat3 = model.normal_mat3_std140();

                    let mut upload_submeshes = |bones_slice: Option<&[u8]>| {
                        for sub in &m3d.submeshes {
                            pass_anim_consts.clear();
                            for constant in &sub.pass.animated_constants {
                                let value = constant.value(time_sec, &timeline_frames);
                                pass_anim_consts.push((constant.key.as_str(), value));
                            }
                            pass_scripted_consts.clear();
                            if !sub.pass.scripted_constants.is_empty()
                                && let Some(se_cell) = &self.script_engine
                            {
                                let mut se = se_cell.borrow_mut();
                                for constant in &sub.pass.scripted_constants {
                                    let animated = pass_anim_consts
                                        .iter()
                                        .find(|(key, _)| *key == constant.key);
                                    let value =
                                        constant.step(&mut se, animated.map(|(_, value)| *value));
                                    pass_scripted_consts.push((constant.key.as_str(), value));
                                }
                            }
                            let ctx = UniformEvalContext {
                                mvp: world_mvp,
                                effect_mvp: world_mvp,
                                model,
                                normal_mat3,
                                vp,
                                eye_position,
                                view_right,
                                view_up,
                                view_forward,
                                color,
                                brightness: m3d.brightness,
                                alpha,
                                effect_alpha: None,
                                time_sec,
                                frametime,
                                viewport: [vw, vh],
                                texel_viewport: [vw, vh],
                                pointer: cur_ptr,
                                pointer_last: prev_ptr,
                                parallax_position,
                                pointer_state: ptr_state,
                                effect_tex_proj: Mat4::identity(),
                                effect_tex_proj_inv: Mat4::identity(),
                                textures: &sub.pass.textures,
                                constants: &sub.pass.constants,
                                scripted_constants: &pass_scripted_consts,
                                animated_constants: &pass_anim_consts,
                                ambient_color: self.ambient_color,
                                skylight_color: self.skylight_color,
                                fog_distance_color: self.fog_distance_color,
                                fog_distance_params: self.fog_distance_params,
                                tex0_translation: [0.0, 0.0],
                                tex0_rotation: [1.0, 0.0, 0.0, 1.0],
                                lights: &self.lights,
                                shadow_matrices,
                                shadow_atlas_info,
                                ssao_texel,
                                bones_std140: bones_slice,
                                bone_alphas: None,
                                blend_weights: &[],
                                audio: &audio_snap,
                            };
                            if let Some(ubo) = &sub.pass.vs_ubo {
                                pack_uniform_buffer_into(
                                    &sub.pass.vs_uniforms.uniforms,
                                    sub.pass.vs_uniforms.buffer_size,
                                    &ctx,
                                    &mut ubo_buf,
                                );
                                upload_ubo_if_changed(
                                    gpu.queue(),
                                    ubo,
                                    &sub.pass.last_vs_ubo,
                                    &ubo_buf,
                                );
                            }
                            if let Some(ubo) = &sub.pass.fs_ubo {
                                pack_uniform_buffer_into(
                                    &sub.pass.fs_uniforms.uniforms,
                                    sub.pass.fs_uniforms.buffer_size,
                                    &ctx,
                                    &mut ubo_buf,
                                );
                                upload_ubo_if_changed(
                                    gpu.queue(),
                                    ubo,
                                    &sub.pass.last_fs_ubo,
                                    &ubo_buf,
                                );
                            }
                            pending_draws.push(SceneOutputDraw::ModelSubmesh { submesh: sub });
                        }
                    };

                    if let Some(rig) = &m3d.puppet_rig {
                        rig.evaluate_bones_std140_into(time_sec, &rig_blends, |bones| {
                            upload_submeshes(Some(bones));
                        });
                    } else {
                        upload_submeshes(None);
                    }
                    continue;
                }
                SceneNode::Image(layer) => layer,
            };

            if layer.skip_when_silent && audio_snap.is_silent() {
                // Keep any effect uniform scripts (e.g., fade-in/out opacity timers) ticking
                // even while skipping the GPU draw during audio silence.
                if let Some(se_cell) = &self.script_engine {
                    let mut se = se_cell.borrow_mut();
                    for cpass in &layer.passes {
                        for constant in &cpass.scripted_constants {
                            constant.step(&mut se, None);
                        }
                    }
                }
                continue;
            }

            // Skip a composite source while no visible layer samples it.
            if let Some((_, shared)) = &layer.composite_into
                && !self.nodes.iter().any(|node| {
                    matches!(node, SceneNode::Image(user) if user.visible.is_shown()
                    && user.passes.iter().any(|pass| {
                        pass.textures.iter().any(|t| Arc::ptr_eq(t, shared))
                    }))
                })
            {
                continue;
            }

            let layer_visible = layer.visible.is_shown();
            let layer_alpha = layer.alpha.get();
            // Opacity applies to the layer's own image, before its effects. Effects that write their
            // own alpha (light shafts) stay visible on a fully transparent layer. A composition
            // layer has no image of its own.
            let has_effects = layer.passes.len() > 1 && !layer.is_compose;
            if !layer_visible
                || layer.group_hidden
                || (!layer.fullscreen && !has_effects && layer_alpha <= 1e-4)
            {
                continue;
            }
            if let Some((text_renderer, runtime_text)) = &layer.text_source {
                let c = layer.color.get();
                let tint = [
                    c[0] * layer.brightness,
                    c[1] * layer.brightness,
                    c[2] * layer.brightness,
                ];
                let rt = runtime_text.borrow();
                let has_pixels = match rt.as_deref() {
                    Some(s) => text_renderer.sync_text_tinted_if_changed(gpu, s, tint),
                    None => text_renderer.sync_text_tinted_if_changed(
                        gpu,
                        text_renderer.initial_text(),
                        tint,
                    ),
                };
                if !has_pixels {
                    continue;
                }
            }
            let layer_color = layer.color.get();
            let layer_origin = layer.origin.get();
            let layer_scale = layer.scale.get();
            let layer_angles = layer.angles.get();
            let mut puppet_blend_overrides: Vec<Option<f32>> = Vec::new();
            if !layer.scripts.puppet_blends.is_empty()
                && let Some(rig) = &layer.puppet_rig
            {
                puppet_blend_overrides.resize(rig.layer_source_indices().len(), None);
                for (rig_idx, s) in &layer.scripts.puppet_blends {
                    if let Some(slot) = puppet_blend_overrides.get_mut(*rig_idx) {
                        *slot = Some(s.current.get());
                    }
                }
            }

            let model = if layer.fullscreen {
                Mat4::translate(cx, cy, 0.0)
            } else if layer.is_billboard_sprite {
                let bx = layer_origin[0]
                    + if layer.camera_relative {
                        eye_position[0]
                    } else {
                        0.0
                    };
                let by = layer_origin[1]
                    + if layer.camera_relative {
                        eye_position[1]
                    } else {
                        0.0
                    };
                let bz = layer_origin[2]
                    + if layer.camera_relative {
                        eye_position[2]
                    } else {
                        0.0
                    };
                let sx = layer_scale[0];
                let sy = layer_scale[1];
                let sz = layer_scale[2];
                let billboard = Mat4([
                    view_right[0] * sx,
                    view_right[1] * sx,
                    view_right[2] * sx,
                    0.0,
                    view_up[0] * sy,
                    view_up[1] * sy,
                    view_up[2] * sy,
                    0.0,
                    view_forward[0] * sz,
                    view_forward[1] * sz,
                    view_forward[2] * sz,
                    0.0,
                    bx,
                    by,
                    bz,
                    1.0,
                ]);
                Mat4::mul(layer.parent_transform.get(), billboard)
            } else {
                let [px, py] = parallax_shift.moved(layer_origin, layer.parallax_depth);
                let local = Mat4::mul(
                    Mat4::translate(px, py, layer_origin[2]),
                    Mat4::mul(
                        Mat4::rotate_euler_xyz(layer_angles[0], layer_angles[1], layer_angles[2]),
                        Mat4::scale(layer_scale[0], layer_scale[1], layer_scale[2]),
                    ),
                );
                Mat4::mul(layer.parent_transform.get(), local)
            };
            let model = match layer.alignment_shift.get() {
                [0.0, 0.0] => model,
                [x, y] => Mat4::mul(model, Mat4::translate(x, y, 0.0)),
            };
            let world_mvp = Mat4::mul(vp, model);

            // Composition layer snapshot: flush prior scene draws before GPU-to-GPU copy.
            if let (Some(src_rt), Some(dst_rt)) = (&self.scene_rt, &layer.capture_scene_into)
                && src_rt.texture_size == dst_rt.texture_size
            {
                flush_scene_draws(
                    &mut pending_draws,
                    &mut encoder,
                    &mut scene_cleared,
                    &mut depth_cleared,
                    self.clear_color,
                );
                encoder.copy_texture_to_texture(
                    wgpu::TexelCopyTextureInfo {
                        texture: &src_rt.texture,
                        mip_level: 0,
                        origin: wgpu::Origin3d::ZERO,
                        aspect: wgpu::TextureAspect::All,
                    },
                    wgpu::TexelCopyTextureInfo {
                        texture: &dst_rt.texture,
                        mip_level: 0,
                        origin: wgpu::Origin3d::ZERO,
                        aspect: wgpu::TextureAspect::All,
                    },
                    wgpu::Extent3d {
                        width: src_rt.texture_size.0,
                        height: src_rt.texture_size.1,
                        depth_or_array_layers: 1,
                    },
                );
            }

            // Local non-fullscreen compose layer clear before executing its effect chain.
            if let Some((rt, clear_col)) = &layer.clear_rt_before_passes {
                flush_scene_draws(
                    &mut pending_draws,
                    &mut encoder,
                    &mut scene_cleared,
                    &mut depth_cleared,
                    self.clear_color,
                );
                let _rpass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("scene-local-compose-clear"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &rt.view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(*clear_col),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    occlusion_query_set: None,
                    timestamp_writes: None,
                    multiview_mask: None,
                });
            }

            let normal_mat3 = model.normal_mat3_std140();
            let final_vw = viewport_width.max(1) as f32;
            let final_vh = viewport_height.max(1) as f32;
            let (ss_trans, ss_rot, ss_page) = layer
                .spritesheet
                .as_ref()
                .map_or(([0.0, 0.0], [1.0, 0.0, 0.0, 1.0], 0), |ss| {
                    ss.evaluate(time_sec)
                });

            let mut run_passes = |bones_slice: Option<&[u8]>, bone_alphas_slice: Option<&[f32]>| {
                let tinted = layer.is_tinted();
                for (pass_idx, cpass) in layer.passes.iter().enumerate() {
                    if !layer.runs(cpass, tinted) {
                        continue;
                    }
                    if !cpass.pre_copies.is_empty() {
                        flush_scene_draws(
                            &mut pending_draws,
                            &mut encoder,
                            &mut scene_cleared,
                            &mut depth_cleared,
                            self.clear_color,
                        );
                        for (src, dst) in &cpass.pre_copies {
                            if src.texture_size == dst.texture_size {
                                encoder.copy_texture_to_texture(
                                    wgpu::TexelCopyTextureInfo {
                                        texture: &src.texture,
                                        mip_level: 0,
                                        origin: wgpu::Origin3d::ZERO,
                                        aspect: wgpu::TextureAspect::All,
                                    },
                                    wgpu::TexelCopyTextureInfo {
                                        texture: &dst.texture,
                                        mip_level: 0,
                                        origin: wgpu::Origin3d::ZERO,
                                        aspect: wgpu::TextureAspect::All,
                                    },
                                    wgpu::Extent3d {
                                        width: src.texture_size.0,
                                        height: src.texture_size.1,
                                        depth_or_array_layers: 1,
                                    },
                                );
                            }
                        }
                    }

                    pass_anim_consts.clear();
                    for constant in &cpass.animated_constants {
                        let value = constant.value(time_sec, &timeline_frames);
                        pass_anim_consts.push((constant.key.as_str(), value));
                    }
                    pass_scripted_consts.clear();
                    if !cpass.scripted_constants.is_empty()
                        && let Some(se_cell) = &self.script_engine
                    {
                        let mut se = se_cell.borrow_mut();
                        for constant in &cpass.scripted_constants {
                            let animated = pass_anim_consts
                                .iter()
                                .find(|(key, _)| *key == constant.key);
                            let value = constant.step(&mut se, animated.map(|(_, value)| *value));
                            pass_scripted_consts.push((constant.key.as_str(), value));
                        }
                    }

                    let (pass_mvp, pass_viewport) = match (&cpass.target, cpass.geometry) {
                        (
                            PassTarget::Offscreen(rt),
                            PassGeometry::LayerQuad
                            | PassGeometry::LayerQuadUnpadded
                            | PassGeometry::PuppetMesh,
                        ) => (
                            layer.local_ortho,
                            [rt.texture_size.0 as f32, rt.texture_size.1 as f32],
                        ),
                        (PassTarget::Offscreen(rt), PassGeometry::LocalComposeCapture) => (
                            world_mvp,
                            [rt.texture_size.0 as f32, rt.texture_size.1 as f32],
                        ),
                        (PassTarget::Offscreen(rt), PassGeometry::NdcQuad) => (
                            Mat4::identity(),
                            [rt.texture_size.0 as f32, rt.texture_size.1 as f32],
                        ),
                        (
                            PassTarget::SceneOutput,
                            PassGeometry::LayerQuad
                            | PassGeometry::LayerQuadUnpadded
                            | PassGeometry::LocalComposeCapture
                            | PassGeometry::PuppetMesh,
                        ) => (
                            // A fullscreen composition layer samples the scene as the screen shows
                            // it, so the scene camera must not crop, zoom or shift it a second time.
                            if layer.fullscreen
                                && (layer.is_compose
                                    || matches!(
                                        self.camera_mode,
                                        SceneCameraMode::Perspective { .. }
                                    ))
                            {
                                layer.local_ortho
                            } else {
                                world_mvp
                            },
                            [vw, vh],
                        ),
                        (PassTarget::SceneOutput, PassGeometry::NdcQuad) => {
                            (Mat4::identity(), [vw, vh])
                        }
                        (
                            PassTarget::FinalSwapchain,
                            PassGeometry::LayerQuad
                            | PassGeometry::LayerQuadUnpadded
                            | PassGeometry::LocalComposeCapture
                            | PassGeometry::PuppetMesh,
                        ) => (layer.local_ortho, [final_vw, final_vh]),
                        (PassTarget::FinalSwapchain, PassGeometry::NdcQuad) => {
                            (Mat4::identity(), [final_vw, final_vh])
                        }
                    };

                    // In Wallpaper Engine, `g_TexelSize` always equals `1 / full_layer_or_scene_size`
                    // (never `1 / downscaled_fbo_size`; e.g. built-in `blur_h_bloom` and Workshop
                    // `bokeh_blur` explicitly scale offsets relative to full resolution).
                    let pass_texel_viewport = match &cpass.target {
                        PassTarget::Offscreen(_) => {
                            if layer.fullscreen {
                                [vw, vh]
                            } else {
                                layer.rt_size
                            }
                        }
                        PassTarget::SceneOutput => [vw, vh],
                        PassTarget::FinalSwapchain => [final_vw, final_vh],
                    };

                    let effect_tex_proj = layer
                        .local_ortho
                        .invert()
                        .map_or(Mat4::identity(), |inv_lo| Mat4::mul(world_mvp, inv_lo));
                    let effect_tex_proj_inv = effect_tex_proj.invert().unwrap_or(Mat4::identity());
                    let ctx = UniformEvalContext {
                        mvp: pass_mvp,
                        effect_mvp: world_mvp,
                        model,
                        normal_mat3,
                        vp,
                        eye_position,
                        view_right,
                        view_up,
                        view_forward,
                        color: layer_color,
                        brightness: layer.brightness,
                        alpha: layer_alpha,
                        // A composition layer's opacity reaches the scene through its effects only.
                        effect_alpha: cpass.is_effect.then_some(if layer.is_compose {
                            layer_alpha
                        } else {
                            1.0
                        }),
                        time_sec,
                        frametime,
                        viewport: pass_viewport,
                        texel_viewport: pass_texel_viewport,
                        pointer: cur_ptr,
                        pointer_last: prev_ptr,
                        parallax_position,
                        pointer_state: ptr_state,
                        effect_tex_proj,
                        effect_tex_proj_inv,
                        textures: &cpass.textures,
                        constants: &cpass.constants,
                        scripted_constants: &pass_scripted_consts,
                        animated_constants: &pass_anim_consts,
                        ambient_color: self.ambient_color,
                        skylight_color: self.skylight_color,
                        fog_distance_color: self.fog_distance_color,
                        fog_distance_params: self.fog_distance_params,
                        tex0_translation: if pass_idx == 0 { ss_trans } else { [0.0, 0.0] },
                        tex0_rotation: if pass_idx == 0 {
                            ss_rot
                        } else {
                            [1.0, 0.0, 0.0, 1.0]
                        },
                        lights: &self.lights,
                        shadow_matrices,
                        shadow_atlas_info,
                        ssao_texel,
                        bones_std140: bones_slice,
                        bone_alphas: bone_alphas_slice,
                        blend_weights: &[],
                        audio: &audio_snap,
                    };

                    if let Some(ubo) = &cpass.vs_ubo {
                        pack_uniform_buffer_into(
                            &cpass.vs_uniforms.uniforms,
                            cpass.vs_uniforms.buffer_size,
                            &ctx,
                            &mut ubo_buf,
                        );
                        upload_ubo_if_changed(gpu.queue(), ubo, &cpass.last_vs_ubo, &ubo_buf);
                    }
                    if let Some(ubo) = &cpass.fs_ubo {
                        pack_uniform_buffer_into(
                            &cpass.fs_uniforms.uniforms,
                            cpass.fs_uniforms.buffer_size,
                            &ctx,
                            &mut ubo_buf,
                        );
                        upload_ubo_if_changed(gpu.queue(), ubo, &cpass.last_fs_ubo, &ubo_buf);
                    }

                    let active_fs_page = if pass_idx == 0 { ss_page } else { 0 };
                    let input = layer.input_of(cpass, tinted);
                    let [active_vs_bg, active_fs_bg] = cpass.bind_groups(input, active_fs_page);
                    match &cpass.target {
                        PassTarget::SceneOutput => {
                            pending_draws.push(SceneOutputDraw::ImagePass {
                                layer,
                                pass: cpass,
                                input,
                                fs_page: active_fs_page,
                            });
                        }
                        PassTarget::FinalSwapchain => {
                            flush_scene_draws(
                                &mut pending_draws,
                                &mut encoder,
                                &mut scene_cleared,
                                &mut depth_cleared,
                                self.clear_color,
                            );
                            // SAFETY: `PassTarget::FinalSwapchain` is only assigned to a trailing
                            // unconditional fullscreen compose pass using `BlendState::REPLACE` and
                            // covering `[-1..+1]` NDC, overwriting 100% of `target_view`.
                            let final_load =
                                wgpu::LoadOp::DontCare(unsafe { wgpu::LoadOpDontCare::enabled() });
                            let mut rpass =
                                encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                                    label: Some("scene-direct-swapchain-pass"),
                                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                                        view: target_view,
                                        depth_slice: None,
                                        resolve_target: None,
                                        ops: wgpu::Operations {
                                            load: final_load,
                                            store: wgpu::StoreOp::Store,
                                        },
                                    })],
                                    depth_stencil_attachment: None,
                                    occlusion_query_set: None,
                                    timestamp_writes: None,
                                    multiview_mask: None,
                                });
                            rpass.set_pipeline(&cpass.pipeline);
                            rpass.set_bind_group(0, active_vs_bg, &[]);
                            rpass.set_bind_group(1, active_fs_bg, &[]);
                            match cpass.geometry {
                                PassGeometry::PuppetMesh => {
                                    if let (Some(pvb), Some(pib)) =
                                        (&layer.puppet_vb, &layer.puppet_ib)
                                    {
                                        rpass.set_vertex_buffer(0, pvb.slice(..));
                                        rpass.set_index_buffer(
                                            pib.slice(..),
                                            wgpu::IndexFormat::Uint16,
                                        );
                                        rpass.draw_indexed(0..layer.puppet_index_count, 0, 0..1);
                                    }
                                }
                                PassGeometry::LayerQuad | PassGeometry::LocalComposeCapture => {
                                    rpass.set_vertex_buffer(0, layer.vertex_buffer.slice(..));
                                    rpass.draw(0..6, 0..1);
                                }
                                PassGeometry::LayerQuadUnpadded => {
                                    let vb = layer
                                        .unpadded_vertex_buffer
                                        .as_ref()
                                        .unwrap_or(&layer.vertex_buffer);
                                    rpass.set_vertex_buffer(0, vb.slice(..));
                                    rpass.draw(0..6, 0..1);
                                }
                                PassGeometry::NdcQuad => {
                                    rpass.set_vertex_buffer(0, self.ndc_quad_vb.slice(..));
                                    rpass.draw(0..6, 0..1);
                                }
                            }
                        }
                        PassTarget::Offscreen(rt) => {
                            flush_scene_draws(
                                &mut pending_draws,
                                &mut encoder,
                                &mut scene_cleared,
                                &mut depth_cleared,
                                self.clear_color,
                            );
                            let offscreen_load = if matches!(
                                cpass.geometry,
                                PassGeometry::NdcQuad | PassGeometry::LocalComposeCapture
                            ) {
                                // SAFETY: `PassGeometry::NdcQuad` covers 100% of the offscreen RT
                                // (`[-1..+1]`) with `BlendState::REPLACE`, overwriting every pixel
                                // without reading previous attachment contents.
                                wgpu::LoadOp::DontCare(unsafe { wgpu::LoadOpDontCare::enabled() })
                            } else {
                                wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT)
                            };
                            let mut rpass =
                                encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                                    label: Some("scene-offscreen-pass"),
                                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                                        view: &rt.view,
                                        depth_slice: None,
                                        resolve_target: None,
                                        ops: wgpu::Operations {
                                            load: offscreen_load,
                                            store: wgpu::StoreOp::Store,
                                        },
                                    })],
                                    depth_stencil_attachment: None,
                                    occlusion_query_set: None,
                                    timestamp_writes: None,
                                    multiview_mask: None,
                                });
                            rpass.set_pipeline(&cpass.pipeline);
                            rpass.set_bind_group(0, active_vs_bg, &[]);
                            rpass.set_bind_group(1, active_fs_bg, &[]);
                            match cpass.geometry {
                                PassGeometry::PuppetMesh => {
                                    if let (Some(pvb), Some(pib)) =
                                        (&layer.puppet_vb, &layer.puppet_ib)
                                    {
                                        rpass.set_vertex_buffer(0, pvb.slice(..));
                                        rpass.set_index_buffer(
                                            pib.slice(..),
                                            wgpu::IndexFormat::Uint16,
                                        );
                                        rpass.draw_indexed(0..layer.puppet_index_count, 0, 0..1);
                                    }
                                }
                                PassGeometry::LayerQuad | PassGeometry::LayerQuadUnpadded
                                    if let Some(region) = &cpass.region =>
                                {
                                    rpass.set_vertex_buffer(0, region.vertices.slice(..));
                                    rpass.draw(0..region.count, 0..1);
                                }
                                PassGeometry::LayerQuad | PassGeometry::LocalComposeCapture => {
                                    rpass.set_vertex_buffer(0, layer.vertex_buffer.slice(..));
                                    rpass.draw(0..6, 0..1);
                                }
                                PassGeometry::LayerQuadUnpadded => {
                                    let vb = layer
                                        .unpadded_vertex_buffer
                                        .as_ref()
                                        .unwrap_or(&layer.vertex_buffer);
                                    rpass.set_vertex_buffer(0, vb.slice(..));
                                    rpass.draw(0..6, 0..1);
                                }
                                PassGeometry::NdcQuad => {
                                    rpass.set_vertex_buffer(0, self.ndc_quad_vb.slice(..));
                                    rpass.draw(0..6, 0..1);
                                }
                            }
                            drop(rpass);
                            // Composite `puppettexturechannels` onto `ping_a` immediately after
                            // pass 0 (`base_pass`) and before downstream effects / skeletal warp.
                            if pass_idx == 0 && !layer.secondary_puppets.is_empty() {
                                let mut blend_weights_buf: Vec<f32> = Vec::new();
                                if let Some(rig) = &layer.puppet_rig {
                                    rig.evaluate_blend_weights(
                                        time_sec,
                                        &puppet_blend_overrides,
                                        &mut blend_weights_buf,
                                    );
                                }
                                if blend_weights_buf.iter().any(|&w| w > 1e-4) {
                                    for ch in &layer.secondary_puppets {
                                        let sub = &ch.submesh;
                                        let cm_vp = [
                                            ch.target_rt.texture_size.0 as f32,
                                            ch.target_rt.texture_size.1 as f32,
                                        ];
                                        let sub_ctx = UniformEvalContext {
                                            mvp: ch.ortho,
                                            effect_mvp: ch.ortho,
                                            model: Mat4::identity(),
                                            normal_mat3: Mat4::identity().normal_mat3_std140(),
                                            vp: ch.ortho,
                                            eye_position,
                                            view_right,
                                            view_up,
                                            view_forward,
                                            color: [1.0, 1.0, 1.0],
                                            brightness: 1.0,
                                            alpha: 1.0,
                                            effect_alpha: None,
                                            time_sec,
                                            frametime,
                                            viewport: cm_vp,
                                            texel_viewport: cm_vp,
                                            pointer: cur_ptr,
                                            pointer_last: prev_ptr,
                                            parallax_position,
                                            pointer_state: ptr_state,
                                            effect_tex_proj: Mat4::identity(),
                                            effect_tex_proj_inv: Mat4::identity(),
                                            textures: &sub.pass.textures,
                                            constants: &sub.pass.constants,
                                            scripted_constants: &[],
                                            animated_constants: &[],
                                            ambient_color: self.ambient_color,
                                            skylight_color: self.skylight_color,
                                            fog_distance_color: self.fog_distance_color,
                                            fog_distance_params: self.fog_distance_params,
                                            tex0_translation: [0.0, 0.0],
                                            tex0_rotation: [1.0, 0.0, 0.0, 1.0],
                                            lights: &self.lights,
                                            shadow_matrices,
                                            shadow_atlas_info,
                                            ssao_texel,
                                            bones_std140: None,
                                            bone_alphas: None,
                                            blend_weights: &blend_weights_buf,
                                            audio: &audio_snap,
                                        };
                                        if let Some(ubo) = &sub.pass.vs_ubo {
                                            pack_uniform_buffer_into(
                                                &sub.pass.vs_uniforms.uniforms,
                                                sub.pass.vs_uniforms.buffer_size,
                                                &sub_ctx,
                                                &mut ubo_buf,
                                            );
                                            upload_ubo_if_changed(
                                                gpu.queue(),
                                                ubo,
                                                &sub.pass.last_vs_ubo,
                                                &ubo_buf,
                                            );
                                        }
                                        if let Some(ubo) = &sub.pass.fs_ubo {
                                            pack_uniform_buffer_into(
                                                &sub.pass.fs_uniforms.uniforms,
                                                sub.pass.fs_uniforms.buffer_size,
                                                &sub_ctx,
                                                &mut ubo_buf,
                                            );
                                            upload_ubo_if_changed(
                                                gpu.queue(),
                                                ubo,
                                                &sub.pass.last_fs_ubo,
                                                &ubo_buf,
                                            );
                                        }
                                        let mut cm_pass = encoder.begin_render_pass(
                                            &wgpu::RenderPassDescriptor {
                                                label: Some("scene-puppet-channelmap-pass"),
                                                color_attachments: &[Some(
                                                    wgpu::RenderPassColorAttachment {
                                                        view: &ch.target_rt.view,
                                                        depth_slice: None,
                                                        resolve_target: None,
                                                        ops: wgpu::Operations {
                                                            load: wgpu::LoadOp::Load,
                                                            store: wgpu::StoreOp::Store,
                                                        },
                                                    },
                                                )],
                                                depth_stencil_attachment: None,
                                                occlusion_query_set: None,
                                                timestamp_writes: None,
                                                multiview_mask: None,
                                            },
                                        );
                                        cm_pass.set_pipeline(&sub.pass.pipeline);
                                        cm_pass.set_bind_group(0, &sub.pass.vs_bind_group, &[]);
                                        cm_pass.set_bind_group(1, &sub.pass.fs_bind_group, &[]);
                                        cm_pass.set_vertex_buffer(0, sub.vertex_buffer.slice(..));
                                        cm_pass.set_index_buffer(
                                            sub.index_buffer.slice(..),
                                            wgpu::IndexFormat::Uint16,
                                        );
                                        cm_pass.draw_indexed(0..sub.index_count, 0, 0..1);
                                    }
                                }
                            }
                        }
                    }
                }
            };

            if let Some(rig) = &layer.puppet_rig {
                if let (Some(morph), Some(vb)) = (&layer.puppet_morph, &layer.puppet_vb) {
                    morph.pose(gpu, vb, rig, time_sec, &puppet_blend_overrides);
                }
                let mut bone_alphas_buf = Vec::new();
                if rig.has_bone_alpha() {
                    rig.evaluate_bone_alphas(
                        time_sec,
                        &puppet_blend_overrides,
                        &mut bone_alphas_buf,
                    );
                }
                let alphas_opt =
                    (!bone_alphas_buf.is_empty()).then_some(bone_alphas_buf.as_slice());
                rig.evaluate_bones_std140_into(time_sec, &puppet_blend_overrides, |bones| {
                    run_passes(Some(bones), alphas_opt);
                });
            } else {
                run_passes(None, None);
            }

            if let Some((output, shared)) = &layer.composite_into {
                encoder.copy_texture_to_texture(
                    output.texture.as_image_copy(),
                    shared.texture.as_image_copy(),
                    wgpu::Extent3d {
                        width: output.texture_size.0,
                        height: output.texture_size.1,
                        depth_or_array_layers: 1,
                    },
                );
            }
        }

        // Draw any dynamic nodes that were not explicitly sorted before a static layer.
        for (di_idx, drawn) in dyn_drawn.iter_mut().enumerate() {
            if !*drawn {
                *drawn = true;
                if let Some(draw) = prepare_dynamic_draw(di_idx, &mut ubo_buf) {
                    pending_draws.push(draw);
                }
            }
        }

        // Flush any remaining batched `SceneOutput` draws (and ensure clear runs even for empty scenes).
        flush_scene_draws(
            &mut pending_draws,
            &mut encoder,
            &mut scene_cleared,
            &mut depth_cleared,
            self.clear_color,
        );

        // If the scene rendered into `scene_rt` for composition layers, blit to `target_view`.
        if let Some(blit) = &self.scene_blit {
            // SAFETY: Fullscreen triangle (`0..3`) covers 100% of `target_view` with `REPLACE`
            // blending, unconditionally overwriting every pixel.
            let blit_load = wgpu::LoadOp::DontCare(unsafe { wgpu::LoadOpDontCare::enabled() });
            let mut rpass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("scene-final-blit-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: target_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: blit_load,
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                occlusion_query_set: None,
                timestamp_writes: None,
                multiview_mask: None,
            });
            rpass.set_pipeline(&blit.pipeline);
            rpass.set_bind_group(0, &blit.bind_group, &[]);
            rpass.draw(0..3, 0..1);
        }

        // Optional lightweight quarter-res separable scene bloom (`general.bloom == true`).
        if let Some(bloom) = &self.scene_bloom {
            {
                // SAFETY: Fullscreen triangle (`0..3`) covers 100% of `bloom_rt` with `REPLACE`.
                let h_load = wgpu::LoadOp::DontCare(unsafe { wgpu::LoadOpDontCare::enabled() });
                let mut rpass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("scene-bloom-extract-h"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &bloom.bloom_rt.view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: h_load,
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    occlusion_query_set: None,
                    timestamp_writes: None,
                    multiview_mask: None,
                });
                rpass.set_pipeline(&bloom.extract_h_pipeline);
                rpass.set_bind_group(0, &bloom.extract_h_bg, &[]);
                rpass.draw(0..3, 0..1);
            }
            {
                let mut rpass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("scene-bloom-blur-v-add"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: target_view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Load,
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    occlusion_query_set: None,
                    timestamp_writes: None,
                    multiview_mask: None,
                });
                rpass.set_pipeline(&bloom.blur_v_add_pipeline);
                rpass.set_bind_group(0, &bloom.blur_v_add_bg, &[]);
                rpass.draw(0..3, 0..1);
            }
        }

        gpu.queue().submit(Some(encoder.finish()));
    }

    /// Renders a single headless frame into an off-screen `Rgba8Unorm` texture and reads back
    /// tightly packed `width * height * 4` RGBA8 pixels.
    pub fn render_to_rgba(
        &self,
        gpu: &GpuContext,
        width: u32,
        height: u32,
        time_sec: f32,
        cursor_norm: Option<(f32, f32)>,
    ) -> Result<Vec<u8>> {
        if self.target_format != wgpu::TextureFormat::Rgba8Unorm {
            return Err(RenderError::Io(format!(
                "render_to_rgba requires SceneRenderer built for Rgba8Unorm, got {:?}",
                self.target_format
            )));
        }
        self.render_and_read_back(gpu, width, height, time_sec, cursor_norm)
    }

    /// Draws the frame of `time_sec` once more and returns it as opaque BGRA8 pixels.
    #[cfg(windows)]
    pub fn capture_frame(
        &self,
        gpu: &GpuContext,
        width: u32,
        height: u32,
        time_sec: f32,
        cursor_norm: Option<(f32, f32)>,
    ) -> Result<crate::still_frame::Picture> {
        let swap = match self.target_format {
            wgpu::TextureFormat::Rgba8Unorm => true,
            wgpu::TextureFormat::Bgra8Unorm => false,
            other => {
                return Err(RenderError::Io(format!("cannot read back {other:?}")));
            }
        };
        let mut bgra = self.render_and_read_back(gpu, width, height, time_sec, cursor_norm)?;
        for pixel in bgra.as_chunks_mut::<4>().0 {
            if swap {
                pixel.swap(0, 2);
            }
            pixel[3] = 255;
        }
        Ok(crate::still_frame::Picture {
            width: width.max(1),
            height: height.max(1),
            bgra,
        })
    }

    /// The pixels are in `target_format`, 4 bytes each.
    fn render_and_read_back(
        &self,
        gpu: &GpuContext,
        width: u32,
        height: u32,
        time_sec: f32,
        cursor_norm: Option<(f32, f32)>,
    ) -> Result<Vec<u8>> {
        let w = width.max(1);
        let h = height.max(1);
        let extent = wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        };
        let target = gpu.device().create_texture(&wgpu::TextureDescriptor {
            label: Some("scene-offscreen-target"),
            size: extent,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: self.target_format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        let view = target.create_view(&wgpu::TextureViewDescriptor::default());

        self.render_to_view(gpu, &view, w, h, time_sec, cursor_norm);

        let unpadded_bpr = w * 4;
        let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let padded_bpr = unpadded_bpr.div_ceil(align) * align;
        let buf_size = u64::from(padded_bpr) * u64::from(h);

        let readback = gpu.device().create_buffer(&wgpu::BufferDescriptor {
            label: Some("scene-offscreen-readback"),
            size: buf_size,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });

        let mut encoder = gpu
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("scene-readback-encoder"),
            });
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &target,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded_bpr),
                    rows_per_image: Some(h),
                },
            },
            extent,
        );
        gpu.queue().submit(Some(encoder.finish()));

        let slice = readback.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res);
        });
        let _ = gpu.device().poll(wgpu::PollType::wait_indefinitely());
        rx.recv()
            .map_err(|e| RenderError::Io(format!("readback channel error: {e}")))?
            .map_err(|e| RenderError::Io(format!("readback buffer map failed: {e}")))?;

        let mapped = slice
            .get_mapped_range()
            .map_err(|e| RenderError::Io(format!("get_mapped_range failed: {e}")))?;
        let mut rgba = Vec::with_capacity((unpadded_bpr as usize) * (h as usize));
        for row in 0..(h as usize) {
            let start = row * (padded_bpr as usize);
            rgba.extend_from_slice(&mapped[start..start + (unpadded_bpr as usize)]);
        }
        drop(mapped);
        readback.unmap();
        Ok(rgba)
    }

    /// Renders a headless frame and saves it to `out_path` as an 8-bit RGBA PNG.
    pub fn render_to_png(
        &self,
        gpu: &GpuContext,
        width: u32,
        height: u32,
        time_sec: f32,
        cursor_norm: Option<(f32, f32)>,
        out_path: &Path,
    ) -> Result<()> {
        let rgba = self.render_to_rgba(gpu, width, height, time_sec, cursor_norm)?;
        if let Some(parent) = out_path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)
                .map_err(|e| RenderError::Io(format!("create output dir: {e}")))?;
        }
        let img = image::RgbaImage::from_raw(width.max(1), height.max(1), rgba)
            .ok_or_else(|| RenderError::Io("RGBA image buffer dimension mismatch".to_string()))?;
        img.save(out_path)
            .map_err(|e| RenderError::Io(format!("save PNG `{}`: {e}", out_path.display())))
    }
}

enum SceneSurfaceInner {
    Wgpu {
        surface: wgpu::Surface<'static>,
        config: wgpu::SurfaceConfiguration,
    },
    #[cfg(windows)]
    D3d11Blt(crate::d3d11_blt::D3d11BltSurface),
}

/// Manages one monitor's presentation surface configured for `Unorm` WE scene rendering.
pub struct SceneMonitorSurface {
    inner: SceneSurfaceInner,
    /// Marks the ends of the last two frames drawn here, the older one first.
    in_flight: [Cell<Option<wgpu::SubmissionIndex>>; 2],
}

impl SceneMonitorSurface {
    /// Configures `surface` on `gpu` with a non-sRGB `Unorm` swapchain format.
    pub fn new(
        gpu: &GpuContext,
        surface: wgpu::Surface<'static>,
        width: u32,
        height: u32,
    ) -> Result<Self> {
        let config = gpu.build_unorm_surface_config(&surface, width, height)?;
        surface.configure(gpu.device(), &config);
        Ok(Self {
            inner: SceneSurfaceInner::Wgpu { surface, config },
            in_flight: Default::default(),
        })
    }

    /// Configures a zero-copy D3D11 Blt-model (`DXGI_SWAP_EFFECT_DISCARD`) swapchain bound to
    /// `hwnd_isize` on the same GPU adapter as `gpu` (issue #30 DirectFlip-free path).
    #[cfg(windows)]
    pub fn new_d3d11_blt(
        gpu: &GpuContext,
        hwnd_isize: isize,
        width: u32,
        height: u32,
    ) -> Result<Self> {
        let blt = crate::d3d11_blt::D3d11BltSurface::new(gpu, hwnd_isize, width, height)?;
        Ok(Self {
            inner: SceneSurfaceInner::D3d11Blt(blt),
            in_flight: Default::default(),
        })
    }

    /// Returns the active swapchain texture format.
    #[must_use]
    pub const fn format(&self) -> wgpu::TextureFormat {
        match &self.inner {
            SceneSurfaceInner::Wgpu { config, .. } => config.format,
            #[cfg(windows)]
            SceneSurfaceInner::D3d11Blt(blt) => blt.format(),
        }
    }

    /// Reconfigures the swapchain after a resize or DPI change.
    pub fn resize(&mut self, gpu: &GpuContext, width: u32, height: u32) {
        match &mut self.inner {
            SceneSurfaceInner::Wgpu { surface, config } => {
                let w = width.max(1);
                let h = height.max(1);
                if config.width == w && config.height == h {
                    return;
                }
                config.width = w;
                config.height = h;
                surface.configure(gpu.device(), config);
            }
            #[cfg(windows)]
            SceneSurfaceInner::D3d11Blt(blt) => blt.resize(gpu, width, height),
        }
    }

    /// Reconfigures the swapchain with its current dimensions.
    pub fn reconfigure(&self, gpu: &GpuContext) {
        match &self.inner {
            SceneSurfaceInner::Wgpu { surface, config } => {
                surface.configure(gpu.device(), config);
            }
            #[cfg(windows)]
            SceneSurfaceInner::D3d11Blt(_) => {}
        }
    }

    fn with_frame_view<F>(&self, gpu: &GpuContext, draw: F) -> Result<()>
    where
        F: FnOnce(&wgpu::TextureView, u32, u32),
    {
        // Two frames in flight at most: the CPU prepares one while the graphics card draws the
        // other. A card that falls behind would otherwise let frames pile up, and the memory each
        // queued frame takes is not given back: a few hundred MB after one slow moment (#156).
        // The timeout only guards against a lost device.
        let [older, newer] = &self.in_flight;
        if let Some(frame) = older.take() {
            let _ = gpu.device().poll(wgpu::PollType::Wait {
                submission_index: Some(frame),
                timeout: Some(std::time::Duration::from_secs(1)),
            });
        }
        let drawn = self.draw_and_present(gpu, draw);
        older.set(newer.take());
        newer.set(
            gpu.queue()
                .submit(std::iter::empty::<wgpu::CommandBuffer>()),
        );
        drawn
    }

    fn draw_and_present<F>(&self, gpu: &GpuContext, draw: F) -> Result<()>
    where
        F: FnOnce(&wgpu::TextureView, u32, u32),
    {
        match &self.inner {
            #[cfg(windows)]
            SceneSurfaceInner::D3d11Blt(blt) => blt.render_and_present(gpu, draw),
            SceneSurfaceInner::Wgpu { surface, config } => {
                let (frame, reconfigure_after_present) = match surface.get_current_texture() {
                    wgpu::CurrentSurfaceTexture::Success(tex) => (tex, false),
                    wgpu::CurrentSurfaceTexture::Suboptimal(tex) => (tex, true),
                    wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                        surface.configure(gpu.device(), config);
                        match surface.get_current_texture() {
                            wgpu::CurrentSurfaceTexture::Success(tex) => (tex, false),
                            wgpu::CurrentSurfaceTexture::Suboptimal(tex) => (tex, true),
                            wgpu::CurrentSurfaceTexture::Timeout
                            | wgpu::CurrentSurfaceTexture::Occluded => {
                                return Err(RenderError::SurfaceAcquire(
                                    SurfaceAcquireFailure::Timeout,
                                ));
                            }
                            wgpu::CurrentSurfaceTexture::Outdated => {
                                return Err(RenderError::SurfaceAcquire(
                                    SurfaceAcquireFailure::Outdated,
                                ));
                            }
                            wgpu::CurrentSurfaceTexture::Lost => {
                                return Err(RenderError::SurfaceAcquire(
                                    SurfaceAcquireFailure::Lost,
                                ));
                            }
                            wgpu::CurrentSurfaceTexture::Validation => {
                                return Err(RenderError::SurfaceAcquire(
                                    SurfaceAcquireFailure::Validation,
                                ));
                            }
                        }
                    }
                    wgpu::CurrentSurfaceTexture::Timeout
                    | wgpu::CurrentSurfaceTexture::Occluded => {
                        return Err(RenderError::SurfaceAcquire(SurfaceAcquireFailure::Timeout));
                    }
                    wgpu::CurrentSurfaceTexture::Validation => {
                        return Err(RenderError::SurfaceAcquire(
                            SurfaceAcquireFailure::Validation,
                        ));
                    }
                };

                let view = frame
                    .texture
                    .create_view(&wgpu::TextureViewDescriptor::default());
                draw(&view, config.width, config.height);
                gpu.queue().present(frame);
                if reconfigure_after_present {
                    surface.configure(gpu.device(), config);
                }
                Ok(())
            }
        }
    }

    /// Presents one scene frame onto this monitor's swapchain.
    pub fn render_scene_frame(
        &self,
        gpu: &GpuContext,
        renderer: &SceneRenderer,
        time_sec: f32,
        cursor_norm: Option<(f32, f32)>,
    ) -> Result<()> {
        self.with_frame_view(gpu, |view, w, h| {
            renderer.render_to_view(gpu, view, w, h, time_sec, cursor_norm);
        })
    }

    /// Presents one Live2D frame onto this monitor's swapchain.
    pub fn render_live2d_frame(
        &self,
        gpu: &GpuContext,
        renderer: &mut crate::live2d::Live2DRenderer,
    ) -> Result<()> {
        self.with_frame_view(gpu, |view, w, h| {
            renderer.render_to_view(gpu, view, w, h);
        })
    }

    /// Presents one native Now Playing / Music wallpaper frame onto this monitor's swapchain.
    pub fn render_music_frame(
        &self,
        gpu: &GpuContext,
        renderer: &mut crate::music::MusicRenderer,
        time_sec: f32,
    ) -> Result<()> {
        self.with_frame_view(gpu, |view, w, h| {
            renderer.render_to_view(gpu, view, w, h, time_sec);
        })
    }
}

#[derive(Default)]
struct LoadStats {
    bc_textures: usize,
    uncompressed_textures: usize,
    we_shaders_compiled: usize,
    fallback_shaders_used: usize,
    effects_loaded: usize,
    effect_passes_compiled: usize,
    particles_loaded: usize,
    puppets_loaded: usize,
    models_3d_loaded: usize,
    texts_loaded: usize,
    scripts_loaded: usize,
    sounds_loaded: usize,
    lights_loaded: usize,
    effects_skipped: Vec<String>,
    #[cfg(not(any(windows, target_os = "linux")))]
    unsupported_video_texture: Option<String>,
    video_textures: Vec<(Arc<GpuTexture>, VideoTexturePlayer)>,
    max_video_tex_dim: Option<u32>,
    cover_slots: Vec<CoverSlot>,
    /// Animated textures by file. `None` if the texture has a single image.
    sheets: HashMap<String, Option<Arc<SpriteSheet>>>,
    /// Layers that show each texture.
    shown_sizes: HashMap<String, Vec<ShownSize>>,
}

/// Returns `true` when any SceneScript in `doc` references cross-layer APIs (`getLayer` or
/// `applyUserProperties`), indicating initially-hidden layers must still be loaded so scripts can
/// toggle them visible at runtime (e.g. jump sprites, alternate characters, level backgrounds).
fn scene_has_dynamic_layer_scripts(doc: &SceneDocument) -> bool {
    let check = |dv: Option<&DynamicValue>| -> bool {
        dv.and_then(DynamicValue::script_binding)
            .is_some_and(|(source, _)| {
                script_mentions(source, "getLayer") || source.contains("applyUserProperties")
            })
    };
    doc.objects.iter().any(|o| {
        check(o.visible.as_ref())
            || check(o.origin.as_ref())
            || check(o.scale.as_ref())
            || check(o.angles.as_ref())
            || check(o.alpha.as_ref())
            || check(o.color.as_ref())
            || check(o.text.as_ref())
    })
}

/// Properties of a layer that scripts and timelines can drive.
fn layer_properties(obj: &SceneObject) -> [(&'static str, Option<&DynamicValue>); 6] {
    [
        ("visible", obj.visible.as_ref()),
        ("alpha", obj.alpha.as_ref()),
        ("color", obj.color.as_ref()),
        ("origin", obj.origin.as_ref()),
        ("scale", obj.scale.as_ref()),
        ("angles", obj.angles.as_ref()),
    ]
}

/// Whether any script of the scene passes `test`.
fn any_script(objects: &[SceneObject], test: impl Fn(&str) -> bool) -> bool {
    let passes = |value: Option<&DynamicValue>| {
        value
            .and_then(DynamicValue::script_binding)
            .is_some_and(|(source, _)| test(source))
    };
    objects.iter().any(|obj| {
        let mut constants = obj
            .effects
            .iter()
            .flat_map(|effect| &effect.passes)
            .flat_map(|pass| pass.constantshadervalues.values())
            .filter_map(|value| value.get("script")?.as_str());
        layer_properties(obj)
            .into_iter()
            .map(|(_, value)| value)
            .chain([obj.text.as_ref()])
            .chain(obj.effects.iter().map(|effect| effect.visible.as_ref()))
            .any(passes)
            || constants.any(&test)
    })
}

/// Whether a script may use `name`. If it hides the names it uses, it may.
fn script_mentions(source: &str, name: &str) -> bool {
    source.contains(name) || is_obfuscated(source)
}

/// Whether a script may assign a value to `property`, written with its dot.
fn script_assigns(source: &str, property: &str) -> bool {
    let assigns = source.split(property).skip(1).any(|rest| {
        let rest = rest.trim_start();
        let rest = rest.strip_prefix(['+', '-', '*', '/']).unwrap_or(rest);
        rest.starts_with('=') && !rest.starts_with("==")
    });
    assigns || is_obfuscated(source)
}

/// Returns `true` when `obj.visible` can change at runtime via a SceneScript or timeline animation.
fn obj_can_become_visible(obj: &SceneObject) -> bool {
    obj.visible
        .as_ref()
        .is_some_and(|d| d.has_script() || d.has_animation())
}

/// Returns `true` when `obj` carries any SceneScript on its transform, visibility, appearance,
/// text, or effect parameters (even if `visible: false`, so hidden controller layers keep running!).
fn obj_has_any_script(obj: &SceneObject) -> bool {
    obj.visible.as_ref().is_some_and(DynamicValue::has_script)
        || obj.origin.as_ref().is_some_and(DynamicValue::has_script)
        || obj.scale.as_ref().is_some_and(DynamicValue::has_script)
        || obj.angles.as_ref().is_some_and(DynamicValue::has_script)
        || obj.alpha.as_ref().is_some_and(DynamicValue::has_script)
        || obj.color.as_ref().is_some_and(DynamicValue::has_script)
        || obj.text.as_ref().is_some_and(DynamicValue::has_script)
        || obj.effects.iter().any(|eff| {
            eff.visible.as_ref().is_some_and(DynamicValue::has_script)
                || eff.passes.iter().any(|p| {
                    p.constantshadervalues
                        .values()
                        .any(|v| v.get("script").and_then(Value::as_str).is_some())
                })
        })
}

/// Timelines among the shader constants of a pass that belongs to `owner`.
fn animated_constants_of(
    constants: &BTreeMap<String, Value>,
    owner: &str,
    scripted: &ScriptedTimelines,
    user_props: &BTreeMap<String, Value>,
) -> Vec<AnimatedConstant> {
    let animation_of = |key: &str| constants.get(key)?.get("animation");
    constants
        .iter()
        .filter_map(|(key, value)| {
            let animation = value.get("animation")?;
            Some(AnimatedConstant {
                key: key.clone(),
                timeline: BoundTimeline::new(animation, owner, key, scripted, animation_of)?,
                base: json_value_to_vec4(&resolve_maybe_dynamic(value, user_props)),
            })
        })
        .collect()
}

fn json_value_to_vec4(v: &Value) -> [f32; 4] {
    match v {
        Value::Number(n) => {
            let f = n.as_f64().unwrap_or(0.0) as f32;
            [f, f, f, f]
        }
        Value::Bool(b) => {
            let f = if *b { 1.0 } else { 0.0 };
            [f, f, f, f]
        }
        Value::String(s) => {
            let mut out = [0.0f32; 4];
            let mut count = 0usize;
            for tok in s.split_whitespace().take(4) {
                if let Ok(f) = tok.parse::<f32>() {
                    out[count] = f;
                    count += 1;
                }
            }
            if count == 1 {
                [out[0], out[0], out[0], out[0]]
            } else {
                out
            }
        }
        Value::Array(arr) => {
            let mut out = [0.0f32; 4];
            for (i, item) in arr.iter().take(4).enumerate() {
                out[i] = item.as_f64().unwrap_or(0.0) as f32;
            }
            out
        }
        _ => [0.0; 4],
    }
}

fn normalize_asset_key(path: &str) -> String {
    path.trim()
        .replace('\\', "/")
        .trim_start_matches('/')
        .to_ascii_lowercase()
}

/// Lists the assets that scene scripts name in `engine.registerAsset('...')` or
/// `thisScene.createLayer('...')`, as `(path in the script, path to load)`.
///
/// Scripts installed from the Workshop declare a `__workshopId`; their assets live in that item's
/// folder (`models/bar.json` is `models/workshop/<id>/bar.json`).
fn collect_script_assets(
    doc: &SceneDocument,
    exists: impl Fn(&str) -> bool,
) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let mut scan_script = |dv: Option<&DynamicValue>| {
        let Some((src, _)) = dv.and_then(DynamicValue::script_binding) else {
            return;
        };
        let workshop_id = src
            .split_once("__workshopId")
            .and_then(|(_, rest)| quoted_argument(rest.trim_start().strip_prefix('=')?));
        for call in ["registerAsset", "createLayer"] {
            for rest in src.split(call).skip(1) {
                let Some(path) = rest
                    .trim_start()
                    .strip_prefix('(')
                    .and_then(quoted_argument)
                    .filter(|p| !p.is_empty())
                else {
                    continue;
                };
                if out
                    .iter()
                    .any(|(known, _)| known.eq_ignore_ascii_case(path))
                {
                    continue;
                }
                let in_workshop = workshop_id
                    .zip(path.split_once('/'))
                    .map(|(id, (folder, file))| format!("{folder}/workshop/{id}/{file}"))
                    .filter(|p| exists(p));
                let source = in_workshop.unwrap_or_else(|| path.to_string());
                out.push((path.to_string(), source));
            }
        }
    };
    for o in &doc.objects {
        scan_script(o.visible.as_ref());
        scan_script(o.origin.as_ref());
        scan_script(o.scale.as_ref());
        scan_script(o.angles.as_ref());
        scan_script(o.alpha.as_ref());
        scan_script(o.color.as_ref());
        scan_script(o.text.as_ref());
    }
    out
}

/// The string literal at the start of `source`, without its quotes.
fn quoted_argument(source: &str) -> Option<&str> {
    let source = source.trim_start();
    let quote = source.chars().next().filter(|c| matches!(c, '\'' | '"'))?;
    source[1..].split_once(quote).map(|(text, _)| text.trim())
}

#[allow(clippy::too_many_arguments)]
fn load_dynamic_asset_template(
    gpu: &GpuContext,
    assets: &SceneAssetSource,
    asset_path: &str,
    user_props: &BTreeMap<String, Value>,
    ortho_w: u32,
    ortho_h: u32,
    perspective_fov_deg: f32,
    scene_draw_format: wgpu::TextureFormat,
    has_depth: bool,
    max_uncompressed_tex_dim: Option<u32>,
    tex_cache: &mut HashMap<String, Arc<GpuTexture>>,
    fallback_white: &Arc<GpuTexture>,
    fallback_particle: &Arc<GpuTexture>,
    stats: &mut LoadStats,
) -> Option<DynamicAssetTemplate> {
    let lower = normalize_asset_key(asset_path);
    if lower.starts_with("particles/") {
        let (pl, used_bc) = ParticleLayer::load(
            gpu,
            assets,
            format!("dyn-tpl-{asset_path}"),
            asset_path,
            [0.0, 0.0, 0.0],
            [1.0, 1.0, 1.0],
            [0.0, 0.0, 0.0],
            Mat4::identity().0,
            [0.0, 0.0],
            [1.0, 1.0, 1.0],
            1.0,
            1.0,
            None,
            user_props,
            ortho_h as f32,
            perspective_fov_deg,
            scene_draw_format,
            make_depth_stencil(has_depth, false, wgpu::CompareFunction::LessEqual),
            fallback_white,
            fallback_particle,
            tex_cache,
            max_uncompressed_tex_dim,
            None,
            1.0,
            777,
        )?;
        stats.particles_loaded += 1;
        if used_bc {
            stats.bc_textures += 1;
        } else {
            stats.uncompressed_textures += 1;
        }
        return Some(DynamicAssetTemplate::Particle(Box::new(pl)));
    }

    // Load a model JSON (`models/*.json`) into a reusable `DynamicImageTemplate`.
    let model_text = assets.read_text(asset_path)?;
    let model_def = ModelDefinition::parse_str(&model_text).ok()?;
    let mat_path = model_def.material.as_deref()?;
    let mat_text = assets.read_text(mat_path)?;
    let mat_def = MaterialDefinition::parse_str(&mat_text).ok()?;
    let mut mat_pass = mat_def.passes.into_iter().next()?;

    let mut base_textures: Vec<Arc<GpuTexture>> = Vec::new();
    let mut spritesheet_anim: Option<SpriteSheetAnim> = None;
    let mut spritesheet_pages: Vec<Arc<GpuTexture>> = Vec::new();
    for (slot_idx, tex_slot) in mat_pass.textures.iter().enumerate() {
        if let Some(tex_ref) = tex_slot {
            if slot_idx == 0
                && spritesheet_combo_enabled(&mat_pass.combos, user_props)
                && let Some(sheet) = load_or_cache_sheet(gpu, assets, tex_ref, stats)
            {
                base_textures.push(Arc::clone(&sheet.pages[0]));
                spritesheet_pages = sheet.pages.clone();
                spritesheet_anim = Some(SpriteSheetAnim {
                    sheet,
                    frame_override: Cell::new(None),
                });
                mat_pass
                    .combos
                    .entry("SPRITESHEET".to_string())
                    .or_insert_with(|| Value::from(1));
                continue;
            }
            base_textures.push(load_or_cache_texture(
                gpu,
                assets,
                tex_ref,
                tex_cache,
                fallback_white,
                max_uncompressed_tex_dim,
                stats,
            ));
        } else {
            base_textures.push(Arc::clone(fallback_white));
        }
    }
    if base_textures.is_empty() {
        base_textures.push(Arc::clone(fallback_white));
    }

    let primary_tex = &base_textures[0];
    let quad_size = if let (Some(w), Some(h)) = (model_def.width, model_def.height)
        && w > 0.0
        && h > 0.0
    {
        [w as f32, h as f32]
    } else if let Some(ref ss) = spritesheet_anim {
        ss.sheet.frame_size
    } else {
        [
            primary_tex.image_size.0.max(1) as f32,
            primary_tex.image_size.1.max(1) as f32,
        ]
    };
    let (x0, x1, y0, y1) = aligned_bounds(quad_size[0], quad_size[1], Some("center"));
    let quad_uv_scale = if spritesheet_anim.is_some() {
        [1.0, 1.0]
    } else {
        primary_tex.uv_scale
    };
    let quad_verts = build_quad_from_bounds(x0, x1, y0, y1, quad_uv_scale);
    let vertex_buffer = gpu.device().create_buffer(&wgpu::BufferDescriptor {
        label: Some(&format!("dyn-tpl-vb-{asset_path}")),
        size: (quad_verts.len() * size_of::<SceneVertex>()) as u64,
        usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    gpu.queue()
        .write_buffer(&vertex_buffer, 0, SceneVertex::slice_as_bytes(&quad_verts));

    let blend = blend_state_from_we(mat_pass.blending.as_deref());
    let depth = make_depth_stencil(has_depth, false, wgpu::CompareFunction::LessEqual);
    let _ = (ortho_w, ortho_h);
    let pass = compile_material_pass(
        gpu,
        assets,
        &format!("dyn-tpl-{asset_path}"),
        &mat_pass,
        base_textures,
        &spritesheet_pages,
        user_props,
        scene_draw_format,
        blend,
        depth,
        PassTarget::SceneOutput,
        None,
        tex_cache,
        fallback_white,
        stats,
    )
    .ok()?;

    Some(DynamicAssetTemplate::Image(Box::new(
        DynamicImageTemplate {
            vertex_buffer,
            quad_size,
            fallback_white: Arc::clone(fallback_white),
            spritesheet: spritesheet_anim,
            pass,
        },
    )))
}

/// Adds to `waiting` the changes of the layers that `ops` will create.
fn keep_changes_of_new_layers(
    ops: &[ScriptLayerOp],
    mut changes: HashMap<String, ScriptLayerChanges>,
    waiting: &mut HashMap<String, ScriptLayerChanges>,
) {
    for op in ops {
        if let ScriptLayerOp::Create { name, .. } = op
            && let Some(newer) = changes.remove(name)
        {
            waiting.entry(name.clone()).or_default().update(newer);
        }
    }
}

/// Applies what scripts changed in the layers. Every other property keeps its current value.
fn apply_layer_mutations(
    nodes: &[SceneNode],
    dynamic_nodes: &mut [DynamicSceneNode],
    cursor_targets: &[CursorTarget],
    changes: &HashMap<String, ScriptLayerChanges>,
) {
    if changes.is_empty() {
        return;
    }
    fn write<T>(target: &mut T, value: Option<T>) {
        if let Some(value) = value {
            *target = value;
        }
    }
    for node in dynamic_nodes {
        let Some(c) = changes.get(node.name()) else {
            continue;
        };
        let angles = c.angles.map(|a| a.map(f32::to_radians));
        match node {
            DynamicSceneNode::Image(di) => {
                write(&mut di.visible, c.visible);
                write(&mut di.origin, c.origin);
                write(&mut di.scale, c.scale);
                write(&mut di.angles, angles);
                write(&mut di.alpha, c.alpha);
                write(&mut di.color, c.color);
                if c.alignment.is_some() {
                    di.pivot = alignment_pivot(c.alignment.as_deref());
                }
            }
            DynamicSceneNode::Particle(dp) => {
                write(&mut dp.visible, c.visible);
                write(&mut dp.layer.origin, c.origin);
                write(&mut dp.layer.scale, c.scale);
                write(&mut dp.layer.angles, angles);
                write(&mut dp.layer.alpha, c.alpha);
                write(&mut dp.layer.color, c.color);
            }
        }
    }

    for node in nodes {
        let layer = node.common();
        let Some(c) = changes.get(layer.name) else {
            continue;
        };
        let scripts = layer.scripts;
        if let Some(visible) = c.visible {
            layer.visible.set(visible);
            if let Some(s) = &scripts.visible {
                s.current.set(visible);
            }
        }
        if let Some(alpha) = c.alpha {
            layer.alpha.set(alpha);
            if let Some(s) = &scripts.alpha {
                s.current.set(alpha);
            }
        }
        if let Some(angles) = c.angles {
            layer.angles.set(angles.map(f32::to_radians));
            if let Some(s) = &scripts.angles {
                s.current.set(angles);
            }
        }
        for (value, cell, script) in [
            (c.color, layer.color, &scripts.color),
            (c.origin, layer.origin, &scripts.origin),
            (c.scale, layer.scale, &scripts.scale),
        ] {
            if let Some(value) = value {
                cell.set(value);
                if let Some(s) = script {
                    s.current.set(value);
                }
            }
        }
        if let Some(text) = &c.text {
            let shown = match node {
                SceneNode::Text(tl) => Some(&tl.runtime_text),
                SceneNode::Image(layer) => layer.text_source.as_ref().map(|(_, text)| text),
                _ => None,
            };
            if let Some(shown) = shown {
                *shown.borrow_mut() = Some(text.clone());
            }
            if let Some(s) = &scripts.text {
                *s.current.borrow_mut() = text.clone();
            }
        }
        if let SceneNode::Image(layer) = node {
            if c.alignment.is_some() {
                let (size, center) = layer.quad;
                let pivot = alignment_pivot(c.alignment.as_deref());
                layer
                    .alignment_shift
                    .set(std::array::from_fn(|i| (pivot[i] - center[i]) * size[i]));
            }
            if let (Some(frame), Some(ss)) = (c.tex_frame, &layer.spritesheet) {
                ss.frame_override.set(Some(frame));
            }
            if let Some(effects) = &c.effects {
                for switched in &layer.switched_effects {
                    if let Some(shown) = effects.get(switched.index) {
                        switched.shown.set(*shown);
                    }
                }
            }
        }
        if let (Some(animations), Some(rig)) = (&c.animations, node.puppet_rig()) {
            rig.set_animations(animations.clone());
        }
    }

    for target in cursor_targets {
        let changes = changes.get(nodes[target.node].common().name);
        if let Some(is_solid) = changes.and_then(|c| c.solid) {
            target.is_solid.set(is_solid);
        }
    }
}

fn ensure_script_engine<'a>(
    e: &'a mut Option<SceneScriptEngine>,
    canvas_size: (u32, u32),
    user_props: &BTreeMap<String, Value>,
    all_objects: &[SceneObject],
) -> Option<&'a mut SceneScriptEngine> {
    if e.is_none() {
        match SceneScriptEngine::new(canvas_size, user_props) {
            Ok(mut se) => {
                se.hold_scripts();
                // Pre-register every named scene object so `thisScene.getLayer(name)` works
                // during both `init()` and `update()` regardless of layer z-order.
                let names: HashMap<u64, &str> = all_objects
                    .iter()
                    .filter_map(|obj| Some((obj.id?, obj.name.as_str())))
                    .collect();
                for obj in all_objects {
                    if obj.name.is_empty() {
                        continue;
                    }
                    let origin = obj
                        .origin
                        .as_ref()
                        .and_then(|d| dynamic_to_vec3(d, user_props))
                        .unwrap_or_else(|| {
                            default_object_origin(obj, canvas_size.0 as f32, canvas_size.1 as f32)
                        });
                    let scale = obj
                        .scale
                        .as_ref()
                        .and_then(|d| dynamic_to_scale(d, user_props))
                        .unwrap_or([1.0, 1.0, 1.0]);
                    let angles = obj
                        .angles
                        .as_ref()
                        .and_then(|d| dynamic_to_vec3(d, user_props))
                        .unwrap_or([0.0, 0.0, 0.0]);
                    let color = obj
                        .color
                        .as_ref()
                        .and_then(|d| dynamic_to_vec3(d, user_props))
                        .unwrap_or([1.0, 1.0, 1.0]);
                    let alpha = obj
                        .alpha
                        .as_ref()
                        .and_then(|d| dynamic_to_f32(d, user_props))
                        .unwrap_or(1.0);
                    let visible = obj
                        .visible
                        .as_ref()
                        .and_then(|d| dynamic_to_bool(d, user_props))
                        .unwrap_or(true);
                    let text = obj
                        .text
                        .as_ref()
                        .and_then(|d| d.resolve_value(user_props))
                        .and_then(|v| match v {
                            Value::String(s) => Some(s),
                            Value::Number(n) => Some(n.to_string()),
                            _ => None,
                        })
                        .unwrap_or_default();
                    let info = ScriptLayerInfo {
                        name: obj.name.clone(),
                        origin,
                        scale,
                        angles: [
                            angles[0].to_degrees(),
                            angles[1].to_degrees(),
                            angles[2].to_degrees(),
                        ],
                        alpha,
                        visible,
                        color,
                        text,
                        tex_frame: None,
                        alignment: obj.alignment.clone(),
                        solid: obj.solid.unwrap_or(true),
                        effects: Some(
                            obj.effects
                                .iter()
                                .map(|effect| {
                                    let name = effect.name.clone().unwrap_or_default();
                                    (name, effect_is_shown(effect, user_props))
                                })
                                .collect(),
                        ),
                    };
                    let parent = obj.parent.and_then(|id| names.get(&id).copied());
                    se.register_layer_snapshot(&info, parent);
                }
                for obj in all_objects {
                    if obj.kind() == SceneObjectKind::Sound && !obj.name.is_empty() {
                        se.set_sound_state(
                            &obj.name,
                            !obj.startsilent.unwrap_or(false),
                            sound_volume(obj, user_props),
                        );
                    }
                }
                se.set_layer_order(all_objects.iter().map(|obj| obj.name.as_str()));
                se.add_timelines(&collect_script_timelines(all_objects));
                *e = Some(se);
            }
            Err(err) => {
                tracing::warn!("Failed to initialize SceneScriptEngine: {err}");
                return None;
            }
        }
    }
    e.as_mut()
}

/// Target of a script that computes a property of `obj`.
fn layer_target<'a>(obj: &'a SceneObject, property: &'a str) -> ScriptTarget<'a> {
    ScriptTarget {
        owner: &obj.name,
        property,
        effect: None,
    }
}

/// Node of an object that draws nothing but has scripts or timelines to run.
#[allow(clippy::too_many_arguments)]
fn build_script_controller(
    engine: &mut Option<SceneScriptEngine>,
    canvas_size: (u32, u32),
    user_props: &BTreeMap<String, Value>,
    all_objects: &[SceneObject],
    obj: &SceneObject,
    initial_visible: bool,
    scripted_timelines: &ScriptedTimelines,
    stats: &mut LoadStats,
) -> SceneNode {
    let vector = |value: &Option<DynamicValue>, default: f32| {
        let value = value.as_ref().and_then(|d| dynamic_to_vec3(d, user_props));
        value.unwrap_or([default; 3])
    };
    let origin = match &obj.origin {
        None if obj.image.is_some() => {
            default_object_origin(obj, canvas_size.0 as f32, canvas_size.1 as f32)
        }
        origin => vector(origin, 0.0),
    };
    let scale = obj
        .scale
        .as_ref()
        .and_then(|d| dynamic_to_scale(d, user_props))
        .unwrap_or([1.0; 3]);
    let angles = vector(&obj.angles, 0.0);
    let color = vector(&obj.color, 1.0);
    let alpha = obj
        .alpha
        .as_ref()
        .and_then(|d| dynamic_to_f32(d, user_props))
        .unwrap_or(1.0);
    let timelines = LayerTimelines::from_object(
        obj,
        &obj.name,
        scripted_timelines,
        initial_visible,
        origin,
        scale,
        angles,
        color,
        alpha,
    );
    let scripts = compile_layer_scripts(
        engine,
        canvas_size,
        user_props,
        all_objects,
        obj,
        initial_visible,
        origin,
        scale,
        angles,
        color,
        alpha,
        "",
        None,
        stats,
    );
    SceneNode::ScriptController(Box::new(PreparedScriptController {
        name: obj.name.clone(),
        parent_transform: Cell::new(Mat4::identity()),
        parallax_depth: parallax_depth_of(obj, user_props),
        visible: Visibility::new(initial_visible),
        origin: Cell::new(origin),
        scale: Cell::new(scale),
        angles: Cell::new(angles),
        color: Cell::new(color),
        alpha: Cell::new(alpha),
        timelines,
        scripts,
    }))
}

#[allow(clippy::too_many_arguments)]
fn compile_layer_scripts(
    engine: &mut Option<SceneScriptEngine>,
    canvas_size: (u32, u32),
    user_props: &BTreeMap<String, Value>,
    all_objects: &[SceneObject],
    obj: &SceneObject,
    initial_visible: bool,
    origin: [f32; 3],
    scale: [f32; 3],
    angles: [f32; 3],
    color: [f32; 3],
    alpha: f32,
    initial_text: &str,
    puppet_rig: Option<&PuppetRig>,
    stats: &mut LoadStats,
) -> LayerScripts {
    let mut out = LayerScripts::default();
    let angles_deg = [
        angles[0].to_degrees(),
        angles[1].to_degrees(),
        angles[2].to_degrees(),
    ];
    let layer_info = ScriptLayerInfo {
        name: obj.name.clone(),
        origin,
        scale,
        angles: angles_deg,
        alpha,
        visible: initial_visible,
        color,
        text: initial_text.to_string(),
        tex_frame: None,
        alignment: obj.alignment.clone(),
        ..Default::default()
    };

    if let Some((src, sp)) = obj.visible.as_ref().and_then(DynamicValue::script_binding)
        && let Some(se) = ensure_script_engine(engine, canvas_size, user_props, all_objects)
    {
        match se.compile_property_of(
            layer_target(obj, "visible"),
            &format!("{}.visible", obj.name),
            src,
            sp,
            user_props,
            &ScriptValue::Bool(initial_visible),
            &layer_info,
        ) {
            Ok((handle, init_val)) => {
                let init_b = matches!(init_val, ScriptValue::Bool(true));
                out.visible = Some(ScriptedBool {
                    handle,
                    current: Cell::new(init_b),
                });
                stats.scripts_loaded += 1;
            }
            Err(err) => tracing::warn!("{err}"),
        }
    }

    if let Some((src, sp)) = obj.alpha.as_ref().and_then(DynamicValue::script_binding)
        && let Some(se) = ensure_script_engine(engine, canvas_size, user_props, all_objects)
    {
        match se.compile_property_of(
            layer_target(obj, "alpha"),
            &format!("{}.alpha", obj.name),
            src,
            sp,
            user_props,
            &ScriptValue::Float(alpha),
            &layer_info,
        ) {
            Ok((handle, init_val)) => {
                let init_f = match init_val {
                    ScriptValue::Float(v) => v,
                    _ => alpha,
                };
                out.alpha = Some(ScriptedF32 {
                    handle,
                    current: Cell::new(init_f),
                });
                stats.scripts_loaded += 1;
            }
            Err(err) => tracing::warn!("{err}"),
        }
    }

    if let Some((src, sp)) = obj.color.as_ref().and_then(DynamicValue::script_binding)
        && let Some(se) = ensure_script_engine(engine, canvas_size, user_props, all_objects)
    {
        match se.compile_property_of(
            layer_target(obj, "color"),
            &format!("{}.color", obj.name),
            src,
            sp,
            user_props,
            &ScriptValue::Vec3(color),
            &layer_info,
        ) {
            Ok((handle, init_val)) => {
                let init_v = match init_val {
                    ScriptValue::Vec3(v) => v,
                    _ => color,
                };
                out.color = Some(ScriptedVec3 {
                    handle,
                    current: Cell::new(init_v),
                });
                stats.scripts_loaded += 1;
            }
            Err(err) => tracing::warn!("{err}"),
        }
    }

    if let Some((src, sp)) = obj.origin.as_ref().and_then(DynamicValue::script_binding)
        && let Some(se) = ensure_script_engine(engine, canvas_size, user_props, all_objects)
    {
        match se.compile_property_of(
            layer_target(obj, "origin"),
            &format!("{}.origin", obj.name),
            src,
            sp,
            user_props,
            &ScriptValue::Vec3(origin),
            &layer_info,
        ) {
            Ok((handle, init_val)) => {
                let init_v = match init_val {
                    ScriptValue::Vec3(v) => v,
                    _ => origin,
                };
                out.origin = Some(ScriptedVec3 {
                    handle,
                    current: Cell::new(init_v),
                });
                stats.scripts_loaded += 1;
            }
            Err(err) => tracing::warn!("{err}"),
        }
    }

    if let Some((src, sp)) = obj.scale.as_ref().and_then(DynamicValue::script_binding)
        && let Some(se) = ensure_script_engine(engine, canvas_size, user_props, all_objects)
    {
        match se.compile_property_of(
            layer_target(obj, "scale"),
            &format!("{}.scale", obj.name),
            src,
            sp,
            user_props,
            &ScriptValue::Vec3(scale),
            &layer_info,
        ) {
            Ok((handle, init_val)) => {
                let init_v = match init_val {
                    ScriptValue::Vec3(v) => v,
                    _ => scale,
                };
                out.scale = Some(ScriptedVec3 {
                    handle,
                    current: Cell::new(init_v),
                });
                stats.scripts_loaded += 1;
            }
            Err(err) => tracing::warn!("{err}"),
        }
    }

    if let Some((src, sp)) = obj.angles.as_ref().and_then(DynamicValue::script_binding)
        && let Some(se) = ensure_script_engine(engine, canvas_size, user_props, all_objects)
    {
        match se.compile_property_of(
            layer_target(obj, "angles"),
            &format!("{}.angles", obj.name),
            src,
            sp,
            user_props,
            &ScriptValue::Vec3(angles_deg),
            &layer_info,
        ) {
            Ok((handle, init_val)) => {
                let init_v = match init_val {
                    ScriptValue::Vec3(v) => v,
                    _ => angles_deg,
                };
                out.angles = Some(ScriptedVec3 {
                    handle,
                    current: Cell::new(init_v),
                });
                stats.scripts_loaded += 1;
            }
            Err(err) => tracing::warn!("{err}"),
        }
    }

    if let Some((src, sp)) = obj.text.as_ref().and_then(DynamicValue::script_binding)
        && let Some(se) = ensure_script_engine(engine, canvas_size, user_props, all_objects)
    {
        match se.compile_property_of(
            layer_target(obj, "text"),
            &format!("{}.text", obj.name),
            src,
            sp,
            user_props,
            &ScriptValue::String(initial_text.to_string()),
            &layer_info,
        ) {
            Ok((handle, init_val)) => {
                let init_s = match init_val {
                    ScriptValue::String(s) => s,
                    _ => initial_text.to_string(),
                };
                out.text = Some(ScriptedString {
                    handle,
                    current: RefCell::new(init_s),
                });
                stats.scripts_loaded += 1;
            }
            Err(err) => tracing::warn!("{err}"),
        }
    }

    if let Some(rig) = puppet_rig {
        for (rig_idx, src_idx) in rig.layer_source_indices().into_iter().enumerate() {
            let Some(anim_obj) = obj.animationlayers.get(src_idx).and_then(Value::as_object) else {
                continue;
            };
            let anim_name = anim_obj
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("anim");
            for key in ["blend", "rate"] {
                let Some(bound) = anim_obj.get(key).and_then(Value::as_object) else {
                    continue;
                };
                let Some(src) = bound.get("script").and_then(Value::as_str) else {
                    continue;
                };
                let base = bound.get("value").and_then(Value::as_f64).unwrap_or(1.0) as f32;
                let Some(se) = ensure_script_engine(engine, canvas_size, user_props, all_objects)
                else {
                    continue;
                };
                match se.compile_property(
                    &format!("{}.{anim_name}.{key}", obj.name),
                    src,
                    bound.get("scriptproperties"),
                    user_props,
                    &ScriptValue::Float(base),
                    &layer_info,
                ) {
                    Ok((handle, init_val)) => {
                        let script = ScriptedF32 {
                            handle,
                            current: Cell::new(match init_val {
                                ScriptValue::Float(v) => v,
                                _ => base,
                            }),
                        };
                        if key == "blend" {
                            out.puppet_blends.push((rig_idx, script));
                        } else {
                            out.puppet_rates.push(ScriptedRate {
                                rig_layer: rig_idx,
                                script,
                                position: Cell::new(None),
                            });
                        }
                        stats.scripts_loaded += 1;
                    }
                    Err(err) => tracing::warn!("{err}"),
                }
            }
        }
    }

    let hidden_effects = obj
        .effects
        .iter()
        .filter(|e| !effect_is_used(e, user_props));
    for pass in hidden_effects.flat_map(|effect| &effect.passes) {
        for (key, raw) in &pass.constantshadervalues {
            if raw.get("script").is_some()
                && let Some(se) = ensure_script_engine(engine, canvas_size, user_props, all_objects)
            {
                out.hidden_constants.extend(ScriptedConstant::compile(
                    se,
                    &obj.name,
                    &obj.name,
                    key,
                    raw,
                    Some(&resolve_maybe_dynamic(raw, user_props)),
                    user_props,
                    &layer_info,
                    stats,
                ));
            }
        }
    }
    out
}

impl SwitchedEffect {
    /// Compiles the script that decides whether `effect` is visible, if it has one. `None` if no
    /// script can change that.
    fn new(
        se: &mut SceneScriptEngine,
        effect: &SceneEffect,
        layer_name: &str,
        layer_info: &ScriptLayerInfo,
        user_props: &BTreeMap<String, Value>,
        stats: &mut LoadStats,
    ) -> Option<Self> {
        let shown = effect_is_shown(effect, user_props);
        let mut compile = |source, script_properties| {
            let scripted = se.add_effect(&layer_info.name, effect.index, shown);
            let owner = effect_owner(&layer_info.name, effect, 0);
            let target = ScriptTarget {
                owner: &owner,
                property: "visible",
                effect: Some(scripted),
            };
            let compiled = se.compile_property_of(
                target,
                &format!("{layer_name}.{}.visible", effect.file),
                source,
                script_properties,
                user_props,
                &ScriptValue::Bool(shown),
                layer_info,
            );
            match compiled {
                Ok((script, _)) => {
                    stats.scripts_loaded += 1;
                    Some((script, scripted))
                }
                Err(err) => {
                    tracing::warn!("{err}");
                    None
                }
            }
        };
        let binding = effect
            .visible
            .as_ref()
            .and_then(DynamicValue::script_binding);
        let script = binding.and_then(|(source, properties)| compile(source, properties));
        (script.is_some() || effect.switched).then(|| Self {
            script,
            index: effect.index,
            shown: Cell::new(shown),
        })
    }
}

/// Whether an effect is shown before any script runs.
fn effect_is_shown(effect: &SceneEffect, user_props: &BTreeMap<String, Value>) -> bool {
    let visible = effect.visible.as_ref();
    visible
        .and_then(|visible| dynamic_to_bool(visible, user_props))
        .unwrap_or(true)
}

/// Numbers the effects of every layer and marks the ones that scripts may show and hide. A script
/// that hides the names it uses is expected to call them by theirs.
fn mark_switched_effects(objects: &mut [SceneObject]) {
    let any_effect = any_script(objects, |source| {
        source.contains("getEffect") && !is_obfuscated(source)
    });
    let named_effects = any_effect || any_script(objects, is_obfuscated);
    for obj in objects {
        for (index, effect) in obj.effects.iter_mut().enumerate() {
            let has_name = effect.name.as_ref().is_some_and(|name| !name.is_empty());
            effect.index = index;
            effect.switched = any_effect || (named_effects && has_name);
        }
    }
}

/// The brightness a layer is drawn with. A solid colour layer is drawn by the `flat` shader, which
/// has no brightness: Wallpaper Engine shows its colour in full even where the object says 0.
fn layer_brightness(shader: Option<&str>, brightness: Option<f32>) -> f32 {
    if shader.is_some_and(|s| s.eq_ignore_ascii_case("flat")) {
        return 1.0;
    }
    brightness.unwrap_or(1.0)
}

/// Whether an effect is drawn, now or when a script shows it.
fn effect_is_used(effect: &SceneEffect, user_props: &BTreeMap<String, Value>) -> bool {
    let is_scripted = effect
        .visible
        .as_ref()
        .is_some_and(DynamicValue::has_script);
    !effect.file.is_empty()
        && (is_scripted || effect.switched || effect_is_shown(effect, user_props))
}

/// Draws the image of a layer to `target` as it is. `blending` is that of the layer when the target
/// is the scene, or `None` to replace what the target holds.
#[allow(clippy::too_many_arguments)]
fn build_layer_copy_pass(
    device: &wgpu::Device,
    layer_name: &str,
    image: Arc<GpuTexture>,
    target: PassTarget,
    format: wgpu::TextureFormat,
    blending: Option<Option<&str>>,
    depth: Option<wgpu::DepthStencilState>,
    fallback_white: &Arc<GpuTexture>,
) -> Result<CompiledPass> {
    let mut combos = BTreeMap::new();
    let alpha_mode = blending.map_or(0, alpha_output_mode_for_blending);
    if alpha_mode != 0 {
        combos.insert("FRAME_ALPHA_OUTPUT_MODE".to_string(), alpha_mode);
    }
    let (vs_meta, fs_meta) =
        translate_we_shader_pair(FALLBACK_SPRITE_VERT_WE, LAYER_COPY_FRAG_WE, &combos, |_| {
            None
        })
        .map_err(|err| RenderError::ShaderCompile(err.to_string()))?;
    build_compiled_pass(
        device,
        &format!("eff-copy-{layer_name}"),
        vs_meta,
        fs_meta,
        vec![image],
        &[],
        BTreeMap::new(),
        Vec::new(),
        Vec::new(),
        format,
        blending.map_or(wgpu::BlendState::REPLACE, blend_state_from_we),
        wgpu::ColorWrites::ALL,
        depth,
        Some("nocull"),
        if blending.is_some() {
            PassGeometry::LayerQuadUnpadded
        } else {
            PassGeometry::NdcQuad
        },
        target,
        Vec::new(),
        fallback_white,
    )
}

/// Textures of a material that do not come from a file: user properties and album covers.
fn user_textures(fields: &BTreeMap<String, Value>) -> &[Value] {
    fields
        .get("usertextures")
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

/// Whether a texture slot shows an album cover: `Some(false)` for the current one and `Some(true)`
/// for the one before. The last of `sources` that sets the slot decides.
fn cover_in_slot(sources: &[&[Value]], slot: usize) -> Option<bool> {
    let texture = sources
        .iter()
        .rev()
        .find_map(|textures| textures.get(slot).filter(|t| !t.is_null()))?;
    match texture.get("name")?.as_str()? {
        "$mediaThumbnail" => Some(false),
        "$mediaPreviousThumbnail" => Some(true),
        _ => None,
    }
}

impl LoadStats {
    fn add_sheet(&mut self, texture: String, sheet: Option<Arc<SpriteSheet>>) {
        match sheet.as_ref().and_then(|sheet| sheet.pages.first()) {
            Some(page) if page.is_bc_compressed => self.bc_textures += 1,
            Some(_) => self.uncompressed_textures += 1,
            None => {}
        }
        self.sheets.insert(texture, sheet);
    }

    /// Texture for a slot that shows an album cover. Until there is one it is `placeholder`, or
    /// white. `aspect` is the shape of the layer.
    fn add_cover_slot(
        &mut self,
        gpu: &GpuContext,
        assets: &SceneAssetSource,
        previous: bool,
        placeholder: Option<&str>,
        aspect: f32,
    ) -> Arc<GpuTexture> {
        // Without the padding of the file, so that covers can take its place in the same quad.
        let image = placeholder
            .and_then(|name| assets.read_texture_bytes(name))
            .and_then(|(_, bytes)| TexFile::from_bytes(&bytes).ok())
            .and_then(|tex| Some((tex.decode_image_to_rgba(0).ok()?, tex.header.flags_raw)));
        let texture = match image {
            Some((image, flags)) => GpuTexture::from_rgba_mipmapped(
                gpu,
                image.width,
                image.height,
                image.pixels,
                flags,
                "cover-placeholder",
            ),
            None => GpuTexture::solid_rgba(gpu, [255; 4], "cover-placeholder"),
        };
        let shown = Arc::new(texture);
        self.cover_slots.push(CoverSlot {
            previous,
            aspect,
            placeholder: Arc::clone(&shown),
            shown: Arc::clone(&shown),
        });
        shown
    }
}

/// Lets the passes of an effect read the image of the layer by themselves while the `effects_before`
/// it, which scripts can hide, are hidden. Nothing has to hand that image on to them then.
fn read_untouched_image(
    device: &wgpu::Device,
    passes_before: &mut [CompiledPass],
    passes: &mut [CompiledPass],
    effects_before: usize,
    input: &Arc<GpuTexture>,
    untouched: &Arc<GpuTexture>,
    fallback_white: &Arc<GpuTexture>,
) {
    let is = |texture: &Arc<GpuTexture>, other| Arc::ptr_eq(texture, other);
    // A pass cannot read what it draws to, and copies are always made from the usual input.
    let needs_input = passes.iter().any(|pass| {
        matches!(&pass.target, PassTarget::Offscreen(target) if is(target, untouched))
            || pass.pre_copies.iter().any(|(from, _)| is(from, input))
    });
    if needs_input {
        return;
    }
    for pass in passes {
        let bound = pass.bind_replacing(device, &pass.textures, input, untouched, fallback_white);
        pass.untouched = Some(UntouchedInput {
            effects_before,
            bound,
            is_copy: false,
        });
    }
    let last = passes_before.last_mut();
    if let Some(copy) = last.filter(|pass| pass.switch.is_some_and(|switch| !switch.when_shown)) {
        let input = copy.untouched.get_or_insert(UntouchedInput {
            effects_before: effects_before - 1,
            bound: None,
            is_copy: true,
        });
        input.is_copy = true;
    }
}

#[allow(clippy::too_many_arguments)]
fn build_layer_effect_passes(
    gpu: &GpuContext,
    assets: &SceneAssetSource,
    layer_name: &str,
    visible_effects: &[&frame_scene::SceneEffect],
    ping_a: &Arc<GpuTexture>,
    ping_b: &Arc<GpuTexture>,
    direct_base_tex: Option<&Arc<GpuTexture>>,
    rt_pool: &mut RenderTargetPool,
    rt_max_dim: u32,
    scene_rt: Option<&Arc<GpuTexture>>,
    layer_rt_size: (u32, u32),
    final_output_target: PassTarget,
    final_output_format: wgpu::TextureFormat,
    scene_depth_stencil: Option<wgpu::DepthStencilState>,
    layer_blending: Option<&str>,
    is_compose: bool,
    final_to_offscreen: bool,
    user_props: &BTreeMap<String, Value>,
    all_objects: &[SceneObject],
    canvas_size: (u32, u32),
    layer_info: &ScriptLayerInfo,
    scripted_timelines: &ScriptedTimelines,
    script_engine: &mut Option<SceneScriptEngine>,
    tex_cache: &mut HashMap<String, Arc<GpuTexture>>,
    fallback_white: &Arc<GpuTexture>,
    max_uncompressed_tex_dim: Option<u32>,
    switched_effects: &mut Vec<SwitchedEffect>,
    stats: &mut LoadStats,
) -> (Vec<CompiledPass>, Arc<GpuTexture>, bool) {
    // Parse all effect definitions upfront so we know which effect is truly the final one.
    let mut parsed_effects: Vec<(&frame_scene::SceneEffect, EffectDefinition)> = Vec::new();
    for &eff in visible_effects {
        let Some(text) = assets.read_text(&eff.file) else {
            stats.effects_skipped.push(format!(
                "{layer_name}: `{}` (effect.json not found)",
                eff.file
            ));
            continue;
        };
        match EffectDefinition::parse_str(&text) {
            Ok(def) if !def.passes.is_empty() => parsed_effects.push((eff, def)),
            Ok(_) => stats
                .effects_skipped
                .push(format!("{layer_name}: `{}` (0 passes)", eff.file)),
            Err(err) => stats
                .effects_skipped
                .push(format!("{layer_name}: `{}` (parse error: {err})", eff.file)),
        }
    }

    if parsed_effects.is_empty() {
        return (Vec::new(), Arc::clone(ping_a), false);
    }

    // Determine whether pass 0 can read directly from its source texture without an extra copy pass:
    // - Non-compose layers with an unpadded `direct_base_tex` sample `direct_base_tex` -> `ping_a`
    //   (always hazard-free because `direct_base_tex` is never a render target).
    // - Multi-effect fullscreen compose layers (`parsed_effects.len() >= 2`) sample `scene_rt` -> `ping_a`
    //   in effect 0, then switch `prev_rt` to `ping_a` before the final effect writes back to `scene_rt`!
    let mut all_passes: Vec<CompiledPass> = Vec::new();
    // Whether scripts can hide every effect so far.
    let mut all_switched = true;
    let (mut prev_rt, mut next_rt, used_direct_input) = if let Some(base_tex) = direct_base_tex {
        (Arc::clone(base_tex), Arc::clone(ping_a), true)
    } else if is_compose
        && parsed_effects.len() >= 2
        && let Some(srt) = scene_rt
    {
        (Arc::clone(srt), Arc::clone(ping_a), true)
    } else {
        (Arc::clone(ping_a), Arc::clone(ping_b), false)
    };
    let spare_rt = Arc::clone(ping_b);
    let untouched_image = Arc::clone(&prev_rt);
    let mut first_direct_swap = used_direct_input;
    let total_effects = parsed_effects.len();

    for (eff_idx, (scene_eff, eff_def)) in parsed_effects.into_iter().enumerate() {
        let is_last_effect = eff_idx + 1 == total_effects;

        // Identify FBOs that carry persistent temporal state across frames (either explicitly marked
        // `unique: true` or read in a pass `bind` before any pass in this effect writes to them,
        // such as `cursorripple`'s `_rt_EightBuffer1` / `_rt_EightBuffer2` simulation ping-pong).
        let mut stateful_fbos: std::collections::HashSet<String> = std::collections::HashSet::new();
        {
            let mut written: std::collections::HashSet<String> = std::collections::HashSet::new();
            for p in &eff_def.passes {
                for b in &p.bind {
                    if !b.name.is_empty() && b.name != "previous" && !written.contains(&b.name) {
                        stateful_fbos.insert(b.name.clone());
                    }
                }
                if let Some(t) = p.target.as_deref()
                    && !t.is_empty()
                {
                    written.insert(t.to_string());
                }
            }
            if !stateful_fbos.is_empty() {
                // Keep all simulation buffers in a stateful effect dedicated so ping-pong never aliases.
                for fbo in &eff_def.fbos {
                    if !fbo.name.is_empty() {
                        stateful_fbos.insert(fbo.name.clone());
                    }
                }
            }
        }
        // Reuse shared named FBOs from `rt_pool` for stateless effects (`slot = 2 + fbo_idx`),
        // and allocate dedicated persistent RTs for stateful effects (`cursorripple`, fluid sim).
        let mut fbo_map: HashMap<String, Arc<GpuTexture>> = HashMap::new();
        for (fbo_idx, fbo) in eff_def.fbos.iter().enumerate() {
            if fbo.name.is_empty() {
                continue;
            }
            let (fw, fh) = if let (Some(width), Some(height)) = (fbo.width, fbo.height) {
                (width.clamp(1, rt_max_dim), height.clamp(1, rt_max_dim))
            } else if let Some(fit) = fbo.fit
                && fit > 0
            {
                let max_side = layer_rt_size.0.max(layer_rt_size.1).max(1) as f32;
                let target_max = fit.min(rt_max_dim) as f32;
                let s = (target_max / max_side).min(1.0);
                (
                    ((layer_rt_size.0 as f32 * s).round() as u32).clamp(1, rt_max_dim),
                    ((layer_rt_size.1 as f32 * s).round() as u32).clamp(1, rt_max_dim),
                )
            } else {
                let div = fbo.scale.unwrap_or(1.0).max(0.25);
                (
                    ((layer_rt_size.0 as f32 / div).round() as u32).clamp(1, rt_max_dim),
                    ((layer_rt_size.1 as f32 / div).round() as u32).clamp(1, rt_max_dim),
                )
            };
            let is_persistent = fbo.unique == Some(true) || stateful_fbos.contains(&fbo.name);
            let repeats = fbo
                .uvs
                .as_deref()
                .is_some_and(|uvs| uvs.eq_ignore_ascii_case("repeat"));
            let rt = if repeats {
                Arc::new(GpuTexture::tile_target(
                    gpu,
                    fw,
                    fh,
                    OFFSCREEN_FORMAT,
                    &format!("rt-tile-{}-{}", layer_name, fbo.name),
                ))
            } else if is_persistent {
                Arc::new(GpuTexture::render_target(
                    gpu,
                    fw,
                    fh,
                    OFFSCREEN_FORMAT,
                    &format!("rt-persist-{}-{}", layer_name, fbo.name),
                ))
            } else {
                rt_pool.get_or_alloc(gpu, (fw, fh), 2 + fbo_idx)
            };
            fbo_map.insert(fbo.name.clone(), rt);
        }

        let mut effect_compiled_passes: Vec<CompiledPass> = Vec::new();
        let mut effect_failed_reason: Option<String> = None;
        let mut effect_wrote_ping_pong = false;
        let mut pending_copy: Option<(Arc<GpuTexture>, Arc<GpuTexture>)> = None;
        let effect_input = Arc::clone(&prev_rt);
        let pass_count = eff_def.passes.len();

        for (pass_idx, pass_spec) in eff_def.passes.iter().enumerate() {
            // Handle `command: "copy"` pass between named FBOs / previous.
            if pass_spec
                .command
                .as_deref()
                .is_some_and(|c| c.eq_ignore_ascii_case("copy"))
            {
                if let (Some(src_name), Some(dst_name)) =
                    (pass_spec.source.as_deref(), pass_spec.target.as_deref())
                {
                    let src = resolve_rt_ref(src_name, &prev_rt, scene_rt, &fbo_map);
                    let dst = resolve_rt_ref(dst_name, &next_rt, scene_rt, &fbo_map);
                    if let (Some(s), Some(d)) = (src, dst) {
                        pending_copy = Some((s, d));
                    }
                }
                continue;
            }

            let Some(mat_path) = pass_spec.material.as_deref() else {
                continue;
            };
            let Some(mat_text) = assets.read_effect_material_text(&scene_eff.file, mat_path) else {
                effect_failed_reason = Some(format!("missing material `{mat_path}`"));
                break;
            };
            let Ok(mat_def) = MaterialDefinition::parse_str(&mat_text) else {
                effect_failed_reason = Some(format!("invalid material JSON `{mat_path}`"));
                break;
            };
            let Some(mat_pass) = mat_def.passes.into_iter().next() else {
                effect_failed_reason = Some(format!("material `{mat_path}` has no passes"));
                break;
            };
            let Some(shader_name) = mat_pass.shader.as_deref() else {
                effect_failed_reason = Some(format!("material `{mat_path}` has no shader"));
                break;
            };
            let Some((vert_src, frag_src)) = assets.read_shader_pair(shader_name) else {
                effect_failed_reason = Some(format!("missing shader `{shader_name}`"));
                break;
            };

            let scene_override = scene_eff.passes.get(pass_idx);

            let user_textures = [
                user_textures(&mat_pass.unknown_fields),
                scene_override.map_or(&[][..], |ov| user_textures(&ov.unknown_fields)),
            ];
            // Merge texture string references: material -> effect pass_spec -> scene_eff override.
            let max_tex_slots = mat_pass
                .textures
                .len()
                .max(pass_spec.textures.len())
                .max(scene_override.map_or(0, |o| o.textures.len()))
                .max(user_textures.iter().map(|t| t.len()).max().unwrap_or(0))
                .max(
                    pass_spec
                        .bind
                        .iter()
                        .filter(|b| b.index < MAX_TEXTURE_SLOTS)
                        .map(|b| b.index + 1)
                        .max()
                        .unwrap_or(0),
                )
                .max(1);
            let mut tex_refs: Vec<Option<String>> = vec![None; max_tex_slots];
            for (i, t) in mat_pass.textures.iter().enumerate() {
                if t.is_some() {
                    tex_refs[i].clone_from(t);
                }
            }
            for (i, t) in pass_spec.textures.iter().enumerate() {
                if t.is_some() {
                    tex_refs[i].clone_from(t);
                }
            }
            if let Some(ov) = scene_override {
                for (i, t) in ov.textures.iter().enumerate() {
                    if t.is_some() {
                        tex_refs[i].clone_from(t);
                    }
                }
            }

            // Inspect shader sampler annotations (`combo`, `default`) before compiling.
            let sampler_annots = extract_sampler_annotations(&vert_src, &frag_src);
            let needed_slots = sampler_annots
                .iter()
                .filter(|a| a.slot < MAX_TEXTURE_SLOTS)
                .map(|a| a.slot + 1)
                .max()
                .unwrap_or(0)
                .max(tex_refs.len());
            if tex_refs.len() < needed_slots {
                tex_refs.resize(needed_slots, None);
            }

            // Build merged combos.
            let mut combos: BTreeMap<String, i64> = BTreeMap::new();
            for (k, v) in &mat_pass.combos {
                combos.insert(k.clone(), json_to_combo_i64(v, user_props));
            }
            for (k, v) in &pass_spec.combos {
                combos.insert(k.clone(), json_to_combo_i64(v, user_props));
            }
            if let Some(ov) = scene_override {
                for (k, v) in &ov.combos {
                    combos.insert(k.clone(), json_to_combo_i64(v, user_props));
                }
            }

            // Resolve every texture slot into a concrete `Arc<GpuTexture>` (RT or static `.tex`).
            let mut resolved_textures: Vec<Arc<GpuTexture>> =
                vec![Arc::clone(fallback_white); tex_refs.len()];
            let mut slot_is_bound: Vec<bool> = vec![false; tex_refs.len()];

            // First, bind static texture refs / `_rt_*` refs from `tex_refs`.
            for (slot, opt_ref) in tex_refs.iter().enumerate() {
                if let Some(previous) = cover_in_slot(&user_textures, slot) {
                    let default = sampler_annots.iter().find(|a| a.slot == slot);
                    let placeholder = opt_ref
                        .as_deref()
                        .or_else(|| default?.default_texture.as_deref());
                    let aspect = layer_rt_size.0 as f32 / layer_rt_size.1.max(1) as f32;
                    resolved_textures[slot] =
                        stats.add_cover_slot(gpu, assets, previous, placeholder, aspect);
                    slot_is_bound[slot] = true;
                } else if let Some(tref) = opt_ref {
                    if let Some(rt) = resolve_rt_ref(tref, &prev_rt, scene_rt, &fbo_map) {
                        resolved_textures[slot] = rt;
                        slot_is_bound[slot] = true;
                    } else if let Some(gpu_tex) = try_load_or_cache_texture(
                        gpu,
                        assets,
                        tref,
                        tex_cache,
                        max_uncompressed_tex_dim,
                        stats,
                    ) {
                        resolved_textures[slot] = gpu_tex;
                        slot_is_bound[slot] = true;
                    } else if tref.starts_with(COMPOSITE_KEY_PREFIX) {
                        // The source layer could not be prepared: blend with this layer itself.
                        resolved_textures[slot] = Arc::clone(&prev_rt);
                        slot_is_bound[slot] = true;
                    }
                }
            }

            // Next, apply explicit `pass_spec.bind` entries (e.g. `previous` -> slot 0/1, `_rt_*`).
            for b in &pass_spec.bind {
                if b.index >= MAX_TEXTURE_SLOTS {
                    continue;
                }
                if b.index >= resolved_textures.len() {
                    resolved_textures.resize(b.index + 1, Arc::clone(fallback_white));
                    slot_is_bound.resize(b.index + 1, false);
                }
                if let Some(rt) = resolve_rt_ref(&b.name, &prev_rt, scene_rt, &fbo_map) {
                    resolved_textures[b.index] = rt;
                    slot_is_bound[b.index] = true;
                }
            }

            // Default slot 0 to `prev_rt` if nothing was bound to slot 0 yet (standard WE single-pass effects).
            if !slot_is_bound.is_empty() && !slot_is_bound[0] {
                resolved_textures[0] = Arc::clone(&prev_rt);
                slot_is_bound[0] = true;
            }

            // Fill remaining unbound slots from inline shader `"default"` texture annotations
            // (e.g. `util/noise`, `util/clouds_256`, `_rt_FullFrameBuffer`) and activate `"combo"` flags.
            // Note: fallback placeholder textures (`util/white`, `util/black`) do NOT activate
            // optional feature combos (such as `OPACITYMASK` or `MASK`) when the material/scene
            // pass did not bind a real texture to that slot.
            for annot in &sampler_annots {
                let slot = annot.slot;
                let was_explicitly_bound = slot < slot_is_bound.len() && slot_is_bound[slot];
                let mut bound_from_rt = false;
                if slot < slot_is_bound.len()
                    && !slot_is_bound[slot]
                    && let Some(def_tex) = annot.default_texture.as_deref()
                {
                    if let Some(rt) = resolve_rt_ref(def_tex, &prev_rt, scene_rt, &fbo_map) {
                        resolved_textures[slot] = rt;
                        slot_is_bound[slot] = true;
                        bound_from_rt = true;
                    } else if let Some(gpu_tex) = try_load_or_cache_texture(
                        gpu,
                        assets,
                        def_tex,
                        tex_cache,
                        max_uncompressed_tex_dim,
                        stats,
                    ) {
                        resolved_textures[slot] = gpu_tex;
                        slot_is_bound[slot] = true;
                    }
                }
                if let Some(combo_key) = &annot.combo_name {
                    let is_bound = was_explicitly_bound || bound_from_rt;
                    combos
                        .entry(combo_key.clone())
                        .or_insert(i64::from(is_bound));
                }
            }

            // Disable `COPYBG` unless `scene_rt` is available.
            if scene_rt.is_none() {
                combos.insert("COPYBG".to_string(), 0);
            }

            // Merge `usershadervalues` and `constantshadervalues` (resolving DynamicValue objects
            // against `user_props` and compiling any inline `constantshadervalues.*.script` SceneScripts).
            let mut constants: BTreeMap<String, Value> = BTreeMap::new();
            apply_user_shader_values(&mat_pass.usershadervalues, user_props, &mut constants);
            let mut raw_constants: BTreeMap<String, Value> = BTreeMap::new();
            for source in [
                Some(&mat_pass.constantshadervalues),
                Some(&pass_spec.constantshadervalues),
                scene_override.map(|ov| &ov.constantshadervalues),
            ]
            .into_iter()
            .flatten()
            {
                for (k, v) in source {
                    constants.insert(k.clone(), resolve_maybe_dynamic(v, user_props));
                    raw_constants.insert(k.clone(), v.clone());
                }
            }
            let owner = effect_owner(&layer_info.name, scene_eff, pass_idx);
            let animated_constants =
                animated_constants_of(&raw_constants, &owner, scripted_timelines, user_props);
            let mut scripted_constants: Vec<ScriptedConstant> = Vec::new();
            for (k, raw_v) in &raw_constants {
                if raw_v.get("script").and_then(Value::as_str).is_some()
                    && let Some(se) =
                        ensure_script_engine(script_engine, canvas_size, user_props, all_objects)
                {
                    scripted_constants.extend(ScriptedConstant::compile(
                        se,
                        &owner,
                        &format!("{layer_name}.{shader_name}"),
                        k,
                        raw_v,
                        constants.get(k),
                        user_props,
                        layer_info,
                        stats,
                    ));
                }
            }

            let is_last_pass_of_effect = pass_idx + 1 == pass_count;
            let composites_to_scene = pass_spec.target.is_none()
                && is_last_effect
                && is_last_pass_of_effect
                && !final_to_offscreen
                && !is_compose;
            if composites_to_scene {
                let alpha_mode = alpha_output_mode_for_blending(layer_blending);
                if alpha_mode != 0 {
                    combos.insert("FRAME_ALPHA_OUTPUT_MODE".to_string(), alpha_mode);
                }
            }

            let combos_used = combos.clone();
            // Translate the effect shader pair via `naga`.
            let (vs_meta, fs_meta) =
                match translate_we_shader_pair(&vert_src, &frag_src, &combos, |inc| {
                    assets.read_shader_include(inc)
                }) {
                    Ok((vs, fs)) => {
                        let varyings_ok = fs
                            .varying_locations
                            .keys()
                            .all(|k| vs.varying_locations.contains_key(k));
                        if !varyings_ok {
                            effect_failed_reason =
                                Some(format!("unmatched FS varyings in `{shader_name}`"));
                            break;
                        }
                        (vs, fs)
                    }
                    Err(err) => {
                        effect_failed_reason = Some(format!("shader `{shader_name}`: {err}"));
                        break;
                    }
                };

            // Decide output target, format, blend state, and geometry.
            let (pass_target, pass_format, pass_blend) = if let Some(target_name) =
                pass_spec.target.as_deref()
            {
                let Some(fbo_rt) = resolve_rt_ref(target_name, &next_rt, scene_rt, &fbo_map) else {
                    effect_failed_reason = Some(format!("unknown FBO target `{target_name}`"));
                    break;
                };
                (
                    PassTarget::Offscreen(fbo_rt),
                    OFFSCREEN_FORMAT,
                    wgpu::BlendState::REPLACE,
                )
            } else if is_last_effect && is_last_pass_of_effect && !final_to_offscreen {
                let blend = scene_write_blend(is_compose, layer_blending);
                (final_output_target.clone(), final_output_format, blend)
            } else {
                effect_wrote_ping_pong = true;
                (
                    PassTarget::Offscreen(Arc::clone(&next_rt)),
                    OFFSCREEN_FORMAT,
                    wgpu::BlendState::REPLACE,
                )
            };

            let geometry = if pass_spec.target.is_some() || !vert_uses_mvp_in_main(&vert_src) {
                PassGeometry::NdcQuad
            } else if eff_idx == 0 && pass_idx == 0 && used_direct_input && !is_compose {
                PassGeometry::LayerQuad
            } else {
                // Any effect pass reading from an offscreen RT (`ping_a`/`ping_b`/`scene_rt`) must
                // use unpadded `[0..1]` UVs so non-power-of-two `.tex` padding (`uv_scale`) is
                // never compounded across multi-pass effect chains.
                PassGeometry::LayerQuadUnpadded
            };

            let mut pass_pre_copies: Vec<(Arc<GpuTexture>, Arc<GpuTexture>)> =
                pending_copy.take().into_iter().collect();
            // Prevent wgpu read-write texture usage hazards (`RESOURCE` + `COLOR_TARGET` in the
            // same render pass, e.g. a final effect pass writing into `scene-full-framebuffer`
            // while sampling `_rt_FullFrameBuffer`): copy the target into a scratch RT first.
            let target_rt_opt: Option<Arc<GpuTexture>> = match &pass_target {
                PassTarget::SceneOutput => scene_rt.cloned(),
                PassTarget::Offscreen(rt) => Some(Arc::clone(rt)),
                PassTarget::FinalSwapchain => None,
            };
            if let Some(target_rt) = target_rt_opt
                && resolved_textures.iter().any(|t| Arc::ptr_eq(t, &target_rt))
            {
                let mut snap = None;
                for slot in 0..32usize {
                    let cand = rt_pool.get_or_alloc(gpu, TargetSize::of(&target_rt), slot);
                    if !Arc::ptr_eq(&cand, &target_rt)
                        && !resolved_textures.iter().any(|t| Arc::ptr_eq(t, &cand))
                    {
                        snap = Some(cand);
                        break;
                    }
                }
                if let Some(snap_rt) = snap {
                    for tex in &mut resolved_textures {
                        if Arc::ptr_eq(tex, &target_rt) {
                            *tex = Arc::clone(&snap_rt);
                        }
                    }
                    pass_pre_copies.push((target_rt, snap_rt));
                }
            }

            let pass_depth = if matches!(pass_target, PassTarget::SceneOutput) {
                scene_depth_stencil.clone()
            } else {
                None
            };
            let compiled = match build_compiled_pass(
                gpu.device(),
                &format!("eff-{layer_name}-{shader_name}"),
                vs_meta,
                fs_meta,
                resolved_textures,
                &[],
                constants,
                scripted_constants,
                animated_constants,
                pass_format,
                pass_blend,
                wgpu::ColorWrites::ALL,
                pass_depth,
                // 2D image/compose layers can be horizontally or vertically mirrored via negative
                // `scale` (e.g. `scale.x < 0`), flipping triangle winding — never backface-cull them.
                Some("nocull"),
                geometry,
                pass_target,
                pass_pre_copies,
                fallback_white,
            ) {
                Ok(c) => c,
                Err(err) => {
                    effect_failed_reason = Some(format!("wgpu pipeline `{shader_name}`: {err}"));
                    break;
                }
            };
            // A pass that writes somewhere else matters only if it reads the image of the layer.
            let reach = if pass_spec.target.is_none() {
                effect_reach(shader_name, &combos_used, &compiled, layer_rt_size)
            } else {
                let reads_layer = compiled
                    .textures
                    .iter()
                    .any(|tex| Arc::ptr_eq(tex, &prev_rt) || Arc::ptr_eq(tex, &next_rt));
                (!reads_layer).then_some(0.0)
            };
            effect_compiled_passes.push(CompiledPass {
                reach,
                is_effect: true,
                ..compiled
            });
        }

        if let Some(reason) = effect_failed_reason {
            stats
                .effects_skipped
                .push(format!("{layer_name}: `{}` ({reason})", scene_eff.file));
            continue;
        }

        if !effect_compiled_passes.is_empty() {
            stats.effects_loaded += 1;
            stats.effect_passes_compiled += effect_compiled_passes.len();
            stats.we_shaders_compiled += effect_compiled_passes.len();
            let has_script = scene_eff
                .visible
                .as_ref()
                .is_some_and(DynamicValue::has_script);
            let effects_before = switched_effects.len();
            let previous_input = Arc::clone(&effect_input);
            if (has_script || scene_eff.switched)
                && let Some(se) =
                    ensure_script_engine(script_engine, canvas_size, user_props, all_objects)
                && let Some(switched) =
                    SwitchedEffect::new(se, scene_eff, layer_name, layer_info, user_props, stats)
            {
                let effect = switched_effects.len();
                switched_effects.push(switched);
                let draws_result = effect_compiled_passes
                    .iter()
                    .any(|pass| !matches!(pass.target, PassTarget::Offscreen(_)));
                for pass in &mut effect_compiled_passes {
                    pass.switch = Some(PassSwitch {
                        effect,
                        when_shown: true,
                    });
                }
                // While the effect is hidden its input goes on untouched. The scene itself needs
                // no copy.
                let copy = if draws_result {
                    (!scene_rt.is_some_and(|scene| Arc::ptr_eq(scene, &effect_input))).then(|| {
                        let depth = matches!(final_output_target, PassTarget::SceneOutput)
                            .then(|| scene_depth_stencil.clone())
                            .flatten();
                        let blending = if is_compose {
                            None
                        } else {
                            Some(layer_blending)
                        };
                        let target = final_output_target.clone();
                        (target, final_output_format, blending, depth)
                    })
                } else {
                    effect_wrote_ping_pong.then(|| {
                        let target = PassTarget::Offscreen(Arc::clone(&next_rt));
                        (target, OFFSCREEN_FORMAT, None, None)
                    })
                };
                if let Some((target, format, blending, depth)) = copy
                    && let Ok(mut pass) = build_layer_copy_pass(
                        gpu.device(),
                        layer_name,
                        effect_input,
                        target,
                        format,
                        blending,
                        depth,
                        fallback_white,
                    )
                {
                    pass.switch = Some(PassSwitch {
                        effect,
                        when_shown: false,
                    });
                    pass.reach = Some(0.0);
                    effect_compiled_passes.push(pass);
                }
            }
            if all_switched && effects_before > 0 {
                read_untouched_image(
                    gpu.device(),
                    &mut all_passes,
                    &mut effect_compiled_passes,
                    effects_before,
                    &previous_input,
                    &untouched_image,
                    fallback_white,
                );
            }
            all_switched &= switched_effects.len() > effects_before;
            all_passes.append(&mut effect_compiled_passes);
            if effect_wrote_ping_pong {
                if first_direct_swap {
                    prev_rt = Arc::clone(&next_rt);
                    next_rt = Arc::clone(&spare_rt);
                    first_direct_swap = false;
                } else {
                    std::mem::swap(&mut prev_rt, &mut next_rt);
                }
            }
        }
    }

    // Safety guarantee: if a later effect failed after an earlier effect wrote to `prev_rt`
    // (ping-pong), ensure the last pass actually writes to `SceneOutput` (unless caller
    // requested `final_to_offscreen` for a downstream puppet mesh pass)!
    if !final_to_offscreen
        && let Some(last) = all_passes.last()
        && matches!(last.target, PassTarget::Offscreen(_))
    {
        // Append a lightweight passthrough sprite draw from `prev_rt` -> `SceneOutput`.
        let mut passthrough_combos = BTreeMap::new();
        if !is_compose {
            let alpha_mode = alpha_output_mode_for_blending(layer_blending);
            if alpha_mode != 0 {
                passthrough_combos.insert("FRAME_ALPHA_OUTPUT_MODE".to_string(), alpha_mode);
            }
        }
        if let Ok((vs_meta, fs_meta)) = translate_we_shader_pair(
            FALLBACK_SPRITE_VERT_WE,
            FALLBACK_SPRITE_FRAG_WE,
            &passthrough_combos,
            |_| None,
        ) {
            let blend = scene_write_blend(is_compose, layer_blending);
            let final_depth = if matches!(final_output_target, PassTarget::SceneOutput) {
                scene_depth_stencil.clone()
            } else {
                None
            };
            if let Ok(passthrough) = build_compiled_pass(
                gpu.device(),
                &format!("eff-final-{layer_name}"),
                vs_meta,
                fs_meta,
                vec![Arc::clone(&prev_rt)],
                &[],
                BTreeMap::new(),
                Vec::new(),
                Vec::new(),
                final_output_format,
                blend,
                wgpu::ColorWrites::ALL,
                final_depth,
                Some("nocull"),
                if is_compose {
                    PassGeometry::NdcQuad
                } else {
                    PassGeometry::LayerQuad
                },
                final_output_target,
                Vec::new(),
                fallback_white,
            ) {
                all_passes.push(passthrough);
            }
        }
    }

    (all_passes, prev_rt, used_direct_input)
}

fn make_depth_stencil(
    enabled: bool,
    write: bool,
    compare: wgpu::CompareFunction,
) -> Option<wgpu::DepthStencilState> {
    if !enabled {
        return None;
    }
    Some(wgpu::DepthStencilState {
        format: DEPTH_FORMAT,
        depth_write_enabled: Some(write),
        depth_compare: Some(compare),
        stencil: wgpu::StencilState::default(),
        bias: wgpu::DepthBiasState::default(),
    })
}

#[allow(clippy::too_many_arguments)]
fn compile_model3d_submesh_pass(
    gpu: &GpuContext,
    assets: &SceneAssetSource,
    label: &str,
    mat_pass: &MaterialPass,
    sub_textures: Vec<Arc<GpuTexture>>,
    user_props: &BTreeMap<String, Value>,
    all_objects: &[SceneObject],
    canvas_size: (u32, u32),
    layer_info: &ScriptLayerInfo,
    script_engine: &mut Option<SceneScriptEngine>,
    target_format: wgpu::TextureFormat,
    has_depth: bool,
    fog_distance_enabled: bool,
    shadow_map_enabled: bool,
    ssao_enabled: bool,
    rig: Option<&PuppetRig>,
    fallback_white: &Arc<GpuTexture>,
    stats: &mut LoadStats,
) -> Result<CompiledPass> {
    let mut combos: BTreeMap<String, i64> = BTreeMap::new();
    for (k, v) in &mat_pass.combos {
        combos.insert(k.to_ascii_uppercase(), json_to_combo_i64(v, user_props));
    }
    // Enable direct PBR lighting on 3D meshes unless explicitly disabled by the material.
    combos.entry("LIGHTING".to_string()).or_insert(1);
    combos.insert("REFLECTION".to_string(), 0);
    combos.insert("SCENESSAO".to_string(), i64::from(ssao_enabled));
    combos.insert("SOFTBLENDING".to_string(), 0);
    combos.insert("LIGHTS_SHADOW_MAPPING".to_string(), 0);
    combos.insert("LIGHTS_SHADOW_MAPPING_QUALITY".to_string(), 0);
    if shadow_map_enabled {
        combos.insert("FRAME_SHADOW_MAP".to_string(), 1);
    }
    combos.insert("LIGHTS_COOKIE".to_string(), 0);
    combos.insert("MORPHING".to_string(), 0);
    combos.insert("BLENDMODE".to_string(), 0);

    // Activate normal mapping & PBR component masks when the corresponding texture slots are bound
    // on modern `generic4`/`generic3`/`generic2` materials. Legacy `generic` explicitly declares its
    // own `NORMALMAP`/`LIGHTMAP` combos (where slot 1 can be a lightmap instead of a normalmap).
    let is_legacy_generic = mat_pass
        .shader
        .as_deref()
        .is_some_and(|s| s.eq_ignore_ascii_case("generic"));
    let has_lightmap = combos.get("LIGHTMAP").copied().unwrap_or(0) != 0;
    if !is_legacy_generic && !has_lightmap {
        if mat_pass
            .textures
            .get(1)
            .and_then(|t| t.as_deref())
            .is_some()
        {
            combos.entry("NORMALMAP".to_string()).or_insert(1);
        }
        if mat_pass
            .textures
            .get(2)
            .and_then(|t| t.as_deref())
            .is_some()
        {
            combos.entry("PBRMASKS".to_string()).or_insert(1);
            if mat_pass.constantshadervalues.contains_key("emissivecolor")
                || mat_pass
                    .constantshadervalues
                    .contains_key("emissivebrightness")
            {
                combos.entry("EMISSIVE_MAP".to_string()).or_insert(1);
            }
        }
    }
    for (slot, tex) in sub_textures.iter().enumerate() {
        combos
            .entry(format!("TEX{slot}FORMAT"))
            .or_insert(i64::from(tex.we_format_id));
    }
    if fog_distance_enabled && combos.get("FOG").copied().unwrap_or(1) != 0 {
        combos.entry("FOG_DIST".to_string()).or_insert(1);
    }
    if let Some(r) = rig {
        combos.insert("SKINNING".to_string(), 1);
        combos.insert("BONECOUNT".to_string(), r.bone_count() as i64);
    }

    let mut constants = BTreeMap::new();
    apply_user_shader_values(&mat_pass.usershadervalues, user_props, &mut constants);
    let not_scripted = ScriptedTimelines::default();
    let animated_constants = animated_constants_of(
        &mat_pass.constantshadervalues,
        "",
        &not_scripted,
        user_props,
    );
    let mut scripted_constants: Vec<ScriptedConstant> = Vec::new();
    let shader_label = mat_pass.shader.as_deref().unwrap_or("generic4");
    for (k, v) in &mat_pass.constantshadervalues {
        let resolved = resolve_maybe_dynamic(v, user_props);
        if v.get("script").and_then(Value::as_str).is_some()
            && let Some(se) =
                ensure_script_engine(script_engine, canvas_size, user_props, all_objects)
        {
            scripted_constants.extend(ScriptedConstant::compile(
                se,
                "",
                &format!("{label}.{shader_label}"),
                k,
                v,
                Some(&resolved),
                user_props,
                layer_info,
                stats,
            ));
        }
        constants.insert(k.clone(), resolved);
    }

    let (vs_meta, fs_meta, used_we) = if let Some(shader_name) = mat_pass.shader.as_deref()
        && let Some((vert_src, frag_src)) = assets.read_shader_pair(shader_name)
    {
        match translate_we_shader_pair(&vert_src, &frag_src, &combos, |inc| {
            assets.read_shader_include(inc)
        }) {
            Ok((vs, fs))
                if fs
                    .varying_locations
                    .keys()
                    .all(|k| vs.varying_locations.contains_key(k)) =>
            {
                (vs, fs, true)
            }
            Ok(_) => {
                tracing::warn!(
                    shader = %shader_name,
                    "3D WE shader pair had unmatched FS varyings; using lit 3D fallback"
                );
                let (vs, fs) = translate_we_shader_pair(
                    FALLBACK_MODEL3D_VERT_WE,
                    FALLBACK_MODEL3D_FRAG_WE,
                    &combos,
                    |_| None,
                )
                .map_err(|e| RenderError::ShaderCompile(format!("3D fallback failed: {e}")))?;
                (vs, fs, false)
            }
            Err(err) => {
                tracing::warn!(
                    shader = %shader_name,
                    error = %err,
                    "3D WE shader translation failed; using lit 3D fallback"
                );
                let (vs, fs) = translate_we_shader_pair(
                    FALLBACK_MODEL3D_VERT_WE,
                    FALLBACK_MODEL3D_FRAG_WE,
                    &combos,
                    |_| None,
                )
                .map_err(|e| RenderError::ShaderCompile(format!("3D fallback failed: {e}")))?;
                (vs, fs, false)
            }
        }
    } else {
        let (vs, fs) = translate_we_shader_pair(
            FALLBACK_MODEL3D_VERT_WE,
            FALLBACK_MODEL3D_FRAG_WE,
            &combos,
            |_| None,
        )
        .map_err(|e| RenderError::ShaderCompile(format!("3D fallback failed: {e}")))?;
        (vs, fs, false)
    };
    if used_we {
        stats.we_shaders_compiled += 1;
    } else {
        stats.fallback_shaders_used += 1;
    }

    let blending_lc = mat_pass
        .blending
        .as_deref()
        .unwrap_or("normal")
        .to_ascii_lowercase();
    let opaque_preserve_alpha = wgpu::BlendState {
        color: wgpu::BlendComponent::REPLACE,
        alpha: wgpu::BlendComponent {
            src_factor: wgpu::BlendFactor::Zero,
            dst_factor: wgpu::BlendFactor::One,
            operation: wgpu::BlendOperation::Add,
        },
    };
    let blend = match blending_lc.as_str() {
        // In Wallpaper Engine 3D materials, omitted or `"normal"` blending is OPAQUE (alpha often
        // stores roughness/detail/specular masks such as `DETAILINALPHA=1` in `arsenal`). Only
        // explicit `"translucent"`, `"additive"`, `"screen"`, etc. alpha-blend.
        "normal" | "opaque" | "none" => opaque_preserve_alpha,
        other => blend_state_from_we(Some(other)),
    };
    let depth_compare = match mat_pass.depthtest.as_deref() {
        Some("disabled") => wgpu::CompareFunction::Always,
        _ => wgpu::CompareFunction::LessEqual,
    };
    let depth_write = if matches!(blending_lc.as_str(), "translucent" | "additive") {
        false
    } else {
        match mat_pass.depthwrite.as_deref() {
            Some("disabled") => false,
            Some("enabled") => true,
            _ => matches!(blending_lc.as_str(), "normal" | "opaque" | "none"),
        }
    };
    let cull_str = mat_pass.cullmode.as_deref().or(Some("normal"));
    let write_mask = if mat_pass
        .alphawriting
        .as_deref()
        .is_some_and(|s| s.eq_ignore_ascii_case("disabled"))
    {
        wgpu::ColorWrites::COLOR
    } else {
        wgpu::ColorWrites::ALL
    };

    build_compiled_pass(
        gpu.device(),
        label,
        vs_meta,
        fs_meta,
        sub_textures,
        &[],
        constants,
        scripted_constants,
        animated_constants,
        target_format,
        blend,
        write_mask,
        make_depth_stencil(has_depth, depth_write, depth_compare),
        cull_str,
        PassGeometry::PuppetMesh,
        PassTarget::SceneOutput,
        Vec::new(),
        fallback_white,
    )
}

#[allow(clippy::too_many_arguments)]
fn compile_material_pass(
    gpu: &GpuContext,
    assets: &SceneAssetSource,
    label: &str,
    mat_pass: &MaterialPass,
    layer_textures: Vec<Arc<GpuTexture>>,
    spritesheet_pages: &[Arc<GpuTexture>],
    user_props: &BTreeMap<String, Value>,
    target_format: wgpu::TextureFormat,
    blend: wgpu::BlendState,
    depth_stencil: Option<wgpu::DepthStencilState>,
    pass_target: PassTarget,
    geometry_override: Option<PassGeometry>,
    _tex_cache: &mut HashMap<String, Arc<GpuTexture>>,
    fallback_white: &Arc<GpuTexture>,
    stats: &mut LoadStats,
) -> Result<CompiledPass> {
    let is_offscreen = matches!(pass_target, PassTarget::Offscreen(_));
    let (vs_meta, fs_meta, used_we_shader, uses_mvp) =
        compile_pass_shader_pair(mat_pass, assets, user_props, &layer_textures, is_offscreen)?;
    if used_we_shader {
        stats.we_shaders_compiled += 1;
    } else {
        stats.fallback_shaders_used += 1;
    }

    let mut constants = BTreeMap::new();
    apply_user_shader_values(&mat_pass.usershadervalues, user_props, &mut constants);
    for (k, v) in &mat_pass.constantshadervalues {
        constants.insert(k.clone(), resolve_maybe_dynamic(v, user_props));
    }
    let animated_constants = animated_constants_of(
        &mat_pass.constantshadervalues,
        "",
        &ScriptedTimelines::default(),
        user_props,
    );

    let geometry = geometry_override.unwrap_or(if uses_mvp {
        PassGeometry::LayerQuad
    } else {
        PassGeometry::NdcQuad
    });

    let write_mask = if mat_pass
        .alphawriting
        .as_deref()
        .is_some_and(|s| s.eq_ignore_ascii_case("disabled"))
    {
        wgpu::ColorWrites::COLOR
    } else {
        wgpu::ColorWrites::ALL
    };

    build_compiled_pass(
        gpu.device(),
        label,
        vs_meta,
        fs_meta,
        layer_textures,
        spritesheet_pages,
        constants,
        Vec::new(),
        animated_constants,
        target_format,
        blend,
        write_mask,
        depth_stencil,
        mat_pass.cullmode.as_deref(),
        geometry,
        pass_target,
        Vec::new(),
        fallback_white,
    )
}

/// Applies WE `materials/*.json` `usershadervalues` (`{ "<user_prop_key>": "<shader_material_key>" }`).
/// Falls back to checking reversed keys if a community material stored `{ "<mat_key>": "<prop_key>" }`.
fn apply_user_shader_values(
    usershadervalues: &BTreeMap<String, String>,
    user_props: &BTreeMap<String, Value>,
    constants: &mut BTreeMap<String, Value>,
) {
    for (k, v) in usershadervalues {
        if let Some(val) = user_props.get(k) {
            constants.insert(v.clone(), val.clone());
        } else if let Some(val) = user_props.get(v) {
            constants.insert(k.clone(), val.clone());
        }
    }
}

/// Everything that makes one pass's pipeline differ from another's: both shaders, then the
/// fixed-function state.
type PipelineKey = (String, String, String);

#[derive(Clone)]
struct BuiltPipeline {
    pipeline: wgpu::RenderPipeline,
    vs_layout: wgpu::BindGroupLayout,
    fs_layout: wgpu::BindGroupLayout,
}

thread_local! {
    static LOAD_PIPELINES: RefCell<Option<HashMap<PipelineKey, BuiltPipeline>>> =
        const { RefCell::new(None) };
}

/// While this lives, identical passes built on this thread share one pipeline. Scenes often put
/// the same effect on dozens of layers, and every compiled copy holds driver and compiler memory
/// for as long as the wallpaper runs. It ends with the load, so nothing outlives its device.
struct SharedPipelines;

impl SharedPipelines {
    fn begin() -> Self {
        LOAD_PIPELINES.set(Some(HashMap::new()));
        Self
    }
}

impl Drop for SharedPipelines {
    fn drop(&mut self) {
        LOAD_PIPELINES.set(None);
    }
}

#[allow(clippy::too_many_arguments)]
fn build_compiled_pass(
    device: &wgpu::Device,
    label: &str,
    vs_meta: TranslatedShader,
    fs_meta: TranslatedShader,
    textures: Vec<Arc<GpuTexture>>,
    spritesheet_pages: &[Arc<GpuTexture>],
    constants: BTreeMap<String, Value>,
    scripted_constants: Vec<ScriptedConstant>,
    animated_constants: Vec<AnimatedConstant>,
    target_format: wgpu::TextureFormat,
    blend: wgpu::BlendState,
    write_mask: wgpu::ColorWrites,
    depth_stencil: Option<wgpu::DepthStencilState>,
    cullmode: Option<&str>,
    geometry: PassGeometry,
    target: PassTarget,
    pre_copies: Vec<(Arc<GpuTexture>, Arc<GpuTexture>)>,
    fallback_white: &Arc<GpuTexture>,
) -> Result<CompiledPass> {
    let cull_mode = match cullmode {
        Some("normal") => Some(wgpu::Face::Back),
        _ => None,
    };
    let key: PipelineKey = (
        vs_meta.wgsl.clone(),
        fs_meta.wgsl.clone(),
        format!(
            "{target_format:?} {blend:?} {write_mask:?} {depth_stencil:?} {cull_mode:?} {:?}",
            vs_meta.attribute_locations
        ),
    );
    let shared = LOAD_PIPELINES.with_borrow(|built| built.as_ref()?.get(&key).cloned());

    let error_scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let (vs_layout, fs_layout) = match &shared {
        Some(built) => (built.vs_layout.clone(), built.fs_layout.clone()),
        None => (
            create_stage_layout(device, &vs_meta, wgpu::ShaderStages::VERTEX),
            create_stage_layout(device, &fs_meta, wgpu::ShaderStages::FRAGMENT),
        ),
    };
    let (vs_ubo, vs_bind_group) =
        create_stage_bindings(device, &vs_layout, &vs_meta, &textures, fallback_white);
    let (fs_ubo, fs_bind_group) =
        create_stage_bindings(device, &fs_layout, &fs_meta, &textures, fallback_white);
    let mut page_fs_bind_groups = Vec::new();
    if spritesheet_pages.len() > 1 {
        let mut page_tex_slots = textures.clone();
        if page_tex_slots.is_empty() {
            page_tex_slots.push(Arc::clone(fallback_white));
        }
        for page_tex in spritesheet_pages {
            page_tex_slots[0] = Arc::clone(page_tex);
            page_fs_bind_groups.push(create_stage_bind_group_with_layout(
                device,
                &fs_layout,
                &fs_meta.samplers,
                fs_ubo.as_ref(),
                &page_tex_slots,
                fallback_white,
            ));
        }
    }

    let pipeline = match &shared {
        Some(built) => built.pipeline.clone(),
        None => {
            let vs_module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some(&shader_module_label("vs", label)),
                source: wgpu::ShaderSource::Wgsl(vs_meta.wgsl.clone().into()),
            });
            let fs_module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some(&shader_module_label("fs", label)),
                source: wgpu::ShaderSource::Wgsl(fs_meta.wgsl.clone().into()),
            });

            let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some(&format!("pl-{label}")),
                bind_group_layouts: &[Some(&vs_layout), Some(&fs_layout)],
                immediate_size: 0,
            });

            let vert_attrs = SceneVertex::build_attributes(&vs_meta.attribute_locations);
            let vert_layout = wgpu::VertexBufferLayout {
                array_stride: size_of::<SceneVertex>() as wgpu::BufferAddress,
                step_mode: wgpu::VertexStepMode::Vertex,
                attributes: &vert_attrs,
            };

            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(&format!("rp-{label}")),
                layout: Some(&pipeline_layout),
                vertex: wgpu::VertexState {
                    module: &vs_module,
                    entry_point: Some("main"),
                    buffers: &[Some(vert_layout)],
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                },
                fragment: Some(wgpu::FragmentState {
                    module: &fs_module,
                    entry_point: Some("main"),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: target_format,
                        blend: Some(blend),
                        write_mask,
                    })],
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                }),
                primitive: wgpu::PrimitiveState {
                    topology: wgpu::PrimitiveTopology::TriangleList,
                    strip_index_format: None,
                    front_face: wgpu::FrontFace::Ccw,
                    cull_mode,
                    unclipped_depth: false,
                    polygon_mode: wgpu::PolygonMode::Fill,
                    conservative: false,
                },
                depth_stencil,
                multisample: wgpu::MultisampleState::default(),
                multiview_mask: None,
                cache: None,
            })
        }
    };

    if let Some(err) = pollster::block_on(error_scope.pop()) {
        return Err(RenderError::ShaderCompile(err.to_string()));
    }

    if shared.is_none() {
        LOAD_PIPELINES.with_borrow_mut(|built| {
            if let Some(built) = built {
                built.insert(
                    key,
                    BuiltPipeline {
                        pipeline: pipeline.clone(),
                        vs_layout: vs_layout.clone(),
                        fs_layout: fs_layout.clone(),
                    },
                );
            }
        });
    }

    Ok(CompiledPass {
        pipeline,
        vs_uniforms: CompactStageUniforms {
            uniforms: vs_meta.uniforms,
            buffer_size: vs_meta.uniform_buffer_size,
        },
        fs_uniforms: CompactStageUniforms {
            uniforms: fs_meta.uniforms,
            buffer_size: fs_meta.uniform_buffer_size,
        },
        vs_ubo,
        fs_ubo,
        last_vs_ubo: RefCell::new(Vec::new()),
        last_fs_ubo: RefCell::new(Vec::new()),
        vs_layout,
        vs_samplers: vs_meta.samplers,
        fs_layout,
        fs_samplers: fs_meta.samplers,
        vs_bind_group,
        fs_bind_group,
        page_fs_bind_groups,
        textures,
        constants,
        scripted_constants,
        animated_constants,
        geometry,
        target,
        pre_copies,
        switch: None,
        tinted: None,
        only_tinted: false,
        untouched: None,
        is_effect: false,
        reach: None,
        region: None,
    })
}

/// Uploads `packed` into `ubo` only when its exact byte contents differ from the previous frame,
/// avoiding redundant DX12/Vulkan staging-ring writes on static layers and meshes.
fn upload_ubo_if_changed(
    queue: &wgpu::Queue,
    ubo: &wgpu::Buffer,
    cache: &RefCell<Vec<u8>>,
    packed: &[u8],
) {
    let mut prev = cache.borrow_mut();
    if prev.as_slice() == packed {
        return;
    }
    prev.clear();
    prev.extend_from_slice(packed);
    queue.write_buffer(ubo, 0, packed);
}

fn create_shadow_map_pass(
    gpu: &GpuContext,
    shadow_light_count: usize,
    tile_dim: u32,
) -> ShadowMapPass {
    let device = gpu.device();
    let tile_dim = tile_dim.clamp(256, SHADOW_TILE_DIM);
    let atlas_dim = if shadow_light_count > 1 {
        tile_dim * 2
    } else {
        tile_dim
    };
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("scene-shadow-map-rt"),
        size: wgpu::Extent3d {
            width: atlas_dim,
            height: atlas_dim,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba16Float,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
        texture_binding_view_dimension: None,
    });
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
        label: Some("scene-shadow-map-sampler"),
        mag_filter: wgpu::FilterMode::Nearest,
        min_filter: wgpu::FilterMode::Nearest,
        mipmap_filter: wgpu::MipmapFilterMode::Nearest,
        address_mode_u: wgpu::AddressMode::ClampToEdge,
        address_mode_v: wgpu::AddressMode::ClampToEdge,
        ..Default::default()
    });
    let depth_tex = Arc::new(GpuTexture {
        texture,
        view,
        sampler,
        texture_size: (atlas_dim, atlas_dim),
        image_size: (atlas_dim, atlas_dim),
        natural_size: (atlas_dim, atlas_dim),
        shader_size: None,
        flags: 0,
        uv_scale: [1.0, 1.0],
        is_bc_compressed: false,
        format: wgpu::TextureFormat::Rgba16Float,
        we_format_id: 0,
    });

    let d_tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("scene-shadow-map-depth"),
        size: wgpu::Extent3d {
            width: atlas_dim,
            height: atlas_dim,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: DEPTH_FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
        texture_binding_view_dimension: None,
    });
    let d_view = d_tex.create_view(&wgpu::TextureViewDescriptor::default());
    let depth_attach = DepthTarget {
        size: (atlas_dim, atlas_dim),
        _texture: d_tex,
        view: d_view,
    };

    let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("scene-shadow-bgl"),
        entries: &[wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::VERTEX,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: true,
                min_binding_size: std::num::NonZeroU64::new(64),
            },
            count: None,
        }],
    });
    let ubo = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("scene-shadow-ubo"),
        size: SHADOW_UBO_STRIDE * SHADOW_MAX_DRAWS as u64,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("scene-shadow-bg"),
        layout: &bgl,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                buffer: &ubo,
                offset: 0,
                size: std::num::NonZeroU64::new(64),
            }),
        }],
    });
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("scene-shadow-shader"),
        source: wgpu::ShaderSource::Wgsl(SHADOW_DEPTH_WGSL.into()),
    });
    let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("scene-shadow-pl"),
        bind_group_layouts: &[Some(&bgl)],
        immediate_size: 0,
    });
    let vert_attrs = [wgpu::VertexAttribute {
        format: wgpu::VertexFormat::Float32x3,
        offset: 0,
        shader_location: 0,
    }];
    let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("scene-shadow-rp"),
        layout: Some(&pl),
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs_main"),
            buffers: &[Some(wgpu::VertexBufferLayout {
                array_stride: size_of::<SceneVertex>() as wgpu::BufferAddress,
                step_mode: wgpu::VertexStepMode::Vertex,
                attributes: &vert_attrs,
            })],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        },
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: Some("fs_main"),
            targets: &[Some(wgpu::ColorTargetState {
                format: wgpu::TextureFormat::Rgba16Float,
                blend: Some(wgpu::BlendState::REPLACE),
                write_mask: wgpu::ColorWrites::ALL,
            })],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        }),
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleList,
            front_face: wgpu::FrontFace::Ccw,
            cull_mode: Some(wgpu::Face::Back),
            ..Default::default()
        },
        depth_stencil: Some(wgpu::DepthStencilState {
            format: DEPTH_FORMAT,
            depth_write_enabled: Some(true),
            depth_compare: Some(wgpu::CompareFunction::LessEqual),
            stencil: wgpu::StencilState::default(),
            bias: wgpu::DepthBiasState {
                constant: 2,
                slope_scale: 2.0,
                clamp: 0.0,
            },
        }),
        multisample: wgpu::MultisampleState::default(),
        multiview_mask: None,
        cache: None,
    });
    ShadowMapPass {
        atlas_dim,
        tile_dim,
        depth_tex,
        depth_attach,
        pipeline,
        ubo,
        bind_group,
    }
}

fn create_ssao_pass(
    gpu: &GpuContext,
    size: (u32, u32),
    strength: f32,
    radius_px: f32,
    bias: f32,
) -> SsaoPass {
    let device = gpu.device();
    let (w, h) = (size.0.max(1), size.1.max(1));

    let make_rg16_rt = |label: &str, filter: wgpu::FilterMode| -> Arc<GpuTexture> {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size: wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba16Float,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some(&format!("{label}-sampler")),
            mag_filter: filter,
            min_filter: filter,
            mipmap_filter: wgpu::MipmapFilterMode::Nearest,
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            ..Default::default()
        });
        Arc::new(GpuTexture {
            texture,
            view,
            sampler,
            texture_size: (w, h),
            image_size: (w, h),
            natural_size: (w, h),
            shader_size: None,
            flags: 0,
            uv_scale: [1.0, 1.0],
            is_bc_compressed: false,
            format: wgpu::TextureFormat::Rgba16Float,
            we_format_id: 0,
        })
    };

    let depth_tex = make_rg16_rt("scene-ssao-depth-rt", wgpu::FilterMode::Nearest);
    let ao_tex = make_rg16_rt("scene-ssao-ao-rt", wgpu::FilterMode::Linear);

    let d_tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("scene-ssao-zbuf"),
        size: wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: DEPTH_FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
        texture_binding_view_dimension: None,
    });
    let d_view = d_tex.create_view(&wgpu::TextureViewDescriptor::default());
    let depth_attach = DepthTarget {
        size: (w, h),
        _texture: d_tex,
        view: d_view,
    };

    let depth_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("scene-ssao-depth-bgl"),
        entries: &[wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::VERTEX,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: true,
                min_binding_size: std::num::NonZeroU64::new(64),
            },
            count: None,
        }],
    });
    let depth_ubo = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("scene-ssao-depth-ubo"),
        size: SHADOW_UBO_STRIDE * SHADOW_MAX_DRAWS as u64,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let depth_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("scene-ssao-depth-bg"),
        layout: &depth_bgl,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                buffer: &depth_ubo,
                offset: 0,
                size: std::num::NonZeroU64::new(64),
            }),
        }],
    });
    let depth_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("scene-ssao-depth-shader"),
        source: wgpu::ShaderSource::Wgsl(SSAO_DEPTH_WGSL.into()),
    });
    let depth_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("scene-ssao-depth-pl"),
        bind_group_layouts: &[Some(&depth_bgl)],
        immediate_size: 0,
    });
    let vert_attrs = [wgpu::VertexAttribute {
        format: wgpu::VertexFormat::Float32x3,
        offset: 0,
        shader_location: 0,
    }];
    let depth_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("scene-ssao-depth-rp"),
        layout: Some(&depth_pl),
        vertex: wgpu::VertexState {
            module: &depth_shader,
            entry_point: Some("vs_main"),
            buffers: &[Some(wgpu::VertexBufferLayout {
                array_stride: size_of::<SceneVertex>() as wgpu::BufferAddress,
                step_mode: wgpu::VertexStepMode::Vertex,
                attributes: &vert_attrs,
            })],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        },
        fragment: Some(wgpu::FragmentState {
            module: &depth_shader,
            entry_point: Some("fs_main"),
            targets: &[Some(wgpu::ColorTargetState {
                format: wgpu::TextureFormat::Rgba16Float,
                blend: Some(wgpu::BlendState::REPLACE),
                write_mask: wgpu::ColorWrites::ALL,
            })],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        }),
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleList,
            front_face: wgpu::FrontFace::Ccw,
            cull_mode: Some(wgpu::Face::Back),
            ..Default::default()
        },
        depth_stencil: Some(wgpu::DepthStencilState {
            format: DEPTH_FORMAT,
            depth_write_enabled: Some(true),
            depth_compare: Some(wgpu::CompareFunction::LessEqual),
            stencil: wgpu::StencilState::default(),
            bias: wgpu::DepthBiasState::default(),
        }),
        multisample: wgpu::MultisampleState::default(),
        multiview_mask: None,
        cache: None,
    });

    let params_data: [f32; 8] = [
        1.0 / w as f32,
        1.0 / h as f32,
        strength,
        radius_px,
        bias,
        0.0,
        0.0,
        0.0,
    ];
    let params_bytes: Vec<u8> = params_data.iter().flat_map(|v| v.to_le_bytes()).collect();
    let params_ubo = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("scene-ssao-params-ubo"),
        size: params_bytes.len() as u64,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    gpu.queue().write_buffer(&params_ubo, 0, &params_bytes);

    let ao_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("scene-ssao-ao-bgl"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 2,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: std::num::NonZeroU64::new(32),
                },
                count: None,
            },
        ],
    });
    let ao_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("scene-ssao-ao-bg"),
        layout: &ao_bgl,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&depth_tex.view),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::Sampler(&depth_tex.sampler),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: params_ubo.as_entire_binding(),
            },
        ],
    });
    let ao_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("scene-ssao-ao-shader"),
        source: wgpu::ShaderSource::Wgsl(SSAO_COMPUTE_WGSL.into()),
    });
    let ao_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("scene-ssao-ao-pl"),
        bind_group_layouts: &[Some(&ao_bgl)],
        immediate_size: 0,
    });
    let ao_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("scene-ssao-ao-rp"),
        layout: Some(&ao_pl),
        vertex: wgpu::VertexState {
            module: &ao_shader,
            entry_point: Some("vs_main"),
            buffers: &[],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        },
        fragment: Some(wgpu::FragmentState {
            module: &ao_shader,
            entry_point: Some("fs_main"),
            targets: &[Some(wgpu::ColorTargetState {
                format: wgpu::TextureFormat::Rgba16Float,
                blend: Some(wgpu::BlendState::REPLACE),
                write_mask: wgpu::ColorWrites::ALL,
            })],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        }),
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        multiview_mask: None,
        cache: None,
    });

    SsaoPass {
        size: (w, h),
        depth_tex,
        depth_attach,
        depth_pipeline,
        depth_ubo,
        depth_bg,
        ao_tex,
        ao_pipeline,
        ao_bg,
    }
}

fn create_scene_blit_pass(
    device: &wgpu::Device,
    scene_rt: &GpuTexture,
    target_format: wgpu::TextureFormat,
    color: ColorAdjustments,
) -> SceneBlitPass {
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("scene-blit-shader"),
        source: wgpu::ShaderSource::Wgsl(SCENE_BLIT_WGSL.into()),
    });
    let color_floats = color.to_uniform_f32s();
    let mut color_bytes = [0u8; 32];
    for (i, f) in color_floats.iter().enumerate() {
        color_bytes[i * 4..(i + 1) * 4].copy_from_slice(&f.to_ne_bytes());
    }
    let color_buffer = wgpu::util::DeviceExt::create_buffer_init(
        device,
        &wgpu::util::BufferInitDescriptor {
            label: Some("scene-blit-color-ub"),
            contents: &color_bytes,
            usage: wgpu::BufferUsages::UNIFORM,
        },
    );
    let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("scene-blit-bgl"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 2,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            },
        ],
    });
    let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("scene-blit-bg"),
        layout: &bgl,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&scene_rt.view),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::Sampler(&scene_rt.sampler),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: color_buffer.as_entire_binding(),
            },
        ],
    });
    let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("scene-blit-pl"),
        bind_group_layouts: &[Some(&bgl)],
        immediate_size: 0,
    });
    let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("scene-blit-rp"),
        layout: Some(&pl),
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
                blend: Some(wgpu::BlendState::REPLACE),
                write_mask: wgpu::ColorWrites::ALL,
            })],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        }),
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        multiview_mask: None,
        cache: None,
    });
    SceneBlitPass {
        pipeline,
        bind_group,
        _color_buffer: color_buffer,
    }
}

fn create_scene_bloom_pass(
    gpu: &GpuContext,
    scene_rt: &GpuTexture,
    target_format: wgpu::TextureFormat,
    threshold: f32,
    strength: f32,
    tint: [f32; 3],
) -> SceneBloomPass {
    use wgpu::util::DeviceExt;

    let device = gpu.device();
    let bw = (scene_rt.texture_size.0 / 4).max(16);
    let bh = (scene_rt.texture_size.1 / 4).max(16);
    let bloom_rt = Arc::new(GpuTexture::render_target(
        gpu,
        bw,
        bh,
        OFFSCREEN_FORMAT,
        "scene-bloom-quarter-rt",
    ));

    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("scene-bloom-shader"),
        source: wgpu::ShaderSource::Wgsl(SCENE_BLOOM_WGSL.into()),
    });
    let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("scene-bloom-bgl"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 2,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            },
        ],
    });
    let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("scene-bloom-pl"),
        bind_group_layouts: &[Some(&bgl)],
        immediate_size: 0,
    });

    // Scale `strength` gently to match WE's soft-knee bloom glow without blowing out highlights.
    let eff_strength = (strength * 0.45).clamp(0.0, 2.0);
    let h_params: [f32; 8] = [
        1.5 / bw as f32,
        0.0,
        threshold,
        eff_strength,
        tint[0],
        tint[1],
        tint[2],
        1.0,
    ];
    let v_params: [f32; 8] = [
        0.0,
        1.5 / bh as f32,
        threshold,
        eff_strength,
        tint[0],
        tint[1],
        tint[2],
        1.0,
    ];
    let f32_bytes =
        |arr: &[f32; 8]| -> Vec<u8> { arr.iter().flat_map(|v| v.to_le_bytes()).collect() };
    let h_ubo = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("scene-bloom-h-ubo"),
        contents: &f32_bytes(&h_params),
        usage: wgpu::BufferUsages::UNIFORM,
    });
    let v_ubo = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("scene-bloom-v-ubo"),
        contents: &f32_bytes(&v_params),
        usage: wgpu::BufferUsages::UNIFORM,
    });

    let extract_h_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("scene-bloom-h-bg"),
        layout: &bgl,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&scene_rt.view),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::Sampler(&scene_rt.sampler),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: h_ubo.as_entire_binding(),
            },
        ],
    });
    let blur_v_add_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("scene-bloom-v-bg"),
        layout: &bgl,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&bloom_rt.view),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::Sampler(&bloom_rt.sampler),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: v_ubo.as_entire_binding(),
            },
        ],
    });

    let extract_h_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("scene-bloom-h-rp"),
        layout: Some(&pl),
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs_main"),
            buffers: &[],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        },
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: Some("fs_extract_h"),
            targets: &[Some(wgpu::ColorTargetState {
                format: OFFSCREEN_FORMAT,
                blend: Some(wgpu::BlendState::REPLACE),
                write_mask: wgpu::ColorWrites::ALL,
            })],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        }),
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        multiview_mask: None,
        cache: None,
    });

    let additive = wgpu::BlendState {
        color: wgpu::BlendComponent {
            src_factor: wgpu::BlendFactor::One,
            dst_factor: wgpu::BlendFactor::One,
            operation: wgpu::BlendOperation::Add,
        },
        alpha: wgpu::BlendComponent {
            src_factor: wgpu::BlendFactor::Zero,
            dst_factor: wgpu::BlendFactor::One,
            operation: wgpu::BlendOperation::Add,
        },
    };
    let blur_v_add_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("scene-bloom-v-rp"),
        layout: Some(&pl),
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs_main"),
            buffers: &[],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        },
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: Some("fs_blur_v_add"),
            targets: &[Some(wgpu::ColorTargetState {
                format: target_format,
                blend: Some(additive),
                write_mask: wgpu::ColorWrites::ALL,
            })],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        }),
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        multiview_mask: None,
        cache: None,
    });

    SceneBloomPass {
        bloom_rt,
        extract_h_pipeline,
        extract_h_bg,
        blur_v_add_pipeline,
        blur_v_add_bg,
    }
}

/// Internal texture key for the finished image of another layer.
const COMPOSITE_KEY_PREFIX: &str = "_rt_we_composite_";

/// Hidden copy of a layer whose finished image other layers sample.
struct CompositeSource {
    /// Texture key the image is published under.
    key: String,
    /// Name of the copied layer.
    layer_name: String,
}

/// Layer ID in `_rt_imageLayerComposite_<id>_a` when it names a layer other than `own_id`.
fn foreign_composite_id(texture: &str, own_id: Option<u64>) -> Option<u64> {
    let id = texture
        .strip_prefix("_rt_imageLayerComposite_")?
        .split('_')
        .next()?
        .parse()
        .ok()?;
    (Some(id) != own_id).then_some(id)
}

/// Effects can sample the finished image of another layer (`_rt_imageLayerComposite_<id>_a`), often
/// a hidden one: X-ray reveals, outfit and version switches. This inserts a hidden copy of every
/// such layer right before its first user and points the texture slots at it. The copies have no
/// name, which keeps them out of the layer list scripts see. Returns them by object index.
/// Numbers the layers that repeat a name, so that a script changes its own layer and not another.
/// The first one keeps the plain name, which is the one `thisScene.getLayer` finds.
fn make_layer_names_unique(objects: &mut [SceneObject]) {
    let mut seen = HashSet::new();
    for (index, obj) in objects.iter_mut().enumerate() {
        if obj.name.is_empty() || !seen.insert(obj.name.clone()) {
            obj.name = format!("{}{LAYER_KEY_SEPARATOR}{index}", obj.name);
        }
    }
}

fn insert_composite_sources(
    doc: &mut SceneDocument,
    user_props: &BTreeMap<String, Value>,
) -> HashMap<usize, CompositeSource> {
    struct Inserter<'a> {
        originals: &'a [SceneObject],
        user_props: &'a BTreeMap<String, Value>,
        out: Vec<SceneObject>,
        sources: HashMap<usize, CompositeSource>,
        /// `false` while a layer is being prepared, to break reference cycles.
        ready: HashMap<u64, bool>,
        next_id: u64,
    }

    impl Inserter<'_> {
        fn is_active(&self, visible: Option<&DynamicValue>) -> bool {
            visible.is_none_or(|v| {
                v.has_script() || dynamic_to_bool(v, self.user_props).unwrap_or(true)
            })
        }

        /// Prepares every layer `obj` samples and rewrites its texture slots.
        fn link(&mut self, obj: &mut SceneObject, own_id: Option<u64>) {
            for effect in &mut obj.effects {
                if !effect_is_used(effect, self.user_props) {
                    continue;
                }
                for texture in effect.passes.iter_mut().flat_map(|p| p.textures.iter_mut()) {
                    if let Some(name) = texture
                        && let Some(id) = foreign_composite_id(name, own_id)
                        && self.insert(id)
                    {
                        *name = format!("{COMPOSITE_KEY_PREFIX}{id}");
                    }
                }
            }
        }

        fn insert(&mut self, id: u64) -> bool {
            if let Some(ready) = self.ready.get(&id) {
                return *ready;
            }
            let Some(original) = self.originals.iter().find(|o| o.id == Some(id)) else {
                return false;
            };
            if original.image.is_none() {
                return false;
            }
            self.ready.insert(id, false);
            let mut copy = original.clone();
            self.link(&mut copy, Some(id));
            let key = format!("{COMPOSITE_KEY_PREFIX}{id}");
            copy.id = Some(self.next_id);
            self.next_id += 1;
            let layer_name = std::mem::take(&mut copy.name);
            copy.visible = None;
            self.sources
                .insert(self.out.len(), CompositeSource { key, layer_name });
            self.out.push(copy);
            self.ready.insert(id, true);
            true
        }
    }

    // Scripts can show layers that start hidden.
    let any_can_show = scene_has_dynamic_layer_scripts(doc);
    let objects = &mut doc.objects;
    let uses_composites = objects.iter().any(|o| {
        o.effects.iter().flat_map(|e| &e.passes).any(|p| {
            p.textures
                .iter()
                .flatten()
                .any(|t| foreign_composite_id(t, o.id).is_some())
        })
    });
    if !uses_composites {
        return HashMap::new();
    }

    let originals = std::mem::take(objects);
    let mut inserter = Inserter {
        originals: &originals,
        user_props,
        out: Vec::with_capacity(originals.len() + 4),
        sources: HashMap::new(),
        ready: HashMap::new(),
        next_id: originals.iter().filter_map(|o| o.id).max().unwrap_or(0) + 1,
    };
    for original in &originals {
        let mut obj = original.clone();
        if any_can_show || obj_can_become_visible(&obj) || inserter.is_active(obj.visible.as_ref())
        {
            let own_id = obj.id;
            inserter.link(&mut obj, own_id);
        }
        inserter.out.push(obj);
    }
    let Inserter { out, sources, .. } = inserter;
    *objects = out;
    sources
}

fn resolve_rt_ref(
    name: &str,
    prev_or_next_rt: &Arc<GpuTexture>,
    scene_rt: Option<&Arc<GpuTexture>>,
    fbo_map: &HashMap<String, Arc<GpuTexture>>,
) -> Option<Arc<GpuTexture>> {
    if name.eq_ignore_ascii_case("previous") || name.starts_with("_rt_imageLayerComposite") {
        return Some(Arc::clone(prev_or_next_rt));
    }
    if name == "_rt_FullFrameBuffer" || name == "_rt_MipMappedFrameBuffer" {
        return scene_rt
            .map(Arc::clone)
            .or_else(|| Some(Arc::clone(prev_or_next_rt)));
    }
    fbo_map.get(name).map(Arc::clone)
}

/// Texture slots (`g_Texture0`, ...) a pass can use; shader stages can read at most 16.
const MAX_TEXTURE_SLOTS: usize = 32;

/// Largest unpacked texture that is loaded in parallel with others: 4096x4096 RGBA with mipmaps
/// takes 85 MiB.
const MAX_PRELOAD_BYTES: usize = 128 * 1024 * 1024;

/// Pre-decodes and uploads all static `.tex` files referenced by visible scene layers and
/// effects in parallel across CPU cores (`std::thread::scope`), eliminating single-threaded
/// LZ4/PNG/JPEG/downscale stalls when switching wallpapers.
#[allow(clippy::too_many_arguments)]
fn preload_scene_textures_parallel(
    gpu: &GpuContext,
    assets: &SceneAssetSource,
    doc: &SceneDocument,
    obj_by_id: &HashMap<u64, &SceneObject>,
    user_props: &BTreeMap<String, Value>,
    has_dynamic_layer_scripts: bool,
    max_uncompressed_dim: Option<u32>,
    pixels_per_unit: f32,
    tex_cache: &mut HashMap<String, Arc<GpuTexture>>,
    stats: &mut LoadStats,
) {
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut refs: Vec<String> = Vec::new();
    let mut push_ref = |r: &str| {
        if !r.is_empty() && !r.starts_with("_rt_") && seen.insert(r.to_string()) {
            refs.push(r.to_string());
        }
    };

    for obj in &doc.objects {
        let vis = has_dynamic_layer_scripts || obj_can_be_shown(obj, obj_by_id, user_props);
        if !vis {
            continue;
        }
        if let Some(model_path) = obj
            .image
            .as_deref()
            .or(obj.model.as_deref())
            .or(obj.sprite.as_deref())
            && let Some(model_txt) = assets.read_text(model_path)
            && let Ok(model_def) = ModelDefinition::parse_str(&model_txt)
            && let Some(mat_path) = model_def.material.as_deref()
            && let Some(mat_txt) = assets.read_text(mat_path)
            && let Ok(mat_def) = MaterialDefinition::parse_str(&mat_txt)
        {
            for pass in &mat_def.passes {
                for t in pass.textures.iter().flatten() {
                    push_ref(t);
                }
            }
            let replaced = obj
                .instance
                .as_ref()
                .and_then(|instance| instance.get("textures")?.get(0)?.as_str());
            let main_texture =
                replaced.or_else(|| mat_def.passes.first()?.textures.first()?.as_deref());
            let mut combos = mat_def
                .passes
                .first()
                .map(|pass| pass.combos.clone())
                .unwrap_or_default();
            if let Some(extra) = obj
                .instance
                .as_ref()
                .and_then(|instance| instance.get("combos")?.as_object())
            {
                combos.extend(extra.iter().map(|(k, v)| (k.clone(), v.clone())));
            }
            if spritesheet_combo_enabled(&combos, user_props)
                && let Some(resolved) = main_texture.and_then(|t| assets.resolve_texture_path(t))
            {
                let key = crate::texture::normalize_texture_cache_key(&resolved);
                let shown = shown_size(obj, &model_def, obj_by_id, user_props, pixels_per_unit);
                stats.shown_sizes.entry(key).or_default().push(shown);
            }
        }
        for eff in &obj.effects {
            let eff_vis = eff
                .visible
                .as_ref()
                .and_then(|d| dynamic_to_bool(d, user_props))
                .unwrap_or(true);
            if !eff_vis {
                continue;
            }
            for pass in &eff.passes {
                for t in pass.textures.iter().flatten() {
                    push_ref(t);
                }
            }
        }
    }

    if refs.len() < 2 {
        return;
    }

    // Resolve texture refs without reading their payloads, deduplicating by canonical resolved
    // asset path so differently spelled refs to the same file (e.g. with/without `.tex`) are
    // decoded and uploaded to VRAM only once. Workers read one texture at a time so the whole
    // scene's compressed texture set never sits in RAM at once during load.
    let mut job_idx_by_resolved: HashMap<String, usize> = HashMap::new();
    let mut jobs: Vec<(Vec<String>, String, String)> = Vec::new();
    for tex_ref in refs {
        let Some(resolved) = assets.resolve_texture_path(&tex_ref) else {
            continue;
        };
        let canonical = crate::texture::normalize_texture_cache_key(&resolved);
        if let Some(&existing_idx) = job_idx_by_resolved.get(&canonical) {
            jobs[existing_idx].0.push(tex_ref);
        } else {
            let idx = jobs.len();
            job_idx_by_resolved.insert(canonical.clone(), idx);
            jobs.push((vec![tex_ref], canonical, resolved));
        }
    }
    if jobs.len() < 2 {
        return;
    }

    let worker_count = std::thread::available_parallelism()
        .map(std::num::NonZeroUsize::get)
        .unwrap_or(4)
        .min(8)
        .min(jobs.len());
    type PreloadedTex = (Vec<String>, String, Arc<GpuTexture>);
    let next_idx = std::sync::atomic::AtomicUsize::new(0);
    let results: std::sync::Mutex<Vec<PreloadedTex>> =
        std::sync::Mutex::new(Vec::with_capacity(jobs.len()));
    let sheets: std::sync::Mutex<Vec<(String, SpriteSheet)>> = std::sync::Mutex::default();
    let shown_sizes = &stats.shown_sizes;

    std::thread::scope(|scope| {
        for _ in 0..worker_count {
            scope.spawn(|| {
                loop {
                    let i = next_idx.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    if i >= jobs.len() {
                        break;
                    }
                    let (ref aliases, ref canonical, ref resolved) = jobs[i];
                    // Drop the raw bytes as soon as the texture is parsed so only the decoded
                    // mip payloads of in-flight jobs stay resident.
                    let tf = {
                        let Some(bytes) = assets.read_bytes(resolved) else {
                            continue;
                        };
                        // Up to eight are unpacked at once; the main layer loader takes the
                        // larger ones, one at a time.
                        let Ok(tf) = TexFile::from_bytes_capped(&bytes, MAX_PRELOAD_BYTES) else {
                            continue;
                        };
                        tf
                    };
                    if let Some(shown) = shown_sizes.get(canonical)
                        && let Some(sheet) = SpriteSheet::load(gpu, &tf, resolved, shown)
                        && let Ok(mut guard) = sheets.lock()
                    {
                        guard.push((canonical.clone(), sheet));
                        continue;
                    }
                    // Leave embedded MP4 video streams (COM STA Media Foundation) and other
                    // textures with several images for the main layer loader.
                    if tf.video_mp4_bytes().is_some()
                        || tf.images.len() > 1
                        || tf.spritesheet.is_some()
                        || tf
                            .decoded_rgba_bytes(0)
                            .is_none_or(|n| n > MAX_PRELOAD_BYTES)
                    {
                        continue;
                    }
                    if let Ok(gpu_tex) =
                        GpuTexture::from_tex_file_capped(gpu, &tf, resolved, max_uncompressed_dim)
                        && let Ok(mut guard) = results.lock()
                    {
                        guard.push((aliases.clone(), canonical.clone(), Arc::new(gpu_tex)));
                    }
                }
            });
        }
    });

    for (canonical, sheet) in sheets.into_inner().unwrap_or_default() {
        stats.add_sheet(canonical, Some(Arc::new(sheet)));
    }
    if let Ok(decoded) = results.into_inner() {
        for (aliases, canonical, arc) in decoded {
            stats.sheets.insert(canonical.clone(), None);
            if arc.is_bc_compressed {
                stats.bc_textures += 1;
            } else {
                stats.uncompressed_textures += 1;
            }
            tex_cache.insert(canonical, Arc::clone(&arc));
            for tex_ref in aliases {
                tex_cache.insert(tex_ref, Arc::clone(&arc));
            }
        }
    }
}

/// Animation of the texture `tex_ref`, loaded once for all the layers that show it.
fn load_or_cache_sheet(
    gpu: &GpuContext,
    assets: &SceneAssetSource,
    tex_ref: &str,
    stats: &mut LoadStats,
) -> Option<Arc<SpriteSheet>> {
    let resolved = assets.resolve_texture_path(tex_ref)?;
    let key = crate::texture::normalize_texture_cache_key(&resolved);
    if let Some(known) = stats.sheets.get(&key) {
        return known.clone();
    }
    let tex = TexFile::from_bytes(&assets.read_bytes(&resolved)?).ok()?;
    let shown = stats.shown_sizes.get(&key).map_or(&[][..], Vec::as_slice);
    let sheet = SpriteSheet::load(gpu, &tex, &resolved, shown).map(Arc::new);
    stats.add_sheet(key, sheet.clone());
    sheet
}

/// Size on screen of a layer, given the `pixels` that a unit of the scene takes.
fn shown_size(
    obj: &SceneObject,
    model: &ModelDefinition,
    obj_by_id: &HashMap<u64, &SceneObject>,
    user_props: &BTreeMap<String, Value>,
    pixels: f32,
) -> ShownSize {
    let mut scale = pixels;
    for scaled in std::iter::once(obj).chain(parents_of(obj, obj_by_id)) {
        let Some(value) = &scaled.scale else {
            continue;
        };
        if value.has_script() || value.has_animation() {
            scale = f32::INFINITY;
        } else if let Some([x, y, _]) = dynamic_to_scale(value, user_props) {
            scale *= x.abs().max(y.abs());
        }
    }
    let own = obj.size.as_deref().and_then(parse_vec2_str);
    let of_model = || Some([model.width? as f32, model.height? as f32]);
    ShownSize {
        scale,
        size: own
            .filter(|size| size[0] > 0.0 && size[1] > 0.0)
            .or_else(of_model),
    }
}

fn try_load_or_cache_texture(
    gpu: &GpuContext,
    assets: &SceneAssetSource,
    tex_ref: &str,
    tex_cache: &mut HashMap<String, Arc<GpuTexture>>,
    max_uncompressed_dim: Option<u32>,
    stats: &mut LoadStats,
) -> Option<Arc<GpuTexture>> {
    if let Some(cached) = tex_cache.get(tex_ref) {
        return Some(Arc::clone(cached));
    }
    let (resolved_path, bytes) = assets.read_texture_bytes(tex_ref)?;
    let canonical_key = crate::texture::normalize_texture_cache_key(&resolved_path);
    if let Some(cached) = tex_cache.get(&canonical_key) {
        let arc = Arc::clone(cached);
        tex_cache.insert(tex_ref.to_string(), Arc::clone(&arc));
        return Some(arc);
    }
    let tf = match TexFile::from_bytes(&bytes) {
        Ok(tf) => tf,
        Err(err) => {
            tracing::warn!(texture = %tex_ref, error = %err, "failed to parse texture");
            return None;
        }
    };
    if let Some(mp4_bytes) = tf.video_mp4_bytes() {
        match VideoTexturePlayer::from_mp4_bytes(
            gpu,
            mp4_bytes,
            tf.header.flags_raw,
            &resolved_path,
            stats.max_video_tex_dim.or(max_uncompressed_dim),
        ) {
            Ok((player, gpu_tex)) => {
                stats.uncompressed_textures += 1;
                let arc = Arc::new(gpu_tex);
                tex_cache.insert(canonical_key, Arc::clone(&arc));
                tex_cache.insert(tex_ref.to_string(), Arc::clone(&arc));
                stats.video_textures.push((Arc::clone(&arc), player));
                return Some(arc);
            }
            Err(err) => {
                #[cfg(not(any(windows, target_os = "linux")))]
                {
                    stats.unsupported_video_texture = Some(format!("{tex_ref}: {err}"));
                }
                tracing::warn!(
                    texture = %tex_ref,
                    error = %err,
                    "failed to decode embedded MP4 .tex video stream"
                );
                return None;
            }
        }
    }
    match GpuTexture::from_tex_file_capped(gpu, &tf, &resolved_path, max_uncompressed_dim) {
        Ok(gpu_tex) => {
            if gpu_tex.is_bc_compressed {
                stats.bc_textures += 1;
            } else {
                stats.uncompressed_textures += 1;
            }
            let arc = Arc::new(gpu_tex);
            tex_cache.insert(canonical_key, Arc::clone(&arc));
            tex_cache.insert(tex_ref.to_string(), Arc::clone(&arc));
            Some(arc)
        }
        Err(err) => {
            tracing::warn!(texture = %tex_ref, error = %err, "failed to upload texture");
            None
        }
    }
}

fn load_or_cache_texture(
    gpu: &GpuContext,
    assets: &SceneAssetSource,
    tex_ref: &str,
    tex_cache: &mut HashMap<String, Arc<GpuTexture>>,
    fallback_white: &Arc<GpuTexture>,
    max_uncompressed_dim: Option<u32>,
    stats: &mut LoadStats,
) -> Arc<GpuTexture> {
    try_load_or_cache_texture(gpu, assets, tex_ref, tex_cache, max_uncompressed_dim, stats)
        .unwrap_or_else(|| Arc::clone(fallback_white))
}

/// Checks whether a WE vertex shader's `main()` body actually transforms vertices by
/// `g_ModelViewProjectionMatrix` / `M_MVP` (vs writing `gl_Position = vec4(a_Position, 1.0)`
/// directly in clip space).
fn vert_uses_mvp_in_main(vert_src: &str) -> bool {
    let Some(main_idx) = vert_src.find("void main") else {
        return true;
    };
    let body = &vert_src[main_idx..];
    body.contains("g_ModelViewProjectionMatrix") || body.contains("M_MVP")
}

/// Whether a layer that could draw something is only there to hold others: a composition layer, or a
/// `"solid": true` folder without an image or a size, that has no effects to show.
fn is_empty_group(obj: &SceneObject, user_props: &BTreeMap<String, Value>) -> bool {
    let is_folder = obj.solid == Some(true)
        && obj.kind() == SceneObjectKind::ImageOrModel
        && obj.image.is_none()
        && obj.sprite.is_none()
        && obj.size.is_none();
    (is_folder || is_compose_object(obj))
        && !obj
            .effects
            .iter()
            .any(|effect| effect_is_used(effect, user_props))
}

fn is_compose_object(obj: &SceneObject) -> bool {
    obj.image.as_deref().is_some_and(|p| {
        let low = p.to_ascii_lowercase();
        low.contains("composelayer")
            || low.contains("fullscreenlayer")
            || low.contains("projectlayer")
    })
}

/// A composition layer that does not copy the scene below it holds its children: Wallpaper Engine
/// draws them into it and applies its effects to the result. There is no such buffer here, but a
/// `perspective` effect, the usual one, can be given to the children's places instead: this is the
/// linear map, in the layer's own units, that comes closest to where it puts them.
fn content_warp(obj: &SceneObject) -> Option<Mat4> {
    if !is_compose_object(obj) || copies_background(obj) {
        return None;
    }
    let [width, height] = obj.size.as_deref().and_then(parse_vec2_str)?;
    let mut effects = obj.effects.iter();
    let effect = effects.next()?;
    if effects.next().is_some() || !effect.file.contains("effects/perspective/") {
        return None;
    }
    let values = &effect.passes.first()?.constantshadervalues;
    let point = |name: &str| values.get(name)?.as_str().and_then(parse_vec2_str);
    // Where the top left, top right, bottom right and bottom left corners go, `0..1` downwards.
    let [a, b, c, d] = [
        point("point0")?,
        point("point1")?,
        point("point2")?,
        point("point3")?,
    ];
    let centre: [f32; 2] = std::array::from_fn(|i| (a[i] + b[i] + c[i] + d[i]) * 0.25);
    let across: [f32; 2] = std::array::from_fn(|i| (b[i] - a[i] + c[i] - d[i]) * 0.5);
    let down: [f32; 2] = std::array::from_fn(|i| (d[i] - a[i] + c[i] - b[i]) * 0.5);
    if !(width > 0.0 && height > 0.0) || across.iter().chain(&down).all(|v| v.abs() < 1e-4) {
        return None;
    }
    // From layer units (Y up) to `0..1` (Y down), through the corners, and back.
    Some(Mat4([
        across[0],
        -across[1] * height / width,
        0.0,
        0.0,
        -down[0] * width / height,
        down[1],
        0.0,
        0.0,
        0.0,
        0.0,
        1.0,
        0.0,
        (centre[0] - 0.5) * width,
        (0.5 - centre[1]) * height,
        0.0,
        1.0,
    ]))
}

/// Whether a composition layer starts as a copy of the scene below it. That is the default; older
/// versions of the editor wrote it in every layer.
fn copies_background(obj: &SceneObject) -> bool {
    let passthrough = obj.config.as_ref().and_then(|c| c.get("passthrough"));
    obj.copybackground != Some(false) && passthrough.and_then(Value::as_bool).unwrap_or(true)
}

/// Returns `true` for composition layers that cover the scene and little else: a `fullscreenlayer`,
/// a `projectlayer`, or a `composelayer` with the size and the place of the scene. They are drawn
/// straight over it, so any other one (a `240x75` audio bar, a ring in a layer larger than the
/// scene) would lose its own size and place.
fn is_fullscreen_compose_object(obj: &SceneObject, ortho_w: u32, ortho_h: u32) -> bool {
    if !is_compose_object(obj) {
        return false;
    }
    if obj.fullscreen == Some(true) {
        return true;
    }
    let low = obj.image.as_deref().unwrap_or("").to_ascii_lowercase();
    if low.contains("fullscreenlayer") || low.contains("projectlayer") {
        return true;
    }
    // Scripts, timelines and user properties can move the layer anywhere.
    let moves = [&obj.origin, &obj.scale, &obj.angles]
        .into_iter()
        .flatten()
        .any(|value| matches!(value, DynamicValue::Bound(_)));
    if moves || obj.parent.is_some() {
        return false;
    }
    let no_props = BTreeMap::new();
    let vec3 = |value: &Option<DynamicValue>, default| {
        value
            .as_ref()
            .and_then(|d| dynamic_to_vec3(d, &no_props))
            .unwrap_or(default)
    };
    let scene = [ortho_w as f32, ortho_h as f32];
    let size = obj
        .size
        .as_deref()
        .and_then(parse_vec2_str)
        .unwrap_or(scene);
    let scale = vec3(&obj.scale, [1.0; 3]);
    let center = vec3(&obj.origin, [scene[0] * 0.5, scene[1] * 0.5, 0.0]);
    let angles = vec3(&obj.angles, [0.0; 3]);
    angles.iter().all(|angle| angle.abs() < 1e-3)
        && (0..2).all(|i| {
            (size[i] * scale[i].abs() / scene[i] - 1.0).abs() <= 0.05
                && (center[i] / scene[i] - 0.5).abs() <= 0.02
        })
}

fn cap_rt_dimensions_to(w: u32, h: u32, max_dim: u32) -> (u32, u32) {
    let w = w.max(1);
    let h = h.max(1);
    let cap = max_dim.clamp(64, MAX_RT_DIM);
    let max_side = w.max(h);
    if max_side <= cap {
        return (w, h);
    }
    let scale = cap as f32 / max_side as f32;
    (
        ((w as f32 * scale).round() as u32).max(1),
        ((h as f32 * scale).round() as u32).max(1),
    )
}

struct UniformEvalContext<'a> {
    mvp: Mat4,
    effect_mvp: Mat4,
    model: Mat4,
    normal_mat3: [f32; 12],
    vp: Mat4,
    eye_position: [f32; 3],
    view_right: [f32; 3],
    view_up: [f32; 3],
    view_forward: [f32; 3],
    color: [f32; 3],
    brightness: f32,
    alpha: f32,
    /// Set for a pass of an effect: what its own `g_UserAlpha` is multiplied by.
    effect_alpha: Option<f32>,
    time_sec: f32,
    frametime: f32,
    viewport: [f32; 2],
    texel_viewport: [f32; 2],
    pointer: [f32; 2],
    pointer_last: [f32; 2],
    pointer_state: [f32; 4],
    /// Normalized camera parallax position, `(0.5, 0.5)` while the camera is centered.
    parallax_position: [f32; 2],
    effect_tex_proj: Mat4,
    effect_tex_proj_inv: Mat4,
    textures: &'a [Arc<GpuTexture>],
    constants: &'a BTreeMap<String, Value>,
    scripted_constants: &'a [(&'a str, [f32; 4])],
    animated_constants: &'a [(&'a str, [f32; 4])],
    ambient_color: [f32; 3],
    skylight_color: [f32; 3],
    fog_distance_color: [f32; 3],
    fog_distance_params: [f32; 4],
    tex0_translation: [f32; 2],
    tex0_rotation: [f32; 4],
    lights: &'a [SceneLight],
    shadow_matrices: [Mat4; 4],
    shadow_atlas_info: [f32; 4],
    ssao_texel: [f32; 4],
    bones_std140: Option<&'a [u8]>,
    bone_alphas: Option<&'a [f32]>,
    blend_weights: &'a [f32],
    audio: &'a AudioSpectrumSnapshot,
}

fn inverse_or_identity(m: &Mat4) -> Mat4 {
    m.invert().unwrap_or(Mat4::identity())
}

fn pack_uniform_buffer_into(
    uniforms: &[ReflectedUniform],
    total_size: u32,
    ctx: &UniformEvalContext<'_>,
    buf: &mut Vec<u8>,
) {
    let buf_len = (total_size as usize).max(16);
    buf.clear();
    buf.resize(buf_len, 0);

    for u in uniforms {
        let off = u.offset as usize;
        if off >= buf.len() {
            continue;
        }
        match u.name.as_str() {
            "g_ModelViewProjectionMatrix" => write_bytes(buf, off, ctx.mvp.as_bytes()),
            "g_EffectModelViewProjectionMatrix" => write_bytes(buf, off, ctx.effect_mvp.as_bytes()),
            "g_EffectTextureProjectionMatrix" => {
                write_bytes(buf, off, ctx.effect_tex_proj.as_bytes())
            }
            "g_EffectTextureProjectionMatrixInverse" => {
                write_bytes(buf, off, ctx.effect_tex_proj_inv.as_bytes())
            }
            // Effects map the pointer into layer space with these, also while drawing offscreen, so
            // they always refer to the layer's placement in the scene and not to the pass target.
            "g_ModelViewProjectionMatrixInverse" | "g_EffectModelViewProjectionMatrixInverse" => {
                write_bytes(buf, off, inverse_or_identity(&ctx.effect_mvp).as_bytes());
            }
            "g_ModelMatrixInverse" => {
                write_bytes(buf, off, inverse_or_identity(&ctx.model).as_bytes());
            }
            "g_LayerModelMatrix" | "g_EffectModelMatrix" => {
                write_bytes(buf, off, ctx.model.as_bytes());
            }
            "g_ModelMatrix" | "g_AltModelMatrix" => write_bytes(buf, off, ctx.model.as_bytes()),
            "g_NormalModelMatrix" | "g_AltNormalModelMatrix" => {
                write_f32s(buf, off, &ctx.normal_mat3)
            }
            "g_ViewProjectionMatrix" | "g_AltViewProjectionMatrix" => {
                write_bytes(buf, off, ctx.vp.as_bytes())
            }
            "g_ShadowMatrix" => write_bytes(buf, off, ctx.shadow_matrices[0].as_bytes()),
            "g_ShadowMatrices" => {
                let slots = (u.size as usize / 64).min(4);
                for (i, mat) in ctx.shadow_matrices.iter().enumerate().take(slots) {
                    write_bytes(buf, off + i * 64, mat.as_bytes());
                }
            }
            "g_ShadowAtlasInfo" => write_f32s(buf, off, &ctx.shadow_atlas_info),
            "g_TextureSSAOTexel" => write_f32s(buf, off, &ctx.ssao_texel),
            "g_BlendMap" => {
                let cap = (u.size as usize / 4).min(ctx.blend_weights.len());
                if cap > 0 {
                    write_f32s(buf, off, &ctx.blend_weights[..cap]);
                }
            }
            "g_EyePosition" => write_f32s(buf, off, &ctx.eye_position),
            "g_ViewRight" | "g_OrientationRight" => write_f32s(buf, off, &ctx.view_right),
            "g_ViewUp" | "g_OrientationUp" => write_f32s(buf, off, &ctx.view_up),
            "g_ViewForward" | "g_OrientationForward" => write_f32s(buf, off, &ctx.view_forward),
            "g_LightAmbientColor" => write_f32s(buf, off, &ctx.ambient_color),
            "g_LightSkylightColor" => write_f32s(buf, off, &ctx.skylight_color),
            "g_FogDistanceColor" => write_f32s(buf, off, &ctx.fog_distance_color),
            "g_FogDistanceParams" => write_f32s(buf, off, &ctx.fog_distance_params),
            "g_LightsPosition" => {
                // `vec3 g_LightsPosition[4]` in std140 uses a 16-byte stride per element.
                let slots = (u.size as usize / 16).min(4);
                for i in 0..slots {
                    let pos = ctx.lights.get(i).map_or([0.0, 0.0, 1000.0], |l| l.position);
                    write_f32s(buf, off + i * 16, &pos);
                }
            }
            "g_LightsColorRadius" => {
                let slots = (u.size as usize / 16).min(4);
                for i in 0..slots {
                    let val = ctx.lights.get(i).map_or([0.0, 0.0, 0.0, 1.0], |l| {
                        [
                            l.color[0] * l.intensity,
                            l.color[1] * l.intensity,
                            l.color[2] * l.intensity,
                            l.radius.max(0.01),
                        ]
                    });
                    write_f32s(buf, off + i * 16, &val);
                }
            }
            "g_LightsColorPremultiplied" => {
                let premul = |idx: usize| -> [f32; 3] {
                    ctx.lights.get(idx).map_or([0.0, 0.0, 0.0], |l| {
                        let scale = l.intensity * l.radius * l.radius;
                        [l.color[0] * scale, l.color[1] * scale, l.color[2] * scale]
                    })
                };
                if u.size as usize >= 64 {
                    for i in 0..4 {
                        let c = premul(i);
                        let rad = ctx.lights.get(i).map_or(1.0, |l| l.radius);
                        write_f32s(buf, off + i * 16, &[c[0], c[1], c[2], rad]);
                    }
                } else {
                    // WE `genericimage2.frag` packs 4 RGB lights into `vec4[3]` with light 3 in `.w`.
                    let l0 = premul(0);
                    let l1 = premul(1);
                    let l2 = premul(2);
                    let l3 = premul(3);
                    write_f32s(buf, off, &[l0[0], l0[1], l0[2], l3[0]]);
                    write_f32s(buf, off + 16, &[l1[0], l1[1], l1[2], l3[1]]);
                    write_f32s(buf, off + 32, &[l2[0], l2[1], l2[2], l3[2]]);
                }
            }
            "g_Bones" => {
                if let Some(bones) = ctx.bones_std140 {
                    let len = bones.len().min(u.size as usize);
                    write_bytes(buf, off, &bones[..len]);
                }
            }
            "g_BonesAlpha" => {
                // Per-bone skinning alpha (`std140` `float[]` stride = 16 bytes), defaulting to 1.0.
                let count = (u.size as usize) / 16;
                for i in 0..count {
                    let a = ctx
                        .bone_alphas
                        .and_then(|arr| arr.get(i).copied())
                        .unwrap_or(1.0);
                    write_f32s(buf, off + i * 16, &[a]);
                }
            }
            "g_AudioSpectrum16Left" => {
                let (l, _) = ctx.audio.downsample_16();
                write_std140_float_array(buf, off, u.size as usize, &l);
            }
            "g_AudioSpectrum16Right" => {
                let (_, r) = ctx.audio.downsample_16();
                write_std140_float_array(buf, off, u.size as usize, &r);
            }
            "g_AudioSpectrum32Left" => {
                let (l, _) = ctx.audio.downsample_32();
                write_std140_float_array(buf, off, u.size as usize, &l);
            }
            "g_AudioSpectrum32Right" => {
                let (_, r) = ctx.audio.downsample_32();
                write_std140_float_array(buf, off, u.size as usize, &r);
            }
            "g_AudioSpectrum64Left" => {
                write_std140_float_array(buf, off, u.size as usize, &ctx.audio.left_64);
            }
            "g_AudioSpectrum64Right" => {
                write_std140_float_array(buf, off, u.size as usize, &ctx.audio.right_64);
            }
            "g_Texture0Rotation" => write_f32s(buf, off, &ctx.tex0_rotation),
            "g_Texture0Translation" => write_f32s(buf, off, &ctx.tex0_translation),
            "g_Color4" => write_f32s(
                buf,
                off,
                &[
                    ctx.color[0] * ctx.brightness,
                    ctx.color[1] * ctx.brightness,
                    ctx.color[2] * ctx.brightness,
                    ctx.alpha,
                ],
            ),
            "g_Color" | "g_Color3" => write_f32s(
                buf,
                off,
                &[
                    ctx.color[0] * ctx.brightness,
                    ctx.color[1] * ctx.brightness,
                    ctx.color[2] * ctx.brightness,
                ],
            ),
            "g_Brightness" => write_f32s(buf, off, &[ctx.brightness]),
            "g_UserAlpha" | "g_Alpha" if ctx.effect_alpha.is_none() => {
                write_f32s(buf, off, &[ctx.alpha])
            }
            "g_Time" => write_f32s(buf, off, &[ctx.time_sec]),
            "g_Daytime" => write_f32s(buf, off, &[0.5]),
            "g_Frametime" => write_f32s(buf, off, &[ctx.frametime]),
            "g_Screen" => write_f32s(
                buf,
                off,
                &[
                    ctx.viewport[0],
                    ctx.viewport[1],
                    ctx.viewport[0] / ctx.viewport[1].max(1.0),
                ],
            ),
            "g_TexelSize" => write_f32s(
                buf,
                off,
                &[
                    1.0 / ctx.texel_viewport[0].max(1.0),
                    1.0 / ctx.texel_viewport[1].max(1.0),
                ],
            ),
            "g_TexelSizeHalf" => write_f32s(
                buf,
                off,
                &[
                    0.5 / ctx.texel_viewport[0].max(1.0),
                    0.5 / ctx.texel_viewport[1].max(1.0),
                ],
            ),
            "g_TextureReductionScale" => write_f32s(buf, off, &[1.0]),
            "g_ParallaxPosition" => write_f32s(buf, off, &ctx.parallax_position),
            "g_PointerPosition" => write_f32s(buf, off, &ctx.pointer),
            "g_PointerPositionLast" => write_f32s(buf, off, &ctx.pointer_last),
            "g_PointerState" => write_f32s(buf, off, &ctx.pointer_state),
            name if name.starts_with("g_Texture") && name.ends_with("Resolution") => {
                let slot = name
                    .trim_start_matches("g_Texture")
                    .trim_end_matches("Resolution")
                    .parse::<usize>()
                    .unwrap_or(0);
                if let Some(tex) = ctx.textures.get(slot) {
                    write_f32s(buf, off, &tex.we_resolution_vec4());
                } else {
                    write_f32s(buf, off, &[1.0, 1.0, 1.0, 1.0]);
                }
            }
            name if name.starts_with("g_Texture") && name.ends_with("Texel") => {
                let slot = name
                    .trim_start_matches("g_Texture")
                    .trim_end_matches("Texel")
                    .parse::<usize>()
                    .unwrap_or(0);
                if let Some(tex) = ctx.textures.get(slot) {
                    write_f32s(buf, off, &tex.we_texel_vec4());
                } else {
                    write_f32s(buf, off, &[1.0, 1.0, 1.0, 1.0]);
                }
            }
            other => {
                // Priority:
                // 0. Live SceneScript-driven `constantshadervalues.*.script` overrides
                // 1. `constantshadervalues` by inline `"material"` key (e.g. `"raylength"` -> `g_Length`)
                // 2. `constantshadervalues` by exact uniform name or stripped `u_`/`g_` suffix
                // 3. Inline shader `// {"default": ...}` metadata value!
                if !ctx.scripted_constants.is_empty() {
                    let stripped = other
                        .strip_prefix("u_")
                        .or_else(|| other.strip_prefix("g_"));
                    let hit = ctx.scripted_constants.iter().find_map(|&(k, val)| {
                        let matches_mk = u.material_key.as_deref() == Some(k);
                        let matches_name = k == other
                            || stripped.is_some_and(|s| s == k || s.eq_ignore_ascii_case(k));
                        (matches_mk || matches_name).then_some(val)
                    });
                    if let Some(arr) = hit {
                        let count = match u.glsl_type.as_str() {
                            "vec2" => 2,
                            "vec3" => 3,
                            "vec4" => 4,
                            _ => 1,
                        };
                        write_f32s(buf, off, &arr[..count]);
                        continue;
                    }
                }
                if !ctx.animated_constants.is_empty() {
                    let stripped = other
                        .strip_prefix("u_")
                        .or_else(|| other.strip_prefix("g_"));
                    let hit = ctx.animated_constants.iter().find_map(|&(k, val)| {
                        let matches_mk = u.material_key.as_deref() == Some(k);
                        let matches_name = k == other
                            || stripped.is_some_and(|s| s == k || s.eq_ignore_ascii_case(k));
                        (matches_mk || matches_name).then_some(val)
                    });
                    if let Some(arr) = hit {
                        let count = match u.glsl_type.as_str() {
                            "vec2" => 2,
                            "vec3" => 3,
                            "vec4" => 4,
                            _ => 1,
                        };
                        write_f32s(buf, off, &arr[..count]);
                        continue;
                    }
                }
                let val = u
                    .material_key
                    .as_deref()
                    .and_then(|mk| ctx.constants.get(mk))
                    .or_else(|| ctx.constants.get(other))
                    .or_else(|| {
                        other
                            .strip_prefix("u_")
                            .or_else(|| other.strip_prefix("g_"))
                            .and_then(|s| ctx.constants.get(s))
                    })
                    .or_else(|| {
                        other
                            .strip_prefix("u_")
                            .or_else(|| other.strip_prefix("g_"))
                            .map(str::to_ascii_lowercase)
                            .and_then(|low| ctx.constants.get(&low))
                    })
                    .or(u.default_value.as_ref());
                if let Some(v) = val {
                    write_json_uniform(buf, off, &u.glsl_type, v);
                }
                if matches!(other, "g_UserAlpha" | "g_Alpha")
                    && let Some(factor) = ctx.effect_alpha
                {
                    let own = val.and_then(Value::as_f64).unwrap_or(1.0) as f32;
                    write_f32s(buf, off, &[own * factor]);
                }
            }
        }
    }
}

fn write_bytes(dst: &mut [u8], offset: usize, src: &[u8]) {
    let end = (offset + src.len()).min(dst.len());
    if end > offset {
        dst[offset..end].copy_from_slice(&src[..end - offset]);
    }
}

fn write_f32s(dst: &mut [u8], offset: usize, vals: &[f32]) {
    for (i, v) in vals.iter().enumerate() {
        write_bytes(dst, offset + i * 4, &v.to_le_bytes());
    }
}

/// Writes a GLSL `std140` `float[N]` array where each scalar element has a 16-byte stride.
fn write_std140_float_array(dst: &mut [u8], offset: usize, max_bytes: usize, vals: &[f32]) {
    let slots = (max_bytes / 16).min(vals.len());
    for (i, &v) in vals.iter().take(slots).enumerate() {
        write_bytes(dst, offset + i * 16, &v.to_le_bytes());
    }
}

fn write_json_uniform(dst: &mut [u8], offset: usize, glsl_type: &str, val: &Value) {
    match val {
        Value::Number(n) => {
            if let Some(f) = n.as_f64() {
                let f32_v = f as f32;
                let count = match glsl_type {
                    "vec2" => 2,
                    "vec3" => 3,
                    "vec4" => 4,
                    _ => 1,
                };
                write_f32s(dst, offset, &vec![f32_v; count]);
            }
        }
        Value::Bool(b) => {
            write_f32s(dst, offset, &[if *b { 1.0 } else { 0.0 }]);
        }
        Value::String(s) => {
            let nums: Vec<f32> = s
                .split(|c: char| c.is_whitespace() || c == ',')
                .filter(|p| !p.is_empty())
                .filter_map(|p| p.parse::<f32>().ok())
                .collect();
            if !nums.is_empty() {
                let cap = match glsl_type {
                    "float" => 1,
                    "vec2" => 2,
                    "vec3" => 3,
                    "vec4" => 4,
                    _ => nums.len(),
                };
                write_f32s(dst, offset, &nums[..nums.len().min(cap)]);
            }
        }
        _ => {}
    }
}

fn create_stage_layout(
    device: &wgpu::Device,
    shader: &TranslatedShader,
    visibility: wgpu::ShaderStages,
) -> wgpu::BindGroupLayout {
    let mut layout_entries = Vec::new();
    if !shader.uniforms.is_empty() {
        layout_entries.push(wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        });
    }

    for s in &shader.samplers {
        layout_entries.push(wgpu::BindGroupLayoutEntry {
            binding: s.texture_binding,
            visibility,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: if s.is_cube {
                    wgpu::TextureViewDimension::Cube
                } else {
                    wgpu::TextureViewDimension::D2
                },
                multisampled: false,
            },
            count: None,
        });
        layout_entries.push(wgpu::BindGroupLayoutEntry {
            binding: s.sampler_binding,
            visibility,
            ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
            count: None,
        });
    }

    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("we-stage-bgl"),
        entries: &layout_entries,
    })
}

/// The uniform buffer and bindings of one stage of one pass.
fn create_stage_bindings(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    shader: &TranslatedShader,
    layer_textures: &[Arc<GpuTexture>],
    fallback_white: &Arc<GpuTexture>,
) -> (Option<wgpu::Buffer>, wgpu::BindGroup) {
    let ubo = (!shader.uniforms.is_empty()).then(|| {
        device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("we-stage-ubo"),
            size: u64::from(shader.uniform_buffer_size.max(16)),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        })
    });
    let bind_group = create_stage_bind_group_with_layout(
        device,
        layout,
        &shader.samplers,
        ubo.as_ref(),
        layer_textures,
        fallback_white,
    );
    (ubo, bind_group)
}

fn create_stage_bind_group_with_layout(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    samplers: &[ReflectedSampler],
    ubo: Option<&wgpu::Buffer>,
    layer_textures: &[Arc<GpuTexture>],
    fallback_white: &Arc<GpuTexture>,
) -> wgpu::BindGroup {
    let mut bg_entries: Vec<wgpu::BindGroupEntry<'_>> = Vec::new();
    if let Some(buf) = ubo {
        bg_entries.push(wgpu::BindGroupEntry {
            binding: 0,
            resource: buf.as_entire_binding(),
        });
    }
    for s in samplers {
        let slot = if s.name == "g_TextureSSAO" {
            8
        } else {
            s.name
                .strip_prefix("g_Texture")
                .and_then(|n| n.parse::<usize>().ok())
                .unwrap_or(0)
        };
        let tex = layer_textures.get(slot).unwrap_or(fallback_white);
        bg_entries.push(wgpu::BindGroupEntry {
            binding: s.texture_binding,
            resource: wgpu::BindingResource::TextureView(&tex.view),
        });
        bg_entries.push(wgpu::BindGroupEntry {
            binding: s.sampler_binding,
            resource: wgpu::BindingResource::Sampler(&tex.sampler),
        });
    }

    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("we-stage-bg"),
        layout,
        entries: &bg_entries,
    })
}

/// First of the four `.tex` flags that mark the painted channels of a packed mask.
const TEX_FLAG_FIRST_COMPONENT: u32 = 1 << 20;

/// Turns on the shader macros of the texture slots a material fills. Packed masks (metallic,
/// roughness, reflection, emissive) only enable the channels marked as painted in the `.tex`.
fn enable_texture_combos(
    combos: &mut BTreeMap<String, i64>,
    annotations: &[SamplerAnnotation],
    slots: &[Option<String>],
    texture_flags: &[u32],
) {
    for annotation in annotations {
        let is_bound = slots
            .get(annotation.slot)
            .is_some_and(|t| t.as_deref().is_some_and(|name| !name.is_empty()));
        if !is_bound || !annotation.is_enabled(combos) {
            continue;
        }
        if let Some(name) = &annotation.combo_name {
            combos.entry(name.to_ascii_uppercase()).or_insert(1);
        }
        let flags = texture_flags.get(annotation.slot).copied().unwrap_or(0);
        for (channel, name) in annotation.component_combos.iter().take(4).enumerate() {
            if let Some(name) = name
                && flags & (TEX_FLAG_FIRST_COMPONENT << channel) != 0
            {
                combos.entry(name.to_ascii_uppercase()).or_insert(1);
            }
        }
    }
}

fn compile_pass_shader_pair(
    pass: &MaterialPass,
    assets: &SceneAssetSource,
    user_props: &BTreeMap<String, Value>,
    textures: &[Arc<GpuTexture>],
    is_offscreen: bool,
) -> Result<(TranslatedShader, TranslatedShader, bool, bool)> {
    let mut combos: BTreeMap<String, i64> = BTreeMap::new();
    for (k, v) in &pass.combos {
        combos.insert(k.to_ascii_uppercase(), json_to_combo_i64(v, user_props));
    }
    combos.entry("LIGHTING".to_string()).or_insert(0);
    combos.entry("REFLECTION".to_string()).or_insert(0);
    combos.insert("BLENDMODE".to_string(), 0);

    if let Some(shader_name) = pass.shader.as_deref()
        && let Some((vert_src, frag_src)) = assets.read_shader_pair(shader_name)
    {
        let texture_flags: Vec<u32> = textures.iter().map(|t| t.flags).collect();
        enable_texture_combos(
            &mut combos,
            &extract_sampler_annotations(&vert_src, &frag_src),
            &pass.textures,
            &texture_flags,
        );
        // Screen-space reflections need a copy of the scene behind the layer.
        combos.insert("REFLECTION".to_string(), 0);
        if is_offscreen && combos["LIGHTING"] != 0 {
            // Light the image where the layer is in the scene, but draw it over its own target.
            combos.insert("PRELIGHTING".to_string(), 1);
        }
        match translate_we_shader_pair(&vert_src, &frag_src, &combos, |inc| {
            assets.read_shader_include(inc)
        }) {
            Ok((vs, fs)) => {
                let all_fs_varyings_provided = fs
                    .varying_locations
                    .keys()
                    .all(|k| vs.varying_locations.contains_key(k));
                if all_fs_varyings_provided {
                    return Ok((vs, fs, true, vert_uses_mvp_in_main(&vert_src)));
                }
                tracing::warn!(
                    shader = %shader_name,
                    "WE shader pair has unmatched FS varying inputs; falling back to built-in sprite shader"
                );
            }
            Err(err) => {
                tracing::warn!(
                    shader = %shader_name,
                    error = %err,
                    "WE shader translation failed; falling back to built-in sprite shader"
                );
            }
        }
    }

    let (vs, fs) = translate_we_shader_pair(
        FALLBACK_SPRITE_VERT_WE,
        FALLBACK_SPRITE_FRAG_WE,
        &combos,
        |_| None,
    )
    .map_err(|e| RenderError::ShaderCompile(format!("fallback sprite shader failed: {e}")))?;
    Ok((vs, fs, false, true))
}

fn load_object_model_and_pass(
    obj: &SceneObject,
    assets: &SceneAssetSource,
) -> (Option<ModelDefinition>, MaterialPass) {
    let model = obj
        .image
        .as_deref()
        .and_then(|p| assets.read_text(p))
        .and_then(|txt| ModelDefinition::parse_str(&txt).ok());
    let pass = model
        .as_ref()
        .and_then(|m| m.material.as_deref())
        .or(obj.sprite.as_deref())
        .and_then(|p| assets.read_text(p))
        .and_then(|txt| MaterialDefinition::parse_str(&txt).ok())
        .and_then(|mat| mat.passes.into_iter().next())
        .unwrap_or_default();
    (model, pass)
}

/// Canvas size for scenes whose projection has no dimensions: that of the largest image layer.
fn largest_image_size(
    objects: &[SceneObject],
    size_of: impl Fn(&SceneObject) -> Option<[f32; 2]>,
) -> Option<(u32, u32)> {
    objects
        .iter()
        .filter(|o| o.image.is_some())
        .filter_map(size_of)
        .filter(|s| s[0] >= 1.0 && s[1] >= 1.0)
        .max_by(|a, b| (a[0] * a[1]).total_cmp(&(b[0] * b[1])))
        .map(|s| (s[0].round() as u32, s[1].round() as u32))
}

/// Unscaled size of an image layer read from its JSON or texture, without creating GPU resources.
fn image_layer_size(assets: &SceneAssetSource, obj: &SceneObject) -> Option<[f32; 2]> {
    if let Some(size) = obj.size.as_deref().and_then(parse_vec2_str) {
        return Some(size);
    }
    let (model, pass) = load_object_model_and_pass(obj, assets);
    if let Some((w, h)) = model.and_then(|m| m.width.zip(m.height)) {
        return Some([w as f32, h as f32]);
    }
    let texture = pass.textures.first()?.as_deref()?;
    let (_, bytes) = assets.read_texture_bytes(texture)?;
    let tex = TexFile::from_bytes(&bytes).ok()?;
    if spritesheet_combo_enabled(&pass.combos, &BTreeMap::new())
        && let Some(frame) = tex.spritesheet.as_ref().and_then(|s| s.frames.first())
    {
        return Some([
            frame.width.abs().max(frame.width_y.abs()),
            frame.height.abs().max(frame.height_x.abs()),
        ]);
    }
    Some([
        tex.header.image_width as f32,
        tex.header.image_height as f32,
    ])
}

fn resolve_layer_size(
    obj: &SceneObject,
    model: Option<&ModelDefinition>,
    primary_tex: &GpuTexture,
    ortho_w: u32,
    ortho_h: u32,
) -> [f32; 2] {
    if obj.fullscreen == Some(true) {
        return [ortho_w as f32, ortho_h as f32];
    }
    if let Some(sz) = obj.size.as_deref().and_then(parse_vec2_str)
        && sz[0] > 0.0
        && sz[1] > 0.0
    {
        return sz;
    }
    if obj.sprite.is_some() {
        return [1.0, 1.0];
    }
    if obj
        .shape
        .as_deref()
        .is_some_and(|s| s.eq_ignore_ascii_case("quad"))
        && obj.image.is_none()
    {
        // Shapes carry no size: the stock 256px light shaft presets and Workshop scenes line up when
        // an unscaled quad is as tall as the scene.
        return [ortho_h as f32, ortho_h as f32];
    }
    if let Some(m) = model
        && let (Some(w), Some(h)) = (m.width, m.height)
        && w > 0.0
        && h > 0.0
    {
        return [w as f32, h as f32];
    }
    [
        primary_tex.natural_size.0 as f32,
        primary_tex.natural_size.1 as f32,
    ]
}

/// Center of a quad placed by `alignment`, as a fraction of its size.
/// Left, right, bottom and top of a layer in its own units, if the cursor can be over it.
fn layer_bounds(node: &SceneNode, obj: &SceneObject, canvas: (u32, u32)) -> Option<[f32; 4]> {
    let size = match (obj.kind(), node) {
        (SceneObjectKind::ImageOrModel, SceneNode::Image(layer)) => layer.quad.0,
        (SceneObjectKind::ImageOrModel | SceneObjectKind::Text, _) => obj
            .size
            .as_deref()
            .and_then(parse_vec2_str)
            .unwrap_or([canvas.0 as f32, canvas.1 as f32]),
        _ => return None,
    };
    let (left, right, bottom, top) = aligned_bounds(size[0], size[1], obj.alignment.as_deref());
    Some([left, right, bottom, top])
}

fn alignment_pivot(alignment: Option<&str>) -> [f32; 2] {
    let (x0, x1, y0, y1) = aligned_bounds(1.0, 1.0, alignment);
    [(x0 + x1) * 0.5, (y0 + y1) * 0.5]
}

fn aligned_bounds(w: f32, h: f32, alignment: Option<&str>) -> (f32, f32, f32, f32) {
    let align = alignment.unwrap_or("center").to_ascii_lowercase();
    let (x0, x1) = if align.contains("left") {
        (0.0, w)
    } else if align.contains("right") {
        (-w, 0.0)
    } else {
        (-w * 0.5, w * 0.5)
    };
    let (y0, y1) = if align.contains("bottom") {
        (0.0, h)
    } else if align.contains("top") {
        (-h, 0.0)
    } else {
        (-h * 0.5, h * 0.5)
    };
    (x0, x1, y0, y1)
}

fn build_quad_from_bounds(
    x0: f32,
    x1: f32,
    y0: f32,
    y1: f32,
    uv_scale: [f32; 2],
) -> [SceneVertex; 6] {
    let u1 = uv_scale[0];
    let v1 = uv_scale[1];
    let normal = [0.0, 0.0, 1.0];
    let color = [1.0, 1.0, 1.0, 1.0];
    let blend_indices = [0u32; 4];
    let blend_weights = [1.0, 0.0, 0.0, 0.0];
    let tangent = [1.0, 0.0, 0.0, 1.0];
    let tl = SceneVertex {
        pos: [x0, y1, 0.0],
        uv: [0.0, 0.0],
        normal,
        color,
        blend_indices,
        blend_weights,
        tangent,
        uv4: [0.0, 0.0, 0.0, 0.0],
    };
    let tr = SceneVertex {
        pos: [x1, y1, 0.0],
        uv: [u1, 0.0],
        normal,
        color,
        blend_indices,
        blend_weights,
        tangent,
        uv4: [u1, 0.0, u1, 0.0],
    };
    let br = SceneVertex {
        pos: [x1, y0, 0.0],
        uv: [u1, v1],
        normal,
        color,
        blend_indices,
        blend_weights,
        tangent,
        uv4: [u1, v1, u1, v1],
    };
    let bl = SceneVertex {
        pos: [x0, y0, 0.0],
        uv: [0.0, v1],
        normal,
        color,
        blend_indices,
        blend_weights,
        tangent,
        uv4: [0.0, v1, 0.0, v1],
    };
    [tl, bl, br, tl, br, tr]
}

fn build_ndc_quad() -> [SceneVertex; 6] {
    build_quad_from_bounds(-1.0, 1.0, -1.0, 1.0, [1.0, 1.0])
}

/// Maps Wallpaper Engine's scene object `colorBlendMode` integer (matching `common_blending.h`)
/// to a hardware blend mode override when non-Normal.
fn effective_we_blending(
    color_blend_mode: Option<i32>,
    mat_blending: Option<&str>,
) -> Option<&str> {
    match color_blend_mode {
        Some(1 | 5) => Some("darken"),
        Some(2) => Some("multiply"),
        Some(6 | 10) => Some("lighten"),
        Some(7) => Some("screen"),
        Some(8 | 9 | 31) => Some("additive"),
        _ => mat_blending,
    }
}

/// The object's `colorBlendMode` when its layer has to be blended by a shader that reads the scene:
/// GPU blend states cannot express the mode, or the layer covers the whole scene and would
/// otherwise replace it. Only multiply (2), screen (7) and additive (31) match Wallpaper Engine as
/// GPU states: it mixes darken, lighten, add and dodge by opacity, and lets 5 and 10 ignore it.
fn shader_blend_mode(obj: &SceneObject, ortho_w: u32, ortho_h: u32) -> Option<i32> {
    obj.color_blend_mode.filter(|&mode| {
        matches!(mode, 1 | 3..=6 | 8..=30 | 32)
            || (matches!(mode, 1..=32) && is_fullscreen_compose_object(obj, ortho_w, ortho_h))
    })
}

/// Returns the fragment shader alpha-weighting mode needed so hardware blending matches
/// Wallpaper Engine's `mix(dst, BlendFn(dst, src), src.a)` semantics on straight-alpha shaders:
/// - `1` (`rgb *= a`) for `screen`, `multiply`, and `lighten`
/// - `2` (`rgb = mix(1, rgb, a)`) for `darken`
/// - `0` (unchanged) for `translucent`, `additive`, and `normal`
fn alpha_output_mode_for_blending(blending: Option<&str>) -> i64 {
    match blending
        .unwrap_or("translucent")
        .to_ascii_lowercase()
        .as_str()
    {
        "screen" | "multiply" | "lighten" => 1,
        "darken" => 2,
        _ => 0,
    }
}

/// How the finished image of a layer with effects is written onto the scene. A full screen
/// composition holds a copy of the scene, so it mixes over it by its alpha: an effect that makes it
/// half transparent leaves half of the scene, instead of replacing it with a half transparent one.
fn scene_write_blend(is_full_screen_composition: bool, blending: Option<&str>) -> wgpu::BlendState {
    blend_state_from_we(if is_full_screen_composition {
        Some("translucent")
    } else {
        blending
    })
}

fn blend_state_from_we(blending: Option<&str>) -> wgpu::BlendState {
    match blending
        .unwrap_or("translucent")
        .to_ascii_lowercase()
        .as_str()
    {
        "additive" => wgpu::BlendState {
            color: wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::SrcAlpha,
                dst_factor: wgpu::BlendFactor::One,
                operation: wgpu::BlendOperation::Add,
            },
            alpha: wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::One,
                dst_factor: wgpu::BlendFactor::One,
                operation: wgpu::BlendOperation::Add,
            },
        },
        "multiply" => wgpu::BlendState {
            color: wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::Dst,
                dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                operation: wgpu::BlendOperation::Add,
            },
            alpha: wgpu::BlendComponent::OVER,
        },
        "screen" => wgpu::BlendState {
            color: wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::One,
                dst_factor: wgpu::BlendFactor::OneMinusSrc,
                operation: wgpu::BlendOperation::Add,
            },
            alpha: wgpu::BlendComponent::OVER,
        },
        "lighten" => wgpu::BlendState {
            color: wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::One,
                dst_factor: wgpu::BlendFactor::One,
                operation: wgpu::BlendOperation::Max,
            },
            alpha: wgpu::BlendComponent::OVER,
        },
        "darken" => wgpu::BlendState {
            color: wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::One,
                dst_factor: wgpu::BlendFactor::One,
                operation: wgpu::BlendOperation::Min,
            },
            alpha: wgpu::BlendComponent::OVER,
        },
        _ => wgpu::BlendState::ALPHA_BLENDING,
    }
}

/// Smallest zoom of a scene, so that the view keeps a size.
const MIN_ZOOM: f32 = 0.01;

/// How many levels of parents a layer can have.
const MAX_PARENTS: usize = 16;

/// The layers above `obj`, from its parent up.
fn parents_of<'a>(
    obj: &SceneObject,
    obj_by_id: &'a HashMap<u64, &'a SceneObject>,
) -> impl Iterator<Item = &'a SceneObject> {
    let parent = |id: Option<u64>| obj_by_id.get(&id?).copied();
    std::iter::successors(parent(obj.parent), move |obj| parent(obj.parent)).take(MAX_PARENTS)
}

/// Whether some parent of `obj` is hidden and can never be shown: it has no script or timeline on
/// its own visibility, and no script in the scene mentions it by name.
fn is_group_hidden_for_good(
    obj: &SceneObject,
    obj_by_id: &HashMap<u64, &SceneObject>,
    user_props: &BTreeMap<String, Value>,
    objects: &[SceneObject],
) -> bool {
    let mut parent = obj.parent;
    // The bound guards against parent cycles.
    for _ in 0..16 {
        let Some(&group) = parent.and_then(|id| obj_by_id.get(&id)) else {
            return false;
        };
        let visible = group
            .visible
            .as_ref()
            .and_then(|d| dynamic_to_bool(d, user_props))
            .unwrap_or(true);
        if !visible && !obj_can_become_visible(group) {
            // Layers that repeat a name carry a number that scripts do not see.
            let name = group.name.split(LAYER_KEY_SEPARATOR).next().unwrap_or("");
            let named = !name.is_empty()
                && any_script(objects, |source| {
                    script_mentions(source, &format!("'{name}'"))
                        || source.contains(&format!("\"{name}\""))
                });
            if !named {
                return true;
            }
        }
        parent = group.parent;
    }
    false
}

/// Volume of a sound layer before its script, if any, has run.
fn sound_volume(obj: &SceneObject, user_props: &BTreeMap<String, Value>) -> f32 {
    obj.volume
        .as_ref()
        .and_then(|d| dynamic_to_f32(d, user_props))
        .unwrap_or(1.0)
}

/// Compiles the script on a sound layer's `volume`. Such scripts also start and stop music layers,
/// for example by the time of day.
fn compile_sound_volume_script(
    engine: &mut Option<SceneScriptEngine>,
    canvas_size: (u32, u32),
    user_props: &BTreeMap<String, Value>,
    all_objects: &[SceneObject],
    obj: &SceneObject,
    volume: f32,
    stats: &mut LoadStats,
) -> Option<ScriptedF32> {
    let (src, sp) = obj.volume.as_ref().and_then(DynamicValue::script_binding)?;
    let se = ensure_script_engine(engine, canvas_size, user_props, all_objects)?;
    let layer_info = ScriptLayerInfo {
        name: obj.name.clone(),
        origin: [0.0; 3],
        scale: [1.0; 3],
        angles: [0.0; 3],
        alpha: 1.0,
        visible: true,
        color: [1.0; 3],
        text: String::new(),
        tex_frame: None,
        alignment: None,
        ..Default::default()
    };
    match se.compile_property(
        &format!("{}.volume", obj.name),
        src,
        sp,
        user_props,
        &ScriptValue::Float(volume),
        &layer_info,
    ) {
        Ok((handle, init)) => {
            stats.scripts_loaded += 1;
            // The layer already has `volume`; a different first value is sent by the first frame.
            let current = match init {
                ScriptValue::Float(v) if v.is_finite() => v.clamp(0.0, 1.0),
                _ => volume,
            };
            if current != volume {
                se.set_sound_volume(&obj.name, current);
            }
            Some(ScriptedF32 {
                handle,
                current: Cell::new(current),
            })
        }
        Err(err) => {
            tracing::warn!("{err}");
            None
        }
    }
}

/// Whether the layer itself is visible when the scene loads.
fn obj_is_visible(obj: &SceneObject, user_props: &BTreeMap<String, Value>) -> bool {
    obj.visible
        .as_ref()
        .and_then(|d| dynamic_to_bool(d, user_props))
        .unwrap_or(true)
}

/// Whether the layer is drawn when the scene loads, or can be later.
fn obj_can_be_shown(
    obj: &SceneObject,
    obj_by_id: &HashMap<u64, &SceneObject>,
    user_props: &BTreeMap<String, Value>,
) -> bool {
    std::iter::once(obj)
        .chain(parents_of(obj, obj_by_id))
        .all(|obj| obj_is_visible(obj, user_props) || obj_can_become_visible(obj))
}

/// The camera parallax of a frame, as Wallpaper Engine moves a layer of depth 1: by the mouse, and
/// away from the centre of the scene by a part of its distance to it.
#[derive(Debug, Clone, Copy, Default)]
struct ParallaxShift {
    /// From the mouse, the same for every layer.
    mouse: [f32; 2],
    /// The part of a layer's distance from `centre` that it moves by.
    amount: f32,
    centre: [f32; 2],
}

impl ParallaxShift {
    /// Where a layer of `depth` at `origin` is drawn.
    fn moved(&self, origin: [f32; 3], depth: [f32; 2]) -> [f32; 2] {
        std::array::from_fn(|axis| {
            let from_centre = (origin[axis] - self.centre[axis]) * self.amount;
            origin[axis] + depth[axis] * (self.mouse[axis] + from_centre)
        })
    }
}

/// Where a layer is drawn in the scene, unless it covers the screen.
fn node_matrix(node: &SceneNode, parallax: ParallaxShift) -> Mat4 {
    let layer = node.common();
    let (parent, depth, shift) = match node {
        SceneNode::Image(l) => (
            l.parent_transform.get(),
            l.parallax_depth,
            l.alignment_shift.get(),
        ),
        SceneNode::Text(l) => (l.parent_transform.get(), l.parallax_depth, [0.0; 2]),
        SceneNode::Model3D(l) => (l.parent_transform.get(), [0.0; 2], [0.0; 2]),
        SceneNode::Particle(l) => (l.parent_transform.get(), [0.0; 2], [0.0; 2]),
        SceneNode::ScriptController(l) => (l.parent_transform.get(), l.parallax_depth, [0.0; 2]),
    };
    let ([x, y, z], [ax, ay, az]) = (layer.origin.get(), layer.angles.get());
    // Flat layers can have no depth, which would leave nothing to invert.
    let [sx, sy, sz] = layer.scale.get();
    let sz = if sz == 0.0 { 1.0 } else { sz };
    let [px, py] = parallax.moved([x, y, z], depth);
    let steps = [
        Mat4::translate(px, py, z),
        Mat4::rotate_euler_xyz(ax, ay, az),
        Mat4::scale(sx, sy, sz),
        Mat4::translate(shift[0], shift[1], 0.0),
    ];
    steps.into_iter().fold(parent, Mat4::mul)
}

/// Where the bones of a layer with a puppet are at `time_sec`. `place` is where the layer is.
fn script_pose(node: &SceneNode, place: Mat4, time_sec: f32) -> Option<ScriptPose<'_>> {
    let rig = node.puppet_rig()?;
    let layer = node.common();
    let mut blends = vec![None; rig.layer_source_indices().len()];
    for (index, blend) in &layer.scripts.puppet_blends {
        if let Some(slot) = blends.get_mut(*index) {
            *slot = Some(blend.current.get());
        }
    }
    Some(ScriptPose {
        layer: layer.name,
        place: place.0,
        bones: rig.bone_transforms(time_sec, &blends),
    })
}

/// Numbers of the layers with the given unique names.
fn find_layers(nodes: &[SceneNode], names: &[String]) -> Vec<usize> {
    let find = |name: &String| nodes.iter().position(|node| node.common().name == name);
    names.iter().filter_map(find).collect()
}

/// How much the parallax moves a layer. One that is attached to another only moves with it.
fn parallax_depth_of(obj: &SceneObject, user_props: &BTreeMap<String, Value>) -> [f32; 2] {
    // A child moves with its parent, by the parent's depth.
    if obj.parent.is_some() {
        return [0.0; 2];
    }
    let depth = obj.parallax_depth_camel.as_ref();
    depth
        .or(obj.parallax_depth.as_ref())
        .and_then(|depth| match depth.resolve_value(user_props)? {
            Value::String(text) => parse_vec2_str(&text),
            // A slider moves both directions together.
            Value::Number(n) => n.as_f64().map(|n| [n as f32; 2]),
            _ => None,
        })
        // Wallpaper Engine moves a layer that names no depth as one of depth 1. 3D models were not
        // compared and stay as they were.
        .unwrap_or(if obj.kind() == SceneObjectKind::Model3D {
            [0.0; 2]
        } else {
            [1.0; 2]
        })
}

/// Default `origin` when `"origin"` is omitted in `scene.json`.
///
/// Unparented layers default to the orthographic canvas center, whereas child layers
/// with a `parent` (and optional puppet `attachment`) default to local `[0, 0, 0]`.
fn default_object_origin(obj: &SceneObject, ortho_w: f32, ortho_h: f32) -> [f32; 3] {
    if obj.parent.is_some() {
        [0.0, 0.0, 0.0]
    } else {
        [ortho_w * 0.5, ortho_h * 0.5, 0.0]
    }
}

/// Length in the scene of a unit of a layer, along the axis that is enlarged the most.
fn unit_length(parent: &Mat4, scale: [f32; 3]) -> f32 {
    let along = |axis: usize| {
        let [x, y, z] = std::array::from_fn(|row| parent.0[axis * 4 + row]);
        (x * x + y * y + z * z).sqrt() * scale[axis].abs()
    };
    along(0).max(along(1))
}

fn compute_parent_transform(
    mut parent_id: Option<u64>,
    obj_by_id: &HashMap<u64, &SceneObject>,
    user_props: &BTreeMap<String, Value>,
) -> Mat4 {
    let mut chain = Vec::new();
    let mut depth = 0usize;
    while let Some(pid) = parent_id {
        if depth >= 16 {
            break;
        }
        let Some(&p) = obj_by_id.get(&pid) else {
            break;
        };
        let o = p
            .origin
            .as_ref()
            .and_then(|d| dynamic_to_scale(d, user_props))
            .unwrap_or([0.0; 3]);
        let s = p
            .scale
            .as_ref()
            .and_then(|d| dynamic_to_vec3(d, user_props))
            .unwrap_or([1.0; 3]);
        let a = p
            .angles
            .as_ref()
            .and_then(|d| dynamic_to_vec3(d, user_props))
            .unwrap_or([0.0; 3]);
        let m = Mat4::mul(
            Mat4::translate(o[0], o[1], o[2]),
            Mat4::mul(
                Mat4::rotate_euler_xyz(a[0], a[1], a[2]),
                Mat4::scale(s[0], s[1], s[2]),
            ),
        );
        chain.push(m);
        parent_id = p.parent;
        depth += 1;
    }
    let mut acc = Mat4::identity();
    for m in chain.into_iter().rev() {
        acc = Mat4::mul(acc, m);
    }
    acc
}

fn resolve_maybe_dynamic(val: &Value, user_props: &BTreeMap<String, Value>) -> Value {
    if val.is_object()
        && let Ok(dv) = serde_json::from_value::<DynamicValue>(val.clone())
        && let Some(resolved) = dv.resolve_value(user_props)
    {
        return resolved;
    }
    val.clone()
}

/// Whether a material opts into `TEXS` frame animation. A `.tex` can carry a leftover frame table
/// while its material draws the whole image, so the table alone must not start an animation.
fn spritesheet_combo_enabled(
    combos: &BTreeMap<String, Value>,
    user_props: &BTreeMap<String, Value>,
) -> bool {
    combos.iter().any(|(k, v)| {
        k.eq_ignore_ascii_case("SPRITESHEET") && json_to_combo_i64(v, user_props) != 0
    })
}

fn json_to_combo_i64(val: &Value, user_props: &BTreeMap<String, Value>) -> i64 {
    let resolved = resolve_maybe_dynamic(val, user_props);
    match resolved {
        Value::Number(n) => n.as_i64().unwrap_or(0),
        Value::Bool(b) => i64::from(b),
        Value::String(s) => s.trim().parse::<i64>().unwrap_or(0),
        _ => 0,
    }
}

fn dynamic_to_bool(dv: &DynamicValue, user_props: &BTreeMap<String, Value>) -> Option<bool> {
    match dv.resolve_value(user_props)? {
        Value::Bool(b) => Some(b),
        Value::Number(n) => Some(n.as_f64().unwrap_or(0.0) != 0.0),
        Value::String(s) => match s.trim().to_ascii_lowercase().as_str() {
            "true" | "1" => Some(true),
            "false" | "0" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

fn dynamic_to_f32(dv: &DynamicValue, user_props: &BTreeMap<String, Value>) -> Option<f32> {
    match dv.resolve_value(user_props)? {
        Value::Number(n) => n.as_f64().map(|f| f as f32),
        Value::String(s) => s.trim().parse::<f32>().ok(),
        Value::Bool(b) => Some(if b { 1.0 } else { 0.0 }),
        _ => None,
    }
}

/// Like [`dynamic_to_vec3`], but a slider bound to a scale gives one number for all axes.
fn dynamic_to_scale(dv: &DynamicValue, user_props: &BTreeMap<String, Value>) -> Option<[f32; 3]> {
    match dv.resolve_value(user_props)? {
        Value::String(s) => parse_vec3_str(&s),
        Value::Number(n) => n.as_f64().map(|n| [n as f32; 3]),
        _ => None,
    }
}

fn dynamic_to_vec3(dv: &DynamicValue, user_props: &BTreeMap<String, Value>) -> Option<[f32; 3]> {
    match dv.resolve_value(user_props)? {
        Value::String(s) => parse_vec3_str(&s),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_solid_colour_layer_has_no_brightness() {
        assert_eq!(layer_brightness(Some("flat"), Some(0.0)), 1.0);
        assert_eq!(layer_brightness(Some("genericimage2"), Some(0.5)), 0.5);
        assert_eq!(layer_brightness(None, None), 1.0);
    }

    #[test]
    fn a_layer_bound_to_sliders_keeps_its_place() {
        // A user-bound `parallaxDepth` used to fail to parse, which dropped the whole layer.
        let object: SceneObject = serde_json::from_value(serde_json::json!({
            "id": 1,
            "parallaxDepth": { "user": "depth", "value": "-0.3 -0.3" },
            "scale": { "user": "size", "value": "0.4 0.4 0.4" },
        }))
        .unwrap();
        let sliders = BTreeMap::from([
            ("depth".to_string(), Value::from(0.5)),
            ("size".to_string(), Value::from(2.0)),
        ]);
        assert_eq!(parallax_depth_of(&object, &sliders), [0.5, 0.5]);
        assert_eq!(parallax_depth_of(&object, &BTreeMap::new()), [-0.3, -0.3]);
        let scale = object.scale.as_ref().unwrap();
        assert_eq!(dynamic_to_scale(scale, &sliders), Some([2.0; 3]));
    }

    #[test]
    fn a_holding_layer_passes_its_perspective_to_its_children() {
        let layer = |copy: bool, points: [&str; 4]| -> SceneObject {
            serde_json::from_value(serde_json::json!({
                "image": "models/util/composelayer.json",
                "copybackground": copy,
                "size": "200 100",
                "effects": [{ "file": "effects/perspective/effect.json", "passes": [{
                    "constantshadervalues": {
                        "point0": points[0], "point1": points[1],
                        "point2": points[2], "point3": points[3],
                    },
                }] }],
            }))
            .unwrap()
        };
        let place = |warp: Mat4, x: f32, y: f32| {
            let m = Mat4::mul(warp, Mat4::translate(x, y, 0.0)).0;
            [m[12], m[13]]
        };
        // Half the size, moved to the bottom right quarter.
        let quarter = ["0.5 0.5", "1 0.5", "1 1", "0.5 1"];
        let warp = content_warp(&layer(false, quarter)).unwrap();
        assert_eq!(place(warp, 0.0, 0.0), [50.0, -25.0]);
        assert_eq!(place(warp, -100.0, 50.0), [0.0, 0.0]);
        assert_eq!(place(warp, 100.0, -50.0), [100.0, -50.0]);
        // A layer that copies what is below holds nothing.
        assert!(content_warp(&layer(true, quarter)).is_none());
        assert!(content_warp(&layer(false, ["0 0"; 4])).is_none());
    }
    use crate::compare::compare_rgba_images;
    use crate::context::GpuContextConfig;
    use frame_pkg::{PkgArchive, build_synthetic_pkg, build_synthetic_tex_v3};

    #[test]
    fn missing_canvas_size_uses_largest_image_layer() {
        let doc = SceneDocument::parse_str(
            r#"{"general":{"orthogonalprojection":{"auto":true,"width":null,"height":null}},
            "objects":[{"id":1,"image":"a.json","size":"64 64"},
            {"id":2,"image":"b.json","size":"1920.000 1080.000"},
            {"id":3,"particle":"p.json","size":"9999 9999"}]}"#,
        )
        .unwrap();
        let size = |o: &SceneObject| o.size.as_deref().and_then(parse_vec2_str);
        assert_eq!(largest_image_size(&doc.objects, size), Some((1920, 1080)));
        assert_eq!(largest_image_size(&doc.objects, |_| None), None);
        assert_eq!(largest_image_size(&[], size), None);
    }

    #[test]
    fn headless_scene_renderer_composites_layered_pkg_scene_accurately() {
        let cfg = GpuContextConfig::default();
        let instance = GpuContext::create_instance(cfg);
        let gpu = GpuContext::new(instance, None, cfg).expect("headless GPU context");

        // Solid green 4x4 RGBA8 background texture + solid red 4x4 texture with alpha=0.5 overlay.
        let green_tex =
            build_synthetic_tex_v3(0, 0, 4, 4, 4, 4, -1, false, &[0, 200, 0, 255].repeat(16));
        let red_tex =
            build_synthetic_tex_v3(0, 0, 4, 4, 4, 4, -1, false, &[200, 0, 0, 255].repeat(16));

        let scene_json = br#"{
            "general": {
                "orthogonalprojection": { "width": 64, "height": 64 },
                "clearcolor": "0 0 0"
            },
            "objects": [
                {
                    "id": 1,
                    "name": "BG",
                    "image": "models/bg.json",
                    "origin": "32 32 0",
                    "size": "64 64",
                    "scale": "1 1 1",
                    "alpha": 1.0
                },
                {
                    "id": 2,
                    "name": "FG",
                    "image": "models/fg.json",
                    "origin": "32 32 0",
                    "size": "32 32",
                    "scale": "1 1 1",
                    "alpha": 0.5
                }
            ]
        }"#;
        let bg_model = br#"{"material":"materials/bg.json"}"#;
        let fg_model = br#"{"material":"materials/fg.json"}"#;
        let bg_mat = br#"{"passes":[{"shader":"fallback_test","textures":["bg"]}]}"#;
        let fg_mat =
            br#"{"passes":[{"shader":"fallback_test","blending":"translucent","textures":["fg"]}]}"#;

        let pkg_bytes = build_synthetic_pkg(
            "PKGV0002",
            &[
                ("scene.json", scene_json),
                ("models/bg.json", bg_model),
                ("models/fg.json", fg_model),
                ("materials/bg.json", bg_mat),
                ("materials/fg.json", fg_mat),
                ("materials/bg.tex", &green_tex),
                ("materials/fg.tex", &red_tex),
            ],
        );
        let pkg = PkgArchive::from_bytes(pkg_bytes).unwrap();
        let assets = SceneAssetSource::from_parts(Some(pkg), None, None);

        let renderer = SceneRenderer::load(&gpu, &assets, wgpu::TextureFormat::Rgba8Unorm)
            .expect("load synthetic scene");
        assert_eq!(renderer.report().rendered_layers, 2);

        let rgba = renderer
            .render_to_rgba(&gpu, 64, 64, 0.0, None)
            .expect("render offscreen RGBA");
        assert_eq!(rgba.len(), 64 * 64 * 4);

        let corner_idx = (2 * 64 + 2) * 4;
        assert!(rgba[corner_idx] < 5);
        assert!((rgba[corner_idx + 1] as i32 - 200).abs() <= 2);
        assert!(rgba[corner_idx + 2] < 5);

        let center_idx = (32 * 64 + 32) * 4;
        assert!((rgba[center_idx] as i32 - 100).abs() <= 3);
        assert!((rgba[center_idx + 1] as i32 - 100).abs() <= 3);
        assert!(rgba[center_idx + 2] < 5);
    }

    #[test]
    fn layers_share_animations_reduced_to_their_size_on_screen() {
        let gpu = headless_gpu();
        // A page with two frames of 160x160: one red, one green.
        let half = |color: [u8; 4]| color.repeat(160);
        let row = [half([255, 0, 0, 255]), half([0, 255, 0, 255])].concat();
        let mut sheet =
            build_synthetic_tex_v3(0, 0, 320, 160, 320, 160, -1, false, &row.repeat(160));
        sheet.extend_from_slice(b"TEXS0002\0");
        sheet.extend_from_slice(&2u32.to_le_bytes());
        for x in [0.0f32, 160.0] {
            sheet.extend_from_slice(&0u32.to_le_bytes());
            for value in [0.5, x, 0.0, 160.0, 0.0, 0.0, 160.0] {
                sheet.extend_from_slice(&value.to_le_bytes());
            }
        }
        let scene = |scale: &str| {
            format!(
                r#"{{
                    "general": {{
                        "orthogonalprojection": {{ "width": 2560, "height": 1440 }},
                        "clearcolor": "0 0 0"
                    }},
                    "objects": [
                        {{
                            "id": 1, "name": "Group", "image": "models/bg.json", "alpha": 0,
                            "origin": "640 720 0", "scale": "0.5 0.5 1"
                        }},
                        {{ "name": "Child", "parent": 1, "image": "models/bg.json", "size": "800 800" }},
                        {{
                            "name": "Other", "image": "models/bg.json", "origin": "1920 720 0",
                            "size": "400 400", "scale": {scale}
                        }}
                    ]
                }}"#
            )
        };
        let vert = br#"
uniform mat4 g_ModelViewProjectionMatrix;
uniform vec4 g_Texture0Rotation;
uniform vec2 g_Texture0Translation;
attribute vec3 a_Position;
attribute vec2 a_TexCoord;
varying vec2 v_TexCoord;
void main() {
    gl_Position = mul(vec4(a_Position, 1.0), g_ModelViewProjectionMatrix);
    v_TexCoord = g_Texture0Translation + a_TexCoord.x * g_Texture0Rotation.xy
        + a_TexCoord.y * g_Texture0Rotation.zw;
}
"#;
        let frag = br#"
uniform sampler2D g_Texture0;
uniform vec4 g_Color4;
varying vec2 v_TexCoord;
void main() {
    gl_FragColor = texSample2D(g_Texture0, v_TexCoord) * g_Color4;
}
"#;
        let load = |scale: &str| {
            let scene = scene(scale);
            let files: [(&str, &[u8]); 6] = [
                ("shaders/genericimage2.vert", vert),
                ("shaders/genericimage2.frag", frag),
                ("scene.json", scene.as_bytes()),
                ("models/bg.json", br#"{"material":"materials/bg.json"}"#),
                (
                    "materials/bg.json",
                    br#"{"passes":[{"shader":"genericimage2","textures":["bg"],"combos":{"SPRITESHEET":1}}]}"#,
                ),
                ("materials/bg.tex", &sheet),
            ];
            let pkg = PkgArchive::from_bytes(build_synthetic_pkg("PKGV0002", &files)).expect("pkg");
            let assets = SceneAssetSource::from_parts(Some(pkg), None, None);
            SceneRenderer::load_offscreen_for_viewport(&gpu, &assets, Some((256, 144)))
                .expect("load scene")
        };
        let sheets = |renderer: &SceneRenderer| -> Vec<Arc<SpriteSheet>> {
            let sheet_of = |node: &SceneNode| match node {
                SceneNode::Image(layer) => Some(Arc::clone(&layer.spritesheet.as_ref()?.sheet)),
                _ => None,
            };
            renderer.nodes.iter().filter_map(sheet_of).collect()
        };

        // Both layers take 40x40 pixels.
        let renderer = load(r#""1 1 1""#);
        let shared = sheets(&renderer);
        assert_eq!(shared.len(), 3);
        assert!(shared.iter().all(|sheet| Arc::ptr_eq(sheet, &shared[0])));
        assert_eq!(shared[0].page_sizes, [(100, 50)]);
        for (time, expected) in [(0.1, [255, 0, 0]), (0.6, [0, 255, 0])] {
            let rgba = renderer
                .render_to_rgba(&gpu, 256, 144, time, None)
                .expect("frame");
            for x in [64 - 18, 64, 64 + 18, 192 - 18, 192 + 18] {
                let at = (72 * 256 + x) * 4;
                let color = [0, 1, 2].map(|c| i32::from(rgba[at + c]));
                assert!(is_near(color, expected), "{color:?} at {x}");
            }
            assert_eq!(rgba[(72 * 256 + 128) * 4], 0);
        }

        // A script can make this one as large as it wants.
        let grows = r#"{ "script": "export function update(v) { return v; }", "value": "1 1 1" }"#;
        assert_eq!(sheets(&load(grows))[0].page_sizes, [(320, 160)]);
    }

    #[test]
    fn a_video_of_a_hidden_layer_still_plays_for_a_particle_system() {
        let cfg = GpuContextConfig::default();
        let instance = GpuContext::create_instance(cfg);
        let gpu = GpuContext::new(instance, None, cfg).expect("headless GPU context");
        let tex = build_synthetic_tex_v3(0, 0, 4, 4, 4, 4, -1, false, &[0, 200, 0, 255].repeat(16));
        let shown = |objects: &str| {
            let scene = format!(
                r#"{{"general":{{"orthogonalprojection":{{"width":64,"height":64}}}},
                    "objects":[{objects}]}}"#
            );
            let pkg_bytes = build_synthetic_pkg(
                "PKGV0002",
                &[
                    ("scene.json", scene.as_bytes()),
                    ("models/clip.json", br#"{"material":"materials/clip.json"}"#),
                    (
                        "materials/clip.json",
                        br#"{"passes":[{"shader":"fallback_test","textures":["clip"]}]}"#,
                    ),
                    (
                        "particles/clip.json",
                        br#"{"material":"materials/clip.json","maxcount":8,
                             "emitter":[{"name":"sphererandom","rate":4}],
                             "renderer":[{"name":"sprite"}]}"#,
                    ),
                    ("materials/clip.tex", &tex),
                ],
            );
            let pkg = PkgArchive::from_bytes(pkg_bytes).unwrap();
            let assets = SceneAssetSource::from_parts(Some(pkg), None, None);
            let renderer = SceneRenderer::load(&gpu, &assets, wgpu::TextureFormat::Rgba8Unorm)
                .expect("load scene");
            let SceneNode::Image(layer) = &renderer.nodes[0] else {
                panic!("the first node is not an image layer");
            };
            let video = Arc::clone(&layer.passes[0].textures[0]);
            renderer.is_video_shown(&video)
        };
        let layer = |id: u32, more: &str| {
            format!(
                r#"{{"id":{id},"name":"L{id}","image":"models/clip.json","size":"64 64"{more}}}"#
            )
        };
        let clear = layer(1, r#","alpha":0.0"#);
        let particles = r#"{"id":9,"name":"P","particle":"particles/clip.json"}"#;
        assert!(shown(&layer(1, "")));
        assert!(!shown(&clear));
        assert!(!shown(&format!("{clear},{}", layer(2, r#","alpha":0.0"#))));
        assert!(shown(&format!("{clear},{}", layer(2, ""))));
        assert!(shown(&format!("{clear},{particles}")));
    }

    #[test]
    fn text_with_a_point_size_that_is_not_a_number_is_drawn_at_the_default_size() {
        let cfg = GpuContextConfig::default();
        let instance = GpuContext::create_instance(cfg);
        let gpu = GpuContext::new(instance, None, cfg).expect("headless GPU context");
        let draw = |size: &str| {
            let scene = format!(
                r#"{{"general":{{"orthogonalprojection":{{"width":64,"height":64}}}},
                    "objects":[{{"id":1,"name":"T","text":"abc","pointsize":{size},
                                 "origin":"32 32 0","size":"64 64"}}]}}"#
            );
            let pkg = build_synthetic_pkg("PKGV0002", &[("scene.json", scene.as_bytes())]);
            let assets = SceneAssetSource::from_parts(PkgArchive::from_bytes(pkg).ok(), None, None);
            SceneRenderer::load(&gpu, &assets, wgpu::TextureFormat::Rgba8Unorm)
                .expect("load text scene")
                .render_to_rgba(&gpu, 64, 64, 0.0, None)
                .expect("render offscreen RGBA")
        };
        assert_eq!(draw(r#""nan""#), draw("24"));
    }

    /// Loads a 64x64 scene with these extra files and draws its first frame.
    fn draw_scene(scene: &[u8], files: &[(&str, &[u8])]) -> Vec<u8> {
        let cfg = GpuContextConfig::default();
        let instance = GpuContext::create_instance(cfg);
        let gpu = GpuContext::new(instance, None, cfg).expect("headless GPU context");
        let mut entries = vec![("scene.json", scene)];
        entries.extend_from_slice(files);
        let pkg = PkgArchive::from_bytes(build_synthetic_pkg("PKGV0002", &entries)).unwrap();
        let assets = SceneAssetSource::from_parts(Some(pkg), None, None);
        SceneRenderer::load(&gpu, &assets, wgpu::TextureFormat::Rgba8Unorm)
            .expect("load scene")
            .render_to_rgba(&gpu, 64, 64, 0.0, None)
            .expect("render offscreen RGBA")
    }

    #[test]
    fn a_scene_with_damaged_textures_still_shows_its_other_layers() {
        let good =
            build_synthetic_tex_v3(0, 0, 4, 4, 4, 4, -1, false, &[0, 200, 0, 255].repeat(16));
        let empty = build_synthetic_tex_v3(0, 0, 0, 0, 0, 0, -1, false, &[]);
        let wide = build_synthetic_tex_v3(9, 0, 40_000, 1, 40_000, 1, -1, false, &[9; 40_000]);
        let mut bomb = build_synthetic_tex_v3(0, 0, 4, 4, 4, 4, -1, true, &[0; 64]);
        bomb[79..83].copy_from_slice(&(200u32 << 20).to_le_bytes());
        let scene = br#"{
            "general": {"orthogonalprojection": {"width": 64, "height": 64}},
            "objects": [
                {"id": 1, "name": "A", "image": "models/empty.json", "origin": "8 8 0", "size": "16 16"},
                {"id": 2, "name": "B", "image": "models/wide.json", "origin": "56 8 0", "size": "16 16"},
                {"id": 3, "name": "C", "image": "models/bomb.json", "origin": "8 56 0", "size": "16 16"},
                {"id": 4, "name": "D", "image": "models/good.json", "origin": "32 32 0", "size": "32 32"}
            ]
        }"#;
        let mut files: Vec<(String, Vec<u8>)> = Vec::new();
        for (name, tex) in [
            ("empty", empty),
            ("wide", wide),
            ("bomb", bomb),
            ("good", good),
        ] {
            files.push((
                format!("models/{name}.json"),
                format!(r#"{{"material":"materials/{name}.json"}}"#).into_bytes(),
            ));
            files.push((
                format!("materials/{name}.json"),
                format!(r#"{{"passes":[{{"shader":"fallback_test","textures":["{name}"]}}]}}"#)
                    .into_bytes(),
            ));
            files.push((format!("materials/{name}.tex"), tex));
        }
        let files: Vec<(&str, &[u8])> = files.iter().map(|(n, d)| (&n[..], &d[..])).collect();
        let rgba = draw_scene(scene, &files);
        let center = (32 * 64 + 32) * 4;
        assert!((i32::from(rgba[center + 1]) - 200).abs() <= 2);
        assert!(rgba[center] < 5);
    }

    #[test]
    fn effect_textures_beyond_the_last_slot_are_ignored() {
        let tex = build_synthetic_tex_v3(0, 0, 4, 4, 4, 4, -1, false, &[0, 200, 0, 255].repeat(16));
        let vert = b"
attribute vec3 a_Position;
attribute vec2 a_TexCoord;
varying vec2 v_TexCoord;
void main() { gl_Position = vec4(a_Position, 1.0); v_TexCoord = a_TexCoord; }
";
        let frag = br#"
uniform sampler2D g_Texture0;
uniform sampler2D g_Texture88888888888; // {"default":"util/white"}
varying vec2 v_TexCoord;
void main() { gl_FragColor = texSample2D(g_Texture0, v_TexCoord); }
"#;
        draw_scene(
            br#"{
                "general": {"orthogonalprojection": {"width": 64, "height": 64}},
                "objects": [{"id": 1, "name": "A", "image": "models/a.json", "origin": "32 32 0",
                             "size": "64 64", "effects": [{"file": "effects/e.json"}]}]
            }"#,
            &[
                ("models/a.json", br#"{"material":"materials/a.json"}"#),
                (
                    "materials/a.json",
                    br#"{"passes":[{"shader":"fallback_test","textures":["a"]}]}"#,
                ),
                ("materials/a.tex", &tex),
                (
                    "effects/e.json",
                    br#"{"passes":[{"material":"materials/e.json",
                         "bind":[{"name":"previous","index":0},{"name":"previous","index":1e30}]}]}"#,
                ),
                ("materials/e.json", br#"{"passes":[{"shader":"e"}]}"#),
                ("shaders/e.vert", vert),
                ("shaders/e.frag", frag),
            ],
        );
    }

    #[test]
    fn unnamed_object_before_a_parented_layer_keeps_the_parent_transform() {
        let cfg = GpuContextConfig::default();
        let instance = GpuContext::create_instance(cfg);
        let gpu = GpuContext::new(instance, None, cfg).expect("headless GPU context");

        let green_tex =
            build_synthetic_tex_v3(0, 0, 4, 4, 4, 4, -1, false, &[0, 200, 0, 255].repeat(16));
        let red_tex =
            build_synthetic_tex_v3(0, 0, 4, 4, 4, 4, -1, false, &[200, 0, 0, 255].repeat(16));

        // The first object has no name, so object indices and named-layer indices differ by one.
        // `Child` sits 32 units right of `Parent`, whose script moves it from x = 16 to x = 8
        // once the scene runs: `Child` has to follow, from x = 48 to x = 40.
        let scene_json = br#"{
            "general": {
                "orthogonalprojection": { "width": 64, "height": 64 },
                "clearcolor": "0 0 0"
            },
            "objects": [
                { "id": 1, "origin": "0 0 0" },
                {
                    "id": 2,
                    "name": "Parent",
                    "image": "models/bg.json",
                    "origin": {
                        "script": "export function update(value) { value.x = 8; return value; }",
                        "value": "16 32 0"
                    },
                    "size": "16 16"
                },
                {
                    "id": 3,
                    "name": "Child",
                    "parent": 2,
                    "image": "models/fg.json",
                    "origin": "32 0 0",
                    "size": "16 16"
                }
            ]
        }"#;
        let pkg_bytes = build_synthetic_pkg(
            "PKGV0002",
            &[
                ("scene.json", scene_json),
                ("models/bg.json", br#"{"material":"materials/bg.json"}"#),
                ("models/fg.json", br#"{"material":"materials/fg.json"}"#),
                (
                    "materials/bg.json",
                    br#"{"passes":[{"shader":"fallback_test","textures":["bg"]}]}"#,
                ),
                (
                    "materials/fg.json",
                    br#"{"passes":[{"shader":"fallback_test","textures":["fg"]}]}"#,
                ),
                ("materials/bg.tex", &green_tex),
                ("materials/fg.tex", &red_tex),
            ],
        );
        let pkg = PkgArchive::from_bytes(pkg_bytes).unwrap();
        let assets = SceneAssetSource::from_parts(Some(pkg), None, None);

        let renderer = SceneRenderer::load(&gpu, &assets, wgpu::TextureFormat::Rgba8Unorm)
            .expect("load parented scene");
        let rgba = renderer
            .render_to_rgba(&gpu, 64, 64, 0.0, None)
            .expect("render offscreen RGBA");

        // x = 34 is covered by `Child` only after it has moved with its parent.
        let child = (32 * 64 + 34) * 4;
        assert!(rgba[child] > 190, "child is not placed relative to parent");
        assert!(rgba[child + 1] < 5);
    }

    #[test]
    fn multi_pass_effect_graph_animates_over_time_with_fbo_ping_pong() {
        let cfg = GpuContextConfig::default();
        let instance = GpuContext::create_instance(cfg);
        let gpu = GpuContext::new(instance, None, cfg).expect("headless GPU context");

        let gray_tex = build_synthetic_tex_v3(
            0,
            0,
            4,
            4,
            4,
            4,
            -1,
            false,
            &[100, 100, 100, 255].repeat(16),
        );

        let scene_json = br#"{
            "general": {
                "orthogonalprojection": { "width": 64, "height": 64 },
                "clearcolor": "0 0 0"
            },
            "objects": [{
                "id": 1,
                "name": "AnimatedLayer",
                "image": "models/bg.json",
                "origin": "32 32 0",
                "size": "64 64",
                "effects": [{
                    "file": "effects/pulse_test/effect.json",
                    "visible": true,
                    "passes": [{ "constantshadervalues": { "boost": 0.5 } }, {}]
                }]
            }]
        }"#;
        let effect_json = br#"{
            "passes": [
                {
                    "material": "materials/effects/p0.json",
                    "target": "_rt_Half",
                    "bind": [{ "name": "previous", "index": 0 }]
                },
                {
                    "material": "materials/effects/p1.json",
                    "bind": [
                        { "name": "_rt_Half", "index": 0 },
                        { "name": "previous", "index": 1 }
                    ]
                }
            ],
            "fbos": [{ "name": "_rt_Half", "scale": 2 }]
        }"#;
        let p0_mat = br#"{"passes":[{"shader":"effects/p0"}]}"#;
        let p1_mat = br#"{"passes":[{"shader":"effects/p1"}]}"#;
        let p0_vert = br#"
attribute vec3 a_Position;
attribute vec2 a_TexCoord;
varying vec2 v_TexCoord;
void main() {
    gl_Position = vec4(a_Position, 1.0);
    v_TexCoord = a_TexCoord;
}
"#;
        let p0_frag = br#"
uniform sampler2D g_Texture0;
uniform float g_Time;
uniform float g_Boost; // {"material":"boost","default":0.2}
varying vec2 v_TexCoord;
void main() {
    vec4 c = texSample2D(g_Texture0, v_TexCoord);
    c.r = saturate(c.r + g_Boost * abs(sin(g_Time)));
    gl_FragColor = c;
}
"#;
        let p1_vert = br#"
uniform mat4 g_ModelViewProjectionMatrix;
attribute vec3 a_Position;
attribute vec2 a_TexCoord;
varying vec2 v_TexCoord;
void main() {
    gl_Position = mul(vec4(a_Position, 1.0), g_ModelViewProjectionMatrix);
    v_TexCoord = a_TexCoord;
}
"#;
        let p1_frag = br#"
uniform sampler2D g_Texture0;
uniform sampler2D g_Texture1;
varying vec2 v_TexCoord;
void main() {
    vec4 fx = texSample2D(g_Texture0, v_TexCoord);
    vec4 orig = texSample2D(g_Texture1, v_TexCoord);
    gl_FragColor = mix(orig, fx, 1.0);
}
"#;

        let pkg_bytes = build_synthetic_pkg(
            "PKGV0002",
            &[
                ("scene.json", scene_json),
                ("models/bg.json", br#"{"material":"materials/bg.json"}"#),
                (
                    "materials/bg.json",
                    br#"{"passes":[{"shader":"fallback_test","textures":["bg"]}]}"#,
                ),
                ("materials/bg.tex", &gray_tex),
                ("effects/pulse_test/effect.json", effect_json),
                ("materials/effects/p0.json", p0_mat),
                ("materials/effects/p1.json", p1_mat),
                ("shaders/effects/p0.vert", p0_vert),
                ("shaders/effects/p0.frag", p0_frag),
                ("shaders/effects/p1.vert", p1_vert),
                ("shaders/effects/p1.frag", p1_frag),
            ],
        );
        let pkg = PkgArchive::from_bytes(pkg_bytes).unwrap();
        let assets = SceneAssetSource::from_parts(Some(pkg), None, None);

        let renderer = SceneRenderer::load_offscreen(&gpu, &assets).expect("load animated scene");
        assert_eq!(renderer.report().effects_loaded, 1);
        assert_eq!(renderer.report().effect_passes_compiled, 2);

        let frame_t0 = renderer.render_to_rgba(&gpu, 64, 64, 0.0, None).unwrap();
        let frame_t1 = renderer
            .render_to_rgba(&gpu, 64, 64, std::f32::consts::FRAC_PI_2, None)
            .unwrap();

        // At t=0: sin(0)=0 -> red ~100. At t=pi/2: sin(pi/2)=1 -> red ~100 + 127 = ~227!
        let center = (32 * 64 + 32) * 4;
        assert!((frame_t0[center] as i32 - 100).abs() <= 3);
        assert!(frame_t1[center] > 215);

        let diff = compare_rgba_images(64, 64, &frame_t0, &frame_t1, None).unwrap();
        assert!(diff.mae > 30.0);
    }

    #[test]
    fn particle_system_emits_and_moves_over_time_with_r8_swizzle() {
        let cfg = GpuContextConfig::default();
        let instance = GpuContext::create_instance(cfg);
        let gpu = GpuContext::new(instance, None, cfg).expect("headless GPU context");

        // R8 single-channel solid white alpha mask (format_id = 9).
        let r8_tex = build_synthetic_tex_v3(9, 0, 4, 4, 4, 4, -1, false, &[255u8; 16]);

        let scene_json = br#"{
            "general": {
                "orthogonalprojection": { "width": 64, "height": 64 },
                "clearcolor": "0 0 0"
            },
            "objects": [{
                "id": 10,
                "name": "SnowTest",
                "particle": "particles/snow.json",
                "origin": "32 32 0",
                "scale": "1 1 1",
                "visible": true
            }]
        }"#;
        let particle_json = br#"{
            "material": "materials/particle/snow.json",
            "maxcount": 32,
            "starttime": 0,
            "emitter": [{
                "name": "boxrandom",
                "origin": "0 0 0",
                "distancemin": "0 0 0",
                "distancemax": "12 12 0",
                "rate": 0,
                "instantaneous": 16
            }],
            "initializer": [
                { "name": "lifetimerandom", "min": 5.0, "max": 6.0 },
                { "name": "sizerandom", "min": 8.0, "max": 8.0 },
                { "name": "velocityrandom", "min": "12 -10 0", "max": "16 -12 0" }
            ],
            "operator": [
                { "name": "movement", "drag": 0.0, "gravity": "0 0 0" }
            ],
            "renderer": [{ "name": "sprite" }]
        }"#;
        let particle_mat = br#"{
            "passes": [{
                "blending": "additive",
                "textures": ["particle/snow"]
            }]
        }"#;

        let pkg_bytes = build_synthetic_pkg(
            "PKGV0002",
            &[
                ("scene.json", scene_json),
                ("particles/snow.json", particle_json),
                ("materials/particle/snow.json", particle_mat),
                ("materials/particle/snow.tex", &r8_tex),
            ],
        );
        let pkg = PkgArchive::from_bytes(pkg_bytes).unwrap();
        let assets = SceneAssetSource::from_parts(Some(pkg), None, None);

        let renderer = SceneRenderer::load_offscreen(&gpu, &assets).expect("load particle scene");
        assert_eq!(renderer.report().particles_loaded, 1);

        let frame_t0 = renderer.render_to_rgba(&gpu, 64, 64, 0.0, None).unwrap();
        let frame_t1 = renderer.render_to_rgba(&gpu, 64, 64, 1.0, None).unwrap();

        // Confirm R8 swizzle rendered neutral white particles (R == G == B > 100), never solid red!
        let mut bright_white_pixels = 0usize;
        for px in frame_t0.as_chunks::<4>().0 {
            if px[0] > 100 {
                assert!(
                    (px[0] as i32 - px[1] as i32).abs() <= 2
                        && (px[0] as i32 - px[2] as i32).abs() <= 2,
                    "expected neutral white from R8 particle swizzle, got RGBA={px:?}"
                );
                bright_white_pixels += 1;
            }
        }
        assert!(
            bright_white_pixels >= 16,
            "expected visible emitted particles at t=0, got {bright_white_pixels} lit pixels"
        );

        // Confirm particles moved across the frame between t=0.0 and t=1.0.
        let diff = compare_rgba_images(64, 64, &frame_t0, &frame_t1, None).unwrap();
        assert!(
            diff.mae > 1.0,
            "expected particle motion between t=0 and t=1, got mae={}",
            diff.mae
        );
    }

    #[test]
    fn puppet_mesh_assembles_atlas_and_animates_via_gpu_skinning() {
        use frame_pkg::{
            MdlBoneKeyframe, MdlVertex, SyntheticMdlAnimation, build_synthetic_puppet_mdl,
        };

        let cfg = GpuContextConfig::default();
        let instance = GpuContext::create_instance(cfg);
        let gpu = GpuContext::new(instance, None, cfg).expect("headless GPU context");

        let red_tex =
            build_synthetic_tex_v3(0, 0, 4, 4, 4, 4, -1, false, &[220, 40, 40, 255].repeat(16));

        // Quad sits in bind-pose at x in [-28, -12], y in [-8, 8] (left side of atlas),
        // controlled 100% by bone 0 (`bind_pos = (-20, 0)`).
        // `default_local_poses` moves bone 0 to `(+12, 0)` (right of center), and animation 77
        // slides bone 0 across from `(+12, 0)` to `(-12, 0)` over 1 second (30 frames @ 30 fps).
        let mk_v = |x: f32, y: f32, u: f32, v: f32| MdlVertex {
            position: [x, y, 0.0],
            normal: [0.0, 0.0, 1.0],
            tangent: [1.0, 0.0, 0.0, 1.0],
            tex_coord: [u, v],
            tex_coord_extra: [0.0, 0.0],
            blend_indices: [0, 0, 0, 0],
            blend_weights: [1.0, 0.0, 0.0, 0.0],
        };
        let verts = vec![
            mk_v(-28.0, 8.0, 0.0, 0.0),
            mk_v(-28.0, -8.0, 0.0, 1.0),
            mk_v(-12.0, -8.0, 1.0, 1.0),
            mk_v(-12.0, 8.0, 1.0, 0.0),
        ];
        let indices = vec![0u16, 1, 2, 0, 2, 3];
        let bind_m = Mat4::translate(-20.0, 0.0, 0.0).0;
        let default_m = Mat4::translate(12.0, 0.0, 0.0).0;
        let kf_start = MdlBoneKeyframe {
            position: [12.0, 0.0, 0.0],
            rotation: [0.0; 3],
            scale: [1.0; 3],
        };
        let kf_end = MdlBoneKeyframe {
            position: [-12.0, 0.0, 0.0],
            rotation: [0.0; 3],
            scale: [1.0; 3],
        };
        let mdl_bytes = build_synthetic_puppet_mdl(
            "materials/cat.json",
            &verts,
            &indices,
            &[(-1, bind_m, default_m)],
            &[SyntheticMdlAnimation {
                id: 77,
                name: "Slide",
                mode: "single",
                fps: 1.0,
                frame_count: 1,
                bone_tracks: vec![vec![kf_start, kf_end]],
            }],
        );

        let scene_json = br#"{
            "general": {
                "orthogonalprojection": { "width": 64, "height": 64 },
                "clearcolor": "0 0 0"
            },
            "objects": [{
                "id": 1,
                "name": "PuppetCat",
                "image": "models/cat.json",
                "origin": "32 32 0",
                "size": "64 64",
                "animationlayers": [{
                    "animation": 77,
                    "additive": true,
                    "blend": 1.0,
                    "rate": 1.0,
                    "visible": true
                }]
            }]
        }"#;
        let model_json = br#"{"material":"materials/cat.json","puppet":"models/cat_puppet.mdl"}"#;
        let mat_json = br#"{"passes":[{"shader":"fallback_test","textures":["cat"]}]}"#;

        let pkg_bytes = build_synthetic_pkg(
            "PKGV0002",
            &[
                ("scene.json", scene_json),
                ("models/cat.json", model_json),
                ("models/cat_puppet.mdl", &mdl_bytes),
                ("materials/cat.json", mat_json),
                ("materials/cat.tex", &red_tex),
            ],
        );
        let pkg = PkgArchive::from_bytes(pkg_bytes).unwrap();
        let assets = SceneAssetSource::from_parts(Some(pkg), None, None);

        let renderer = SceneRenderer::load_offscreen(&gpu, &assets).expect("load puppet scene");
        assert_eq!(renderer.report().puppets_loaded, 1);

        // At t=0.0: assembled default pose centers quad at (32 + 12, 32) = (44, 32) -> right side is red!
        let frame_t0 = renderer.render_to_rgba(&gpu, 64, 64, 0.0, None).unwrap();
        let px_right_t0 = (32 * 64 + 44) * 4;
        let px_left_t0 = (32 * 64 + 20) * 4;
        assert!(
            frame_t0[px_right_t0] > 200,
            "expected puppet assembled on right at t=0, got R={}",
            frame_t0[px_right_t0]
        );
        assert!(
            frame_t0[px_left_t0] < 10,
            "expected left side empty at t=0, got R={}",
            frame_t0[px_left_t0]
        );

        // At t=1.0: animation moves bone 0 to (-12, 0) -> world (20, 32) -> left side is red!
        let frame_t1 = renderer.render_to_rgba(&gpu, 64, 64, 1.0, None).unwrap();
        assert!(
            frame_t1[px_left_t0] > 200,
            "expected puppet animated to left at t=1, got R={}",
            frame_t1[px_left_t0]
        );
        assert!(
            frame_t1[px_right_t0] < 10,
            "expected right side empty at t=1, got R={}",
            frame_t1[px_right_t0]
        );
    }

    #[test]
    fn a_layer_follows_a_bone_until_a_timeline_reaches_an_event() {
        // Workshop 3230719120: the images on a helmet follow the head, and the first ones give way to
        // the next when their timeline ends.
        let gpu = headless_gpu();
        let place = |x: f32| frame_pkg::MdlBoneKeyframe {
            position: [x, 0.0, 0.0],
            rotation: [0.0; 3],
            scale: [1.0; 3],
        };
        let corner = frame_pkg::MdlVertex {
            position: [0.0; 3],
            normal: [0.0, 0.0, 1.0],
            tangent: [1.0, 0.0, 0.0, 1.0],
            tex_coord: [0.0; 2],
            tex_coord_extra: [0.0; 2],
            blend_indices: [0; 4],
            blend_weights: [1.0, 0.0, 0.0, 0.0],
        };
        let rest = Mat4::translate(12.0, 0.0, 0.0).0;
        let puppet = frame_pkg::build_synthetic_puppet_mdl(
            "materials/head.json",
            &[corner; 3],
            &[0, 1, 2],
            &[(-1, rest, rest)],
            &[frame_pkg::SyntheticMdlAnimation {
                id: 77,
                name: "Slide",
                mode: "single",
                fps: 1.0,
                frame_count: 1,
                bone_tracks: vec![vec![place(12.0), place(-12.0)]],
            }],
        );
        let follow = "let offset;
            export function update(value) {
                const bone = thisScene.getLayer('Head').getBoneTransform(0).translation();
                offset = offset || value.subtract(bone);
                return offset.add(bone); }";
        let vanish = "export function animationEvent(event) {
                if (event.name === 'end') thisLayer.visible = false; }";
        let scene = serde_json::json!({
            "general": {
                "orthogonalprojection": { "width": 64, "height": 64 }, "clearcolor": "0 0 0",
            },
            "objects": [
                {
                    "id": 1, "name": "Head", "image": "models/head.json", "origin": "32 32 0",
                    "size": "64 64", "animationlayers": [{ "animation": 77 }],
                },
                {
                    "id": 2, "name": "Mask", "image": "models/mask.json", "size": "4 4",
                    "origin": { "script": follow, "value": "44 40 0" },
                    "angles": {
                        "script": vanish, "value": "0 0 0",
                        "animation": {
                            "c0": [{ "frame": 0, "value": 0 }, { "frame": 10, "value": 0 }],
                            "options": {
                                "events": [{ "frame": 10, "name": "end" }],
                                "fps": 10, "length": 10, "mode": "single",
                            },
                        },
                    },
                },
            ],
        })
        .to_string();
        let white = build_synthetic_tex_v3(0, 0, 4, 4, 4, 4, -1, false, &[255; 64]);
        let renderer = load_test_scene(
            &gpu,
            &[
                ("scene.json", scene.as_bytes()),
                (
                    "models/head.json",
                    br#"{"material":"materials/head.json","puppet":"models/head_puppet.mdl"}"#,
                ),
                ("models/head_puppet.mdl", &puppet),
                ("models/mask.json", br#"{"material":"materials/head.json"}"#),
                (
                    "materials/head.json",
                    br#"{"passes":[{"shader":"genericimage2","textures":["head"]}]}"#,
                ),
                ("materials/head.tex", &white),
            ],
        );
        let mask_at = |time: f32| {
            renderer.render_to_rgba(&gpu, 64, 64, time, None).unwrap();
            renderer.layer_places().remove(1)
        };
        assert_eq!(mask_at(0.0), ("Mask".to_string(), true, [44.0, 40.0, 0.0]));
        assert_eq!(mask_at(0.5), ("Mask".to_string(), true, [32.0, 40.0, 0.0]));
        assert_eq!(mask_at(1.0), ("Mask".to_string(), false, [20.0, 40.0, 0.0]));
    }

    #[test]
    fn scripted_text_layer_renders_and_updates_when_script_changes() {
        let cfg = GpuContextConfig::default();
        let instance = GpuContext::create_instance(cfg);
        let gpu = GpuContext::new(instance, None, cfg).expect("headless gpu");
        let scene_json = br#"{
            "general": {
                "clearcolor": "0 0 0",
                "orthogonalprojection": { "width": 256, "height": 128 }
            },
            "objects": [{
                "id": 1,
                "name": "LiveClock",
                "origin": "128 64 0",
                "size": "240 100",
                "pointsize": 36.0,
                "horizontalalign": "center",
                "verticalalign": "center",
                "color": "1 1 1",
                "alpha": 1.0,
                "text": {
                    "value": "00:00",
                    "script": "export function update(v) { return engine.runtime < 0.5 ? '11:11' : '88:88'; }"
                }
            }]
        }"#;
        let pkg_bytes = build_synthetic_pkg("PKGV0002", &[("scene.json", scene_json)]);
        let pkg = PkgArchive::from_bytes(pkg_bytes).unwrap();
        let assets = SceneAssetSource::from_parts(Some(pkg), None, None);

        let renderer = SceneRenderer::load_offscreen(&gpu, &assets).expect("load text scene");
        assert_eq!(renderer.report().texts_loaded, 1);
        assert_eq!(renderer.report().scripts_loaded, 1);

        let f0 = renderer.render_to_rgba(&gpu, 256, 128, 0.1, None).unwrap();
        let f1 = renderer.render_to_rgba(&gpu, 256, 128, 1.0, None).unwrap();

        let lit_f0 = f0
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|px| px[0] > 128)
            .count();
        let lit_f1 = f1
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|px| px[0] > 128)
            .count();
        assert!(
            lit_f0 > 50,
            "expected visible glyphs at t=0.1, lit={lit_f0}"
        );
        assert!(
            lit_f1 > 50,
            "expected visible glyphs at t=1.0, lit={lit_f1}"
        );
        assert_ne!(
            f0, f1,
            "expected rendered text pixels to change between '11:11' and '88:88'"
        );
    }

    #[test]
    fn phase4f_effect_uniform_script_and_get_layer_drive_shader_output() {
        let cfg = GpuContextConfig::default();
        let instance = GpuContext::create_instance(cfg);
        let gpu = GpuContext::new(instance, None, cfg).expect("headless gpu");

        let dark_tex =
            build_synthetic_tex_v3(0, 0, 4, 4, 4, 4, -1, false, &[40, 40, 40, 255].repeat(16));
        let scene_json = br#"{
            "general": {
                "orthogonalprojection": { "width": 64, "height": 64 },
                "clearcolor": "0 0 0"
            },
            "objects": [
                {
                    "id": 1,
                    "name": "Marker",
                    "image": "models/bg.json",
                    "origin": "32 32 0",
                    "size": "64 64",
                    "alpha": 0.8
                },
                {
                    "id": 2,
                    "name": "ScriptedLayer",
                    "image": "models/bg.json",
                    "origin": "32 32 0",
                    "size": "64 64",
                    "effects": [{
                        "file": "effects/script_u/effect.json",
                        "visible": true,
                        "passes": [{
                            "constantshadervalues": {
                                "boost": {
                                    "value": 0.0,
                                    "script": "export function update(v) { const m = thisScene.getLayer('Marker'); return engine.runtime < 0.5 ? 0.0 : (m ? m.alpha : 0.0); }"
                                }
                            }
                        }]
                    }]
                }
            ]
        }"#;
        let effect_json = br#"{ "passes": [{ "material": "materials/eff.json" }] }"#;
        let eff_mat = br#"{ "passes": [{ "shader": "effects/su" }] }"#;
        let su_vert = br#"
uniform mat4 g_ModelViewProjectionMatrix;
attribute vec3 a_Position;
attribute vec2 a_TexCoord;
varying vec2 v_TexCoord;
void main() {
    gl_Position = mul(vec4(a_Position, 1.0), g_ModelViewProjectionMatrix);
    v_TexCoord = a_TexCoord;
}
"#;
        let su_frag = br#"
uniform sampler2D g_Texture0;
uniform float g_Boost; // {"material":"boost","default":0.0}
varying vec2 v_TexCoord;
void main() {
    vec4 c = texSample2D(g_Texture0, v_TexCoord);
    c.r = saturate(c.r + g_Boost);
    gl_FragColor = c;
}
"#;

        let pkg_bytes = build_synthetic_pkg(
            "PKGV0002",
            &[
                ("scene.json", scene_json),
                ("models/bg.json", br#"{"material":"materials/bg.json"}"#),
                (
                    "materials/bg.json",
                    br#"{"passes":[{"shader":"fallback_test","textures":["bg"]}]}"#,
                ),
                ("materials/bg.tex", &dark_tex),
                ("effects/script_u/effect.json", effect_json),
                ("materials/eff.json", eff_mat),
                ("shaders/effects/su.vert", su_vert),
                ("shaders/effects/su.frag", su_frag),
            ],
        );
        let pkg = PkgArchive::from_bytes(pkg_bytes).unwrap();
        let assets = SceneAssetSource::from_parts(Some(pkg), None, None);
        let renderer = SceneRenderer::load_offscreen(&gpu, &assets).expect("load scripted fx");
        assert_eq!(renderer.report().scripts_loaded, 1);

        let f0 = renderer.render_to_rgba(&gpu, 64, 64, 0.1, None).unwrap();
        let f1 = renderer.render_to_rgba(&gpu, 64, 64, 1.0, None).unwrap();
        let center = (32 * 64 + 32) * 4;
        assert!(
            f0[center] < 55,
            "expected low red at t=0.1, got {}",
            f0[center]
        );
        assert!(
            f1[center] > 230,
            "expected boosted red from thisScene.getLayer('Marker').alpha at t=1.0, got {}",
            f1[center]
        );
    }

    #[test]
    fn phase4f_sound_light_and_perspective_camera_scene_loads_and_renders() {
        let cfg = GpuContextConfig::default();
        let instance = GpuContext::create_instance(cfg);
        let gpu = GpuContext::new(instance, None, cfg).expect("headless gpu");

        let white_tex = build_synthetic_tex_v3(
            0,
            0,
            4,
            4,
            4,
            4,
            -1,
            false,
            &[255, 255, 255, 255].repeat(16),
        );
        let scene_json = br#"{
            "camera": {
                "eye": "0 0 100",
                "center": "0 0 0",
                "up": "0 1 0"
            },
            "general": {
                "orthogonalprojection": null,
                "fov": 60.0,
                "nearz": 0.1,
                "farz": 1000.0,
                "clearcolor": "0 0 0",
                "ambientcolor": "0.1 0.1 0.1"
            },
            "objects": [
                {
                    "id": 1,
                    "name": "AmbientMusic",
                    "sound": ["sounds/bgm.wav"],
                    "volume": 0.65,
                    "playbackmode": "loop"
                },
                {
                    "id": 2,
                    "name": "WarmKeyLight",
                    "light": "point",
                    "origin": "0 0 50",
                    "color": "0.9 0.3 0.1",
                    "intensity": 1.0,
                    "radius": 50.0
                },
                {
                    "id": 3,
                    "name": "LitPlane",
                    "image": "models/plane.json",
                    "origin": "0 0 0",
                    "size": "80 80",
                    "scale": "1 1 1"
                }
            ]
        }"#;
        let lit_vert = br#"
uniform mat4 g_ModelViewProjectionMatrix;
uniform vec3 g_LightsPosition[4];
attribute vec3 a_Position;
attribute vec2 a_TexCoord;
varying vec2 v_TexCoord;
varying vec3 v_LightPos;
void main() {
    gl_Position = mul(vec4(a_Position, 1.0), g_ModelViewProjectionMatrix);
    v_TexCoord = a_TexCoord;
    v_LightPos = g_LightsPosition[0];
}
"#;
        let lit_frag = br#"
uniform sampler2D g_Texture0;
uniform vec4 g_LightsColorPremultiplied[3];
uniform vec3 g_LightAmbientColor;
varying vec2 v_TexCoord;
varying vec3 v_LightPos;
void main() {
    vec4 base = texSample2D(g_Texture0, v_TexCoord);
    float d2 = max(dot(v_LightPos, v_LightPos), 1.0);
    vec3 lit = g_LightAmbientColor + g_LightsColorPremultiplied[0].rgb / d2;
    gl_FragColor = vec4(saturate(base.rgb * lit), 1.0);
}
"#;

        let pkg_bytes = build_synthetic_pkg(
            "PKGV0002",
            &[
                ("scene.json", scene_json),
                ("sounds/bgm.wav", b"RIFFfakewavpayload"),
                (
                    "models/plane.json",
                    br#"{"material":"materials/plane.json"}"#,
                ),
                (
                    "materials/plane.json",
                    br#"{"passes":[{"shader":"lit_test","textures":["white"]}]}"#,
                ),
                ("materials/white.tex", &white_tex),
                ("shaders/lit_test.vert", lit_vert),
                ("shaders/lit_test.frag", lit_frag),
            ],
        );
        let pkg = PkgArchive::from_bytes(pkg_bytes).unwrap();
        let assets = SceneAssetSource::from_parts(Some(pkg), None, None);
        let mut renderer =
            SceneRenderer::load(&gpu, &assets, wgpu::TextureFormat::Rgba8Unorm).expect("load 3D");
        assert_eq!(renderer.report().sounds_loaded, 1);
        assert_eq!(renderer.report().lights_loaded, 1);
        assert!(renderer.report().skipped_layers.is_empty());

        let specs = renderer.take_sound_specs();
        assert_eq!(specs.len(), 1);
        assert_eq!(specs[0].name, "AmbientMusic");
        assert!((specs[0].volume - 0.65).abs() < 1e-4);
        assert_eq!(specs[0].mode, SoundPlaybackMode::Loop);
        assert_eq!(specs[0].tracks[0], b"RIFFfakewavpayload");

        let rgba = renderer.render_to_rgba(&gpu, 64, 64, 0.0, None).unwrap();
        let center = (32 * 64 + 32) * 4;
        // Center of perspective plane receives ambient (0.1) + warm key light (0.9, 0.3, 0.1)
        // at distance 50 with radius 50 => (1.0, 0.4, 0.2)!
        assert!(
            rgba[center] > 235,
            "expected warm R~255, got {}",
            rgba[center]
        );
        assert!(
            rgba[center + 1] > 80 && rgba[center + 1] < 130,
            "expected warm G~102, got {}",
            rgba[center + 1]
        );
        assert!(
            rgba[center + 2] > 30 && rgba[center + 2] < 75,
            "expected warm B~51, got {}",
            rgba[center + 2]
        );
    }

    #[test]
    fn fullscreen_effect_layer_is_cropped_once_on_a_narrower_screen() {
        // Workshop 2255303219 (issue #109): a 3:1 canvas on a square screen. The layer samples the
        // scene already cropped to the screen, so drawing it with the scene camera cropped it again.
        let gpu = headless_gpu();
        let white = build_synthetic_tex_v3(0, 0, 4, 4, 4, 4, -1, false, &[255; 64]);
        let vert = br#"
uniform mat4 g_ModelViewProjectionMatrix;
attribute vec3 a_Position;
attribute vec2 a_TexCoord;
varying vec2 v_TexCoord;
void main() {
    gl_Position = mul(vec4(a_Position, 1.0), g_ModelViewProjectionMatrix);
    v_TexCoord = a_TexCoord;
}
"#;
        let frag = br#"
uniform sampler2D g_Texture0;
varying vec2 v_TexCoord;
void main() {
    gl_FragColor = texSample2D(g_Texture0, v_TexCoord);
}
"#;
        // A layer after the effect makes it draw into the scene target instead of the screen.
        let above = r#", { "name": "Corner", "image": "models/bg.json", "origin": "70 6 0",
            "size": "4 4" }"#;
        for above in ["", above] {
            let scene = format!(
                r#"{{
                    "general": {{
                        "orthogonalprojection": {{ "width": 192, "height": 64 }},
                        "clearcolor": "0 0 0"
                    }},
                    "objects": [
                        {{ "name": "Dot", "image": "models/bg.json", "origin": "96 32 0",
                           "size": "20 20" }},
                        {{ "name": "Post", "image": "models/util/fullscreenlayer.json",
                           "effects": [{{ "file": "effects/copy/effect.json" }}] }}{above}
                    ]
                }}"#
            );
            let files: [(&str, &[u8]); 8] = [
                ("scene.json", scene.as_bytes()),
                ("models/bg.json", br#"{"material":"materials/bg.json"}"#),
                (
                    "materials/bg.json",
                    br#"{"passes":[{"shader":"fallback_test","textures":["bg"]}]}"#,
                ),
                ("materials/bg.tex", &white),
                (
                    "effects/copy/effect.json",
                    br#"{"passes":[{"material":"materials/copy.json"}]}"#,
                ),
                (
                    "materials/copy.json",
                    br#"{"passes":[{"shader":"effects/copy"}]}"#,
                ),
                ("shaders/effects/copy.vert", vert),
                ("shaders/effects/copy.frag", frag),
            ];
            let pkg = PkgArchive::from_bytes(build_synthetic_pkg("PKGV0002", &files)).expect("pkg");
            let assets = SceneAssetSource::from_parts(Some(pkg), None, None);
            let renderer =
                SceneRenderer::load_offscreen_for_viewport(&gpu, &assets, Some((64, 64)))
                    .expect("load scene");
            assert_eq!(renderer.report().effects_loaded, 1);
            let rgba = renderer
                .render_to_rgba(&gpu, 64, 64, 0.0, None)
                .expect("frame");
            // The 20 unit dot covers pixels 22..42 of the 64 the screen shows.
            assert!(is_near(color_at(&rgba, 32, 32), [255; 3]));
            for x in [12, 52] {
                let color = color_at(&rgba, x, 32);
                assert!(is_near(color, [0; 3]), "{color:?} at {x}");
            }
        }
    }

    #[test]
    fn phase4f_trailing_fullscreen_compose_eliminates_scene_blit() {
        let cfg = GpuContextConfig::default();
        let instance = GpuContext::create_instance(cfg);
        let gpu = GpuContext::new(instance, None, cfg).expect("headless gpu");

        let blue_tex =
            build_synthetic_tex_v3(0, 0, 4, 4, 4, 4, -1, false, &[20, 40, 200, 255].repeat(16));
        let scene_json = br#"{
            "general": {
                "orthogonalprojection": { "width": 64, "height": 64 },
                "clearcolor": "0 0 0"
            },
            "objects": [
                {
                    "id": 1,
                    "name": "BG",
                    "image": "models/bg.json",
                    "origin": "32 32 0",
                    "size": "64 64"
                },
                {
                    "id": 2,
                    "name": "FinalPost",
                    "image": "models/util/fullscreenlayer.json",
                    "fullscreen": true,
                    "effects": [{
                        "file": "effects/invert/effect.json",
                        "visible": true
                    }]
                }
            ]
        }"#;
        let invert_vert = br#"
attribute vec3 a_Position;
attribute vec2 a_TexCoord;
varying vec2 v_TexCoord;
void main() {
    gl_Position = vec4(a_Position, 1.0);
    v_TexCoord = a_TexCoord;
}
"#;
        let invert_frag = br#"
uniform sampler2D g_Texture0;
varying vec2 v_TexCoord;
void main() {
    vec4 c = texSample2D(g_Texture0, v_TexCoord);
    gl_FragColor = vec4(1.0 - c.rgb, 1.0);
}
"#;
        let pkg_bytes = build_synthetic_pkg(
            "PKGV0002",
            &[
                ("scene.json", scene_json),
                ("models/bg.json", br#"{"material":"materials/bg.json"}"#),
                (
                    "materials/bg.json",
                    br#"{"passes":[{"shader":"fallback_test","textures":["bg"]}]}"#,
                ),
                ("materials/bg.tex", &blue_tex),
                (
                    "effects/invert/effect.json",
                    br#"{"passes":[{"material":"materials/inv.json"}]}"#,
                ),
                (
                    "materials/inv.json",
                    br#"{"passes":[{"shader":"effects/inv"}]}"#,
                ),
                ("shaders/effects/inv.vert", invert_vert),
                ("shaders/effects/inv.frag", invert_frag),
            ],
        );
        let pkg = PkgArchive::from_bytes(pkg_bytes).unwrap();
        let assets = SceneAssetSource::from_parts(Some(pkg), None, None);
        let renderer = SceneRenderer::load_offscreen(&gpu, &assets).expect("load compose scene");
        assert!(
            renderer.scene_rt.is_some(),
            "expected scene_rt allocated for fullscreen compose"
        );
        assert!(
            renderer.scene_blit.is_none(),
            "expected trailing fullscreen compose pass to target FinalSwapchain directly and eliminate scene_blit"
        );

        let rgba = renderer.render_to_rgba(&gpu, 64, 64, 0.0, None).unwrap();
        let center = (32 * 64 + 32) * 4;
        // Inverted [20, 40, 200] => [235, 215, 55]
        assert!((rgba[center] as i32 - 235).abs() <= 3);
        assert!((rgba[center + 1] as i32 - 215).abs() <= 3);
        assert!((rgba[center + 2] as i32 - 55).abs() <= 3);
    }

    #[test]
    fn renders_3d_mdl_meshes_with_depth32float_occlusion() {
        let cfg = GpuContextConfig::default();
        let instance = GpuContext::create_instance(cfg);
        let gpu = GpuContext::new(instance, None, cfg).expect("headless gpu");

        let build_quad_mdl = |mat_path: &str| -> Vec<u8> {
            let mut b = Vec::new();
            let flags: u32 = 0x0F; // pos + normal + tangent + uv
            b.extend_from_slice(b"MDLV0023\0");
            b.extend_from_slice(&flags.to_le_bytes());
            b.extend_from_slice(&1u32.to_le_bytes());
            b.extend_from_slice(&1u32.to_le_bytes());
            b.extend_from_slice(mat_path.as_bytes());
            b.push(0);
            b.extend_from_slice(&0u32.to_le_bytes());
            for f in [-5.0f32, -5.0, 0.0, 5.0, 5.0, 0.0] {
                b.extend_from_slice(&f.to_le_bytes());
            }
            b.extend_from_slice(&flags.to_le_bytes());
            b.extend_from_slice(&(4u32 * 48).to_le_bytes());
            // CCW front-facing quad facing +Z toward the camera
            let corners = [
                (-5.0f32, -5.0f32, 0.0f32, 0.0f32, 1.0f32),
                (5.0, -5.0, 0.0, 1.0, 1.0),
                (5.0, 5.0, 0.0, 1.0, 0.0),
                (-5.0, 5.0, 0.0, 0.0, 0.0),
            ];
            for (x, y, z, u, v) in corners {
                for f in [x, y, z, 0.0, 0.0, 1.0, 1.0, 0.0, 0.0, 1.0, u, v] {
                    b.extend_from_slice(&f.to_le_bytes());
                }
            }
            b.extend_from_slice(&12u32.to_le_bytes());
            for idx in [0u16, 1, 2, 0, 2, 3] {
                b.extend_from_slice(&idx.to_le_bytes());
            }
            b.extend_from_slice(&[0u8; 6]);
            b.push(0);
            b
        };

        let red_tex =
            build_synthetic_tex_v3(0, 0, 4, 4, 4, 4, -1, false, &[240, 20, 20, 255].repeat(16));
        let blue_tex =
            build_synthetic_tex_v3(0, 0, 4, 4, 4, 4, -1, false, &[20, 40, 240, 255].repeat(16));
        let near_mdl = build_quad_mdl("materials/near.json");
        let far_mdl = build_quad_mdl("materials/far.json");

        // Deliberately list the NEAR red mesh BEFORE the FAR blue mesh:
        // without Depth32Float depth testing, the later blue mesh would overwrite red!
        let scene_json = br#"{
            "camera": { "eye": "0 0 10", "center": "0 0 0", "up": "0 1 0" },
            "general": {
                "orthogonalprojection": null,
                "fov": 60.0,
                "nearz": 0.1,
                "farz": 200.0,
                "clearcolor": "0 0 0",
                "ambientcolor": "0.8 0.8 0.8"
            },
            "objects": [
                {
                    "id": 1,
                    "name": "NearRed",
                    "model": "models/near.mdl",
                    "origin": "0 0 0",
                    "scale": "0.5 0.5 1"
                },
                {
                    "id": 2,
                    "name": "FarBlue",
                    "model": "models/far.mdl",
                    "origin": "0 0 -5",
                    "scale": "3 3 3"
                }
            ]
        }"#;
        let near_mat = br#"{"passes":[{"shader":"fallback_3d","textures":["near"]}]}"#;
        let far_mat = br#"{"passes":[{"shader":"fallback_3d","textures":["far"]}]}"#;

        let pkg_bytes = build_synthetic_pkg(
            "PKGV0002",
            &[
                ("scene.json", scene_json),
                ("models/near.mdl", &near_mdl),
                ("models/far.mdl", &far_mdl),
                ("materials/near.json", near_mat),
                ("materials/far.json", far_mat),
                ("materials/near.tex", &red_tex),
                ("materials/far.tex", &blue_tex),
            ],
        );
        let pkg = PkgArchive::from_bytes(pkg_bytes).unwrap();
        let assets = SceneAssetSource::from_parts(Some(pkg), None, None);
        let renderer = SceneRenderer::load_offscreen(&gpu, &assets).expect("load 3d scene");
        assert!(renderer.has_depth, "3D scene must enable Depth32Float");
        assert_eq!(renderer.report().models_3d_loaded, 2);

        let rgba = renderer.render_to_rgba(&gpu, 64, 64, 0.0, None).unwrap();
        let center = (32 * 64 + 32) * 4;
        assert!(
            rgba[center] > 150 && rgba[center + 2] < 60,
            "expected nearer red 3D mesh to occlude later-drawn farther blue mesh, got rgba={:?}",
            &rgba[center..center + 4]
        );
        // Outer corner sees only the larger farther blue mesh
        let corner = (4 * 64 + 4) * 4;
        assert!(
            rgba[corner + 2] > 150 && rgba[corner] < 60,
            "expected farther blue 3D mesh visible around edges, got rgba={:?}",
            &rgba[corner..corner + 4]
        );
    }

    #[test]
    fn user_shader_values_maps_prop_key_to_material_key() {
        let mut usv = BTreeMap::new();
        usv.insert("schemecolor".to_string(), "tint".to_string());
        usv.insert("bgcolor".to_string(), "tint2".to_string());
        let mut user_props = BTreeMap::new();
        user_props.insert("schemecolor".to_string(), Value::from("1 0.2 0.05"));
        user_props.insert("bgcolor".to_string(), Value::from("0.1 0.05 0.0"));
        let mut constants = BTreeMap::new();

        apply_user_shader_values(&usv, &user_props, &mut constants);
        assert_eq!(
            constants.get("tint").and_then(Value::as_str),
            Some("1 0.2 0.05")
        );
        assert_eq!(
            constants.get("tint2").and_then(Value::as_str),
            Some("0.1 0.05 0.0")
        );
    }

    #[test]
    fn spritesheet_animation_requires_material_combo() {
        let props = BTreeMap::new();
        let on = |k: &str, v: i64| {
            spritesheet_combo_enabled(&BTreeMap::from([(k.to_string(), Value::from(v))]), &props)
        };
        assert!(on("SPRITESHEET", 1));
        assert!(on("spritesheet", 1));
        assert!(!on("SPRITESHEET", 0));
        assert!(!on("VERSION", 2));
        assert!(!spritesheet_combo_enabled(&BTreeMap::new(), &props));
    }

    #[test]
    fn material_masks_enable_only_the_painted_channels() {
        let frag = r#"
uniform sampler2D g_Texture1; // {"combo":"NORMALMAP","requireany":true,"require":{"LIGHTING":1,"REFLECTION":1}}
uniform sampler2D g_Texture2; // {"combo":"PBRMASKS","components":[{"combo":"METALLIC_MAP"},{"combo":"ROUGHNESS_MAP"},{"combo":"REFLECTION_MAP"},{"combo":"EMISSIVE_MAP"}],"requireany":true,"require":{"LIGHTING":1,"REFLECTION":1}}
"#;
        let annotations = extract_sampler_annotations("", frag);
        let slots = [
            Some("a".to_string()),
            Some("n".to_string()),
            Some("m".to_string()),
        ];
        let run = |lighting: i64, mask_flags: u32| {
            let mut combos = BTreeMap::from([("LIGHTING".to_string(), lighting)]);
            enable_texture_combos(&mut combos, &annotations, &slots, &[2, 2, mask_flags]);
            combos
                .into_iter()
                .filter(|(_, v)| *v != 0)
                .map(|(k, _)| k)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            run(1, 0x80_0002),
            ["EMISSIVE_MAP", "LIGHTING", "NORMALMAP", "PBRMASKS"]
        );
        assert_eq!(
            run(1, 0x10_0002),
            ["LIGHTING", "METALLIC_MAP", "NORMALMAP", "PBRMASKS"]
        );
        assert!(run(0, 0x80_0002).is_empty(), "unlit materials ignore them");
    }

    #[test]
    fn spritesheet_anim_evaluates_multipage_uv_rects() {
        let sheet = SpriteSheet {
            frames: vec![
                frame_pkg::TexSpriteFrame {
                    image_id: 0,
                    frame_time: 0.5,
                    x: 0.0,
                    y: 0.0,
                    width: 512.0,
                    width_y: 0.0,
                    height_x: 0.0,
                    height: 256.0,
                },
                frame_pkg::TexSpriteFrame {
                    image_id: 1,
                    frame_time: 0.5,
                    x: 512.0,
                    y: 256.0,
                    width: 512.0,
                    width_y: 0.0,
                    height_x: 0.0,
                    height: 256.0,
                },
            ],
            frame_size: [512.0, 256.0],
            total_duration: 1.0,
            pages: Vec::new(),
            page_sizes: vec![(1024, 512), (1024, 512)],
        };
        let anim = SpriteSheetAnim {
            sheet: Arc::new(sheet),
            frame_override: Cell::new(None),
        };

        let (t0, r0, p0) = anim.evaluate(0.1);
        assert_eq!(p0, 0);
        assert!((t0[0] - 0.0).abs() < 1e-5 && (t0[1] - 0.0).abs() < 1e-5);
        assert!((r0[0] - 0.5).abs() < 1e-5 && (r0[3] - 0.5).abs() < 1e-5);

        let (t1, r1, p1) = anim.evaluate(0.6);
        assert_eq!(p1, 1);
        assert!((t1[0] - 0.5).abs() < 1e-5 && (t1[1] - 0.5).abs() < 1e-5);
        assert!((r1[0] - 0.5).abs() < 1e-5 && (r1[3] - 0.5).abs() < 1e-5);
    }

    #[test]
    fn shadow_map_pass_and_lighting_v1_shadow_shader_compile_cleanly() {
        let cfg = GpuContextConfig::default();
        let instance = GpuContext::create_instance(cfg);
        let gpu = GpuContext::new(instance, None, cfg).expect("headless gpu");
        let sm1 = create_shadow_map_pass(&gpu, 1, SHADOW_TILE_DIM);
        assert_eq!(
            sm1.depth_tex.texture_size,
            (SHADOW_TILE_DIM, SHADOW_TILE_DIM)
        );
        let sm4 = create_shadow_map_pass(&gpu, 3, SHADOW_TILE_DIM);
        assert_eq!(
            sm4.depth_tex.texture_size,
            (SHADOW_TILE_DIM * 2, SHADOW_TILE_DIM * 2)
        );
        let ssao = create_ssao_pass(&gpu, (320, 180), 1.0, 12.0, 0.02);
        assert_eq!(ssao.ao_tex.texture_size, (320, 180));

        let vert = r#"
uniform mat4 g_ModelMatrix;
uniform mat4 g_ViewProjectionMatrix;
attribute vec3 a_Position;
attribute vec3 a_Normal;
varying vec3 v_WorldPos;
varying vec3 v_Normal;
void main() {
    vec4 wp = mul(vec4(a_Position, 1.0), g_ModelMatrix);
    v_WorldPos = wp.xyz;
    v_Normal = a_Normal;
    gl_Position = mul(wp, g_ViewProjectionMatrix);
}
"#;
        let frag = r#"
#require LightingV1
uniform vec3 g_EyePosition;
varying vec3 v_WorldPos;
varying vec3 v_Normal;
void main() {
    vec3 lit = PerformLighting_V1(v_WorldPos, vec3(1.0), v_Normal, g_EyePosition - v_WorldPos, vec3(1.0), vec3(0.04), 0.5, 0.0);
    gl_FragColor = vec4(lit, 1.0);
}
"#;
        let mut combos = BTreeMap::new();
        combos.insert("LIGHTING".to_string(), 1);
        combos.insert("FRAME_SHADOW_MAP".to_string(), 1);
        let (_vs, fs) = translate_we_shader_pair(vert, frag, &combos, |_| None)
            .expect("shadow shader compiles");
        assert!(
            fs.uniforms.iter().any(|u| u.name == "g_ShadowMatrices"),
            "g_ShadowMatrices uniform should be reflected"
        );
        assert!(
            fs.uniforms.iter().any(|u| u.name == "g_ShadowAtlasInfo"),
            "g_ShadowAtlasInfo uniform should be reflected"
        );
        assert!(
            fs.samplers.iter().any(|s| s.name == "g_Texture7"),
            "g_Texture7 shadow atlas sampler should be reflected"
        );
    }

    #[test]
    fn puppet_channelmap_shader_and_blend_weights_pack_cleanly() {
        let vert = r#"
// [COMBO] {"combo":"BLENDROWCOUNT","default":1}
uniform mat4 g_ModelViewProjectionMatrix;
uniform vec4 g_BlendMap[BLENDROWCOUNT];
attribute vec3 a_Position;
attribute vec4 a_TexCoordVec4;
attribute uint4 a_BlendIndices;
varying vec3 v_TexCoordBlend;
void main() {
    gl_Position = mul(vec4(a_Position, 1.0), g_ModelViewProjectionMatrix);
    v_TexCoordBlend = vec3(a_TexCoordVec4.xy, g_BlendMap[0].x);
}
"#;
        let frag = r#"
uniform sampler2D g_Texture0;
uniform vec4 g_Color4;
varying vec3 v_TexCoordBlend;
void main() {
    vec4 albedo = texSample2D(g_Texture0, v_TexCoordBlend.xy);
    albedo.rgb *= g_Color4 * max(1.0, v_TexCoordBlend.z);
    gl_FragColor = albedo;
}
"#;
        let mut combos = BTreeMap::new();
        combos.insert("BLENDROWCOUNT".to_string(), 1);
        let (vs, fs) = translate_we_shader_pair(vert, frag, &combos, |_| None)
            .expect("puppettexturechannels-like shader compiles");
        assert!(
            vs.uniforms.iter().any(|u| u.name == "g_BlendMap"),
            "g_BlendMap uniform should be reflected"
        );
        assert!(
            fs.samplers.iter().any(|s| s.name == "g_Texture0"),
            "g_Texture0 sampler should be reflected"
        );
    }

    /// Average color of a `size`-wide square around a point of a 64x64 frame.
    fn color_at(rgba: &[u8], x: usize, y: usize) -> [i32; 3] {
        let at = (y * 64 + x) * 4;
        [0, 1, 2].map(|c| i32::from(rgba[at + c]))
    }

    fn is_near(color: [i32; 3], expected: [i32; 3]) -> bool {
        (0..3).all(|c| (color[c] - expected[c]).abs() <= 6)
    }

    fn headless_gpu() -> GpuContext {
        let cfg = GpuContextConfig::default();
        let instance = GpuContext::create_instance(cfg);
        GpuContext::new(instance, None, cfg).expect("headless gpu")
    }

    fn load_test_scene(gpu: &GpuContext, files: &[(&str, &[u8])]) -> SceneRenderer {
        let pkg = PkgArchive::from_bytes(build_synthetic_pkg("PKGV0002", files)).expect("pkg");
        let assets = SceneAssetSource::from_parts(Some(pkg), None, None);
        SceneRenderer::load_offscreen(gpu, &assets).expect("load scene")
    }

    #[test]
    fn layers_with_effects_fade_out_unless_the_effect_draws_by_itself() {
        let gpu = headless_gpu();
        let white = build_synthetic_tex_v3(0, 0, 4, 4, 4, 4, -1, false, &[255; 64]);
        // On the left, an image that fades out. On the right, light on a transparent image.
        let scene = br#"{
            "general": {
                "orthogonalprojection": { "width": 64, "height": 64 },
                "clearcolor": "0 0 0"
            },
            "objects": [
                {
                    "name": "Splash", "image": "models/bg.json", "origin": "16 32 0",
                    "size": "20 20",
                    "alpha": {
                        "animation": {
                            "c0": [{ "frame": 0, "value": 1 }, { "frame": 10, "value": 0 }],
                            "options": { "fps": 10, "length": 10, "mode": "single" }
                        },
                        "value": 1
                    },
                    "effects": [{ "file": "effects/red/effect.json", "passes": [{}] }]
                },
                {
                    "name": "Light", "image": "models/bg.json", "origin": "48 32 0",
                    "size": "20 20", "alpha": 0,
                    "effects": [{ "file": "effects/light/effect.json", "passes": [{}] }]
                }
            ]
        }"#;
        let vert = br#"
uniform mat4 g_ModelViewProjectionMatrix;
attribute vec3 a_Position;
attribute vec2 a_TexCoord;
varying vec2 v_TexCoord;
void main() {
    gl_Position = mul(vec4(a_Position, 1.0), g_ModelViewProjectionMatrix);
    v_TexCoord = a_TexCoord;
}
"#;
        let red = br#"
uniform sampler2D g_Texture0;
varying vec2 v_TexCoord;
void main() {
    gl_FragColor = texSample2D(g_Texture0, v_TexCoord) * vec4(1.0, 0.0, 0.0, 1.0);
}
"#;
        let light = b"void main() { gl_FragColor = vec4(0.0, 1.0, 0.0, 1.0); }";
        let renderer = load_test_scene(
            &gpu,
            &[
                ("scene.json", scene),
                ("models/bg.json", br#"{"material":"materials/bg.json"}"#),
                (
                    "materials/bg.json",
                    br#"{"passes":[{"shader":"genericimage2","textures":["bg"]}]}"#,
                ),
                ("materials/bg.tex", &white),
                (
                    "effects/red/effect.json",
                    br#"{"passes":[{"material":"materials/red.json"}]}"#,
                ),
                (
                    "materials/red.json",
                    br#"{"passes":[{"shader":"effects/red"}]}"#,
                ),
                ("shaders/effects/red.vert", vert),
                ("shaders/effects/red.frag", red),
                (
                    "effects/light/effect.json",
                    br#"{"passes":[{"material":"materials/light.json"}]}"#,
                ),
                (
                    "materials/light.json",
                    br#"{"passes":[{"shader":"effects/light"}]}"#,
                ),
                ("shaders/effects/light.vert", vert),
                ("shaders/effects/light.frag", light),
            ],
        );
        assert_eq!(renderer.report().effects_loaded, 2);
        for (time, splash) in [(0.0, [255, 0, 0]), (0.5, [128, 0, 0]), (2.0, [0; 3])] {
            let rgba = renderer
                .render_to_rgba(&gpu, 64, 64, time, None)
                .expect("frame");
            let shown = color_at(&rgba, 16, 32);
            assert!(is_near(shown, splash), "{shown:?} at {time}");
            assert!(is_near(color_at(&rgba, 48, 32), [0, 255, 0]));
        }
    }

    #[test]
    fn composition_layers_keep_their_place_and_the_scene_below() {
        let gpu = headless_gpu();
        let gray = build_synthetic_tex_v3(
            0,
            0,
            4,
            4,
            4,
            4,
            -1,
            false,
            &[100, 100, 100, 255].repeat(16),
        );
        // A spot in the middle of a square layer: one larger than the scene, one smaller.
        let scene = |layer: &str| {
            format!(
                r#"{{
                    "general": {{
                        "orthogonalprojection": {{ "width": 128, "height": 64 }},
                        "clearcolor": "0 0 0"
                    }},
                    "objects": [
                        {{
                            "name": "Background", "image": "models/bg.json", "size": "128 64",
                            "origin": "64 32 0"
                        }},
                        {{
                            "name": "Spot", "image": "models/util/composelayer.json", {layer},
                            "effects": [{{ "file": "effects/spot/effect.json", "passes": [{{}}] }}]
                        }}
                    ]
                }}"#
            )
        };
        let vert = br#"
uniform mat4 g_ModelViewProjectionMatrix;
attribute vec3 a_Position;
attribute vec2 a_TexCoord;
varying vec2 v_TexCoord;
void main() {
    gl_Position = mul(vec4(a_Position, 1.0), g_ModelViewProjectionMatrix);
    v_TexCoord = a_TexCoord;
}
"#;
        let frag = br#"
uniform sampler2D g_Texture0;
varying vec2 v_TexCoord;
void main() {
    vec4 below = texSample2D(g_Texture0, v_TexCoord);
    float spot = step(length(v_TexCoord - vec2(0.5, 0.5)), 0.05);
    gl_FragColor = vec4(below.rgb + vec3(spot, 0.0, 0.0), below.a);
}
"#;
        let shows = |layer: &str, spot: [usize; 2]| {
            let scene = scene(layer);
            let renderer = load_test_scene(
                &gpu,
                &[
                    ("scene.json", scene.as_bytes()),
                    ("models/bg.json", br#"{"material":"materials/bg.json"}"#),
                    (
                        "models/util/composelayer.json",
                        br#"{"material":"materials/bg.json","passthrough":true}"#,
                    ),
                    (
                        "materials/bg.json",
                        br#"{"passes":[{"shader":"fallback_test","textures":["bg"]}]}"#,
                    ),
                    ("materials/bg.tex", &gray),
                    (
                        "effects/spot/effect.json",
                        br#"{"passes":[{"material":"materials/spot.json"}]}"#,
                    ),
                    (
                        "materials/spot.json",
                        br#"{"passes":[{"shader":"effects/spot"}]}"#,
                    ),
                    ("shaders/effects/spot.vert", vert),
                    ("shaders/effects/spot.frag", frag),
                ],
            );
            let rgba = renderer
                .render_to_rgba(&gpu, 128, 64, 0.0, None)
                .expect("frame");
            let red: Vec<_> = (0..128 * 64)
                .filter(|i| rgba[i * 4] > 200)
                .map(|i| [i % 128, i / 128])
                .collect();
            let bounds = |axis: usize| {
                let along = || red.iter().map(|p| p[axis]);
                (along().min().unwrap_or(0), along().max().unwrap_or(0))
            };
            let ((left, right), (top, bottom)) = (bounds(0), bounds(1));
            assert!(right > left + 2, "{layer}: no spot");
            assert!(
                (right - left).abs_diff(bottom - top) <= 1,
                "{layer}: not round"
            );
            let center = [(left + right) / 2, (top + bottom) / 2];
            let near = (0..2).all(|i| center[i].abs_diff(spot[i]) <= 1);
            assert!(near, "{layer}: {center:?}");
            // The corners keep the color of the scene.
            for corner in [0, 127, 63 * 128, 64 * 128 - 1] {
                assert!(rgba[corner * 4].abs_diff(100) <= 2, "{layer}");
            }
        };
        shows(r#""size": "160 160", "origin": "60 20 0""#, [60, 44]);
        shows(r#""size": "60 60", "origin": "90 32 0""#, [90, 32]);
        shows(
            r#""size": "60 60", "origin": "30 32 0", "config": { "passthrough": true }"#,
            [30, 32],
        );
    }

    #[test]
    fn layers_in_a_group_that_stays_hidden_are_not_drawn() {
        // Workshop 3299228616: clock variants turned off by a user option. Each child has a script of
        // its own for `visible`, which must not bring it back.
        let gpu = headless_gpu();
        let white = build_synthetic_tex_v3(0, 0, 4, 4, 4, 4, -1, false, &[255; 64]);
        let child = |x: u32, parent: u32| {
            format!(
                r#"{{ "name": "Digit", "parent": {parent}, "image": "models/bg.json",
                    "origin": "{x} 0 0", "size": "16 16",
                    "visible": {{ "script": "export function update() {{ return true; }}",
                                 "value": true }} }}"#
            )
        };
        let scene = format!(
            r#"{{
                "general": {{
                    "orthogonalprojection": {{ "width": 64, "height": 64 }},
                    "clearcolor": "0 0 0"
                }},
                "objects": [
                    {{ "id": 1, "name": "Off", "visible": false, "origin": "16 32 0" }},
                    {{ "id": 2, "name": "On", "origin": "48 32 0" }},
                    {}, {}
                ]
            }}"#,
            child(0, 1),
            child(0, 2)
        );
        let renderer = load_test_scene(
            &gpu,
            &[
                ("scene.json", scene.as_bytes()),
                ("models/bg.json", br#"{"material":"materials/bg.json"}"#),
                (
                    "materials/bg.json",
                    br#"{"passes":[{"shader":"fallback_test","textures":["bg"]}]}"#,
                ),
                ("materials/bg.tex", &white),
            ],
        );
        let rgba = renderer
            .render_to_rgba(&gpu, 64, 64, 0.0, None)
            .expect("frame");
        assert!(is_near(color_at(&rgba, 48, 32), [255; 3]));
        assert!(is_near(color_at(&rgba, 16, 32), [0; 3]));
    }

    #[test]
    fn finds_the_scripts_that_assign_a_property() {
        for source in ["thisLayer.alpha = 1", "layer.alpha=v", "l.alpha *= 0.5"] {
            assert!(script_assigns(source, ".alpha"), "{source}");
        }
        for source in [
            "if (layer.alpha == 1)",
            "let a = l.alpha;",
            "l.alphabet = 1",
            "",
        ] {
            assert!(!script_assigns(source, ".alpha"), "{source}");
        }
    }

    #[test]
    fn layers_that_repeat_a_name_get_their_own() {
        let mut doc = SceneDocument::parse_str(
            r#"{ "general": {}, "objects": [
                { "name": "Spiral" }, {}, { "name": "Spiral" }, { "name": "Bars" }
            ] }"#,
        )
        .expect("scene");
        make_layer_names_unique(&mut doc.objects);
        let names: Vec<&str> = doc.objects.iter().map(|o| o.name.as_str()).collect();
        assert_eq!(names, ["Spiral", "\u{1}1", "Spiral\u{1}2", "Bars"]);
    }

    #[test]
    fn scaled_down_composelayer_is_not_treated_as_fullscreen() {
        // Reproduces Workshop 3848788178 (Issue #4): a 1920x1080 composelayer scaled down
        // to an audio bar must not be classified as a fullscreen compose layer.
        let scaled: SceneObject = serde_json::from_str(
            r#"{
                "image": "models/util/composelayer.json",
                "name": "Green",
                "size": "1920 1080",
                "scale": "0.10610 0.72040 0.62471"
            }"#,
        )
        .expect("scaled composelayer parses");
        assert!(
            !is_fullscreen_compose_object(&scaled, 1672, 941),
            "scaled-down composelayer must not be treated as fullscreen"
        );

        let unscaled: SceneObject = serde_json::from_str(
            r#"{
                "image": "models/util/composelayer.json",
                "name": "FullScreenFx",
                "size": "1920 1080",
                "scale": "1.0 1.0 1.0"
            }"#,
        )
        .expect("unscaled composelayer parses");
        assert!(
            is_fullscreen_compose_object(&unscaled, 1920, 1080),
            "full-size composelayer should be treated as fullscreen"
        );

        // Larger than the scene, or as large but somewhere else.
        for place in [
            r#""size": "2000 2000", "scale": "0.67263 0.67263 0.67263""#,
            r#""size": "1280 720", "origin": "640 180 0""#,
            r#""size": "1280 720", "angles": "0 0 0.5""#,
            r#""size": "1280 720", "parent": 4"#,
        ] {
            let layer = format!(r#"{{ "image": "models/util/composelayer.json", {place} }}"#);
            let layer: SceneObject = serde_json::from_str(&layer).expect("composelayer parses");
            assert!(!is_fullscreen_compose_object(&layer, 1280, 720), "{place}");
        }

        assert_eq!(alpha_output_mode_for_blending(Some("screen")), 1);
        assert_eq!(alpha_output_mode_for_blending(Some("multiply")), 1);
        assert_eq!(alpha_output_mode_for_blending(Some("lighten")), 1);
        assert_eq!(alpha_output_mode_for_blending(Some("darken")), 2);
        assert_eq!(alpha_output_mode_for_blending(Some("translucent")), 0);
        assert_eq!(alpha_output_mode_for_blending(Some("additive")), 0);
        assert_eq!(alpha_output_mode_for_blending(None), 0);

        // Issue #7: WE `common_blending.h` BLENDMODE 31 is `A + B * opacity` (additive).
        assert_eq!(
            effective_we_blending(Some(31), Some("translucent")),
            Some("additive")
        );
        assert_eq!(effective_we_blending(Some(8), None), Some("additive"));
        assert_eq!(
            effective_we_blending(Some(0), Some("translucent")),
            Some("translucent")
        );
    }

    #[test]
    fn parented_object_defaults_omitted_origin_to_zero() {
        let root: SceneObject = serde_json::from_str(r#"{"id": 1, "name": "root"}"#).unwrap();
        let child: SceneObject = serde_json::from_str(
            r#"{"id": 2, "parent": 1, "attachment": "Attachment", "name": "child"}"#,
        )
        .unwrap();
        assert_eq!(
            default_object_origin(&root, 3840.0, 2160.0),
            [1920.0, 1080.0, 0.0]
        );
        assert_eq!(
            default_object_origin(&child, 3840.0, 2160.0),
            [0.0, 0.0, 0.0]
        );
    }

    #[test]
    fn composite_sources_are_inserted_before_their_first_user() {
        let scene = r#"{"objects":[
            {"id":1,"name":"body","image":"a.json","effects":[
                {"file":"effects/blend/effect.json","visible":{"user":"v2","value":false},
                 "passes":[{"textures":[null,"_rt_imageLayerComposite_2_a","_rt_imageLayerComposite_1_a"]}]}]},
            {"id":2,"name":"outfit","image":"b.json","visible":false,"effects":[
                {"file":"effects/blend/effect.json","passes":[{"textures":[null,"_rt_imageLayerComposite_3_a"]}]}]},
            {"id":3,"name":"extra","image":"c.json","visible":false}]}"#;
        let load = |v2: bool| {
            let mut doc = SceneDocument::parse_str(scene).expect("scene");
            let props = BTreeMap::from([("v2".to_string(), Value::from(v2))]);
            let sources = insert_composite_sources(&mut doc, &props);
            (doc.objects, sources)
        };

        let (objects, sources) = load(true);
        let names: Vec<&str> = objects.iter().map(|o| o.name.as_str()).collect();
        assert_eq!(
            names,
            ["", "", "body", "outfit", "extra"],
            "scripts must not see the copies"
        );
        assert_eq!(sources.len(), 2);
        assert_eq!(sources[&0].key, "_rt_we_composite_3");
        assert_eq!(sources[&1].key, "_rt_we_composite_2");
        assert_eq!(sources[&1].layer_name, "outfit");
        let slots = &objects[2].effects[0].passes[0].textures;
        assert_eq!(slots[1].as_deref(), Some("_rt_we_composite_2"));
        // A layer sampling itself keeps reading its own previous pass.
        assert_eq!(slots[2].as_deref(), Some("_rt_imageLayerComposite_1_a"));
        assert!(objects[0].visible.is_none() && objects[3].visible.is_some());
        let ids: std::collections::HashSet<_> = objects.iter().map(|o| o.id).collect();
        assert_eq!(ids.len(), objects.len());

        // Nothing is prepared while the switch is off.
        let (objects, sources) = load(false);
        assert_eq!((objects.len(), sources.len()), (3, 0));
    }

    #[test]
    fn finds_the_assets_scripts_create_layers_from() {
        let script = |source: &str| serde_json::json!({ "name": "Bars", "visible": { "script": source, "value": true } });
        let doc = SceneDocument::parse_str(
            &serde_json::json!({
                "general": {},
                "objects": [
                    script("export let __workshopId = '42';\nthisScene.createLayer('models/bar.json');"),
                    script("let coin = engine.registerAsset( \"particles/coin.json\" ); thisScene.createLayer(coin);"),
                ]
            })
            .to_string(),
        )
        .expect("scene");
        assert_eq!(
            collect_script_assets(&doc, |p| p == "models/workshop/42/bar.json"),
            [
                (
                    "models/bar.json".to_string(),
                    "models/workshop/42/bar.json".to_string()
                ),
                (
                    "particles/coin.json".to_string(),
                    "particles/coin.json".to_string()
                ),
            ]
        );
    }

    #[test]
    fn blend_modes_without_a_gpu_state_read_the_scene() {
        let layer = |image: &str, mode: i32| -> SceneObject {
            serde_json::from_value(serde_json::json!({
                "name": "Layer", "image": image, "size": "100 100", "colorBlendMode": mode
            }))
            .expect("object")
        };
        let mode = |image, mode| shader_blend_mode(&layer(image, mode), 100, 100);
        assert_eq!(mode("models/spiral.json", 11), Some(11));
        assert_eq!(mode("models/spiral.json", 1), Some(1));
        assert_eq!(mode("models/spiral.json", 31), None);
        assert_eq!(mode("models/spiral.json", 2), None);
        assert_eq!(mode("models/spiral.json", 0), None);
        // Drawing a full screen composition replaces the scene, whatever the mode.
        assert_eq!(mode("models/util/composelayer.json", 2), Some(2));
        assert_eq!(mode("models/util/composelayer.json", 0), None);
    }

    #[test]
    fn alignment_moves_the_center_of_the_quad() {
        assert_eq!(alignment_pivot(None), [0.0, 0.0]);
        assert_eq!(alignment_pivot(Some("bottom")), [0.0, 0.5]);
        assert_eq!(alignment_pivot(Some("top right")), [-0.5, -0.5]);
    }

    #[test]
    fn composite_reference_cycles_terminate() {
        let scene = r#"{"objects":[
            {"id":1,"name":"a","image":"a.json","effects":[{"file":"e","passes":[{"textures":["_rt_imageLayerComposite_2_a"]}]}]},
            {"id":2,"name":"b","image":"b.json","effects":[{"file":"e","passes":[{"textures":["_rt_imageLayerComposite_1_a"]}]}]}]}"#;
        let mut doc = SceneDocument::parse_str(scene).expect("scene");
        let sources = insert_composite_sources(&mut doc, &BTreeMap::new());
        assert_eq!(doc.objects.len(), 2 + sources.len());
        assert!(sources.len() <= 2);
    }

    #[test]
    fn color_adjustments_apply_grayscale_and_brightness_in_gpu_blit() {
        let cfg = GpuContextConfig::default();
        let instance = GpuContext::create_instance(cfg);
        let gpu = GpuContext::new(instance, None, cfg).expect("headless gpu");

        let red_tex =
            build_synthetic_tex_v3(0, 0, 4, 4, 4, 4, -1, false, &[220, 40, 20, 255].repeat(16));
        let scene_json = br#"{
            "general": {
                "orthogonalprojection": { "width": 64, "height": 64 },
                "clearcolor": "0 0 0"
            },
            "objects": [{
                "id": 1,
                "name": "BG",
                "image": "models/bg.json",
                "origin": "32 32 0",
                "size": "64 64"
            }]
        }"#;
        let pkg_bytes = build_synthetic_pkg(
            "PKGV0002",
            &[
                ("scene.json", scene_json),
                ("models/bg.json", br#"{"material":"materials/bg.json"}"#),
                (
                    "materials/bg.json",
                    br#"{"passes":[{"shader":"genericimage2","textures":["bg"]}]}"#,
                ),
                ("materials/bg.tex", &red_tex),
            ],
        );
        let pkg = PkgArchive::from_bytes(pkg_bytes).unwrap();
        let assets = SceneAssetSource::from_parts(Some(pkg), None, None);

        // Grayscale (saturation = 0.0) should produce R == G == B near Rec.709 luma (~77).
        let gray_quality = SceneQualityConfig {
            color: ColorAdjustments {
                saturation: 0.0,
                ..ColorAdjustments::default()
            },
            ..SceneQualityConfig::default()
        };
        let renderer = SceneRenderer::load_offscreen_for_viewport_with_quality(
            &gpu,
            &assets,
            Some((64, 64)),
            gray_quality,
        )
        .expect("load grayscale");
        assert!(renderer.scene_blit.is_some());
        let rgba = renderer.render_to_rgba(&gpu, 64, 64, 0.0, None).unwrap();
        let c = (32 * 64 + 32) * 4;
        assert!(
            (rgba[c] as i16 - rgba[c + 1] as i16).abs() <= 2
                && (rgba[c + 1] as i16 - rgba[c + 2] as i16).abs() <= 2,
            "expected grayscale R≈G≈B, got {:?}",
            &rgba[c..c + 3]
        );
        assert!(
            rgba[c] > 60 && rgba[c] < 95,
            "expected Rec.709 luma ~77, got {}",
            rgba[c]
        );
    }

    #[test]
    fn flip_x_mirrors_rendered_scene_horizontally_in_gpu_blit() {
        let gpu = headless_gpu();
        // Left half red (x < 32), right half blue (x >= 32) on a 64x64 scene.
        let mut pixels = vec![0u8; 4 * 4 * 4];
        for y in 0..4usize {
            for x in 0..4usize {
                let i = (y * 4 + x) * 4;
                if x < 2 {
                    pixels[i..i + 4].copy_from_slice(&[255, 0, 0, 255]);
                } else {
                    pixels[i..i + 4].copy_from_slice(&[0, 0, 255, 255]);
                }
            }
        }
        let split_tex = build_synthetic_tex_v3(0, 0, 4, 4, 4, 4, -1, false, &pixels);
        let scene_json = br#"{
            "general": {
                "orthogonalprojection": { "width": 64, "height": 64 },
                "clearcolor": "0 0 0"
            },
            "objects": [{
                "name": "Split",
                "image": "models/bg.json",
                "origin": "32 32 0",
                "size": "64 64"
            }]
        }"#;
        let pkg_bytes = build_synthetic_pkg(
            "PKGV0002",
            &[
                ("scene.json", scene_json),
                ("models/bg.json", br#"{"material":"materials/bg.json"}"#),
                (
                    "materials/bg.json",
                    br#"{"passes":[{"shader":"genericimage2","textures":["bg"]}]}"#,
                ),
                ("materials/bg.tex", &split_tex),
            ],
        );
        let pkg = PkgArchive::from_bytes(pkg_bytes).unwrap();
        let assets = SceneAssetSource::from_parts(Some(pkg), None, None);

        let flip_quality = SceneQualityConfig {
            color: ColorAdjustments {
                flip_x: true,
                ..ColorAdjustments::default()
            },
            ..SceneQualityConfig::default()
        };
        let renderer = SceneRenderer::load_offscreen_for_viewport_with_quality(
            &gpu,
            &assets,
            Some((64, 64)),
            flip_quality,
        )
        .expect("load flipped scene");
        assert!(renderer.scene_blit.is_some());
        let rgba = renderer.render_to_rgba(&gpu, 64, 64, 0.0, None).unwrap();
        // With flip_x = true, left side (x = 8) must now be blue and right side (x = 56) red.
        let left = color_at(&rgba, 8, 32);
        let right = color_at(&rgba, 56, 32);
        assert!(
            left[2] > 200 && left[0] < 30,
            "expected flipped left blue, got {left:?}"
        );
        assert!(
            right[0] > 200 && right[2] < 30,
            "expected flipped right red, got {right:?}"
        );
    }

    /// Three columns of 32x32 pixels: red, green and blue.
    fn wide_cover() -> Option<Arc<MediaCover>> {
        let column = |x: usize| [[255, 0, 0, 255], [0, 255, 0, 255], [0, 0, 255, 255]][x / 32];
        let pixels = (0..32 * 96).flat_map(|i| column(i % 96)).collect();
        MediaCover::from_rgba(96, 32, pixels).map(Arc::new)
    }

    fn plain_cover(color: [u8; 3]) -> Option<Arc<MediaCover>> {
        let [r, g, b] = color;
        MediaCover::from_rgba(8, 8, [r, g, b, 255].repeat(64)).map(Arc::new)
    }

    #[test]
    fn covers_take_the_shape_of_the_layer_and_leave_the_placeholder() {
        let gpu = headless_gpu();
        // A 3x4 gray image in a 4x4 file: the padding must not cut the cover.
        let gray = [90, 90, 90, 255].repeat(16);
        let gray = build_synthetic_tex_v3(0, 0, 4, 4, 3, 4, -1, false, &gray);
        let scene = br#"{
            "general": {
                "orthogonalprojection": { "width": 64, "height": 64 },
                "clearcolor": "0 0 0"
            },
            "objects": [
                {
                    "name": "Square", "image": "models/bg.json", "origin": "16 48 0",
                    "size": "32 32",
                    "instance": { "usertextures": [{ "name": "$mediaThumbnail", "type": "system" }] }
                },
                {
                    "name": "Wide", "image": "models/bg.json", "origin": "32 16 0", "size": "60 20",
                    "instance": { "usertextures": [{ "name": "$mediaThumbnail", "type": "system" }] }
                },
                {
                    "name": "Before", "image": "models/bg.json", "origin": "48 48 0",
                    "size": "32 32",
                    "instance": {
                        "usertextures": [{ "name": "$mediaPreviousThumbnail", "type": "system" }]
                    }
                }
            ]
        }"#;
        let mut renderer = load_test_scene(
            &gpu,
            &[
                ("scene.json", scene),
                ("models/bg.json", br#"{"material":"materials/bg.json"}"#),
                (
                    "materials/bg.json",
                    br#"{"passes":[{"shader":"fallback_test","textures":["bg"]}]}"#,
                ),
                ("materials/bg.tex", &gray),
            ],
        );
        assert!(renderer.uses_media());
        let mut frame = |media: Option<Option<Arc<MediaCover>>>| {
            if let Some(cover) = media {
                let media = MediaMetadataSnapshot {
                    cover,
                    ..MediaMetadataSnapshot::default()
                };
                renderer.dispatch_media(&gpu, &media);
            }
            let rgba = renderer
                .render_to_rgba(&gpu, 64, 64, 0.0, None)
                .expect("frame");
            // Left, middle and right of each layer.
            let columns = |xs: [usize; 3], y| xs.map(|x| color_at(&rgba, x, y));
            [
                columns([3, 16, 29], 16),
                columns([6, 32, 58], 48),
                columns([35, 48, 61], 16),
            ]
        };
        let [red, green, blue] = [[255, 0, 0], [0, 255, 0], [0, 0, 255]];
        let gray = [90, 90, 90];
        let all = |shown: [[i32; 3]; 3], color| shown.iter().all(|&c| is_near(c, color));

        let empty = frame(None);
        assert!(empty.iter().all(|&layer| all(layer, gray)), "{empty:?}");

        // A square layer shows the middle of a wide cover, a wide one all of it.
        let [square, wide, before] = frame(Some(wide_cover()));
        assert!(all(square, green), "{square:?}");
        assert!(is_near(wide[0], red) && is_near(wide[1], green) && is_near(wide[2], blue));
        assert!(all(before, gray), "{before:?}");

        let [square, wide, before] = frame(Some(plain_cover([200, 100, 50])));
        assert!(all(square, [200, 100, 50]) && all(wide, [200, 100, 50]));
        assert!(all(before, green), "{before:?}");

        let [square, _, before] = frame(Some(None));
        assert!(all(square, gray), "{square:?}");
        assert!(all(before, [200, 100, 50]), "{before:?}");
    }

    #[test]
    fn covers_fade_with_the_timeline_a_script_plays() {
        let gpu = headless_gpu();
        let white = build_synthetic_tex_v3(0, 0, 4, 4, 4, 4, -1, false, &[255; 64]);
        // The transition of the official guide: the previous cover on top, fading out.
        let scene = br#"{
            "general": {
                "orthogonalprojection": { "width": 64, "height": 64 },
                "clearcolor": "0 0 0"
            },
            "objects": [{
                "name": "Album", "image": "models/bg.json", "origin": "32 32 0", "size": "64 64",
                "instance": { "usertextures": [{ "name": "$mediaThumbnail", "type": "system" }] },
                "effects": [
                    {
                        "id": 7, "file": "effects/blend/effect.json",
                        "passes": [{
                            "usertextures": [
                                null, { "name": "$mediaPreviousThumbnail", "type": "system" }
                            ],
                            "constantshadervalues": {
                                "multiply": {
                                    "animation": {
                                        "c0": [
                                            { "frame": 0, "value": 1 }, { "frame": 10, "value": 0 }
                                        ],
                                        "options": {
                                            "fps": 10, "length": 10, "mode": "single",
                                            "startpaused": true
                                        }
                                    },
                                    "script": "export function mediaThumbnailChanged(event) { thisObject.getAnimation().play(); }",
                                    "value": 0
                                }
                            }
                        }]
                    },
                    {
                        "id": 8, "file": "effects/tint/effect.json",
                        "visible": {
                            "script": "export function mediaThumbnailChanged(event) { thisObject.visible = !event.hasThumbnail; }",
                            "value": true
                        },
                        "passes": [{
                            "constantshadervalues": {
                                "color": {
                                    "script": "export function update(value) { return new Vec3(value.x, 0.5, 1); }",
                                    "value": "0.2 0 0"
                                }
                            }
                        }]
                    }
                ]
            }]
        }"#;
        let vert = br#"
uniform mat4 g_ModelViewProjectionMatrix;
attribute vec3 a_Position;
attribute vec2 a_TexCoord;
varying vec2 v_TexCoord;
void main() {
    gl_Position = mul(vec4(a_Position, 1.0), g_ModelViewProjectionMatrix);
    v_TexCoord = a_TexCoord;
}
"#;
        let blend = br#"
uniform sampler2D g_Texture0;
uniform sampler2D g_Texture1; // {"default":"util/white"}
uniform float g_Multiply; // {"material":"multiply","default":1}
varying vec2 v_TexCoord;
void main() {
    vec4 below = texSample2D(g_Texture0, v_TexCoord);
    gl_FragColor = mix(below, texSample2D(g_Texture1, v_TexCoord), g_Multiply);
}
"#;
        let tint = br#"
uniform sampler2D g_Texture0;
uniform vec3 g_TintColor; // {"material":"color","default":"1 1 1"}
varying vec2 v_TexCoord;
void main() {
    gl_FragColor = vec4(texSample2D(g_Texture0, v_TexCoord).rgb * g_TintColor, 1.0);
}
"#;
        let mut renderer = load_test_scene(
            &gpu,
            &[
                ("scene.json", scene),
                ("models/bg.json", br#"{"material":"materials/bg.json"}"#),
                (
                    "materials/bg.json",
                    br#"{"passes":[{"shader":"fallback_test","textures":["bg"]}]}"#,
                ),
                ("materials/bg.tex", &white),
                (
                    "effects/blend/effect.json",
                    br#"{"passes":[{"material":"materials/effects/blend.json"}]}"#,
                ),
                (
                    "materials/effects/blend.json",
                    br#"{"passes":[{"shader":"effects/blend"}]}"#,
                ),
                ("shaders/effects/blend.vert", vert),
                ("shaders/effects/blend.frag", blend),
                (
                    "effects/tint/effect.json",
                    br#"{"passes":[{"material":"materials/effects/tint.json"}]}"#,
                ),
                (
                    "materials/effects/tint.json",
                    br#"{"passes":[{"shader":"effects/tint"}]}"#,
                ),
                ("shaders/effects/tint.vert", vert),
                ("shaders/effects/tint.frag", tint),
            ],
        );
        assert_eq!(renderer.report().effects_loaded, 2);
        let center = |renderer: &SceneRenderer, time: f32| {
            let rgba = renderer
                .render_to_rgba(&gpu, 64, 64, time, None)
                .expect("frame");
            color_at(&rgba, 32, 32)
        };
        let play = |renderer: &mut SceneRenderer, cover| {
            let media = MediaMetadataSnapshot {
                cover,
                ..MediaMetadataSnapshot::default()
            };
            renderer.dispatch_media(&gpu, &media);
        };

        // Without music the script tints the placeholder.
        let idle = center(&renderer, 1.0);
        assert!(is_near(idle, [51, 128, 255]), "{idle:?}");

        play(&mut renderer, plain_cover([200, 0, 0]));
        let done = center(&renderer, 3.0);
        assert!(is_near(done, [200, 0, 0]), "{done:?}");
        play(&mut renderer, plain_cover([0, 0, 200]));
        let start = center(&renderer, 3.0);
        assert!(is_near(start, [200, 0, 0]), "{start:?}");
        let half = center(&renderer, 3.5);
        assert!(is_near(half, [100, 0, 100]), "{half:?}");
        let end = center(&renderer, 5.0);
        assert!(is_near(end, [0, 0, 200]), "{end:?}");

        // When the music stops, so does the cover, and the tint comes back.
        play(&mut renderer, None);
        let stopped = center(&renderer, 8.0);
        assert!(is_near(stopped, [51, 128, 255]), "{stopped:?}");
    }

    #[test]
    fn the_zoom_of_a_scene_follows_its_timeline_script_and_option() {
        // Workshop 2887099508 opens at 3x and shows the whole scene 15 seconds later.
        let gpu = headless_gpu();
        let white = build_synthetic_tex_v3(0, 0, 4, 4, 4, 4, -1, false, &[255; 64]);
        let timeline = r#"{ "animation": {
            "c0": [{ "frame": 0, "value": 3 }, { "frame": 60, "value": 1 }],
            "options": { "fps": 30, "length": 60, "mode": "single" } }, "value": 3 }"#;
        let script = r#"{ "script": "export function update(value) { return 1; }", "value": 3 }"#;
        let option = r#"{ "user": "zoom", "value": 3 }"#;
        let camera = r#", { "camera": "default", "name": "", "origin": "16 0 0", "zoom": 2 }"#;
        let hidden = r#", { "camera": "default", "name": "", "zoom": 3, "visible": false }"#;
        // Zoom of the scene, other objects, time, and the columns that the 10 unit dot covers.
        let cases = [
            ("1", "", 0.0, 27..37),
            (timeline, "", 0.0, 17..47),
            (timeline, "", 2.0, 27..37),
            (script, "", 0.0, 27..37),
            (option, "", 0.0, 22..42),
            ("1", camera, 0.0, 0..10),
            ("1", hidden, 0.0, 27..37),
        ];
        for (zoom, objects, time_sec, dot) in cases {
            let scene = format!(
                r#"{{ "general": {{ "orthogonalprojection": {{ "width": 64, "height": 64 }},
                    "clearcolor": "0 0 0", "zoom": {zoom} }},
                    "objects": [{{ "name": "Dot", "image": "models/bg.json", "origin": "32 32 0",
                        "size": "10 10" }}{objects}] }}"#
            );
            let files: [(&str, &[u8]); 4] = [
                ("scene.json", scene.as_bytes()),
                ("models/bg.json", br#"{"material":"materials/bg.json"}"#),
                (
                    "materials/bg.json",
                    br#"{"passes":[{"shader":"fallback_test","textures":["bg"]}]}"#,
                ),
                ("materials/bg.tex", &white),
            ];
            let pkg = PkgArchive::from_bytes(build_synthetic_pkg("PKGV0002", &files)).expect("pkg");
            let assets = SceneAssetSource::from_parts(Some(pkg), None, None)
                .with_user_property_overrides([("zoom".to_string(), Value::from(2))].into());
            let renderer = SceneRenderer::load_offscreen(&gpu, &assets).expect("load scene");
            // Scripts run once the camera is set, so what they do to it shows in the next frame.
            let draw = || renderer.render_to_rgba(&gpu, 64, 64, time_sec, None);
            draw().expect("first frame");
            let rgba = draw().expect("frame");
            for x in [2, 13, 19, 24, 32, 40, 45, 50] {
                let expected = if dot.contains(&x) { [255; 3] } else { [0; 3] };
                let color = color_at(&rgba, x, 32);
                assert!(
                    is_near(color, expected),
                    "{color:?} at {x} for zoom {zoom}{objects} at {time_sec} s"
                );
            }
        }
    }

    #[test]
    fn an_event_before_the_first_frame_wins_over_what_scripts_started_with() {
        // The title is empty until something plays, which can be known while the scene loads.
        let gpu = headless_gpu();
        let scene = br#"{
            "general": { "orthogonalprojection": { "width": 64, "height": 64 } },
            "objects": [{ "name": "Title", "origin": "32 32 0", "size": "64 32", "text": {
                "script": "export function init() { return ''; } export function mediaPropertiesChanged(event) { thisLayer.text = event.title; }",
                "value": "Placeholder" } }]
        }"#;
        let mut renderer = load_test_scene(&gpu, &[("scene.json", scene)]);
        let text = |renderer: &SceneRenderer| match &renderer.nodes[0] {
            SceneNode::Text(layer) => layer.runtime_text.borrow().clone(),
            _ => panic!("not a text"),
        };
        assert_eq!(text(&renderer).as_deref(), Some(""));
        let playing = MediaMetadataSnapshot {
            title: "Song".to_string(),
            ..Default::default()
        };
        renderer.dispatch_media(&gpu, &playing);
        renderer.render_to_rgba(&gpu, 64, 64, 0.0, None).unwrap();
        assert_eq!(text(&renderer).as_deref(), Some("Song"));
    }

    #[test]
    fn scripts_run_even_if_what_they_belong_to_is_not_drawn() {
        // Workshop 2887099508 does nothing until a hidden effect, an empty composition layer and a
        // sound have run their scripts.
        let gpu = headless_gpu();
        let white = build_synthetic_tex_v3(0, 0, 4, 4, 4, 4, -1, false, &[255; 64]);
        let scene = br#"{
            "general": { "orthogonalprojection": { "width": 64, "height": 64 }, "clearcolor": "0 0 0" },
            "objects": [
                { "name": "Dot", "image": "models/bg.json", "origin": "32 32 0", "size": "20 20",
                  "alpha": { "script": "export function update() { return shared.effect && shared.group && shared.sound ? 1 : 0; }", "value": 1 },
                  "effects": [{ "file": "effects/none/effect.json", "visible": false, "passes": [{
                    "constantshadervalues": { "speed": { "value": 1,
                        "script": "export function init() { shared.effect = true; }" } } }] }] },
                { "name": "Group", "image": "models/util/composelayer.json", "size": "10 10", "visible": {
                    "script": "export function init() { shared.group = true; }", "value": true } },
                { "name": "Music", "sound": ["sounds/none.mp3"], "origin": {
                    "script": "export function init() { shared.sound = true; }", "value": "0 0 0" } }
            ]
        }"#;
        let files: [(&str, &[u8]); 4] = [
            ("scene.json", scene),
            ("models/bg.json", br#"{"material":"materials/bg.json"}"#),
            (
                "materials/bg.json",
                br#"{"passes":[{"shader":"fallback_test","textures":["bg"]}]}"#,
            ),
            ("materials/bg.tex", &white),
        ];
        let renderer = load_test_scene(&gpu, &files);
        assert_eq!(renderer.report().scripts_loaded, 4);
        let rgba = renderer.render_to_rgba(&gpu, 64, 64, 0.0, None).unwrap();
        assert!(is_near(color_at(&rgba, 32, 32), [255; 3]));
    }

    #[test]
    fn scripts_move_the_camera_unless_a_camera_layer_is_active() {
        // Workshop 2887099508: a black layer crosses the scene and its script keeps the camera on it,
        // so it only darkens the view. Without the camera it was a black box over the wallpaper.
        let gpu = headless_gpu();
        let white = build_synthetic_tex_v3(0, 0, 4, 4, 4, 4, -1, false, &[255; 64]);
        let follow = "let start;
            export function update(value) {
            const camera = thisScene.getCameraTransforms();
            start = start || camera.eye.subtract(thisLayer.origin);
            camera.eye = thisLayer.origin.add(start);
            thisScene.setCameraTransforms(camera); return value; }";
        let zoom_in = "export function update(value) {
            thisScene.setCameraTransforms({ zoom: 2 }); return value; }";
        let moving = r#"{ "animation": { "relative": true,
            "c0": [{ "frame": 0, "value": 0 }, { "frame": 30, "value": 16 }],
            "c1": [{ "frame": 0, "value": 0 }], "c2": [{ "frame": 0, "value": 0 }],
            "options": { "fps": 30, "length": 30, "mode": "single" } }, "value": "5 5 0" }"#;
        let camera_layer = r#", { "camera": "default", "name": "", "origin": "0 0 0" }"#;
        // Script, other objects, and the columns that the dot covers at the end.
        let cases = [
            (follow, "", 11..21),
            (zoom_in, "", 22..42),
            (follow, camera_layer, 27..37),
            (zoom_in, camera_layer, 27..37),
        ];
        for (script, objects, dot) in cases {
            let script = serde_json::to_string(script).unwrap();
            let scene = format!(
                r#"{{ "general": {{ "orthogonalprojection": {{ "width": 64, "height": 64 }},
                    "clearcolor": "0 0 0" }},
                    "objects": [{{ "name": "Dot", "image": "models/bg.json", "origin": "32 32 0",
                        "size": "10 10" }},
                        {{ "name": "Guide", "image": "models/bg.json", "origin": {moving},
                        "size": "1 1", "visible": {{ "script": {script}, "value": true }} }}{objects}] }}"#
            );
            let files: [(&str, &[u8]); 4] = [
                ("scene.json", scene.as_bytes()),
                ("models/bg.json", br#"{"material":"materials/bg.json"}"#),
                (
                    "materials/bg.json",
                    br#"{"passes":[{"shader":"fallback_test","textures":["bg"]}]}"#,
                ),
                ("materials/bg.tex", &white),
            ];
            let renderer = load_test_scene(&gpu, &files);
            // The camera starts wherever the layer is, so a half played opening would leave it aside.
            assert_eq!(renderer.resume_time(0.5), 0.0);
            assert_eq!(renderer.resume_time(1.5), 1.5);
            let mut rgba = Vec::new();
            for time_sec in [0.0, 1.0, 1.1, 1.2] {
                rgba = renderer
                    .render_to_rgba(&gpu, 64, 64, time_sec, None)
                    .expect("frame");
            }
            for x in [2, 13, 19, 24, 32, 40, 45, 60] {
                let expected = if dot.contains(&x) { [255; 3] } else { [0; 3] };
                let color = color_at(&rgba, x, 32);
                assert!(
                    is_near(color, expected),
                    "{color:?} at {x} for {script}{objects}"
                );
            }
        }
    }

    #[test]
    fn clicks_reach_the_layers_under_the_cursor() {
        let gpu = headless_gpu();
        let script = "const add = (what) => { shared.log += thisLayer.name + '.' + what + ' '; };
            export function init() { shared.log = ''; }
            export function cursorEnter() { add('enter'); }
            export function cursorLeave() { add('leave'); }
            export function cursorDown() { add('down'); }
            export function cursorMove() { add('move'); }
            export function cursorUp() { add('up'); }
            export function cursorClick(event) { add('click at ' + event.localPosition.x); }";
        let listen = serde_json::json!({ "script": script, "value": "1 1 1" });
        let layer = |name: &str, origin: &str, size: &str| {
            serde_json::json!({
                "name": name, "origin": origin, "size": size, "image": "models/bg.json",
                "color": listen,
            })
        };
        let mut back = layer("Back", "32 32 0", "64 64");
        back["id"] = 1.into();
        // Twice as big and turned a quarter: it covers from (36, 24) to (44, 56).
        let mut holder = layer("Holder", "40 40 0", "0 0");
        holder["id"] = 2.into();
        holder["scale"] = "2 2 1".into();
        holder["angles"] = "0 0 1.5707963".into();
        holder["color"] = "1 1 1".into();
        let mut button = layer("Button", "0 0 0", "16 4");
        button["parent"] = 2.into();
        button["visible"] = false.into();
        let mut guard = layer("Guard", "8 32 0", "16 64");
        guard["disablepropagation"] = true.into();
        guard["color"] = "1 1 1".into();
        let mut off = layer("Off", "32 32 0", "64 64");
        off["solid"] = false.into();
        let scene = serde_json::json!({
            "general": { "orthogonalprojection": { "width": 64, "height": 64 } },
            "objects": [back, holder, button, guard, off],
        });
        let renderer = load_test_scene(
            &gpu,
            &[
                ("scene.json", scene.to_string().as_bytes()),
                ("models/bg.json", br#"{"material":"materials/bg.json"}"#),
                (
                    "materials/bg.json",
                    br#"{"passes":[{"shader":"fallback_test"}]}"#,
                ),
            ],
        );
        renderer.render_to_rgba(&gpu, 64, 64, 0.0, None).unwrap();
        let mut seen = 0;
        let mut log = || {
            let log = renderer.shared_values()["log"]
                .as_str()
                .unwrap()
                .to_string();
            let new = log[seen..].trim().to_string();
            seen = log.len();
            new
        };
        let (on_button, beside, on_guard) = ((0.6, 0.2), (0.8, 0.2), (0.1, 0.5));
        renderer.dispatch_cursor_move(on_button.0, on_button.1);
        assert_eq!(log(), "Button.enter Back.enter Button.move Back.move");
        renderer.dispatch_cursor_down(on_button.0, on_button.1);
        // The same press, noticed again.
        renderer.dispatch_cursor_down(on_button.0, on_button.1);
        assert_eq!(log(), "Button.down Back.down");
        renderer.dispatch_cursor_up(on_button.0, on_button.1);
        let released = log();
        let at = released
            .strip_prefix("Button.up Back.up Button.click at ")
            .unwrap();
        let (across, rest) = at.split_once(' ').unwrap();
        assert!((across.parse::<f32>().unwrap() - 13.6).abs() < 0.01, "{at}");
        assert!(rest.starts_with("Back.click at 38.4"), "{at}");

        // Pressed on the button and released beside it: only the background is clicked.
        renderer.dispatch_cursor_down(on_button.0, on_button.1);
        log();
        renderer.dispatch_cursor_move(beside.0, beside.1);
        assert_eq!(log(), "Button.move Back.move");
        renderer.dispatch_cursor_up(beside.0, beside.1);
        let released = log();
        assert!(
            released.starts_with("Back.up Button.up Back.click"),
            "{released}"
        );
        assert!(released.ends_with("Button.leave"), "{released}");

        // Nothing below the guard is clicked, but the cursor is still over it.
        renderer.dispatch_cursor_down(on_guard.0, on_guard.1);
        renderer.release_cursor();
        assert_eq!(log(), "");
        renderer.follow_cursor(None);
        assert_eq!(log(), "Back.leave");
        assert_eq!(renderer.layers_under(0.6, 0.9), ["Back"]);
    }

    #[test]
    fn scripts_know_the_size_of_the_text_that_is_shown() {
        // A media player draws a box as wide as the title of the song.
        let gpu = headless_gpu();
        let scene = br#"{
            "general": { "orthogonalprojection": { "width": 400, "height": 64 } },
            "objects": [
                { "name": "Title", "origin": "200 32 0", "size": "300 20", "pointsize": 6,
                  "font": "systemfont_arial", "text": { "value": "Song",
                    "script": "export function update() { return engine.runtime < 1 ? 'iiii' : 'iiiiiiiiiiii'; }" } },
                { "name": "Box", "image": "models/bg.json", "origin": "200 32 0", "size": "10 10", "scale": {
                    "script": "export function update() { shared.width = thisScene.getLayer('Title').size.x; }",
                    "value": "1 1 1" } }
            ]
        }"#;
        let files: [(&str, &[u8]); 3] = [
            ("scene.json", scene),
            ("models/bg.json", br#"{"material":"materials/bg.json"}"#),
            (
                "materials/bg.json",
                br#"{"passes":[{"shader":"fallback_test"}]}"#,
            ),
        ];
        let renderer = load_test_scene(&gpu, &files);
        let width_at = |time: f32| {
            renderer.render_to_rgba(&gpu, 400, 64, time, None).unwrap();
            renderer.shared_values()["width"].as_f64().unwrap()
        };
        width_at(0.0);
        let short = width_at(0.1);
        width_at(2.0);
        let long = width_at(2.1);
        assert!((10.0..60.0).contains(&short), "{short}");
        assert!((2.8..3.2).contains(&(long / short)), "{short} {long}");
    }

    #[test]
    fn scripts_show_the_effects_of_other_layers() {
        // Workshop 2887099508 blushes when the cursor comes near.
        let gpu = headless_gpu();
        let white = build_synthetic_tex_v3(0, 0, 4, 4, 4, 4, -1, false, &[255; 64]);
        let script = "export function update() {
            const time = engine.runtime;
            const face = thisScene.getLayer('Face');
            face.getEffect('Red').visible = time === 1 || time === 3;
            face.getEffect('Green').visible = time === 2 || time === 3;
            face.getEffect(2).visible = time !== 4;
            return 0; }";
        let effect = |name: &str, visible: bool| {
            serde_json::json!({
                "file": format!("effects/{name}/effect.json"), "name": name, "visible": visible,
                "passes": [{}],
            })
        };
        let scene = serde_json::json!({
            "general": {
                "orthogonalprojection": { "width": 64, "height": 64 }, "clearcolor": "0 0 0",
            },
            "objects": [
                {
                    "name": "Face", "image": "models/bg.json", "origin": "32 32 0", "size": "20 20",
                    "effects": [effect("Red", false), effect("Green", false), effect("Blue", true)],
                },
                {
                    "name": "Mouse", "image": "models/bg.json", "origin": "8 8 0", "size": "2 2",
                    "alpha": { "script": script, "value": 0 },
                },
            ],
        })
        .to_string();
        let vert = b"
uniform mat4 g_ModelViewProjectionMatrix;
attribute vec3 a_Position;
attribute vec2 a_TexCoord;
varying vec2 v_TexCoord;
void main() {
    gl_Position = mul(vec4(a_Position, 1.0), g_ModelViewProjectionMatrix);
    v_TexCoord = a_TexCoord;
}
";
        // Each effect takes away half of its color.
        let mut files: Vec<(String, Vec<u8>)> = Vec::new();
        for (name, color) in [
            ("Red", "0.5, 1.0, 1.0"),
            ("Green", "1.0, 0.5, 1.0"),
            ("Blue", "1.0, 1.0, 0.5"),
        ] {
            let frag = format!(
                "uniform sampler2D g_Texture0;
varying vec2 v_TexCoord;
void main() {{
    gl_FragColor = texSample2D(g_Texture0, v_TexCoord) * vec4({color}, 1.0);
}}
"
            );
            let effect = format!(r#"{{"passes":[{{"material":"materials/{name}.json"}}]}}"#);
            let material = format!(r#"{{"passes":[{{"shader":"effects/{name}"}}]}}"#);
            files.push((format!("effects/{name}/effect.json"), effect.into()));
            files.push((format!("materials/{name}.json"), material.into()));
            files.push((format!("shaders/effects/{name}.vert"), vert.to_vec()));
            files.push((format!("shaders/effects/{name}.frag"), frag.into()));
        }
        let mut all_files: Vec<(&str, &[u8])> = vec![
            ("scene.json", scene.as_bytes()),
            ("models/bg.json", br#"{"material":"materials/bg.json"}"#),
            (
                "materials/bg.json",
                br#"{"passes":[{"shader":"genericimage2","textures":["bg"]}]}"#,
            ),
            ("materials/bg.tex", &white),
        ];
        all_files.extend(
            files
                .iter()
                .map(|(name, bytes)| (name.as_str(), &bytes[..])),
        );
        let renderer = load_test_scene(&gpu, &all_files);
        assert_eq!(renderer.report().effects_loaded, 3);
        let passes_drawn = || {
            let SceneNode::Image(face) = &renderer.nodes[0] else {
                panic!("an image layer");
            };
            face.passes
                .iter()
                .filter(|pass| face.runs(pass, false))
                .count()
        };
        // Hidden effects at the start of the chain cost nothing.
        for (time, face, passes) in [
            (0.0, [255, 255, 128], 1),
            (1.0, [128, 255, 128], 3),
            (2.0, [255, 128, 128], 2),
            (3.0, [128, 128, 128], 3),
            (4.0, [255, 255, 255], 1),
            (5.0, [255, 255, 128], 1),
        ] {
            let rgba = renderer.render_to_rgba(&gpu, 64, 64, time, None).unwrap();
            let shown = color_at(&rgba, 32, 32);
            assert!(is_near(shown, face), "{shown:?} at {time}");
            assert_eq!(passes_drawn(), passes, "at {time}");
        }
    }

    #[test]
    fn layers_move_against_the_cursor_and_take_theirs_with_them() {
        let gpu = headless_gpu();
        let white = build_synthetic_tex_v3(0, 0, 4, 4, 4, 4, -1, false, &[255; 64]);
        // The numbers of the example in the documentation: the image moves up to `amount` times
        // `cameraparallaxmouseinfluence` times half of the canvas.
        let scene = |influence: f32| {
            format!(
                r#"{{
                "general": {{
                    "orthogonalprojection": {{ "width": 64, "height": 64 }}, "clearcolor": "0 0 0",
                    "cameraparallax": true, "cameraparallaxamount": 0.5, "cameraparallaxdelay": 0,
                    "cameraparallaxmouseinfluence": {influence}
                }},
                "objects": [
                    {{ "id": 1, "name": "Near", "image": "models/bg.json", "origin": "32 32 0",
                      "size": "8 8", "parallaxDepth": "1 1" }},
                    {{ "id": 2, "name": "Attached", "parent": 1, "image": "models/bg.json",
                      "origin": "0 -16 0", "size": "4 4", "parallaxDepth": "1 1" }},
                    {{ "id": 3, "name": "Far", "image": "models/bg.json", "origin": "8 8 0",
                      "size": "4 4", "parallaxDepth": "0 0" }}
                ]
            }}"#
            )
        };
        // Shown at 256x256: four pixels for each unit.
        let shown = |influence: f32, cursor: (f32, f32), points: &[(usize, usize)]| {
            let scene = scene(influence);
            let files: [(&str, &[u8]); 4] = [
                ("scene.json", scene.as_bytes()),
                ("models/bg.json", br#"{"material":"materials/bg.json"}"#),
                (
                    "materials/bg.json",
                    br#"{"passes":[{"shader":"fallback_test","textures":["bg"]}]}"#,
                ),
                ("materials/bg.tex", &white),
            ];
            let renderer = load_test_scene(&gpu, &files);
            let rgba = renderer.render_to_rgba(&gpu, 256, 256, 0.0, Some(cursor));
            let rgba = rgba.unwrap();
            let is_white = |&(x, y): &(usize, usize)| {
                let at = (y * 256 + x) * 4;
                rgba[at] > 128
            };
            points.iter().map(is_white).collect::<Vec<_>>()
        };
        // `Near`, the layer attached to it, and `Far`, with the cursor at the bottom left corner:
        // 8 units to the right and upwards.
        let moved = [(160, 96), (160, 160), (32, 224), (128, 128), (128, 192)];
        assert_eq!(
            shown(0.5, (0.0, 1.0), &moved),
            [true, true, true, false, false]
        );
        // A negative influence makes them follow the cursor.
        let followed = [(96, 160), (96, 224), (32, 224), (128, 128), (128, 192)];
        assert_eq!(
            shown(-0.5, (0.0, 1.0), &followed),
            [true, true, true, false, false]
        );
        let still = [(128, 128), (128, 192), (32, 224)];
        assert_eq!(shown(0.5, (0.5, 0.5), &still), [true, true, true]);
    }

    #[test]
    fn the_pointer_stays_on_what_a_zoomed_scene_shows() {
        let gpu = headless_gpu();
        let scene = br#"{ "general": { "orthogonalprojection": { "width": 64, "height": 64 },
            "zoom": 4 }, "objects": [] }"#;
        let renderer = load_test_scene(&gpu, &[("scene.json", scene)]);
        renderer.render_to_rgba(&gpu, 64, 64, 0.0, None).unwrap();
        assert_eq!(renderer.cursor_world_pos(0.5, 0.5), [32.0, 32.0, 0.0]);
        assert_eq!(renderer.cursor_world_pos(1.0, 0.0), [40.0, 40.0, 0.0]);
    }

    #[test]
    fn images_of_effects_follow_the_size_on_screen() {
        // A layer 2048 units wide, on a screen that shows eight of them in each pixel.
        let mut fitted =
            FittedTargets::new(2048.0 * EFFECT_DETAIL, (2048, 1024), [64, 2048], 0.125);
        let size = |fitted: &FittedTargets| fitted.size().drawn;
        assert_eq!(size(&fitted), (512, 256));
        assert_eq!(fitted.size().nominal, Some((2048, 1024)));
        assert!(!fitted.follow(0.13, 10.0), "too small a change");
        // It grows at once, with some margin, and shrinks when it has not needed the size for a while.
        assert!(fitted.follow(0.25, 10.1));
        assert_eq!(size(&fitted), (1152, 576));
        assert!(!fitted.follow(0.125, 10.2));
        assert!(fitted.follow(0.125, 13.0));
        assert_eq!(size(&fitted), (1024, 512));
        assert!(fitted.follow(0.125, 16.0));
        assert_eq!(size(&fitted), (512, 256));
        // Never larger than the image itself, nor so small that nothing is left.
        assert!(fitted.follow(100.0, 17.0));
        assert_eq!(size(&fitted), (2048, 1024));
        assert!(!fitted.follow(0.0, 18.0));
        assert!(fitted.follow(0.0, 30.0) || fitted.follow(0.0, 40.0));
        assert_eq!(size(&fitted), (64, 32));
    }

    #[test]
    fn a_layer_changes_its_images_when_the_zoom_ends() {
        let gpu = headless_gpu();
        let white = build_synthetic_tex_v3(0, 0, 4, 4, 4, 4, -1, false, &[255; 64]);
        let vert = br#"
uniform mat4 g_ModelViewProjectionMatrix;
attribute vec3 a_Position;
attribute vec2 a_TexCoord;
varying vec2 v_TexCoord;
void main() {
    gl_Position = mul(vec4(a_Position, 1.0), g_ModelViewProjectionMatrix);
    v_TexCoord = a_TexCoord;
}
"#;
        // The first effect turns white after a second, so an image that is not drawn again shows.
        let clock = br#"
uniform float g_Time;
void main() {
    gl_FragColor = vec4(vec3(step(1.0, g_Time)), 1.0);
}
"#;
        // The second one draws nothing if it is not told the same size all the time.
        let copy = br#"
uniform sampler2D g_Texture0;
uniform vec4 g_Texture0Resolution;
varying vec2 v_TexCoord;
void main() {
    float same = step(abs(g_Texture0Resolution.x - 256.0), 0.5);
    gl_FragColor = vec4(texSample2D(g_Texture0, v_TexCoord).rgb * same + 0.2, 1.0);
}
"#;
        let scene = br#"{
            "general": { "orthogonalprojection": { "width": 2048, "height": 2048 }, "zoom": {
                "animation": { "c0": [{ "frame": 0, "value": 3 }, { "frame": 60, "value": 1 }],
                    "options": { "fps": 30, "length": 60, "mode": "single" } }, "value": 3 } },
            "objects": [{ "name": "Back", "image": "models/bg.json", "origin": "1024 1024 0",
                "size": "2048 2048", "effects": [
                    { "file": "effects/clock/effect.json" }, { "file": "effects/copy/effect.json" }] }]
        }"#;
        let files: [(&str, &[u8]); 12] = [
            ("scene.json", scene),
            ("models/bg.json", br#"{"material":"materials/bg.json"}"#),
            (
                "materials/bg.json",
                br#"{"passes":[{"shader":"fallback_test","textures":["bg"]}]}"#,
            ),
            ("materials/bg.tex", &white),
            (
                "effects/clock/effect.json",
                br#"{"passes":[{"material":"materials/clock.json"}]}"#,
            ),
            (
                "effects/copy/effect.json",
                br#"{"passes":[{"material":"materials/copy.json"}]}"#,
            ),
            (
                "materials/clock.json",
                br#"{"passes":[{"shader":"effects/clock"}]}"#,
            ),
            (
                "materials/copy.json",
                br#"{"passes":[{"shader":"effects/copy"}]}"#,
            ),
            ("shaders/effects/clock.vert", vert),
            ("shaders/effects/clock.frag", clock),
            ("shaders/effects/copy.vert", vert),
            ("shaders/effects/copy.frag", copy),
        ];
        let pkg = PkgArchive::from_bytes(build_synthetic_pkg("PKGV0002", &files)).expect("pkg");
        let assets = SceneAssetSource::from_parts(Some(pkg), None, None);
        let mut renderer =
            SceneRenderer::load_offscreen_for_viewport(&gpu, &assets, Some((256, 256)))
                .expect("load scene");
        assert_eq!(renderer.report().effects_loaded, 2);
        // It keeps the large images until it has not needed them for a second.
        for (time_sec, side, expected) in [
            (0.0, 512, [51; 3]),
            (5.0, 512, [255; 3]),
            (7.0, 256, [255; 3]),
        ] {
            renderer.fit_effect_targets(&gpu, time_sec);
            let SceneNode::Image(layer) = &renderer.nodes[0] else {
                panic!("not an image layer");
            };
            let targets = layer.fitted_targets();
            assert!(!targets.is_empty());
            for target in targets {
                assert_eq!(target.texture_size, (side, side), "at {time_sec} s");
            }
            let rgba = renderer
                .render_to_rgba(&gpu, 64, 64, time_sec, None)
                .expect("frame");
            let color = color_at(&rgba, 32, 32);
            assert!(is_near(color, expected), "{color:?} at {time_sec} s");
        }
    }

    #[test]
    fn only_the_cells_that_a_mesh_uses_are_drawn() {
        let quad = build_quad_from_bounds(-100.0, 100.0, 50.0, -50.0, [0.5, 0.25]);
        let whole = build_quad_from_bounds(-100.0, 100.0, 50.0, -50.0, [1.0, 1.0]);
        let mut corners = [whole[0]; 3];
        for (corner, uv) in corners.iter_mut().zip([[0.0, 0.0], [0.5, 0.0], [0.0, 0.5]]) {
            corner.uv = uv;
        }
        let used = UsedCells::of_mesh(&corners, &[0, 1, 2, 0, 2, 1]);
        // Half of a quarter of the image, and the cells that its long side crosses.
        assert!(
            used.share() > 0.125 && used.share() < 0.14,
            "{}",
            used.share()
        );
        assert!(used.0[0] && !used.0[UsedCells::SIDE * UsedCells::SIDE - 1]);

        let grown = used.grown(0.25);
        for (index, near) in grown.0.iter().enumerate() {
            let [x, y] = [index % UsedCells::SIDE, index / UsedCells::SIDE];
            // 16 cells of margin and one more, in both directions.
            assert_eq!(
                *near,
                x.saturating_sub(17) + y.saturating_sub(17) <= 32,
                "{x} {y}"
            );
        }

        // The triangles take as much of the quad as cells there are, with the UVs of each place.
        let cut = used.cut(&quad, &whole).expect("a plain quad");
        let area: f32 = cut
            .as_chunks::<3>()
            .0
            .iter()
            .map(|[a, b, c]| {
                let side = |v: &SceneVertex| [v.pos[0] - a.pos[0], v.pos[1] - a.pos[1]];
                let (b, c) = (side(b), side(c));
                (b[0] * c[1] - b[1] * c[0]).abs() / 2.0
            })
            .sum();
        assert!((area / 20_000.0 - used.share()).abs() < 1e-4);
        for vertex in &cut {
            let across = (vertex.pos[0] + 100.0) / 200.0;
            assert!((vertex.uv[0] - across * 0.5).abs() < 1e-5);
        }
    }

    #[test]
    fn a_mesh_needs_the_detail_of_its_most_stretched_part() {
        let corners = [[0.0, 0.0], [10.0, 0.0], [0.0, 10.0]];
        // The same triangle, taken from a piece of the image as large as it is and from a half of it.
        let vertices = [0.1, 0.05].into_iter().flat_map(|size: f32| {
            corners.map(|[x, y]| frame_pkg::MdlVertex {
                position: [x, y, 0.0],
                normal: [0.0, 0.0, 1.0],
                tangent: [1.0, 0.0, 0.0, 1.0],
                tex_coord: [x / 10.0 * size, y / 10.0 * size],
                tex_coord_extra: [0.0; 2],
                blend_indices: [0; 4],
                blend_weights: [0.0; 4],
            })
        });
        let mut mesh = frame_pkg::MdlSubmesh {
            material_path: String::new(),
            submesh_kind: 0,
            aabb_min: [0.0; 3],
            aabb_max: [0.0; 3],
            vertex_flags: 0,
            vertices: vertices.collect(),
            indices: vec![0, 1, 2],
            morph_slots: Vec::new(),
        };
        assert!((mesh_stretch(&mesh, [100.0, 100.0]) - 1.0).abs() < 1e-3);
        mesh.indices = vec![0, 1, 2, 3, 4, 5];
        assert!((mesh_stretch(&mesh, [100.0, 100.0]) - 2.0).abs() < 1e-3);
    }

    #[test]
    fn paused_timelines_wait_on_their_first_frame() {
        let animated = |options: &str| -> SceneObject {
            serde_json::from_str(&format!(
                r#"{{
                    "name": "Layer",
                    "alpha": {{
                        "animation": {{
                            "c0": [{{ "frame": 0, "value": 0 }}, {{ "frame": 10, "value": 1 }}],
                            "options": {{ "fps": 10, "length": 10, "mode": "single", {options} }}
                        }},
                        "value": 0.7
                    }},
                    "origin": {{
                        "animation": {{
                            "c0": [{{ "frame": 0, "value": 5 }}, {{ "frame": 10, "value": 9 }}],
                            "options": {{ "fps": 10, "length": 10, "mode": "single", "startpaused": true }}
                        }},
                        "value": "1 2 3"
                    }}
                }}"#
            ))
            .expect("object")
        };
        let alpha_after = |obj: &SceneObject,
                           scripted: &ScriptedTimelines,
                           frames: Option<&[f32]>| {
            let timelines = LayerTimelines::from_object(
                obj,
                "Layer",
                scripted,
                true,
                [1.0, 2.0, 3.0],
                [1.0; 3],
                [0.0; 3],
                [1.0; 3],
                0.7,
            );
            let (visible, alpha) = (Visibility::new(true), Cell::new(0.7));
            let vectors = [[1.0; 3], [1.0, 2.0, 3.0], [1.0; 3], [0.0; 3]].map(Cell::new);
            let [color, origin, scale, angles] = &vectors;
            let apply = |time, frames| {
                timelines.apply_to(time, frames, &visible, &alpha, color, origin, scale, angles);
            };
            apply(0.5, frames);
            let shown = (alpha.get(), origin.get()[0]);
            // At rest it does not undo what a script writes.
            alpha.set(0.3);
            apply(0.6, frames);
            (shown, alpha.get())
        };
        let clock = ScriptedTimelines::default();
        let running = animated(r#""name": "Fade""#);
        let ((alpha, x), later) = alpha_after(&running, &clock, None);
        assert!((alpha - 0.5).abs() < 1e-4 && (later - 0.6).abs() < 1e-4);
        assert_eq!(x, 5.0);
        let paused = animated(r#""startpaused": true"#);
        assert_eq!(alpha_after(&paused, &clock, None), ((0.0, 5.0), 0.3));
        // A linked timeline waits with the one it follows.
        let linked = animated(r#""parent": { "key": "origin" }"#);
        assert_eq!(alpha_after(&linked, &clock, None), ((0.0, 5.0), 0.3));

        // Scripts only number timelines when one of them asks.
        assert!(collect_script_timelines(std::slice::from_ref(&linked)).is_empty());
        let mut asking = linked;
        asking.text = serde_json::from_str(r#"{ "script": "thisLayer.getAnimation('origin')" }"#)
            .expect("text");
        let timelines = collect_script_timelines(std::slice::from_ref(&asking));
        let leaders: Vec<_> = timelines.iter().map(|t| (&*t.property, t.leader)).collect();
        assert_eq!(leaders, [("alpha", 1), ("origin", 1)]);
        let scripted = ScriptedTimelines::new(&timelines);
        assert_eq!(alpha_after(&asking, &scripted, None), ((0.7, 1.0), 0.3));
        assert_eq!(
            alpha_after(&asking, &scripted, Some(&[10.0, 10.0])),
            ((1.0, 9.0), 0.3)
        );
    }

    #[test]
    fn a_hidden_group_hides_its_layers_until_a_script_shows_it() {
        let gpu = headless_gpu();
        let white = build_synthetic_tex_v3(0, 0, 4, 4, 4, 4, -1, false, &[255; 64]);
        // The group is off the center, and nothing in it says where the script moves it.
        let scene = br#"{
            "general": {
                "orthogonalprojection": { "width": 64, "height": 64 },
                "clearcolor": "0 0 0"
            },
            "objects": [
                {
                    "id": 1, "name": "Widget", "image": "models/bg.json", "origin": "16 32 0",
                    "size": "2 2", "alpha": 0
                },
                {
                    "id": 2, "parent": 1, "name": "Holder", "image": "models/bg.json",
                    "size": "2 2", "alpha": 0,
                    "visible": {
                        "script": "export function mediaPlaybackChanged(event) { thisLayer.visible = event.state !== MediaPlaybackEvent.PLAYBACK_STOPPED; }",
                        "value": false
                    }
                },
                {
                    "id": 3, "parent": 2, "name": "Cover", "image": "models/bg.json",
                    "size": "20 20",
                    "alpha": {
                        "script": "export function update() { thisLayer.visible = true; return 0.5; }",
                        "value": 1
                    }
                }
            ]
        }"#;
        let mut renderer = load_test_scene(
            &gpu,
            &[
                ("scene.json", scene),
                ("models/bg.json", br#"{"material":"materials/bg.json"}"#),
                (
                    "materials/bg.json",
                    br#"{"passes":[{"shader":"fallback_test","textures":["bg"]}]}"#,
                ),
                ("materials/bg.tex", &white),
            ],
        );
        let mut frame = |state: Option<frame_audio::MediaPlaybackState>, time: f32| {
            if let Some(state) = state {
                let media = MediaMetadataSnapshot {
                    title: format!("{state:?}"),
                    state,
                    ..MediaMetadataSnapshot::default()
                };
                renderer.dispatch_media(&gpu, &media);
            }
            let rgba = renderer
                .render_to_rgba(&gpu, 64, 64, time, None)
                .expect("frame");
            [color_at(&rgba, 16, 32), color_at(&rgba, 40, 32)]
        };
        let (black, gray) = ([0; 3], [128; 3]);
        assert_eq!(frame(None, 0.0), [black, black]);
        let playing = Some(frame_audio::MediaPlaybackState::Playing);
        for (state, time) in [(playing, 0.1), (None, 0.2), (None, 0.3)] {
            let [cover, elsewhere] = frame(state, time);
            assert!(is_near(cover, gray), "{cover:?}");
            assert_eq!(elsewhere, black);
        }
        let stopped = Some(frame_audio::MediaPlaybackState::Stopped);
        assert_eq!(frame(stopped, 0.4), [black, black]);
    }

    #[test]
    fn layers_created_by_scripts_stay_where_they_were_put() {
        let gpu = headless_gpu();
        let white = build_synthetic_tex_v3(0, 0, 4, 4, 4, 4, -1, false, &[255; 64]);
        // The script places the bars as it loads, and only their height changes later.
        let scene = br#"{
            "general": {
                "orthogonalprojection": { "width": 64, "height": 64 },
                "clearcolor": "0 0 0"
            },
            "objects": [{
                "name": "Bars", "image": "models/bg.json", "origin": "8 32 0", "size": "4 4",
                "visible": {
                    "script": "const bars = [thisLayer];\nexport function init() { for (let i = 1; i < 4; i++) { const bar = thisScene.createLayer('models/bg.json'); bar.origin = new Vec3(8 + 16 * i, 32, 0); bars.push(bar); } }\nexport function update() { for (const bar of bars) bar.scale = new Vec3(1, 1 + engine.runtime, 1); }",
                    "value": true
                }
            }]
        }"#;
        let renderer = load_test_scene(
            &gpu,
            &[
                ("scene.json", scene),
                ("models/bg.json", br#"{"material":"materials/bg.json"}"#),
                (
                    "materials/bg.json",
                    br#"{"passes":[{"shader":"fallback_test","textures":["bg"]}]}"#,
                ),
                ("materials/bg.tex", &white),
            ],
        );
        for time in [0.0f32, 1.0, 3.0] {
            let rgba = renderer
                .render_to_rgba(&gpu, 64, 64, time, None)
                .expect("frame");
            let half = (2.0 * (1.0 + time)) as usize;
            for x in [8, 24, 40, 56] {
                let shown = [32 - half + 1, 32 + half - 2].map(|y| color_at(&rgba, x, y));
                assert_eq!(shown, [[255; 3]; 2], "bar at {x}, {time} s");
                assert_eq!(color_at(&rgba, x, 32 - half - 2), [0; 3]);
                assert_eq!(color_at(&rgba, x + 6, 32), [0; 3]);
            }
        }
    }
}
