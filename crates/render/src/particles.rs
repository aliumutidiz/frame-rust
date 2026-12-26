//! Clean-room Wallpaper Engine particle simulator and instanced `wgpu` renderer (Stage S4).
//!
//! Supports `sphererandom`/`boxrandom` emitters, standard initializers (`lifetimerandom`,
//! `sizerandom`, `alpharandom`, `colorrandom`, `velocityrandom`, `turbulentvelocityrandom`,
//! `rotationrandom`, `angularvelocityrandom`), operators (`movement`, `angularmovement`,
//! `alphafade`, `sizechange`, `colorchange`, `oscillate*`, `turbulence`, `vortex`),
//! `sprite` & `spritetrail` renderers, and `.tex` `TEXS` spritesheet frame animation.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::f32::consts::TAU;
use std::mem::size_of;
use std::sync::Arc;

use frame_pkg::{TexFile, TexSpriteFrame};
use frame_scene::{
    MaterialDefinition, ParticleDefinition, ParticleEntry, ParticleInstanceOverride, parse_vec3_str,
};
use serde_json::Value;

use crate::assets::SceneAssetSource;
use crate::context::GpuContext;
use crate::pipelines;
use crate::texture::{GpuTexture, normalize_texture_cache_key};
use crate::timeline::TimelineTrack;
use crate::we_shader::{ReflectedUniform, shader_module_label, translate_we_shader_pair};

/// Instanced WGSL shader rendering rotated `sprite` billboards and velocity-stretched `spritetrail` quads.
const PARTICLE_WGSL: &str = r#"
struct ParticleUniforms {
    model: mat4x4<f32>,
    vp: mat4x4<f32>,
    tint: vec4<f32>,   // rgb = layer color * brightness, a = layer alpha
    params: vec4<f32>, // x = channel_mode (0=RGBA, 1=R8 alpha, 2=RG88 luma+alpha), w = overbright
};

@group(0) @binding(0) var<uniform> u: ParticleUniforms;
@group(0) @binding(1) var p_tex: texture_2d<f32>;
@group(0) @binding(2) var p_smp: sampler;

struct InstIn {
    @location(0) pos_rot: vec4<f32>,      // xyz = local pos, w = unused/flags
    @location(1) axis_size: vec4<f32>,    // xy = unit up basis (sin, cos), z = width, w = height
    @location(2) color_rgba: vec4<f32>,   // rgba
    @location(3) uv_rect: vec4<f32>,      // u0, v0, u1, v1
    @location(4) joint: vec2<f32>,        // rope: direction at each end, in radians
};

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) color: vec4<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) vid: u32, inst: InstIn) -> VsOut {
    var corners = array<vec2<f32>, 6>(
        vec2<f32>(-0.5,  0.5),
        vec2<f32>(-0.5, -0.5),
        vec2<f32>( 0.5, -0.5),
        vec2<f32>(-0.5,  0.5),
        vec2<f32>( 0.5, -0.5),
        vec2<f32>( 0.5,  0.5),
    );
    var uvs = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0),
        vec2<f32>(0.0, 1.0),
        vec2<f32>(1.0, 1.0),
        vec2<f32>(0.0, 0.0),
        vec2<f32>(1.0, 1.0),
        vec2<f32>(1.0, 0.0),
    );

    let c = corners[vid];
    // For sprite and trail quads, compute the corners in emitter-local space and transform them by
    // `u.model`, as Wallpaper Engine's `genericparticle.vert` does: non-uniform object scale then
    // shapes them too (fog flattened into mist, rain scaled down to fine streaks). Rope segments
    // (`inst.pos_rot.w >= 1.5`) keep their width across the screen and stretch along the tangent.
    let is_rope = inst.pos_rot.w >= 1.5;
    var world_pos: vec3<f32>;
    if (!is_rope) {
        let local_up = inst.axis_size.xy;
        let local_right = vec2<f32>(local_up.y, -local_up.x);
        let local_offset = local_right * (c.x * inst.axis_size.z) + local_up * (c.y * inst.axis_size.w);
        let local_pos = vec3<f32>(
            inst.pos_rot.x + local_offset.x,
            inst.pos_rot.y + local_offset.y,
            inst.pos_rot.z,
        );
        world_pos = (u.model * vec4<f32>(local_pos, 1.0)).xyz;
    } else {
        // A piece of a ribbon from `pos_rot.xy` to `axis_size.xy`. Each end is turned to the
        // direction of the curve there, so that neighbouring pieces share their edge.
        let at_end = c.y > 0.0;
        let point = select(inst.pos_rot.xy, inst.axis_size.xy, at_end);
        let angle = select(inst.joint.x, inst.joint.y, at_end);
        let center = (u.model * vec4<f32>(point, inst.pos_rot.z, 1.0)).xyz;
        let raw_dir = u.model[0].xy * cos(angle) + u.model[1].xy * sin(angle);
        let dir = raw_dir / max(length(raw_dir), 1e-5);
        let z_len = length(u.model[2].xyz);
        let quad_scale = select(1.0, z_len, z_len > 1e-5);
        // `pos_rot.w = 2.0 + w1 / w0`: the width runs from `w0` to `w1`.
        let taper = select(1.0, max(inst.pos_rot.w - 2.0, 0.0), at_end);
        let right = vec2<f32>(dir.y, -dir.x);
        let side = right * (c.x * inst.axis_size.z * taper * quad_scale);
        world_pos = vec3<f32>(center.xy + side, center.z);
    }

    var out: VsOut;
    out.pos = u.vp * vec4<f32>(world_pos, 1.0);
    let uv01 = uvs[vid];
    out.uv = vec2<f32>(
        mix(inst.uv_rect.x, inst.uv_rect.z, uv01.x),
        mix(inst.uv_rect.y, inst.uv_rect.w, uv01.y),
    );
    out.color = inst.color_rgba * u.tint;
    return out;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let raw = textureSample(p_tex, p_smp, in.uv);
    var tex_c = raw;
    if (u.params.x > 1.5) {
        // RG88: luminance in R, alpha in G
        tex_c = vec4<f32>(raw.r, raw.r, raw.r, raw.g);
    } else if (u.params.x > 0.5) {
        // R8: white RGB with alpha in R
        tex_c = vec4<f32>(1.0, 1.0, 1.0, raw.r);
    }
    let c = tex_c * in.color;
    return vec4<f32>(c.rgb * u.params.w, c.a);
}
"#;

/// Instanced WGSL shader for `REFRACT=1` screen-space refractive particles (e.g. glass raindrops,
/// heat haze, water ripples), matching Wallpaper Engine's `genericparticle.frag` (`DecompressNormalWithMask`
/// + `ComputeScreenRefractionTangents` + `_rt_FullFrameBuffer` background sampling).
const PARTICLE_REFRACT_WGSL: &str = r#"
struct ParticleUniforms {
    model: mat4x4<f32>,
    vp: mat4x4<f32>,
    tint: vec4<f32>,   // rgb = layer color * brightness, a = layer alpha
    params: vec4<f32>, // x = channel_mode, y = normal_mode (0=none, 1=RG88, 2=WX_swizzled), z = refract_amount, w = overbright
};

@group(0) @binding(0) var<uniform> u: ParticleUniforms;
@group(0) @binding(1) var p_tex: texture_2d<f32>;
@group(0) @binding(2) var p_smp: sampler;
@group(0) @binding(3) var n_tex: texture_2d<f32>;
@group(0) @binding(4) var n_smp: sampler;
@group(0) @binding(5) var bg_tex: texture_2d<f32>;
@group(0) @binding(6) var bg_smp: sampler;

struct InstIn {
    @location(0) pos_rot: vec4<f32>,
    @location(1) axis_size: vec4<f32>,
    @location(2) color_rgba: vec4<f32>,
    @location(3) uv_rect: vec4<f32>,
    @location(4) joint: vec2<f32>,
};

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) color: vec4<f32>,
    @location(2) clip_pos: vec4<f32>,
    @location(3) tangents: vec4<f32>, // xy = right axis, zw = up axis
};

@vertex
fn vs_main(@builtin(vertex_index) vid: u32, inst: InstIn) -> VsOut {
    var corners = array<vec2<f32>, 6>(
        vec2<f32>(-0.5,  0.5),
        vec2<f32>(-0.5, -0.5),
        vec2<f32>( 0.5, -0.5),
        vec2<f32>(-0.5,  0.5),
        vec2<f32>( 0.5, -0.5),
        vec2<f32>( 0.5,  0.5),
    );
    var uvs = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0),
        vec2<f32>(0.0, 1.0),
        vec2<f32>(1.0, 1.0),
        vec2<f32>(0.0, 0.0),
        vec2<f32>(1.0, 1.0),
        vec2<f32>(1.0, 0.0),
    );

    let c = corners[vid];
    let m0 = u.model[0].xy;
    let m1 = u.model[1].xy;
    let local_up = inst.axis_size.xy;
    let local_right = vec2<f32>(local_up.y, -local_up.x);
    let raw_dir = m0 * local_up.x + m1 * local_up.y;
    let dir_len = length(raw_dir);
    let dir = select(local_up, raw_dir / dir_len, dir_len > 1e-5);
    let is_rope = inst.pos_rot.w >= 1.5;
    var right: vec2<f32>;
    var tangent = dir;
    var world_pos: vec3<f32>;
    if (!is_rope) {
        // As for plain particles: the whole quad goes through the object's transform.
        let raw_right = m0 * local_right.x + m1 * local_right.y;
        let right_len = length(raw_right);
        right = select(local_right, raw_right / right_len, right_len > 1e-5);
        let local_offset = local_right * (c.x * inst.axis_size.z) + local_up * (c.y * inst.axis_size.w);
        let local_pos = vec3<f32>(inst.pos_rot.xy + local_offset, inst.pos_rot.z);
        world_pos = (u.model * vec4<f32>(local_pos, 1.0)).xyz;
    } else {
        // As in the plain shader: a piece of a ribbon with its ends turned along the curve.
        let at_end = c.y > 0.0;
        let point = select(inst.pos_rot.xy, inst.axis_size.xy, at_end);
        let angle = select(inst.joint.x, inst.joint.y, at_end);
        let center = (u.model * vec4<f32>(point, inst.pos_rot.z, 1.0)).xyz;
        let raw_tangent = m0 * cos(angle) + m1 * sin(angle);
        tangent = raw_tangent / max(length(raw_tangent), 1e-5);
        let z_len = length(u.model[2].xyz);
        let quad_scale = select(1.0, z_len, z_len > 1e-5);
        let taper = select(1.0, max(inst.pos_rot.w - 2.0, 0.0), at_end);
        right = vec2<f32>(tangent.y, -tangent.x);
        world_pos = vec3<f32>(center.xy + right * (c.x * inst.axis_size.z * taper * quad_scale), center.z);
    }

    let clip = u.vp * vec4<f32>(world_pos, 1.0);
    var out: VsOut;
    out.pos = clip;
    out.clip_pos = clip;
    let uv01 = uvs[vid];
    out.uv = vec2<f32>(
        mix(inst.uv_rect.x, inst.uv_rect.z, uv01.x),
        mix(inst.uv_rect.y, inst.uv_rect.w, uv01.y),
    );
    out.color = inst.color_rgba * u.tint;
    out.tangents = vec4<f32>(right.x, right.y, tangent.x, tangent.y);
    return out;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let raw = textureSample(p_tex, p_smp, in.uv);
    var tex_c = raw;
    if (u.params.x > 1.5) {
        tex_c = vec4<f32>(raw.r, raw.r, raw.r, raw.g);
    } else if (u.params.x > 0.5) {
        tex_c = vec4<f32>(1.0, 1.0, 1.0, raw.r);
    }
    var color = tex_c * in.color;

    var offset = vec2<f32>(0.0, 0.0);
    if (u.params.y > 0.5) {
        let n_raw = textureSample(n_tex, n_smp, in.uv);
        var nxy: vec2<f32>;
        var mask: f32 = 1.0;
        if (u.params.y > 1.5) {
            // WE `DecompressNormalWithMask` for RGBA8/DXT5 normal maps: X in `.a`, Y in `.g`, mask in `.r`.
            nxy = vec2<f32>(n_raw.a, n_raw.g) * 2.0 - vec2<f32>(1.0, 1.0);
            mask = n_raw.r;
        } else {
            // RG88 normal map: XY in `.rg`.
            nxy = n_raw.rg * 2.0 - vec2<f32>(1.0, 1.0);
        }
        // As WE's `ComputeScreenRefractionTangents` on Direct3D: the quad's axes read as rows,
        // and +y of the offset goes down the screen, so a drop mirrors what is behind it.
        let off_dir = vec2<f32>(dot(in.tangents.xy, nxy), dot(in.tangents.zw, nxy));
        offset = off_dir * (u.params.z * mask * color.a);
    }

    let inv_w = 1.0 / max(abs(in.clip_pos.w), 1e-4);
    let ndc = in.clip_pos.xy * inv_w;
    let screen_uv = clamp(
        vec2<f32>(ndc.x * 0.5 + 0.5, 0.5 - ndc.y * 0.5) + offset,
        vec2<f32>(0.001, 0.001),
        vec2<f32>(0.999, 0.999),
    );
    let bg = textureSample(bg_tex, bg_smp, screen_uv).rgb;
    return vec4<f32>(color.rgb * bg * u.params.w, color.a);
}
"#;

#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct ParticleUniforms {
    model: [f32; 16],
    vp: [f32; 16],
    tint: [f32; 4],
    params: [f32; 4],
}

impl ParticleUniforms {
    fn as_bytes(&self) -> &[u8] {
        // SAFETY: `ParticleUniforms` is `#[repr(C)]` containing strictly `f32` arrays with no padding.
        unsafe {
            std::slice::from_raw_parts(std::ptr::from_ref(self).cast::<u8>(), size_of::<Self>())
        }
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct ParticleInstance {
    pos_rot: [f32; 4],
    axis_size: [f32; 4],
    color_rgba: [f32; 4],
    uv_rect: [f32; 4],
    /// `rope` only: direction of the ribbon at each end of the piece, as angles.
    joint: [f32; 2],
}

impl ParticleInstance {
    const LAYOUT: wgpu::VertexBufferLayout<'static> = wgpu::VertexBufferLayout {
        array_stride: size_of::<Self>() as wgpu::BufferAddress,
        step_mode: wgpu::VertexStepMode::Instance,
        attributes: &[
            wgpu::VertexAttribute {
                format: wgpu::VertexFormat::Float32x4,
                offset: 0,
                shader_location: 0,
            },
            wgpu::VertexAttribute {
                format: wgpu::VertexFormat::Float32x4,
                offset: 16,
                shader_location: 1,
            },
            wgpu::VertexAttribute {
                format: wgpu::VertexFormat::Float32x4,
                offset: 32,
                shader_location: 2,
            },
            wgpu::VertexAttribute {
                format: wgpu::VertexFormat::Float32x4,
                offset: 48,
                shader_location: 3,
            },
            wgpu::VertexAttribute {
                format: wgpu::VertexFormat::Float32x2,
                offset: 64,
                shader_location: 4,
            },
        ],
    };

    fn slice_as_bytes(items: &[Self]) -> &[u8] {
        // SAFETY: `ParticleInstance` is `#[repr(C)]` containing strictly `f32` arrays.
        unsafe {
            std::slice::from_raw_parts(items.as_ptr().cast::<u8>(), std::mem::size_of_val(items))
        }
    }
}

/// Frame view/transform context passed to [`ParticleLayer::update_and_upload`].
#[derive(Debug, Clone, Copy)]
pub struct ParticleFrameContext {
    /// Column-major model-view-projection matrix.
    pub mvp: [f32; 16],
    /// Column-major world model matrix.
    pub model: [f32; 16],
    /// Column-major view-projection matrix.
    pub vp: [f32; 16],
    /// Active camera eye position in world space.
    pub eye_position: [f32; 3],
    /// Camera right axis in world space.
    pub view_right: [f32; 3],
    /// Camera up axis in world space.
    pub view_up: [f32; 3],
    /// Camera forward axis in world space.
    pub view_forward: [f32; 3],
    /// Cursor position in scene world space (for cursor-locked particle control points), or
    /// `None` while the cursor is on another monitor.
    pub cursor_world: Option<[f32; 3]>,
}

/// Per-corner vertex for custom translated WE particle shaders (`shaders/particle.{vert,frag}` etc.).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct ParticleCustomVertex {
    position: [f32; 3], // @location(0) a_Position
    tc4: [f32; 4],      // @location(5) a_TexCoordVec4 = [u, v, rot_z, size]
    color: [f32; 4],    // @location(7) a_Color
    tc2: [f32; 2],      // @location(8) a_TexCoordC2 = [rot_x, rot_y]
    tc4_c1: [f32; 4],   // @location(9) a_TexCoordVec4C1 = [vx, vy, vz, age_frac]
}

impl ParticleCustomVertex {
    const LAYOUT: wgpu::VertexBufferLayout<'static> = wgpu::VertexBufferLayout {
        array_stride: size_of::<Self>() as wgpu::BufferAddress,
        step_mode: wgpu::VertexStepMode::Vertex,
        attributes: &[
            wgpu::VertexAttribute {
                format: wgpu::VertexFormat::Float32x3,
                offset: 0,
                shader_location: 0,
            },
            wgpu::VertexAttribute {
                format: wgpu::VertexFormat::Float32x4,
                offset: 12,
                shader_location: 5,
            },
            wgpu::VertexAttribute {
                format: wgpu::VertexFormat::Float32x4,
                offset: 28,
                shader_location: 7,
            },
            wgpu::VertexAttribute {
                format: wgpu::VertexFormat::Float32x2,
                offset: 44,
                shader_location: 8,
            },
            wgpu::VertexAttribute {
                format: wgpu::VertexFormat::Float32x4,
                offset: 52,
                shader_location: 9,
            },
        ],
    };

    fn slice_as_bytes(items: &[Self]) -> &[u8] {
        // SAFETY: `ParticleCustomVertex` is `#[repr(C)]` containing strictly `f32` arrays with no padding.
        unsafe {
            std::slice::from_raw_parts(items.as_ptr().cast::<u8>(), std::mem::size_of_val(items))
        }
    }
}

struct ParticleCustomShader {
    pipeline: Arc<wgpu::RenderPipeline>,
    vs_bgl: Arc<wgpu::BindGroupLayout>,
    fs_bgl: Arc<wgpu::BindGroupLayout>,
    vs_uniforms: Arc<Vec<ReflectedUniform>>,
    vs_ubo_size: u32,
    fs_uniforms: Arc<Vec<ReflectedUniform>>,
    fs_ubo_size: u32,
    fs_samplers: Arc<Vec<(u32, u32, u32)>>,
    constants: Arc<BTreeMap<String, Value>>,
    textures: Arc<Vec<Arc<GpuTexture>>>,
    vs_ubo: Option<wgpu::Buffer>,
    fs_ubo: Option<wgpu::Buffer>,
    vs_bind_group: wgpu::BindGroup,
    fs_bind_group: wgpu::BindGroup,
    vertex_buffer: wgpu::Buffer,
}

/// Loads a particle texture through the scene's shared `tex_cache`, keyed by canonical
/// resolved asset path so duplicate references across particle systems and image layers
/// never upload redundant copies to VRAM.
fn load_or_cache_particle_texture(
    gpu: &GpuContext,
    assets: &SceneAssetSource,
    tex_ref: &str,
    tex_cache: &mut std::collections::HashMap<String, Arc<GpuTexture>>,
    max_uncompressed_dim: Option<u32>,
) -> Option<Arc<GpuTexture>> {
    if let Some(cached) = tex_cache.get(tex_ref) {
        return Some(Arc::clone(cached));
    }
    let (resolved, bytes) = assets.read_texture_bytes(tex_ref)?;
    let canonical = normalize_texture_cache_key(&resolved);
    if let Some(cached) = tex_cache.get(&canonical) {
        let arc = Arc::clone(cached);
        tex_cache.insert(tex_ref.to_string(), Arc::clone(&arc));
        return Some(arc);
    }
    let tf = TexFile::from_bytes(&bytes).ok()?;
    let gpu_tex =
        GpuTexture::from_tex_file_capped(gpu, &tf, &resolved, max_uncompressed_dim).ok()?;
    let arc = Arc::new(gpu_tex);
    tex_cache.insert(canonical, Arc::clone(&arc));
    tex_cache.insert(tex_ref.to_string(), Arc::clone(&arc));
    Some(arc)
}

impl ParticleCustomShader {
    #[allow(clippy::too_many_arguments)]
    fn try_compile(
        gpu: &GpuContext,
        assets: &SceneAssetSource,
        name: &str,
        mat_pass: &frame_scene::MaterialPass,
        user_props: &BTreeMap<String, Value>,
        primary_tex: &Arc<GpuTexture>,
        fallback_white: &Arc<GpuTexture>,
        tex_cache: &mut std::collections::HashMap<String, Arc<GpuTexture>>,
        max_uncompressed_dim: Option<u32>,
        has_spritesheet: bool,
        is_trail: bool,
        max_count: usize,
        target_format: wgpu::TextureFormat,
        blend: wgpu::BlendState,
        depth_stencil: Option<wgpu::DepthStencilState>,
    ) -> Option<Self> {
        let shader_name = mat_pass.shader.as_deref()?;
        let is_stock_particle = shader_name.eq_ignore_ascii_case("particle")
            || shader_name.eq_ignore_ascii_case("genericparticle");
        if is_stock_particle && !assets.has_project_shader(shader_name) {
            return None;
        }
        let (vert_src, frag_src) = assets.read_shader_pair(shader_name)?;

        let mut combos: BTreeMap<String, i64> = BTreeMap::new();
        combos.insert("HLSL_GS40_DISABLED".to_string(), 0);
        combos.insert("GS_ENABLED".to_string(), 0);
        combos.insert("THICKFORMAT".to_string(), i64::from(is_trail));
        combos.insert("TRAILRENDERER".to_string(), i64::from(is_trail));
        combos.insert("SPRITESHEET".to_string(), i64::from(has_spritesheet));
        for (k, v) in &mat_pass.combos {
            let iv = match v {
                Value::Number(n) => n.as_i64().unwrap_or(0),
                Value::Bool(b) => i64::from(*b),
                Value::String(s) => s.trim().parse::<i64>().unwrap_or(0),
                _ => 0,
            };
            combos.insert(k.clone(), iv);
        }

        let (vs_meta, fs_meta) = translate_we_shader_pair(&vert_src, &frag_src, &combos, |inc| {
            assets.read_shader_include(inc)
        })
        .ok()?;
        if !fs_meta
            .varying_locations
            .keys()
            .all(|k| vs_meta.varying_locations.contains_key(k))
        {
            return None;
        }

        // Resolve additional textures beyond slot 0 through the shared scene texture cache.
        let mut textures: Vec<Arc<GpuTexture>> = vec![Arc::clone(primary_tex)];
        for extra in mat_pass.textures.iter().skip(1) {
            let tex = extra
                .as_deref()
                .and_then(|tref| {
                    load_or_cache_particle_texture(
                        gpu,
                        assets,
                        tref,
                        tex_cache,
                        max_uncompressed_dim,
                    )
                })
                .unwrap_or_else(|| Arc::clone(fallback_white));
            textures.push(tex);
        }

        // Merge material `constantshadervalues` + resolved `usershadervalues`.
        let mut constants = mat_pass.constantshadervalues.clone();
        for (prop_key, mat_key) in &mat_pass.usershadervalues {
            if let Some(val) = user_props.get(prop_key) {
                constants.insert(mat_key.clone(), val.clone());
            }
        }

        let device = gpu.device();
        let mut vs_entries = Vec::new();
        if vs_meta.uniform_buffer_size > 0 {
            vs_entries.push(wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            });
        }
        let vs_bgl = Arc::new(
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some(&format!("we-particle-custom-vs-bgl-{name}")),
                entries: &vs_entries,
            }),
        );

        let mut fs_entries = Vec::new();
        if fs_meta.uniform_buffer_size > 0 {
            fs_entries.push(wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            });
        }
        let mut fs_samplers: Vec<(u32, u32, u32)> = Vec::new();
        for s in &fs_meta.samplers {
            let slot = s
                .name
                .strip_prefix("g_Texture")
                .and_then(|rest| rest.parse::<u32>().ok())
                .unwrap_or(0);
            fs_samplers.push((s.texture_binding, s.sampler_binding, slot));
            fs_entries.push(wgpu::BindGroupLayoutEntry {
                binding: s.texture_binding,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            });
            fs_entries.push(wgpu::BindGroupLayoutEntry {
                binding: s.sampler_binding,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            });
        }
        let fs_bgl = Arc::new(
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some(&format!("we-particle-custom-fs-bgl-{name}")),
                entries: &fs_entries,
            }),
        );

        let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some(&format!("we-particle-custom-pl-{name}")),
            bind_group_layouts: &[Some(vs_bgl.as_ref()), Some(fs_bgl.as_ref())],
            immediate_size: 0,
        });

        let shaders = pipelines::Shaders {
            label: &shader_module_label("we-particle-custom", name),
            vertex: pipelines::Stage {
                wgsl: &vs_meta.wgsl,
                entry_point: "main",
            },
            fragment: pipelines::Stage {
                wgsl: &fs_meta.wgsl,
                entry_point: "main",
            },
            groups: &[&vs_entries, &fs_entries],
        };
        let pipeline = Arc::new(pipelines::create(
            device,
            &shaders,
            |vs_module, fs_module| {
                device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                    label: Some(&format!("we-particle-custom-rp-{name}")),
                    layout: Some(&pl),
                    vertex: wgpu::VertexState {
                        module: vs_module,
                        entry_point: Some("main"),
                        buffers: &[Some(ParticleCustomVertex::LAYOUT)],
                        compilation_options: wgpu::PipelineCompilationOptions::default(),
                    },
                    fragment: Some(wgpu::FragmentState {
                        module: fs_module,
                        entry_point: Some("main"),
                        targets: &[Some(wgpu::ColorTargetState {
                            format: target_format,
                            blend: Some(blend),
                            write_mask: wgpu::ColorWrites::ALL,
                        })],
                        compilation_options: wgpu::PipelineCompilationOptions::default(),
                    }),
                    primitive: wgpu::PrimitiveState {
                        topology: wgpu::PrimitiveTopology::TriangleList,
                        cull_mode: None,
                        ..Default::default()
                    },
                    depth_stencil: depth_stencil.clone(),
                    multisample: wgpu::MultisampleState::default(),
                    multiview_mask: None,
                    cache: None,
                })
            },
        ));

        let vs_uniforms = Arc::new(vs_meta.uniforms);
        let vs_ubo_size = vs_meta.uniform_buffer_size;
        let fs_uniforms = Arc::new(fs_meta.uniforms);
        let fs_ubo_size = fs_meta.uniform_buffer_size;
        let fs_samplers = Arc::new(fs_samplers);
        let constants = Arc::new(constants);
        let textures = Arc::new(textures);

        Some(Self::create_instance_buffers(
            gpu,
            name,
            pipeline,
            vs_bgl,
            fs_bgl,
            vs_uniforms,
            vs_ubo_size,
            fs_uniforms,
            fs_ubo_size,
            fs_samplers,
            constants,
            textures,
            max_count.max(1),
        ))
    }

    #[allow(clippy::too_many_arguments)]
    fn create_instance_buffers(
        gpu: &GpuContext,
        name: &str,
        pipeline: Arc<wgpu::RenderPipeline>,
        vs_bgl: Arc<wgpu::BindGroupLayout>,
        fs_bgl: Arc<wgpu::BindGroupLayout>,
        vs_uniforms: Arc<Vec<ReflectedUniform>>,
        vs_ubo_size: u32,
        fs_uniforms: Arc<Vec<ReflectedUniform>>,
        fs_ubo_size: u32,
        fs_samplers: Arc<Vec<(u32, u32, u32)>>,
        constants: Arc<BTreeMap<String, Value>>,
        textures: Arc<Vec<Arc<GpuTexture>>>,
        max_count: usize,
    ) -> Self {
        let device = gpu.device();
        let vs_ubo = (vs_ubo_size > 0).then(|| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(&format!("particle-custom-vs-ubo-{name}")),
                size: u64::from(vs_ubo_size.max(16)),
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        });
        let fs_ubo = (fs_ubo_size > 0).then(|| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(&format!("particle-custom-fs-ubo-{name}")),
                size: u64::from(fs_ubo_size.max(16)),
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        });

        let mut vs_bg_entries = Vec::new();
        if let Some(ref buf) = vs_ubo {
            vs_bg_entries.push(wgpu::BindGroupEntry {
                binding: 0,
                resource: buf.as_entire_binding(),
            });
        }
        let vs_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some(&format!("particle-custom-vs-bg-{name}")),
            layout: vs_bgl.as_ref(),
            entries: &vs_bg_entries,
        });

        let mut fs_bg_entries = Vec::new();
        if let Some(ref buf) = fs_ubo {
            fs_bg_entries.push(wgpu::BindGroupEntry {
                binding: 0,
                resource: buf.as_entire_binding(),
            });
        }
        for &(tex_binding, smp_binding, slot) in fs_samplers.iter() {
            let tex = textures.get(slot as usize).unwrap_or(&textures[0]);
            fs_bg_entries.push(wgpu::BindGroupEntry {
                binding: tex_binding,
                resource: wgpu::BindingResource::TextureView(&tex.view),
            });
            fs_bg_entries.push(wgpu::BindGroupEntry {
                binding: smp_binding,
                resource: wgpu::BindingResource::Sampler(&tex.sampler),
            });
        }
        let fs_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some(&format!("particle-custom-fs-bg-{name}")),
            layout: fs_bgl.as_ref(),
            entries: &fs_bg_entries,
        });

        let vertex_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(&format!("particle-custom-vb-{name}")),
            size: (max_count * 6 * size_of::<ParticleCustomVertex>()) as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        Self {
            pipeline,
            vs_bgl,
            fs_bgl,
            vs_uniforms,
            vs_ubo_size,
            fs_uniforms,
            fs_ubo_size,
            fs_samplers,
            constants,
            textures,
            vs_ubo,
            fs_ubo,
            vs_bind_group,
            fs_bind_group,
            vertex_buffer,
        }
    }

    fn clone_for_spawn(&self, gpu: &GpuContext, name: &str, max_count: usize) -> Self {
        Self::create_instance_buffers(
            gpu,
            name,
            Arc::clone(&self.pipeline),
            Arc::clone(&self.vs_bgl),
            Arc::clone(&self.fs_bgl),
            Arc::clone(&self.vs_uniforms),
            self.vs_ubo_size,
            Arc::clone(&self.fs_uniforms),
            self.fs_ubo_size,
            Arc::clone(&self.fs_samplers),
            Arc::clone(&self.constants),
            Arc::clone(&self.textures),
            max_count.max(1),
        )
    }

    fn pack_ubo(
        &self,
        is_vs: bool,
        frame: &ParticleFrameContext,
        time_sec: f32,
        tex_aspect: f32,
        renderer_kind: RendererKind,
        buf: &mut Vec<u8>,
    ) {
        let (uniforms, total_size) = if is_vs {
            (self.vs_uniforms.as_slice(), self.vs_ubo_size)
        } else {
            (self.fs_uniforms.as_slice(), self.fs_ubo_size)
        };
        let textures = &self.textures;
        let constants = &self.constants;
        let len = (total_size as usize).max(16);
        buf.clear();
        buf.resize(len, 0);
        let write_f32s = |dst: &mut [u8], off: usize, vals: &[f32]| {
            let byte_len = vals.len() * 4;
            if off + byte_len <= dst.len() {
                for (i, &v) in vals.iter().enumerate() {
                    dst[off + i * 4..off + (i + 1) * 4].copy_from_slice(&v.to_le_bytes());
                }
            }
        };
        let identity: [f32; 16] = [
            1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
        ];
        for u in uniforms {
            let off = u.offset as usize;
            if off >= buf.len() {
                continue;
            }
            match u.name.as_str() {
                "g_ModelViewProjectionMatrix" => write_f32s(buf, off, &frame.mvp),
                "g_ModelMatrix" => write_f32s(buf, off, &frame.model),
                "g_ModelMatrixInverse" => write_f32s(buf, off, &identity),
                "g_ViewProjectionMatrix" => write_f32s(buf, off, &frame.vp),
                "g_EyePosition" => write_f32s(buf, off, &frame.eye_position),
                "g_OrientationRight" | "g_ViewRight" => write_f32s(buf, off, &frame.view_right),
                "g_OrientationUp" | "g_ViewUp" => write_f32s(buf, off, &frame.view_up),
                "g_OrientationForward" | "g_ViewForward" => {
                    write_f32s(buf, off, &frame.view_forward)
                }
                "g_Time" => write_f32s(buf, off, &[time_sec]),
                "g_RenderVar0" => {
                    let v = match renderer_kind {
                        RendererKind::SpriteTrail {
                            length,
                            min_length,
                            max_length,
                        }
                        | RendererKind::RopeTrail {
                            length,
                            min_length,
                            max_length,
                        } => [length, max_length, min_length, 0.0],
                        RendererKind::Sprite | RendererKind::Rope => [0.0, 1.0, 0.0, 0.0],
                    };
                    write_f32s(buf, off, &v);
                }
                "g_RenderVar1" => write_f32s(buf, off, &[1.0, 1.0, 1.0, tex_aspect]),
                name if name.starts_with("g_Texture") && name.ends_with("Resolution") => {
                    let slot = name
                        .trim_start_matches("g_Texture")
                        .trim_end_matches("Resolution")
                        .parse::<usize>()
                        .unwrap_or(0);
                    let res = textures
                        .get(slot)
                        .map_or([1.0, 1.0, 1.0, 1.0], |t| t.we_resolution_vec4());
                    write_f32s(buf, off, &res);
                }
                _ => {
                    let resolved = u
                        .material_key
                        .as_deref()
                        .and_then(|mk| constants.get(mk))
                        .or_else(|| constants.get(&u.name))
                        .or_else(|| {
                            u.name
                                .strip_prefix("g_")
                                .or_else(|| u.name.strip_prefix("u_"))
                                .and_then(|s| {
                                    let lc = s.to_ascii_lowercase();
                                    constants
                                        .iter()
                                        .find(|(k, _)| k.to_ascii_lowercase() == lc)
                                        .map(|(_, v)| v)
                                })
                        })
                        .or(u.default_value.as_ref());
                    if let Some(val) = resolved {
                        match val {
                            Value::Number(n) => {
                                write_f32s(buf, off, &[n.as_f64().unwrap_or(0.0) as f32])
                            }
                            Value::Bool(b) => write_f32s(buf, off, &[if *b { 1.0 } else { 0.0 }]),
                            Value::String(s) => {
                                let nums: Vec<f32> = s
                                    .split_whitespace()
                                    .filter_map(|t| t.parse::<f32>().ok())
                                    .collect();
                                if !nums.is_empty() {
                                    let max_f = (u.size as usize / 4).min(nums.len());
                                    write_f32s(buf, off, &nums[..max_f]);
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
        }
    }
}

/// Fast deterministic xorshift64 PRNG for repeatable particle simulation.
#[derive(Debug, Clone)]
struct FastRng(u64);

impl FastRng {
    fn new(seed: u64) -> Self {
        Self(seed.max(1) ^ 0x9E37_79B9_7F4A_7C15)
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn f01(&mut self) -> f32 {
        ((self.next_u64() >> 40) as f32) / ((1u32 << 24) as f32)
    }

    fn range(&mut self, lo: f32, hi: f32) -> f32 {
        lo + (hi - lo) * self.f01()
    }
}

#[derive(Debug, Clone)]
struct LiveParticle {
    pos: [f32; 3],
    vel: [f32; 3],
    rot_z: f32,
    ang_vel_z: f32,
    base_size: f32,
    size: f32,
    base_alpha: f32,
    alpha: f32,
    base_color: [f32; 3],
    color: [f32; 3],
    age: f32,
    lifetime: f32,
    seed: f32,
    frame_seed: usize,
    /// Center and distance that a vortex keeps it at while it moves.
    orbit: Option<([f32; 3], f32)>,
    /// Part of the next step that it lives: it is born at some point of its first one.
    share: f32,
}

#[derive(Debug, Clone)]
enum EmitterKind {
    SphereRandom {
        origin: [f32; 3],
        directions: [f32; 3],
        dist_min: [f32; 3],
        dist_max: [f32; 3],
        /// Per axis: only the positive side, only the negative one, or 0 for both.
        sign: [f32; 3],
        rate: f32,
        instantaneous: u32,
    },
    BoxRandom {
        origin: [f32; 3],
        directions: [f32; 3],
        dist_min: [f32; 3],
        dist_max: [f32; 3],
        /// Per axis: only the positive side, only the negative one, or 0 for both.
        sign: [f32; 3],
        rate: f32,
        instantaneous: u32,
    },
}

#[derive(Debug, Clone, Copy)]
enum RendererKind {
    Sprite,
    SpriteTrail {
        length: f32,
        min_length: f32,
        max_length: f32,
    },
    /// Connected continuous ribbon (`rope`) stitching consecutive emitted particles end-to-end.
    Rope,
    /// Ribbon/rope trail (`ropetrail`) where `length` is trail duration in seconds
    /// (`world_length = speed * length`), NOT a multiplier on `half_size * tex_aspect`.
    RopeTrail {
        length: f32,
        min_length: f32,
        max_length: f32,
    },
}

struct ParticleSimState {
    particles: Vec<LiveParticle>,
    emit_accum: Vec<f32>,
    did_burst: bool,
    /// Particles emitted so far, for initializers that place them in order.
    emitted: u64,
    sim_time: f32,
    last_render_time: Option<f32>,
    rng: FastRng,
    scratch_instances: Vec<ParticleInstance>,
    scratch_custom_verts: Vec<ParticleCustomVertex>,
    scratch_ubo: Vec<u8>,
    last_ubo: Option<[u8; std::mem::size_of::<ParticleUniforms>()]>,
}

struct ChildParticleLayer {
    layer: ParticleLayer,
    local_origin: [f32; 3],
    local_scale: [f32; 3],
    local_angles: [f32; 3],
    last_count: Cell<u32>,
}

/// An operator with its parameters parsed once. [`ParticleLayer::step_once`] reads them for every
/// particle in every step, and most are text (`"0 0 0"`) in the preset.
#[derive(Clone)]
struct ParticleOperator {
    name: String,
    params: Vec<OperatorParam>,
}

/// One parameter of a [`ParticleOperator`] in every form an operator may ask for.
#[derive(Clone)]
struct OperatorParam {
    key: String,
    number: Option<f32>,
    vector: Option<[f32; 3]>,
    color: Option<[f32; 3]>,
    text: Option<String>,
}

impl ParticleOperator {
    fn new(entry: &ParticleEntry) -> Self {
        let params = entry.params.keys().map(|key| OperatorParam {
            key: key.clone(),
            number: entry.get_f32(key),
            vector: entry.get_vec3(key),
            color: entry.get_color_rgb(key),
            text: entry.get_str(key).map(str::to_owned),
        });
        Self {
            name: entry.name.clone(),
            params: params.collect(),
        }
    }

    fn param(&self, key: &str) -> Option<&OperatorParam> {
        self.params.iter().find(|param| param.key == key)
    }

    /// Same as [`ParticleEntry::get_f32`].
    fn get_f32(&self, key: &str) -> Option<f32> {
        self.param(key)?.number
    }

    /// Same as [`ParticleEntry::get_vec3`].
    fn get_vec3(&self, key: &str) -> Option<[f32; 3]> {
        self.param(key)?.vector
    }

    /// Same as [`ParticleEntry::get_color_rgb`].
    fn get_color_rgb(&self, key: &str) -> Option<[f32; 3]> {
        self.param(key)?.color
    }

    /// Same as [`ParticleEntry::get_str`].
    fn get_str(&self, key: &str) -> Option<&str> {
        self.param(key)?.text.as_deref()
    }
}

/// Prepared GPU + CPU particle system attached to a `SceneRenderer`.
pub struct ParticleLayer {
    /// Human-readable layer name.
    pub name: String,
    /// Object world origin `[x, y, z]`.
    pub origin: [f32; 3],
    /// Object scale `[sx, sy, sz]`.
    pub scale: [f32; 3],
    /// Object Euler angles `[rx, ry, rz]`.
    pub angles: [f32; 3],
    /// Accumulated parent transform (column-major 4×4).
    pub parent_transform: [f32; 16],
    /// Parallax depth factor `[px, py]`.
    pub parallax_depth: [f32; 2],
    /// Layer tint RGB.
    pub color: [f32; 3],
    /// Layer brightness multiplier.
    pub brightness: f32,
    /// Layer opacity multiplier.
    pub alpha: f32,

    max_count: usize,
    count_mult: f32,
    avg_lifetime: f32,
    speed_mult: f32,
    lifetime_mult: f32,
    size_mult: f32,
    alpha_mult: f32,
    rate_mult: f32,
    tex_aspect: f32,
    perspective: bool,
    /// The system is in world space: the scale of its object moves the particles apart, but does
    /// not make them larger nor faster to leave the emitter.
    world_space: bool,
    /// Scale of the object in the last frame, for `world_space`.
    object_scale: Cell<f32>,
    camera_z: f32,
    color_override: Option<[f32; 3]>,
    /// Optional `USERCOLORBLEND` two-color palette `(color1, color2)` from `mat_pass.usershadervalues`.
    user_color_blend: Option<([f32; 3], [f32; 3])>,
    seq_multiplier: f32,
    random_frame: bool,
    emitters: Vec<EmitterKind>,
    /// Control point each emitter spawns around (`0` = system origin), parallel to `emitters`.
    emitter_cps: Vec<u32>,
    /// `(speedmin, speedmax)` away from the emitter center, parallel to `emitters`.
    emitter_speeds: Vec<(f32, f32)>,
    /// Control point rotations from `instanceoverride.controlpointangle<N>`: `(id, base, track)`.
    cp_angles: Vec<(u32, [f32; 3], Option<TimelineTrack>)>,
    initializers: Vec<ParticleEntry>,
    operators: Vec<ParticleOperator>,
    /// Pre-parsed control points `(id, lock_to_pointer, offset)` so the per-particle inner loop
    /// never re-parses `"x y z"` offset strings.
    resolved_cps: Vec<(u32, bool, [f32; 3])>,
    renderer_kind: RendererKind,
    sprite_uv_frames: Vec<[f32; 4]>,
    default_uv_rect: [f32; 4],
    channel_mode: f32,
    normal_mode: f32,
    refract_amount: f32,
    overbright: f32,
    uses_refract: bool,

    state: RefCell<ParticleSimState>,
    bgl: Arc<wgpu::BindGroupLayout>,
    pipeline: Arc<wgpu::RenderPipeline>,
    uniform_buffer: wgpu::Buffer,
    bind_group: wgpu::BindGroup,
    instance_buffer: wgpu::Buffer,
    texture: Arc<GpuTexture>,
    normal_texture: Option<Arc<GpuTexture>>,
    refract_bg_texture: Option<Arc<GpuTexture>>,
    custom_shader: Option<ParticleCustomShader>,
    last_self_count: Cell<u32>,
    children: Vec<ChildParticleLayer>,
}

impl ParticleLayer {
    /// Loads a `particles/*.json` preset (and its material/texture) and prepares its GPU resources.
    #[allow(clippy::too_many_arguments)]
    pub fn load(
        gpu: &GpuContext,
        assets: &SceneAssetSource,
        name: String,
        particle_path: &str,
        origin: [f32; 3],
        scale: [f32; 3],
        angles: [f32; 3],
        parent_transform: [f32; 16],
        parallax_depth: [f32; 2],
        color: [f32; 3],
        brightness: f32,
        alpha: f32,
        instance_override: Option<&Value>,
        user_props: &BTreeMap<String, Value>,
        ortho_height: f32,
        perspective_fov_deg: f32,
        target_format: wgpu::TextureFormat,
        depth_stencil: Option<wgpu::DepthStencilState>,
        fallback_white: &Arc<GpuTexture>,
        fallback_particle: &Arc<GpuTexture>,
        tex_cache: &mut std::collections::HashMap<String, Arc<GpuTexture>>,
        max_uncompressed_dim: Option<u32>,
        refract_bg_rt: Option<&Arc<GpuTexture>>,
        density_scale: f32,
        seed: u64,
    ) -> Option<(Self, bool)> {
        Self::load_with_depth(
            gpu,
            assets,
            name,
            particle_path,
            origin,
            scale,
            angles,
            parent_transform,
            parallax_depth,
            color,
            brightness,
            alpha,
            instance_override,
            None,
            user_props,
            ortho_height,
            perspective_fov_deg,
            target_format,
            depth_stencil,
            fallback_white,
            fallback_particle,
            tex_cache,
            max_uncompressed_dim,
            refract_bg_rt,
            density_scale,
            seed,
            0,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn load_with_depth(
        gpu: &GpuContext,
        assets: &SceneAssetSource,
        name: String,
        particle_path: &str,
        origin: [f32; 3],
        scale: [f32; 3],
        angles: [f32; 3],
        parent_transform: [f32; 16],
        parallax_depth: [f32; 2],
        color: [f32; 3],
        brightness: f32,
        alpha: f32,
        instance_override: Option<&Value>,
        child_maxcount_cap: Option<u32>,
        user_props: &BTreeMap<String, Value>,
        ortho_height: f32,
        perspective_fov_deg: f32,
        target_format: wgpu::TextureFormat,
        depth_stencil: Option<wgpu::DepthStencilState>,
        fallback_white: &Arc<GpuTexture>,
        fallback_particle: &Arc<GpuTexture>,
        tex_cache: &mut std::collections::HashMap<String, Arc<GpuTexture>>,
        max_uncompressed_dim: Option<u32>,
        refract_bg_rt: Option<&Arc<GpuTexture>>,
        density_scale: f32,
        seed: u64,
        depth: u8,
    ) -> Option<(Self, bool)> {
        if depth > 4 {
            return None;
        }
        let json = assets.read_text(particle_path)?;
        let def = ParticleDefinition::parse_str(&json).ok()?;
        let mut ov = ParticleInstanceOverride::from_json(instance_override, user_props);
        let density = density_scale.clamp(0.25, 1.0);
        ov.count *= density;

        // Load material & texture (including optional TEXS spritesheet UV frames).
        let mat_pass = def
            .material
            .as_deref()
            .and_then(|p| assets.read_text(p))
            .and_then(|txt| MaterialDefinition::parse_str(&txt).ok())
            .and_then(|m| m.passes.into_iter().next())
            .unwrap_or_default();

        // Resolve `mat_pass.usershadervalues` (`{ "<user_prop_key>": "<shader_material_key>" }`).
        let mut effective_color = color;
        let mut user_c1: Option<[f32; 3]> = None;
        let mut user_c2: Option<[f32; 3]> = None;
        for (prop_key, mat_key) in &mat_pass.usershadervalues {
            let Some(rgb) = user_props
                .get(prop_key)
                .and_then(Value::as_str)
                .and_then(frame_scene::parse_vec3_str)
            else {
                continue;
            };
            match mat_key.to_ascii_lowercase().as_str() {
                "tint" | "color" => {
                    effective_color = [
                        effective_color[0] * rgb[0],
                        effective_color[1] * rgb[1],
                        effective_color[2] * rgb[2],
                    ];
                }
                "color1" => user_c1 = Some(rgb),
                "color2" => user_c2 = Some(rgb),
                _ => {}
            }
        }
        let has_user_color_blend = mat_pass.combos.iter().any(|(k, v)| {
            k.eq_ignore_ascii_case("USERCOLORBLEND")
                && matches!(v, Value::Number(n) if n.as_i64().unwrap_or(0) != 0)
        });
        let user_color_blend = if has_user_color_blend || (user_c1.is_some() && user_c2.is_some()) {
            Some((user_c1.unwrap_or([1.0; 3]), user_c2.unwrap_or([1.0; 3])))
        } else {
            None
        };

        let mut sprite_uv_frames: Vec<[f32; 4]> = Vec::new();
        let mut first_frame_aspect: Option<f32> = None;
        let mut uploaded_bc = false;
        let mut used_fallback_tex = false;
        let texture = mat_pass
            .textures
            .first()
            .and_then(|t| t.as_deref())
            .and_then(|tref| {
                let (resolved, bytes) = assets.read_texture_bytes(tref)?;
                let tf = TexFile::from_bytes(&bytes).ok()?;
                if let Some(sheet) = &tf.spritesheet {
                    let tw = tf.header.texture_width.max(1) as f32;
                    let th = tf.header.texture_height.max(1) as f32;
                    for f in &sheet.frames {
                        if first_frame_aspect.is_none() {
                            let fw = f.width.abs().max(f.width_y.abs()).max(1.0);
                            let fh = f.height.abs().max(f.height_x.abs()).max(1.0);
                            first_frame_aspect = Some((fh / fw).clamp(0.1, 10.0));
                        }
                        sprite_uv_frames.push(sprite_frame_to_uv_rect(f, tw, th));
                    }
                }
                let canonical = normalize_texture_cache_key(&resolved);
                if let Some(cached) = tex_cache.get(&canonical) {
                    uploaded_bc = cached.is_bc_compressed;
                    let arc = Arc::clone(cached);
                    tex_cache.insert(tref.to_string(), Arc::clone(&arc));
                    return Some(arc);
                }
                let gpu_tex =
                    GpuTexture::from_tex_file_capped(gpu, &tf, &resolved, max_uncompressed_dim)
                        .ok()?;
                uploaded_bc = gpu_tex.is_bc_compressed;
                let arc = Arc::new(gpu_tex);
                tex_cache.insert(canonical, Arc::clone(&arc));
                tex_cache.insert(tref.to_string(), Arc::clone(&arc));
                Some(arc)
            })
            .unwrap_or_else(|| {
                used_fallback_tex = true;
                Arc::clone(fallback_particle)
            });

        let tex_aspect = first_frame_aspect.unwrap_or_else(|| {
            (texture.image_size.1 as f32 / texture.image_size.0.max(1) as f32).clamp(0.1, 10.0)
        });
        let def_flags = def.flags.unwrap_or(0);
        let perspective = (def_flags & 4) != 0;
        // Perspective camera distance from the scene's `perspectiveoverridefov` (or `fov`, default 50°):
        // `camera_z = ortho_h / (2 * tan(fov_y / 2))`.
        let half_fov_rad = (perspective_fov_deg.clamp(10.0, 160.0) * 0.5).to_radians();
        let camera_z = (ortho_height.max(64.0) / (2.0 * half_fov_rad.tan())).max(120.0);

        let default_uv_rect = [0.0, 0.0, texture.uv_scale[0], texture.uv_scale[1]];

        let raw_base_max = def.maxcount.unwrap_or(128).clamp(1, 4096);
        let base_max = child_maxcount_cap
            .map_or(raw_base_max, |cap| raw_base_max.min(cap.clamp(1, 4096)))
            as f32;
        // The count override of the object changes how many come out, not how many fit: counted in
        // Wallpaper Engine with overrides of 0.5 and 3. Only the density setting changes both.
        let max_count = effective_particle_max_count(base_max, density);
        let avg_lifetime = def
            .initializer
            .iter()
            .find(|i| i.name == "lifetimerandom")
            .map_or(3.0, |i| {
                let lo = i.get_f32("min").unwrap_or(1.0);
                let hi = i.get_f32("max").unwrap_or(lo);
                0.5 * (lo + hi)
            })
            .max(0.05)
            * ov.lifetime.max(0.05);

        let emitters = parse_emitters(&def.emitter);
        let emitter_cps = def
            .emitter
            .iter()
            .map(|e| e.get_f32("controlpoint").unwrap_or(0.0).max(0.0) as u32)
            .collect();
        let emitter_speeds = def
            .emitter
            .iter()
            .map(|e| {
                (
                    e.get_f32("speedmin").unwrap_or(0.0),
                    e.get_f32("speedmax").unwrap_or(0.0),
                )
            })
            .collect();
        let cp_angles = parse_control_point_angles(instance_override);
        let cp_positions = parse_control_point_positions(instance_override);
        if emitters.is_empty() {
            return None;
        }
        let renderer_kind = parse_renderer(&def.renderer);

        let has_refract_combo = mat_pass.combos.iter().any(|(k, v)| {
            k.eq_ignore_ascii_case("REFRACT")
                && match v {
                    Value::Number(n) => n.as_i64().unwrap_or(0) != 0,
                    Value::Bool(b) => *b,
                    Value::String(s) => s.trim().parse::<i64>().unwrap_or(0) != 0,
                    _ => false,
                }
        });
        let uses_refract = has_refract_combo && refract_bg_rt.is_some();
        let mut normal_mode = 0.0f32;
        let normal_texture = if uses_refract {
            mat_pass
                .textures
                .get(1)
                .and_then(|t| t.as_deref())
                .and_then(|tref| {
                    let arc = load_or_cache_particle_texture(
                        gpu,
                        assets,
                        tref,
                        tex_cache,
                        max_uncompressed_dim,
                    )?;
                    normal_mode = if arc.format == wgpu::TextureFormat::Rg8Unorm {
                        1.0
                    } else {
                        2.0
                    };
                    Some(arc)
                })
        } else {
            None
        };
        let refract_amount = mat_pass
            .constantshadervalues
            .iter()
            .find(|(k, _)| {
                let lc = k.to_ascii_lowercase();
                lc.contains("refract_amount") || lc == "refractamount"
            })
            .and_then(|(_, v)| match v {
                Value::Number(n) => n.as_f64().map(|f| f as f32),
                Value::String(s) => s.trim().parse::<f32>().ok(),
                _ => None,
            })
            .unwrap_or(0.05)
            .clamp(-1.0, 1.0);
        let overbright = mat_pass
            .constantshadervalues
            .iter()
            .find(|(k, _)| k.to_ascii_lowercase().contains("overbright"))
            .and_then(|(_, v)| match v {
                Value::Number(n) => n.as_f64().map(|f| f as f32),
                Value::String(s) => s.trim().parse::<f32>().ok(),
                _ => None,
            })
            .unwrap_or(1.0)
            .clamp(0.0, 5.0);

        let shader = if uses_refract {
            PARTICLE_REFRACT_WGSL
        } else {
            PARTICLE_WGSL
        };

        let mut bgl_entries = vec![
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 2,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            },
        ];
        if uses_refract {
            for (tb, sb) in [(3, 4), (5, 6)] {
                bgl_entries.push(wgpu::BindGroupLayoutEntry {
                    binding: tb,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                });
                bgl_entries.push(wgpu::BindGroupLayoutEntry {
                    binding: sb,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                });
            }
        }
        let bgl = Arc::new(gpu.device().create_bind_group_layout(
            &wgpu::BindGroupLayoutDescriptor {
                label: Some("we-particle-bgl"),
                entries: &bgl_entries,
            },
        ));

        let uniform_buffer = gpu.device().create_buffer(&wgpu::BufferDescriptor {
            label: Some(&format!("particle-ubo-{name}")),
            size: size_of::<ParticleUniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let normal_bind_tex = normal_texture.as_ref().unwrap_or(fallback_white);
        let bg_bind_tex = refract_bg_rt.unwrap_or(fallback_white);
        let mut bg_entries = vec![
            wgpu::BindGroupEntry {
                binding: 0,
                resource: uniform_buffer.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::TextureView(&texture.view),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: wgpu::BindingResource::Sampler(&texture.sampler),
            },
        ];
        if uses_refract {
            bg_entries.push(wgpu::BindGroupEntry {
                binding: 3,
                resource: wgpu::BindingResource::TextureView(&normal_bind_tex.view),
            });
            bg_entries.push(wgpu::BindGroupEntry {
                binding: 4,
                resource: wgpu::BindingResource::Sampler(&normal_bind_tex.sampler),
            });
            bg_entries.push(wgpu::BindGroupEntry {
                binding: 5,
                resource: wgpu::BindingResource::TextureView(&bg_bind_tex.view),
            });
            bg_entries.push(wgpu::BindGroupEntry {
                binding: 6,
                resource: wgpu::BindingResource::Sampler(&bg_bind_tex.sampler),
            });
        }
        let bind_group = gpu.device().create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some(&format!("particle-bg-{name}")),
            layout: &bgl,
            entries: &bg_entries,
        });

        let pl = gpu
            .device()
            .create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("we-particle-pl"),
                bind_group_layouts: &[Some(bgl.as_ref())],
                immediate_size: 0,
            });

        let blend = particle_blend_state(mat_pass.blending.as_deref());
        let custom_shader = ParticleCustomShader::try_compile(
            gpu,
            assets,
            &name,
            &mat_pass,
            user_props,
            &texture,
            fallback_white,
            tex_cache,
            max_uncompressed_dim,
            !sprite_uv_frames.is_empty(),
            matches!(
                renderer_kind,
                RendererKind::SpriteTrail { .. } | RendererKind::RopeTrail { .. }
            ),
            max_count.max(1),
            target_format,
            blend,
            depth_stencil.clone(),
        );
        let shaders = pipelines::Shaders {
            label: "we-particle",
            vertex: pipelines::Stage {
                wgsl: shader,
                entry_point: "vs_main",
            },
            fragment: pipelines::Stage {
                wgsl: shader,
                entry_point: "fs_main",
            },
            groups: &[&bgl_entries],
        };
        let pipeline = Arc::new(pipelines::create(
            gpu.device(),
            &shaders,
            |vs_module, fs_module| {
                gpu.device()
                    .create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                        label: Some(&format!("we-particle-rp-{name}")),
                        layout: Some(&pl),
                        vertex: wgpu::VertexState {
                            module: vs_module,
                            entry_point: Some("vs_main"),
                            buffers: &[Some(ParticleInstance::LAYOUT)],
                            compilation_options: wgpu::PipelineCompilationOptions::default(),
                        },
                        fragment: Some(wgpu::FragmentState {
                            module: fs_module,
                            entry_point: Some("fs_main"),
                            targets: &[Some(wgpu::ColorTargetState {
                                format: target_format,
                                blend: Some(blend),
                                write_mask: wgpu::ColorWrites::ALL,
                            })],
                            compilation_options: wgpu::PipelineCompilationOptions::default(),
                        }),
                        primitive: wgpu::PrimitiveState {
                            topology: wgpu::PrimitiveTopology::TriangleList,
                            cull_mode: None,
                            ..Default::default()
                        },
                        depth_stencil: depth_stencil.clone(),
                        multisample: wgpu::MultisampleState::default(),
                        multiview_mask: None,
                        cache: None,
                    })
            },
        ));

        let instance_buffer = gpu.device().create_buffer(&wgpu::BufferDescriptor {
            label: Some(&format!("particle-inst-{name}")),
            size: (instance_capacity(renderer_kind, max_count) * size_of::<ParticleInstance>())
                as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let channel_mode = match texture.format {
            wgpu::TextureFormat::R8Unorm => 1.0,
            wgpu::TextureFormat::Rg8Unorm => 2.0,
            _ => 0.0,
        };
        let emit_len = emitters.len();
        // Load static child particle systems (`children: [{ name: "particles/..." }]`),
        // e.g. `magic_charge_rays.json` under `magic_charge.json` and `snowstormfog.json` under `snowstorm.json`.
        let mut children = Vec::new();
        if let Some(child_defs) = def.children.as_ref() {
            for (ci, child_def) in child_defs.iter().enumerate() {
                if child_def.name.is_empty() {
                    continue;
                }
                let is_static_child = child_def
                    .child_type
                    .as_deref()
                    .is_none_or(|t| t.eq_ignore_ascii_case("static") || t.is_empty());
                if !is_static_child {
                    continue;
                }
                let c_origin = child_def
                    .origin
                    .as_deref()
                    .and_then(parse_vec3_str)
                    .unwrap_or([0.0; 3]);
                let c_scale = child_def
                    .scale
                    .as_deref()
                    .and_then(parse_vec3_str)
                    .unwrap_or([1.0; 3]);
                let c_angles = child_def
                    .angles
                    .as_deref()
                    .and_then(parse_vec3_str)
                    .unwrap_or([0.0; 3]);
                let c_seed = seed
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add((ci as u64 + 1).wrapping_mul(1442695040888963407));
                if let Some((child_layer, _)) = Self::load_with_depth(
                    gpu,
                    assets,
                    format!("{name}::child{ci}"),
                    &child_def.name,
                    c_origin,
                    c_scale,
                    c_angles,
                    parent_transform,
                    parallax_depth,
                    color,
                    brightness,
                    alpha,
                    instance_override,
                    child_def.maxcount,
                    user_props,
                    ortho_height,
                    perspective_fov_deg,
                    target_format,
                    depth_stencil.clone(),
                    fallback_white,
                    fallback_particle,
                    tex_cache,
                    max_uncompressed_dim,
                    refract_bg_rt,
                    density_scale,
                    c_seed,
                    depth + 1,
                ) {
                    children.push(ChildParticleLayer {
                        layer: child_layer,
                        local_origin: c_origin,
                        local_scale: c_scale,
                        local_angles: c_angles,
                        last_count: Cell::new(0),
                    });
                }
            }
        }

        let layer = Self {
            name,
            origin,
            scale,
            angles,
            parent_transform,
            parallax_depth,
            color: effective_color,
            brightness,
            alpha,
            max_count,
            count_mult: ov.count.max(0.01),
            avg_lifetime,
            speed_mult: ov.speed,
            lifetime_mult: ov.lifetime,
            size_mult: ov.size,
            // When a stock WE particle texture (e.g. wispy `particle/fog/fog3`) is missing and
            // falls back to our dense radial glow circle, attenuate opacity so stacked additive
            // fog/glow emitters never blow out into a blinding white blotch.
            alpha_mult: if used_fallback_tex {
                let is_additive = mat_pass
                    .blending
                    .as_deref()
                    .is_some_and(|b| b.eq_ignore_ascii_case("additive"));
                ov.alpha * if is_additive { 0.12 } else { 0.25 }
            } else {
                ov.alpha
            },
            rate_mult: ov.rate,
            tex_aspect,
            perspective,
            world_space: (def_flags & 1) != 0,
            object_scale: Cell::new(1.0),
            camera_z,
            color_override: ov.color_override,
            user_color_blend,
            seq_multiplier: def.sequencemultiplier.unwrap_or(1.0).max(0.01),
            random_frame: def
                .animationmode
                .as_deref()
                .is_some_and(|m| m.eq_ignore_ascii_case("randomframe")),
            emitters,
            emitter_cps,
            emitter_speeds,
            cp_angles,
            initializers: def.initializer,
            operators: def.operator.iter().map(ParticleOperator::new).collect(),
            resolved_cps: def
                .controlpoint
                .into_iter()
                .map(|cp| {
                    let off = cp
                        .offset
                        .as_deref()
                        .and_then(parse_vec3_str)
                        .unwrap_or([0.0; 3]);
                    let moved = cp_positions.iter().find(|(id, _)| *id == cp.id);
                    (cp.id, (cp.flags & 1) != 0, moved.map_or(off, |(_, at)| *at))
                })
                .collect(),
            renderer_kind,
            sprite_uv_frames,
            default_uv_rect,
            channel_mode,
            normal_mode,
            refract_amount,
            overbright,
            uses_refract,
            state: RefCell::new(ParticleSimState {
                particles: Vec::with_capacity(max_count),
                emit_accum: vec![0.0; emit_len],
                did_burst: false,
                emitted: 0,
                sim_time: 0.0,
                last_render_time: None,
                rng: FastRng::new(seed),
                scratch_instances: Vec::with_capacity(max_count),
                scratch_custom_verts: Vec::with_capacity(if custom_shader.is_some() {
                    max_count * 6
                } else {
                    0
                }),
                scratch_ubo: Vec::with_capacity(256),
                last_ubo: None,
            }),
            bgl,
            pipeline,
            uniform_buffer,
            bind_group,
            instance_buffer,
            texture,
            normal_texture,
            refract_bg_texture: if uses_refract {
                refract_bg_rt.cloned()
            } else {
                None
            },
            custom_shader,
            last_self_count: Cell::new(0),
            children,
        };

        // Pre-warm continuous emitters (`rate > 0`) respecting `starttime` (up to 60s so slow
        // drifting clouds like dust motes reach steady-state spatial distribution); burst-only
        // emitters (`rate == 0`) respect `starttime` directly.
        let has_continuous_emitter = layer.emitters.iter().any(|e| match e {
            EmitterKind::SphereRandom { rate, .. } | EmitterKind::BoxRandom { rate, .. } => {
                *rate > 0.0
            }
        });
        let prewarm = if has_continuous_emitter {
            def.starttime
                .unwrap_or(0.0)
                .max(avg_lifetime.clamp(0.5, 4.0))
                .clamp(0.5, 60.0)
        } else {
            def.starttime.unwrap_or(0.0).clamp(0.0, 60.0)
        };
        if prewarm > 0.0 {
            layer.advance_by(prewarm, None);
        } else {
            // Trigger instantaneous bursts at t=0 without advancing positions.
            layer.step_once(0.0, None);
        }

        Some((layer, uploaded_bc))
    }

    /// Returns `true` when this particle system samples `_rt_FullFrameBuffer` for refraction
    /// (`REFRACT=1`), requiring a scene snapshot copy prior to drawing.
    #[must_use]
    pub fn needs_scene_capture(&self) -> bool {
        self.uses_refract || self.children.iter().any(|c| c.layer.needs_scene_capture())
    }

    /// Spawns a fresh runtime particle instance sharing this template's compiled pipeline and texture
    /// (used for `thisScene.createLayer('particles/*.json')` dynamic bursts).
    #[must_use]
    pub fn spawn_instance(
        &self,
        gpu: &GpuContext,
        name: String,
        spawn_time: f32,
        seed: u64,
    ) -> Self {
        let uniform_buffer = gpu.device().create_buffer(&wgpu::BufferDescriptor {
            label: Some(&format!("particle-dyn-ubo-{name}")),
            size: size_of::<ParticleUniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut bg_entries = vec![
            wgpu::BindGroupEntry {
                binding: 0,
                resource: uniform_buffer.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::TextureView(&self.texture.view),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: wgpu::BindingResource::Sampler(&self.texture.sampler),
            },
        ];
        if self.uses_refract {
            let n_tex = self.normal_texture.as_ref().unwrap_or(&self.texture);
            let bg_tex = self.refract_bg_texture.as_ref().unwrap_or(&self.texture);
            bg_entries.push(wgpu::BindGroupEntry {
                binding: 3,
                resource: wgpu::BindingResource::TextureView(&n_tex.view),
            });
            bg_entries.push(wgpu::BindGroupEntry {
                binding: 4,
                resource: wgpu::BindingResource::Sampler(&n_tex.sampler),
            });
            bg_entries.push(wgpu::BindGroupEntry {
                binding: 5,
                resource: wgpu::BindingResource::TextureView(&bg_tex.view),
            });
            bg_entries.push(wgpu::BindGroupEntry {
                binding: 6,
                resource: wgpu::BindingResource::Sampler(&bg_tex.sampler),
            });
        }
        let bind_group = gpu.device().create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some(&format!("particle-dyn-bg-{name}")),
            layout: self.bgl.as_ref(),
            entries: &bg_entries,
        });
        let instance_buffer = gpu.device().create_buffer(&wgpu::BufferDescriptor {
            label: Some(&format!("particle-dyn-inst-{name}")),
            size: (instance_capacity(self.renderer_kind, self.max_count)
                * size_of::<ParticleInstance>()) as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let inst_name = name.clone();
        let inst = Self {
            name,
            origin: [0.0; 3],
            scale: [1.0; 3],
            angles: [0.0; 3],
            parent_transform: [
                1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
            ],
            parallax_depth: [0.0; 2],
            color: self.color,
            brightness: self.brightness,
            alpha: self.alpha,
            max_count: self.max_count,
            count_mult: self.count_mult,
            avg_lifetime: self.avg_lifetime,
            speed_mult: self.speed_mult,
            lifetime_mult: self.lifetime_mult,
            size_mult: self.size_mult,
            alpha_mult: self.alpha_mult,
            rate_mult: self.rate_mult,
            tex_aspect: self.tex_aspect,
            perspective: self.perspective,
            world_space: self.world_space,
            object_scale: self.object_scale.clone(),
            camera_z: self.camera_z,
            color_override: self.color_override,
            user_color_blend: self.user_color_blend,
            seq_multiplier: self.seq_multiplier,
            random_frame: self.random_frame,
            emitters: self.emitters.clone(),
            emitter_cps: self.emitter_cps.clone(),
            emitter_speeds: self.emitter_speeds.clone(),
            cp_angles: self.cp_angles.clone(),
            initializers: self.initializers.clone(),
            operators: self.operators.clone(),
            resolved_cps: self.resolved_cps.clone(),
            renderer_kind: self.renderer_kind,
            sprite_uv_frames: self.sprite_uv_frames.clone(),
            default_uv_rect: self.default_uv_rect,
            channel_mode: self.channel_mode,
            normal_mode: self.normal_mode,
            refract_amount: self.refract_amount,
            overbright: self.overbright,
            uses_refract: self.uses_refract,
            state: RefCell::new(ParticleSimState {
                particles: Vec::with_capacity(self.max_count.min(64)),
                emit_accum: vec![0.0; self.emitters.len()],
                did_burst: false,
                emitted: 0,
                sim_time: 0.0,
                last_render_time: Some(spawn_time),
                rng: FastRng::new(seed),
                scratch_instances: Vec::with_capacity(self.max_count.min(64)),
                scratch_custom_verts: Vec::new(),
                scratch_ubo: Vec::new(),
                last_ubo: None,
            }),
            bgl: Arc::clone(&self.bgl),
            pipeline: Arc::clone(&self.pipeline),
            uniform_buffer,
            bind_group,
            instance_buffer,
            texture: Arc::clone(&self.texture),
            normal_texture: self.normal_texture.clone(),
            refract_bg_texture: self.refract_bg_texture.clone(),
            custom_shader: self
                .custom_shader
                .as_ref()
                .map(|cs| cs.clone_for_spawn(gpu, &inst_name, self.max_count)),
            last_self_count: Cell::new(0),
            children: self
                .children
                .iter()
                .enumerate()
                .map(|(ci, c)| ChildParticleLayer {
                    layer: c.layer.spawn_instance(
                        gpu,
                        format!("{inst_name}::child{ci}"),
                        spawn_time,
                        seed.wrapping_add(ci as u64 + 1),
                    ),
                    local_origin: c.local_origin,
                    local_scale: c.local_scale,
                    local_angles: c.local_angles,
                    last_count: Cell::new(0),
                })
                .collect(),
        };
        inst.step_once(0.0, None);
        inst
    }

    /// Advances the particle simulation to `time_sec` and uploads active instances to the GPU.
    /// Returns `true` if this particle layer reacts to cursor coordinates (either via a
    /// pointer-locked control point or a custom particle shader that may read `g_PointerPosition`).
    #[must_use]
    pub fn uses_cursor(&self) -> bool {
        self.custom_shader.is_some()
            || self.resolved_cps.iter().any(|&(_, lock, _)| lock)
            || self.children.iter().any(|c| c.layer.uses_cursor())
    }

    /// Returns the number of live instances ready to draw (including attached static children).
    pub fn update_and_upload(
        &self,
        gpu: &GpuContext,
        frame: &ParticleFrameContext,
        time_sec: f32,
    ) -> u32 {
        let self_count = self.update_and_upload_self(gpu, frame, time_sec);
        self.last_self_count.set(self_count);
        let mut total = self_count;
        for child in &self.children {
            let local_m = mat4_trs(child.local_origin, child.local_angles, child.local_scale);
            let child_model = mat4_mul(frame.model, local_m);
            let child_mvp = mat4_mul(frame.vp, child_model);
            let child_frame = ParticleFrameContext {
                mvp: child_mvp,
                model: child_model,
                vp: frame.vp,
                eye_position: frame.eye_position,
                view_right: frame.view_right,
                view_up: frame.view_up,
                view_forward: frame.view_forward,
                cursor_world: frame.cursor_world,
            };
            let c = child.layer.update_and_upload(gpu, &child_frame, time_sec);
            child.last_count.set(c);
            total = total.saturating_add(c);
        }
        total
    }

    fn update_and_upload_self(
        &self,
        gpu: &GpuContext,
        frame: &ParticleFrameContext,
        time_sec: f32,
    ) -> u32 {
        let dt_total = {
            let mut st = self.state.borrow_mut();
            let dt = match st.last_render_time {
                None => time_sec.clamp(0.0, 10.0),
                Some(prev) => {
                    if time_sec >= prev {
                        (time_sec - prev).min(0.25)
                    } else {
                        0.0
                    }
                }
            };
            st.last_render_time = Some(time_sec);
            dt
        };

        if self.world_space {
            let [m0, m1, m2, _, m4, m5, m6, ..] = frame.model;
            let scale = (length3([m0, m1, m2]) * length3([m4, m5, m6])).sqrt();
            self.object_scale.set(scale.max(1e-3));
        }

        if dt_total > 0.0 {
            // Particle positions live in the layer's local space, so undo its full transform
            // (origin, rotation, scale and any parent) rather than just origin and scale.
            let cursor_local = frame.cursor_world.map(|c| {
                let inv = crate::puppet::invert_mat4(&frame.model);
                std::array::from_fn(|i| {
                    inv[i] * c[0] + inv[4 + i] * c[1] + inv[8 + i] * c[2] + inv[12 + i]
                })
            });
            // The rate override is how fast the whole system runs, not how many particles come out:
            // in Wallpaper Engine 0.1 keeps as many alive, ten times slower. `starttime` is in the
            // time of the system, so the warm-up does not use it.
            self.advance_by(dt_total * self.rate_mult.max(0.0), cursor_local);
        }

        if let Some(ref custom) = self.custom_shader {
            let mut st = self.state.borrow_mut();
            let ParticleSimState {
                particles,
                scratch_custom_verts,
                scratch_ubo,
                ..
            } = &mut *st;
            scratch_custom_verts.clear();
            const CORNERS: [[f32; 2]; 6] = [
                [0.0, 0.0],
                [0.0, 1.0],
                [1.0, 1.0],
                [0.0, 0.0],
                [1.0, 1.0],
                [1.0, 0.0],
            ];
            let layer_alpha = self.alpha * self.alpha_mult;
            let mut live = 0usize;
            for p in particles.iter() {
                if live >= self.max_count || p.alpha <= 0.001 || p.size <= 1e-5 {
                    continue;
                }
                let p_size = p.size * 0.5;
                let age_frac = (p.age / p.lifetime.max(1e-4)).clamp(0.0, 1.0);
                let col = [
                    p.color[0] * self.color[0] * self.brightness,
                    p.color[1] * self.color[1] * self.brightness,
                    p.color[2] * self.color[2] * self.brightness,
                    p.alpha * layer_alpha,
                ];
                let tc4_c1 = [p.vel[0], p.vel[1], p.vel[2], age_frac];
                for c in CORNERS {
                    scratch_custom_verts.push(ParticleCustomVertex {
                        position: p.pos,
                        tc4: [c[0], c[1], p.rot_z, p_size],
                        color: col,
                        tc2: [0.0, 0.0],
                        tc4_c1,
                    });
                }
                live += 1;
            }
            if live > 0 {
                if let Some(ref vs_ubo) = custom.vs_ubo {
                    custom.pack_ubo(
                        true,
                        frame,
                        time_sec,
                        self.tex_aspect,
                        self.renderer_kind,
                        scratch_ubo,
                    );
                    gpu.queue().write_buffer(vs_ubo, 0, scratch_ubo);
                }
                if let Some(ref fs_ubo) = custom.fs_ubo {
                    custom.pack_ubo(
                        false,
                        frame,
                        time_sec,
                        self.tex_aspect,
                        self.renderer_kind,
                        scratch_ubo,
                    );
                    gpu.queue().write_buffer(fs_ubo, 0, scratch_ubo);
                }
                gpu.queue().write_buffer(
                    &custom.vertex_buffer,
                    0,
                    ParticleCustomVertex::slice_as_bytes(scratch_custom_verts),
                );
            }
            return live as u32;
        }

        let ubo = ParticleUniforms {
            model: frame.model,
            vp: frame.vp,
            tint: [
                self.color[0] * self.brightness,
                self.color[1] * self.brightness,
                self.color[2] * self.brightness,
                self.alpha * self.alpha_mult,
            ],
            params: [
                self.channel_mode,
                self.normal_mode,
                self.refract_amount,
                self.overbright,
            ],
        };

        let mut st = self.state.borrow_mut();
        let ubo_bytes = ubo.as_bytes();
        if st.last_ubo.as_ref().map(|b| b.as_slice()) != Some(ubo_bytes) {
            gpu.queue().write_buffer(&self.uniform_buffer, 0, ubo_bytes);
            if let Ok(arr) = ubo_bytes.try_into() {
                st.last_ubo = Some(arr);
            }
        }
        let ParticleSimState {
            particles,
            scratch_instances,
            ..
        } = &mut *st;
        scratch_instances.clear();

        let frame_count = self.sprite_uv_frames.len();
        if matches!(self.renderer_kind, RendererKind::Rope) {
            let base_uv = if frame_count > 0 {
                self.sprite_uv_frames[0]
            } else {
                self.default_uv_rect
            };
            let last = particles.len().saturating_sub(1);
            let seg_count = last.max(1) as f32;
            for seg_idx in 0..last {
                let (p0, p1) = (&particles[seg_idx], &particles[seg_idx + 1]);
                let before = particles[seg_idx.saturating_sub(1)].pos;
                let after = particles[(seg_idx + 2).min(last)].pos;
                let step = 1.0 / ROPE_STEPS as f32;
                // The ribbon turns evenly from the direction at one particle to that at the next,
                // and narrows where they differ much, as in Wallpaper Engine's shader.
                let facing = |t: f32| {
                    let along = catmull_rom_direction(before, p0.pos, p1.pos, after, t);
                    let length = along[0].hypot(along[1]);
                    let segment = [p1.pos[0] - p0.pos[0], p1.pos[1] - p0.pos[1]];
                    if length > 1e-3 {
                        [along[0] / length, along[1] / length]
                    } else {
                        let length = segment[0].hypot(segment[1]).max(1e-3);
                        [segment[0] / length, segment[1] / length]
                    }
                };
                let (first, second) = (facing(0.0), facing(1.0));
                let turned = |t: f32| [lerp(first[0], second[0], t), lerp(first[1], second[1], t)];
                for part in 0..ROPE_STEPS {
                    let (from, to) = (part as f32 * step, (part + 1) as f32 * step);
                    let mid = (from + to) * 0.5;
                    let alpha = lerp(p0.alpha, p1.alpha, mid);
                    // Width of the ribbon at each end, as measured in Wallpaper Engine: the size
                    // of the particle. `particles` is oldest first, so `from` is the older end.
                    let w0 = lerp(p0.size, p1.size, from).max(1e-3);
                    let w1 = lerp(p0.size, p1.size, to).max(0.0);
                    if alpha <= 0.001 || (w0 <= 1e-3 && w1 <= 1e-3) {
                        continue;
                    }
                    let a = catmull_rom(before, p0.pos, p1.pos, after, from);
                    let b = catmull_rom(before, p0.pos, p1.pos, after, to);
                    if (b[0] - a[0]).hypot(b[1] - a[1]) <= 1e-3 {
                        continue;
                    }
                    let (near, far) = (turned(from), turned(to));
                    let w0 = w0 * near[0].hypot(near[1]).max(0.2);
                    let w1 = w1 * far[0].hypot(far[1]).max(0.2);
                    let rgb: [f32; 3] =
                        std::array::from_fn(|i| lerp(p0.color[i], p1.color[i], mid));
                    let final_rgb = if let Some((c1, c2)) = self.user_color_blend {
                        let t = rgb[0].clamp(0.0, 1.0);
                        std::array::from_fn(|i| lerp(c1[i], c2[i], t))
                    } else {
                        rgb
                    };
                    let inst_alpha = if self.user_color_blend.is_some() {
                        alpha * 0.5
                    } else {
                        alpha
                    };
                    // V runs along the whole rope, so beam textures stay solid across the joints
                    // and only fade at its ends.
                    let v_at = |t: f32| {
                        base_uv[1] + (base_uv[3] - base_uv[1]) * (seg_idx as f32 + t) / seg_count
                    };
                    let taper = (w1 / w0).clamp(0.0, 8.0);
                    scratch_instances.push(ParticleInstance {
                        pos_rot: [a[0], a[1], (a[2] + b[2]) * 0.5, 2.0 + taper],
                        axis_size: [b[0], b[1], w0, 0.0],
                        color_rgba: [final_rgb[0], final_rgb[1], final_rgb[2], inst_alpha],
                        // The quad takes its first V at its far end.
                        uv_rect: [base_uv[0], v_at(to), base_uv[2], v_at(from)],
                        joint: [near[1].atan2(near[0]), far[1].atan2(far[0])],
                    });
                }
            }
        } else {
            // Only a perspective projection divides by the depth.
            let trail_eye = if frame.vp[11] == 0.0 {
                [
                    frame.eye_position[0],
                    frame.eye_position[1],
                    TRAIL_ORTHO_EYE_Z,
                ]
            } else {
                frame.eye_position
            };
            for p in particles.iter() {
                if p.alpha <= 0.001 || p.size <= 1e-5 {
                    continue;
                }
                // In Wallpaper Engine, `sizerandom` specifies a half-scale particle size (`size * 0.5`)
                // in local emitter space; scaling by `0.5` aligns fog, light shafts, leaves, fireflies,
                // and raindrops with real WE proportions.
                let half_size = p.size * 0.5 / self.object_scale.get();
                let (dir_x, dir_y, mut width, mut height, is_trail_flag) = match self.renderer_kind
                {
                    RendererKind::Sprite | RendererKind::Rope => {
                        let (s, c) = p.rot_z.sin_cos();
                        (s, c, half_size, half_size * self.tex_aspect, 0.0f32)
                    }
                    RendererKind::SpriteTrail {
                        length,
                        min_length,
                        max_length,
                    } => {
                        let raw_speed = (p.vel[0] * p.vel[0] + p.vel[1] * p.vel[1]).sqrt();
                        // WE `spritetrail` (`ComputeParticleTrailTangents` + `ComputeParticlePosition`):
                        // shares the same `in_ParticleSize = size * 0.5` basis as `Sprite`, stretching
                        // along the effective velocity (`speed * speed_mult * length * tex_aspect`).
                        // It is stretched in 3D, so one that goes into the scene looks shorter.
                        let speed = length3(p.vel);
                        let eff_speed = speed * self.speed_mult.max(0.0);
                        let Some(stretch) =
                            trail_stretch(eff_speed, length, min_length, max_length)
                        else {
                            continue;
                        };
                        if raw_speed <= 1e-6 {
                            continue;
                        }
                        let up_scale = stretch * raw_speed / speed;
                        let turned = trail_width(&frame.model, trail_eye, p.pos, p.vel);
                        (
                            p.vel[0] / raw_speed,
                            p.vel[1] / raw_speed,
                            half_size * turned,
                            half_size * up_scale * self.tex_aspect,
                            1.0f32,
                        )
                    }
                    RendererKind::RopeTrail {
                        length,
                        min_length,
                        max_length,
                    } => {
                        let raw_speed = (p.vel[0] * p.vel[0] + p.vel[1] * p.vel[1]).sqrt();
                        let (dx, dy) = if raw_speed > 1e-3 {
                            (p.vel[0] / raw_speed, p.vel[1] / raw_speed)
                        } else {
                            (0.0, 1.0)
                        };
                        // WE `ropetrail`/`rope` ribbons span full `p.size` across the trail normal
                        // (`±0.5 * size`) and stretch along velocity with half-duration integration
                        // (`0.5 * eff_speed * length`), scaled in the vertex shader by `u.model`.
                        let eff_speed = raw_speed * self.speed_mult.max(0.0);
                        let trail_len = (0.5 * eff_speed * length)
                            .clamp(min_length, max_length)
                            .max(p.size);
                        (dx, dy, p.size, trail_len, 1.0f32)
                    }
                };

                let mut inst_alpha = p.alpha;
                let (px, py, pz) = if self.perspective {
                    // True perspective projection using `camera_z = ortho_h / (2 * tan(fov_y / 2))`.
                    // Cull particles behind the camera near plane and apply a smooth near-plane fade
                    // instead of clamping behind-camera Z onto a flat plane.
                    let depth = self.camera_z - p.pos[2];
                    let near_clip = (self.camera_z * 0.08).max(24.0);
                    if depth <= near_clip {
                        continue;
                    }
                    let near_fade_end = near_clip * 2.75;
                    let near_fade = ((depth - near_clip) / (near_fade_end - near_clip).max(1.0))
                        .clamp(0.0, 1.0);
                    let persp = (self.camera_z / depth).clamp(0.25, 10.0);
                    width *= persp;
                    height *= persp;
                    inst_alpha *= near_fade;
                    (p.pos[0] * persp, p.pos[1] * persp, 0.0)
                } else {
                    (p.pos[0], p.pos[1], p.pos[2])
                };

                let uv_rect = if frame_count > 0 {
                    let idx = if self.random_frame {
                        p.frame_seed % frame_count
                    } else {
                        let frac = (p.age / p.lifetime.max(1e-4)) * self.seq_multiplier;
                        ((frac * frame_count as f32) as usize) % frame_count
                    };
                    self.sprite_uv_frames[idx]
                } else {
                    self.default_uv_rect
                };

                let final_rgb = if let Some((c1, c2)) = self.user_color_blend {
                    let t = p.color[0].clamp(0.0, 1.0);
                    [
                        c1[0] + (c2[0] - c1[0]) * t,
                        c1[1] + (c2[1] - c1[1]) * t,
                        c1[2] + (c2[2] - c1[2]) * t,
                    ]
                } else {
                    p.color
                };
                if self.user_color_blend.is_some() {
                    inst_alpha *= 0.5;
                }
                scratch_instances.push(ParticleInstance {
                    pos_rot: [px, py, pz, is_trail_flag],
                    axis_size: [dir_x, dir_y, width, height],
                    color_rgba: [final_rgb[0], final_rgb[1], final_rgb[2], inst_alpha],
                    uv_rect,
                    joint: [0.0; 2],
                });
            }
        }

        let count = scratch_instances
            .len()
            .min(instance_capacity(self.renderer_kind, self.max_count));
        if count > 0 {
            gpu.queue().write_buffer(
                &self.instance_buffer,
                0,
                ParticleInstance::slice_as_bytes(&scratch_instances[..count]),
            );
        }
        count as u32
    }

    /// Records the instanced (or custom-shader) draw call into an active render pass.
    pub fn record_draw<'a>(&'a self, rpass: &mut wgpu::RenderPass<'a>, instance_count: u32) {
        if instance_count == 0 {
            return;
        }
        let self_count = if self.children.is_empty() {
            instance_count
        } else {
            self.last_self_count.get()
        };
        if self_count > 0 {
            if let Some(ref custom) = self.custom_shader {
                rpass.set_pipeline(&custom.pipeline);
                rpass.set_bind_group(0, &custom.vs_bind_group, &[]);
                rpass.set_bind_group(1, &custom.fs_bind_group, &[]);
                rpass.set_vertex_buffer(0, custom.vertex_buffer.slice(..));
                rpass.draw(0..(self_count * 6), 0..1);
            } else {
                rpass.set_pipeline(&self.pipeline);
                rpass.set_bind_group(0, &self.bind_group, &[]);
                rpass.set_vertex_buffer(0, self.instance_buffer.slice(..));
                rpass.draw(0..6, 0..self_count);
            }
        }
        for child in &self.children {
            let c = child.last_count.get();
            if c > 0 {
                child.layer.record_draw(rpass, c);
            }
        }
    }

    fn advance_by(&self, mut total_dt: f32, cursor_local: Option<[f32; 3]>) {
        let max_step = if total_dt > 10.0 {
            1.0 / 15.0
        } else {
            1.0 / 30.0
        };
        while total_dt > 1e-5 {
            let step = total_dt.min(max_step);
            total_dt -= step;
            self.step_once(step, cursor_local);
        }
    }

    /// Position of a control point in local space. `None` when it is locked to a pointer that is
    /// currently not over this wallpaper.
    fn resolve_control_point(
        &self,
        cp_id: u32,
        cursor_local: Option<[f32; 3]>,
    ) -> Option<[f32; 3]> {
        if let Some(&(_, lock_to_pointer, off)) =
            self.resolved_cps.iter().find(|&&(id, _, _)| id == cp_id)
        {
            if lock_to_pointer {
                return cursor_local.map(|c| [c[0] + off[0], c[1] + off[1], c[2] + off[2]]);
            }
            return Some(off);
        }
        Some([0.0; 3])
    }

    /// Rotates `v` by the (possibly animated) angles of a control point.
    fn control_point_rotate(&self, cp_id: u32, time_sec: f32, v: [f32; 3]) -> [f32; 3] {
        let Some((_, base, track)) = self.cp_angles.iter().find(|(id, _, _)| *id == cp_id) else {
            return v;
        };
        let angles = track
            .as_ref()
            .map_or(*base, |t| t.eval_vec3(time_sec, *base));
        let m = mat4_trs([0.0; 3], angles, [1.0; 3]);
        std::array::from_fn(|i| m[i] * v[0] + m[4 + i] * v[1] + m[8 + i] * v[2])
    }

    /// Where an emitter attached to `cp_id` spawns, relative to its own `origin`. Control point 0
    /// is the system origin (its offset is ignored) unless it is locked to the pointer, which makes
    /// the whole system follow the cursor (WE's `examplecursorfollow` and mouse trails).
    fn emitter_anchor(&self, cp_id: u32, cursor_local: Option<[f32; 3]>) -> Option<[f32; 3]> {
        let locked = self
            .resolved_cps
            .iter()
            .any(|&(id, lock, _)| id == cp_id && lock);
        if cp_id == 0 && !locked {
            return Some([0.0; 3]);
        }
        self.resolve_control_point(cp_id, cursor_local)
    }

    /// Where `mapsequencebetweencontrolpoints` puts the particle number `index`, or `None` without
    /// that initializer.
    fn place_in_line(&self, index: u64, cursor_local: Option<[f32; 3]>) -> Option<[f32; 3]> {
        let line = self
            .initializers
            .iter()
            .find(|i| i.name == "mapsequencebetweencontrolpoints")?;
        let end = |key: &str, default: f32| {
            let id = line.get_f32(key).unwrap_or(default).max(0.0) as u32;
            self.resolve_control_point(id, cursor_local)
        };
        let from = end("controlpointstart", 0.0)?;
        let to = end("controlpointend", 1.0)?;
        let mirror = line
            .get_str("limitbehavior")
            .is_some_and(|b| b.eq_ignore_ascii_case("mirror"));
        let count = line.get_f32("count").unwrap_or(32.0).max(1.0) as u64;
        let bounds = line.get_pair("bounds").unwrap_or([0.0, 1.0]);
        let t = bounds[0] + (bounds[1] - bounds[0]) * sequence_position(index, count, mirror);
        Some(std::array::from_fn(|i| from[i] + (to[i] - from[i]) * t))
    }

    fn step_once(&self, dt: f32, cursor_local: Option<[f32; 3]>) {
        if self.max_count == 0 {
            return;
        }
        let mut st = self.state.borrow_mut();
        // In Wallpaper Engine, `instanceoverride.speed` scales kinematic motion (velocity,
        // gravity, turbulence, vortex, oscillation), while emission rate and particle aging /
        // lifetime / alpha-fade run on unscaled simulation time (`rate` and `lifetime` have
        // their own dedicated override sliders). Keeping `age` unscaled ensures systems with
        // tiny `speed` (e.g. `0.001` for near-stationary twinkling stars) still emit and fade in.
        let motion_dt = dt * self.speed_mult.max(0.0);
        st.sim_time += motion_dt;
        let sim_time = st.sim_time;

        // 1. Emit new particles.
        let do_burst = !st.did_burst;
        st.did_burst = true;
        for (idx, emitter) in self.emitters.iter().enumerate() {
            let (rate, burst) = match emitter {
                EmitterKind::SphereRandom {
                    rate,
                    instantaneous,
                    ..
                }
                | EmitterKind::BoxRandom {
                    rate,
                    instantaneous,
                    ..
                } => {
                    // As in Wallpaper Engine, the emitter runs at its full rate until the system is
                    // full and then waits for particles to die. A system that fills faster than they
                    // die sends them in waves: the flock of birds in Workshop 3597772384.
                    let desired = *rate * self.count_mult;
                    (desired, if do_burst { *instantaneous } else { 0 })
                }
            };
            let Some(anchor) = self.emitter_anchor(self.emitter_cps[idx], cursor_local) else {
                continue;
            };
            st.emit_accum[idx] += rate * dt;
            let to_spawn = (st.emit_accum[idx].floor() as u32).saturating_add(burst);
            st.emit_accum[idx] -= st.emit_accum[idx].floor();

            for _ in 0..to_spawn {
                if st.particles.len() >= self.max_count {
                    break;
                }
                let mut p = self.spawn_particle(emitter, &mut st.rng, sim_time);
                let (speed_min, speed_max) = self.emitter_speeds[idx];
                if speed_min != 0.0 || speed_max != 0.0 {
                    // New particles leave the emitter center in a straight line, or head for it
                    // if the speed is negative (the beams of `magic_focus`, #166).
                    let (EmitterKind::SphereRandom { origin, .. }
                    | EmitterKind::BoxRandom { origin, .. }) = emitter;
                    let mut away: [f32; 3] = std::array::from_fn(|i| p.pos[i] - origin[i]);
                    if length3(away) < 1e-3 {
                        let theta = st.rng.range(0.0, TAU);
                        away = [theta.cos(), theta.sin(), 0.0];
                    }
                    let speed = st
                        .rng
                        .range(speed_min.min(speed_max), speed_min.max(speed_max))
                        / length3(away)
                        / self.object_scale.get();
                    for (vel, dir) in p.vel.iter_mut().zip(away) {
                        *vel += dir * speed;
                    }
                }
                let anchor = self
                    .place_in_line(st.emitted, cursor_local)
                    .unwrap_or(anchor);
                st.emitted += 1;
                for (pos, offset) in p.pos.iter_mut().zip(anchor) {
                    *pos += offset;
                }
                st.particles.push(p);
            }
        }

        // 2. Integrate operators & age particles.
        for p in &mut st.particles {
            // Born all at once, those of a step moved together and drew lines in a dense system.
            let share = std::mem::replace(&mut p.share, 1.0);
            let (dt, motion_dt) = (dt * share, motion_dt * share);
            p.age += dt;
            let u = (p.age / p.lifetime.max(1e-4)).clamp(0.0, 1.0);
            p.alpha = p.base_alpha;
            p.size = p.base_size;
            p.color = p.base_color;

            for op in &self.operators {
                match op.name.as_str() {
                    "movement" => {
                        let grav = op.get_vec3("gravity").unwrap_or([0.0; 3]);
                        let drag = op.get_f32("drag").unwrap_or(0.0).max(0.0);
                        let damp = (1.0 - drag * motion_dt).clamp(0.0, 1.0);
                        #[allow(clippy::needless_range_loop)]
                        // Move, then slow down: the other way round, a particle with drag
                        // stopped earlier the longer the step was.
                        for i in 0..3 {
                            p.vel[i] += grav[i] * motion_dt;
                            p.pos[i] += p.vel[i] * motion_dt;
                            p.vel[i] *= damp;
                        }
                        if let Some((center, distance)) = p.orbit {
                            keep_distance(&mut p.pos, center, distance);
                        }
                    }
                    "angularmovement" => {
                        let force = op.get_vec3("force").unwrap_or([0.0; 3]);
                        let drag = op.get_f32("drag").unwrap_or(0.0).max(0.0);
                        let damp = (1.0 - drag * motion_dt).clamp(0.0, 1.0);
                        p.ang_vel_z = (p.ang_vel_z + force[2] * motion_dt) * damp;
                        p.rot_z += p.ang_vel_z * motion_dt;
                    }
                    "alphafade" => {
                        let fade_in = op.get_f32("fadeintime").unwrap_or(0.5);
                        let fade_out = op.get_f32("fadeouttime").unwrap_or(0.5);
                        p.alpha *= fade(u, fade_in, fade_out);
                    }
                    "sizechange" => {
                        let t0 = op.get_f32("starttime").unwrap_or(0.0);
                        let t1 = op.get_f32("endtime").unwrap_or(1.0).max(t0 + 1e-4);
                        let v0 = op.get_f32("startvalue").unwrap_or(1.0);
                        // In WE, omitted `endvalue` on `sizechange` defaults to `0.0` (shrink out).
                        let v1 = op.get_f32("endvalue").unwrap_or(0.0);
                        let k = ((u - t0) / (t1 - t0)).clamp(0.0, 1.0);
                        // Wallpaper Engine applies the object's size override once more in this
                        // operator, also while its value is 1: an override of 0.45 draws at 0.2,
                        // one of 2 at 4. Measured, and wallpapers are tuned to it: the ropes of
                        // 3598808038 are that thick there. Rope trails were not measured.
                        let again = match self.renderer_kind {
                            RendererKind::RopeTrail { .. } => 1.0,
                            _ => self.size_mult,
                        };
                        p.size *= (v0 + (v1 - v0) * k) * again;
                    }
                    "alphachange" => {
                        let t0 = op.get_f32("starttime").unwrap_or(0.0);
                        let t1 = op.get_f32("endtime").unwrap_or(1.0).max(t0 + 1e-4);
                        let v0 = op.get_f32("startvalue").unwrap_or(1.0);
                        let v1 = op.get_f32("endvalue").unwrap_or(0.0);
                        let k = ((u - t0) / (t1 - t0)).clamp(0.0, 1.0);
                        p.alpha *= v0 + (v1 - v0) * k;
                    }
                    "colorchange" => {
                        let t0 = op.get_f32("starttime").unwrap_or(0.0);
                        let t1 = op.get_f32("endtime").unwrap_or(1.0).max(t0 + 1e-4);
                        // Multiplies the colour of the particle, as `sizechange` does its size: the
                        // black ropes of 3598808038 stay black in Wallpaper Engine.
                        let c0 = op.get_color_rgb("startvalue").unwrap_or([1.0; 3]);
                        let c1 = op.get_color_rgb("endvalue").unwrap_or([1.0; 3]);
                        let k = ((u - t0) / (t1 - t0)).clamp(0.0, 1.0);
                        for i in 0..3 {
                            p.color[i] *= c0[i] + (c1[i] - c0[i]) * k;
                        }
                    }
                    "oscillatealpha" => {
                        let fmin = op.get_f32("frequencymin").unwrap_or(0.0);
                        let fmax = op.get_f32("frequencymax").unwrap_or(10.0).max(fmin);
                        let smin = op.get_f32("scalemin").unwrap_or(0.0);
                        let smax = op.get_f32("scalemax").unwrap_or(1.0);
                        let freq = fmin + (fmax - fmin) * (p.seed * 7.13).fract();
                        let wave = 0.5 + 0.5 * (p.age * freq + p.seed * TAU).sin();
                        // The top of the wave is another one for each particle, between both scales:
                        // on average half of the way up, not all of it.
                        let top = smin + (smax - smin) * (p.seed * 17.77).fract();
                        p.alpha *= smin + (top - smin) * wave;
                    }
                    "oscillatesize" => {
                        let fmin = op.get_f32("frequencymin").unwrap_or(0.0);
                        let fmax = op.get_f32("frequencymax").unwrap_or(10.0).max(fmin);
                        let smin = op.get_f32("scalemin").unwrap_or(0.8);
                        let smax = op.get_f32("scalemax").unwrap_or(1.2);
                        let freq = fmin + (fmax - fmin) * (p.seed * 11.37).fract();
                        let wave = 0.5 + 0.5 * (p.age * freq + p.seed * TAU).sin();
                        let top = smin + (smax - smin) * (p.seed * 23.91).fract();
                        p.size *= smin + (top - smin) * wave;
                    }
                    "oscillateposition" => {
                        // A particle swings `scale` units to each side of where it would be, with
                        // one frequency and another phase on each axis.
                        let fmin = op.get_f32("frequencymin").unwrap_or(0.0);
                        let fmax = op.get_f32("frequencymax").unwrap_or(5.0).max(fmin);
                        let smin = op.get_f32("scalemin").unwrap_or(0.0);
                        let smax = op.get_f32("scalemax").unwrap_or(10.0).max(smin);
                        let mask = op.get_vec3("mask").unwrap_or([1.0, 1.0, 0.0]);
                        let freq = fmin + (fmax - fmin) * (p.seed * 5.71).fract();
                        let scale = smin + (smax - smin) * (p.seed * 13.19).fract();
                        for (axis, turns) in [1.0f32, 3.37, 7.91].into_iter().enumerate() {
                            let phase = (p.seed * turns).fract() * TAU;
                            let swing = |time: f32| (time * freq + phase).sin();
                            p.pos[axis] += (swing(sim_time) - swing(sim_time - motion_dt))
                                * scale
                                * mask[axis];
                        }
                    }
                    "turbulence" => {
                        let speed = op.get_f32("speedmin").unwrap_or(50.0);
                        let scale = op.get_f32("scale").unwrap_or(0.01);
                        let ts = op.get_f32("timescale").unwrap_or(1.0);
                        let nx = (p.pos[1] * scale + sim_time * ts + p.seed * 13.7).sin();
                        let ny = (p.pos[0] * scale - sim_time * ts + p.seed * 7.3).cos();
                        p.vel[0] += nx * speed * motion_dt;
                        p.vel[1] += ny * speed * motion_dt;
                    }
                    "vortex" | "vortex_v2" => {
                        let cp_id = op.get_f32("controlpoint").unwrap_or(0.0).max(0.0) as u32;
                        let Some(center) = self.emitter_anchor(cp_id, cursor_local) else {
                            continue;
                        };
                        let offset = op.get_vec3("offset").unwrap_or([0.0; 3]);
                        let axis = self.control_point_rotate(
                            cp_id,
                            sim_time,
                            op.get_vec3("axis").unwrap_or([0.0, 0.0, 1.0]),
                        );
                        let axis_len = length3(axis);
                        if axis_len < 1e-4 {
                            continue;
                        }
                        let axis = axis.map(|c| c / axis_len);
                        let flags = op.get_f32("flags").unwrap_or(0.0) as u32;
                        let to_particle: [f32; 3] =
                            std::array::from_fn(|i| p.pos[i] - center[i] - offset[i]);
                        let (push, distance) = vortex_push(to_particle, axis, flags & 1 != 0);

                        let inner = op.get_f32("speedinner").unwrap_or(50.0);
                        let bounds = (op.get_f32("distanceinner"), op.get_f32("distanceouter"));
                        let speed = match (op.get_f32("speedouter"), bounds) {
                            (Some(outer), (near, Some(far))) => {
                                let near = near.unwrap_or(0.0);
                                let t =
                                    ((distance - near) / (far - near).max(1e-3)).clamp(0.0, 1.0);
                                inner + (outer - inner) * t * t * (3.0 - 2.0 * t)
                            }
                            _ => inner,
                        };
                        for i in 0..3 {
                            p.vel[i] += push[i] * speed * motion_dt;
                        }

                        // Flag 2 ("maintain distance to center"): it only goes around. In Wallpaper
                        // Engine it stays at the distance where it was born, also when it is fast
                        // or leaves the emitter with a speed of its own.
                        let reach = length3(to_particle);
                        if flags & 2 != 0 && reach > 1e-3 {
                            let outward = to_particle.map(|c| c / reach);
                            let speed_before = length3(p.vel);
                            let escaping = dot3(p.vel, outward);
                            for i in 0..3 {
                                p.vel[i] -= outward[i] * escaping;
                            }
                            // Each step ends along the circle: that turns the speed, not lowers it.
                            let around = length3(p.vel);
                            if p.orbit.is_some() && around > 1e-3 {
                                p.vel = p.vel.map(|c| c * speed_before / around);
                            }
                            let center = std::array::from_fn(|i| center[i] + offset[i]);
                            if p.orbit.is_none() {
                                // It has already moved once since it was born.
                                let born = (reach - escaping * motion_dt).max(0.0);
                                keep_distance(&mut p.pos, center, born);
                                p.orbit = Some((center, born));
                            } else {
                                p.orbit = Some((center, reach));
                            }
                        }
                    }
                    "maintaindistancetocontrolpoint" => {
                        let cp_id = op.get_f32("controlpoint").unwrap_or(0.0).max(0.0) as u32;
                        let Some(center) = self.emitter_anchor(cp_id, cursor_local) else {
                            continue;
                        };
                        let target = op.get_f32("distance").unwrap_or(200.0).max(0.0);
                        // `0` keeps the exact distance; higher values drift toward it faster.
                        let strength = op.get_f32("variablestrength").unwrap_or(0.0).max(0.0);
                        let k = if strength > 0.0 {
                            1.0 - (-strength * motion_dt).exp()
                        } else {
                            1.0
                        };
                        let to_particle: [f32; 3] = std::array::from_fn(|i| p.pos[i] - center[i]);
                        let reach = length3(to_particle);
                        if reach > 1e-3 {
                            let scale = 1.0 + (target / reach - 1.0) * k;
                            for i in 0..3 {
                                p.pos[i] = center[i] + to_particle[i] * scale;
                            }
                        }
                    }
                    "controlpointattract" => {
                        let cp_id = op.get_f32("controlpoint").unwrap_or(0.0).max(0.0) as u32;
                        let Some(cp_pos) = self.resolve_control_point(cp_id, cursor_local) else {
                            continue;
                        };
                        let extra_orig = op.get_vec3("origin").unwrap_or([0.0; 3]);
                        let target = [
                            cp_pos[0] + extra_orig[0],
                            cp_pos[1] + extra_orig[1],
                            cp_pos[2] + extra_orig[2],
                        ];
                        let scale = op.get_f32("scale").unwrap_or(100.0);
                        let threshold = op.get_f32("threshold").unwrap_or(512.0).max(1.0);
                        let dx = target[0] - p.pos[0];
                        let dy = target[1] - p.pos[1];
                        let dz = target[2] - p.pos[2];
                        let dist = (dx * dx + dy * dy + dz * dz).sqrt();
                        if dist > 1e-3 && dist < threshold {
                            let inv_d = 1.0 / dist;
                            let falloff = 1.0 - (dist / threshold);
                            let accel = scale * falloff * motion_dt;
                            p.vel[0] += dx * inv_d * accel;
                            p.vel[1] += dy * inv_d * accel;
                            p.vel[2] += dz * inv_d * accel;
                        }
                    }
                    "capvelocity" => {
                        let max_spd = op.get_f32("maxspeed").unwrap_or(500.0).max(0.0);
                        let spd_sq =
                            p.vel[0] * p.vel[0] + p.vel[1] * p.vel[1] + p.vel[2] * p.vel[2];
                        if spd_sq > max_spd * max_spd && spd_sq > 1e-6 {
                            let factor = max_spd / spd_sq.sqrt();
                            p.vel[0] *= factor;
                            p.vel[1] *= factor;
                            p.vel[2] *= factor;
                        }
                    }
                    "collisionplane" => {
                        let plane_y = op.get_vec3("origin").map_or(0.0, |v| v[1]);
                        let bounce = op.get_f32("bouncefactor").unwrap_or(0.5).clamp(0.0, 2.0);
                        let behavior = op.get_str("behavior").unwrap_or("bounce");
                        if p.pos[1] < plane_y {
                            if behavior.eq_ignore_ascii_case("delete") {
                                p.age = p.lifetime;
                            } else {
                                p.pos[1] = plane_y;
                                if p.vel[1] < 0.0 {
                                    p.vel[1] = -p.vel[1] * bounce;
                                }
                            }
                        }
                    }
                    "collisionbounds" => {
                        let bmin = op.get_vec3("min").unwrap_or([-1000.0, -1000.0, -1000.0]);
                        let bmax = op.get_vec3("max").unwrap_or([1000.0, 1000.0, 1000.0]);
                        let bounce = op.get_f32("bouncefactor").unwrap_or(0.8).clamp(0.0, 2.0);
                        for i in 0..3 {
                            if p.pos[i] < bmin[i] {
                                p.pos[i] = bmin[i];
                                if p.vel[i] < 0.0 {
                                    p.vel[i] = -p.vel[i] * bounce;
                                }
                            } else if p.pos[i] > bmax[i] {
                                p.pos[i] = bmax[i];
                                if p.vel[i] > 0.0 {
                                    p.vel[i] = -p.vel[i] * bounce;
                                }
                            }
                        }
                    }
                    "maintaindistance" => {
                        let cp_id = op.get_f32("controlpoint").unwrap_or(0.0).max(0.0) as u32;
                        let Some(target) = self.resolve_control_point(cp_id, cursor_local) else {
                            continue;
                        };
                        let min_d = op.get_f32("distancemin").unwrap_or(0.0).max(0.0);
                        let max_d = op.get_f32("distancemax").unwrap_or(512.0).max(min_d);
                        let dx = p.pos[0] - target[0];
                        let dy = p.pos[1] - target[1];
                        let dz = p.pos[2] - target[2];
                        let dist = (dx * dx + dy * dy + dz * dz).sqrt();
                        if dist > 1e-3 && (dist < min_d || dist > max_d) {
                            let clamped = dist.clamp(min_d, max_d);
                            let ratio = clamped / dist;
                            p.pos[0] = target[0] + dx * ratio;
                            p.pos[1] = target[1] + dy * ratio;
                            p.pos[2] = target[2] + dz * ratio;
                        }
                    }
                    _ => {}
                }
            }
        }

        // 3. Remove expired particles.
        st.particles.retain(|p| p.age < p.lifetime);
    }

    fn spawn_particle(
        &self,
        emitter: &EmitterKind,
        rng: &mut FastRng,
        sim_time: f32,
    ) -> LiveParticle {
        let pos = match emitter {
            EmitterKind::SphereRandom {
                origin,
                directions,
                dist_min,
                dist_max,
                sign,
                ..
            } => {
                let theta = rng.range(0.0, TAU);
                // Uniform 3D spherical volume sampling when Z spread is active;
                // true uniform 2D disc sampling (`[cos(theta), sin(theta), 0] * sqrt(r)`)
                // for flat XY emitters so particles distribute evenly out to `dist_max`
                // instead of bunching into the center.
                let is_3d = directions[2].abs() > 1e-4 && dist_max[2].abs() > 1e-4;
                let (dir, r_frac) = if is_3d {
                    let u = rng.range(-1.0, 1.0);
                    let sin_phi = (1.0 - u * u).max(0.0).sqrt();
                    (
                        [sin_phi * theta.cos(), sin_phi * theta.sin(), u],
                        rng.f01().cbrt(),
                    )
                } else {
                    ([theta.cos(), theta.sin(), 0.0], rng.f01().sqrt())
                };
                let dir: [f32; 3] = std::array::from_fn(|i| on_side(dir[i], sign[i]));
                [
                    origin[0]
                        + dir[0]
                            * directions[0]
                            * (dist_min[0] + (dist_max[0] - dist_min[0]) * r_frac),
                    origin[1]
                        + dir[1]
                            * directions[1]
                            * (dist_min[1] + (dist_max[1] - dist_min[1]) * r_frac),
                    origin[2]
                        + dir[2]
                            * directions[2]
                            * (dist_min[2] + (dist_max[2] - dist_min[2]) * r_frac),
                ]
            }
            EmitterKind::BoxRandom {
                origin,
                directions,
                dist_min,
                dist_max,
                sign,
                ..
            } => {
                let mut out = *origin;
                for i in 0..3 {
                    let side = if rng.f01() < 0.5 { -1.0 } else { 1.0 };
                    let mag = rng.range(dist_min[i], dist_max[i]);
                    out[i] += on_side(side, sign[i]) * mag * directions[i];
                }
                out
            }
        };

        let mut lifetime = 3.0f32;
        let mut size = 32.0f32;
        let mut alpha = 1.0f32;
        let mut color = [1.0f32; 3];
        let mut vel = [0.0f32; 3];
        let mut rot_z = 0.0f32;
        let mut ang_vel_z = 0.0f32;

        for init in &self.initializers {
            let exp = init.get_f32("exponent").unwrap_or(1.0).max(0.01);
            match init.name.as_str() {
                "lifetimerandom" => {
                    let lo = init.get_f32("min").unwrap_or(1.0);
                    let hi = init.get_f32("max").unwrap_or(lo);
                    lifetime = rng_exp_range(rng, lo, hi, exp).max(0.05);
                }
                "sizerandom" => {
                    let lo = init.get_f32("min").unwrap_or(0.0);
                    let hi = init.get_f32("max").unwrap_or(lo);
                    size = rng_exp_range(rng, lo, hi, exp).max(1e-4);
                }
                "alpharandom" => {
                    let lo = init.get_f32("min").unwrap_or(0.0);
                    let hi = init.get_f32("max").unwrap_or(1.0);
                    alpha = rng_exp_range(rng, lo, hi, exp).clamp(0.0, 1.0);
                }
                "colorrandom" => {
                    // WE defaults: `min = 0 0 0` (black), `max = 255 255 255` (white).
                    let c0 = init.get_color_rgb("min").unwrap_or([0.0; 3]);
                    let c1 = init.get_color_rgb("max").unwrap_or([1.0; 3]);
                    let k = rng.f01().powf(exp);
                    for i in 0..3 {
                        color[i] = c0[i] + (c1[i] - c0[i]) * k;
                    }
                }
                "hsvcolorrandom" => {
                    let h0 = init.get_f32("huemin").unwrap_or(0.0);
                    let h1 = init.get_f32("huemax").unwrap_or(1.0).max(h0);
                    let s0 = init.get_f32("saturationmin").unwrap_or(0.0);
                    let s1 = init.get_f32("saturationmax").unwrap_or(1.0).max(s0);
                    let v0 = init.get_f32("valuemin").unwrap_or(0.0);
                    let v1 = init.get_f32("valuemax").unwrap_or(1.0).max(v0);
                    let h = rng_exp_range(rng, h0, h1, exp).rem_euclid(1.0);
                    let s = rng_exp_range(rng, s0, s1, exp).clamp(0.0, 1.0);
                    let v = rng_exp_range(rng, v0, v1, exp).clamp(0.0, 1.0);
                    color = hsv_to_rgb(h, s, v);
                }
                "velocityrandom" => {
                    let v0 = init.get_vec3("min").unwrap_or([0.0; 3]);
                    let v1 = init.get_vec3("max").unwrap_or(v0);
                    for i in 0..3 {
                        vel[i] += rng_exp_range(rng, v0[i], v1[i], exp);
                    }
                }
                "turbulentvelocityrandom" => {
                    // Wallpaper Engine's defaults and direction, measured with trail particles:
                    // speeds of 100 to 250, around `forward` turned by `offset` radians.
                    let smin = init.get_f32("speedmin").unwrap_or(100.0);
                    let smax = init.get_f32("speedmax").unwrap_or(250.0).max(smin);
                    let spd = rng_exp_range(rng, smin, smax, exp);
                    let fwd = init.get_vec3("forward").unwrap_or([0.0, 1.0, 0.0]);
                    let fwd_len = (fwd[0] * fwd[0] + fwd[1] * fwd[1]).sqrt();
                    let base_ang = if fwd_len > 1e-4 {
                        fwd[1].atan2(fwd[0])
                    } else {
                        std::f32::consts::FRAC_PI_2
                    } + init.get_f32("offset").unwrap_or(0.0);
                    let scale = init.get_f32("scale").unwrap_or(1.0);
                    let ang = if scale.abs() <= 1e-4 {
                        base_ang
                    } else {
                        let timescale = init.get_f32("timescale").unwrap_or(1.0);
                        let pmin = init.get_f32("phasemin").unwrap_or(0.0);
                        let pmax = init.get_f32("phasemax").unwrap_or(pmin);
                        let phase = if (pmax - pmin).abs() > 1e-5 {
                            rng.range(pmin, pmax)
                        } else {
                            pmin
                        };
                        base_ang + velocity_turn(sim_time * timescale, phase) * scale
                    };
                    vel[0] += ang.cos() * spd;
                    vel[1] += ang.sin() * spd;
                }
                "rotationrandom" => {
                    let lo = init.get_vec3("min").map_or(0.0, |v| v[2]);
                    let hi = init.get_vec3("max").map_or(TAU, |v| v[2]);
                    rot_z = rng_exp_range(rng, lo, hi, exp);
                }
                "angularvelocityrandom" => {
                    let v0 = init.get_vec3("min").map_or(0.0, |v| v[2]);
                    let v1 = init.get_vec3("max").map_or(v0, |v| v[2]);
                    ang_vel_z = rng_exp_range(rng, v0, v1, exp);
                }
                _ => {}
            }
        }

        if let Some(ov_c) = self.color_override {
            // Preserve the preset's relative brightness (e.g. dimmed `magic_charge_rays` at ~0.55)
            // while replacing the hue with `instanceoverride.colorn`.
            let base_peak = color[0].max(color[1]).max(color[2]).clamp(0.0, 1.0);
            color = [
                ov_c[0] * base_peak,
                ov_c[1] * base_peak,
                ov_c[2] * base_peak,
            ];
        }
        lifetime = (lifetime * self.lifetime_mult).max(0.05);
        size = (size * self.size_mult).max(1e-4);

        let seed = rng.f01();
        let frame_seed = rng.next_u64() as usize;
        LiveParticle {
            pos,
            vel,
            rot_z,
            ang_vel_z,
            base_size: size,
            size,
            base_alpha: alpha,
            alpha,
            base_color: color,
            color,
            age: 0.0,
            lifetime,
            seed,
            frame_seed,
            orbit: None,
            share: (frame_seed % 1009) as f32 / 1009.0,
        }
    }
}

/// Where a vortex pushes a particle, and the distance that its speed depends on. `axis` has length 1.
///
/// Seen in Wallpaper Engine: it goes clockwise when the axis points at the viewer. With an infinite
/// axis everything is measured from the axis. Without it, from the center, and what is close to the
/// axis gets less push.
fn vortex_push(to_particle: [f32; 3], axis: [f32; 3], infinite_axis: bool) -> ([f32; 3], f32) {
    let along = dot3(to_particle, axis);
    let radial: [f32; 3] = std::array::from_fn(|i| to_particle[i] - axis[i] * along);
    let distance = length3(if infinite_axis { radial } else { to_particle });
    (
        cross3(radial, axis).map(|c| c / distance.max(1.0)),
        distance,
    )
}

/// Opacity that `alphafade` gives at `u`, from 0 when the particle is born to 1 when it dies.
fn fade(u: f32, fade_in: f32, fade_out: f32) -> f32 {
    // If it starts to go before it has come in, Wallpaper Engine flickers in between, around 1.25.
    // Fading both ways at once made it a third as bright.
    if fade_in > fade_out && u >= fade_out && u <= fade_in {
        return 1.25;
    }
    let mut opacity = 1.0;
    if fade_in > 1e-4 && u < fade_in {
        opacity *= (u / fade_in).clamp(0.0, 1.0);
    }
    if fade_out < 1.0 - 1e-4 && u > fade_out {
        opacity *= ((1.0 - u) / (1.0 - fade_out)).clamp(0.0, 1.0);
    }
    opacity
}

/// Position from 0 to 1 of the particle number `index` in a line of `count` places. Mirrored it goes
/// there and back; repeated, the last place is the first of the next round.
fn sequence_position(index: u64, count: u64, mirror: bool) -> f32 {
    let last = count.saturating_sub(1).max(1);
    let place = if mirror {
        let step = index % (2 * last);
        step.min(2 * last - step)
    } else {
        index % last
    };
    place as f32 / last as f32
}

/// `value` on the side that the `sign` of an emitter asks for; 0 leaves it as it is.
fn on_side(value: f32, sign: f32) -> f32 {
    if sign == 0.0 {
        value
    } else {
        value.abs() * sign.signum()
    }
}

/// Puts `pos` back at `distance` from `center`, in the direction it has now.
fn keep_distance(pos: &mut [f32; 3], center: [f32; 3], distance: f32) {
    let from_center: [f32; 3] = std::array::from_fn(|i| pos[i] - center[i]);
    let now = length3(from_center);
    if now > 1e-3 {
        *pos = std::array::from_fn(|i| center[i] + from_center[i] * distance / now);
    }
}

/// Angle that `turbulentvelocityrandom` turns its direction by at `time` (with a `scale` of 1).
/// It changes with time, so that particles born one after another draw a curling line. Measured in
/// Wallpaper Engine: up to about a quarter turn to each side, around once a second.
fn velocity_turn(time: f32, phase: f32) -> f32 {
    let t = time + phase;
    ((t * 5.2).sin() * 0.85 + (t * 8.9 + 1.3).sin() * 0.15) * std::f32::consts::FRAC_PI_2
}

/// How many times its size a `spritetrail` particle is long, as Wallpaper Engine's shader has it.
/// A particle that does not move has no direction to stretch along and is not drawn at all: there
/// is no shortest length unless the wallpaper gives one.
fn trail_stretch(speed: f32, length: f32, min_length: f32, max_length: f32) -> Option<f32> {
    if speed <= 1e-6 {
        return None;
    }
    Some((speed * length).min(max_length).max(min_length))
}

/// How far in front of the middle of an orthographic scene is the eye that strokes turn to: in
/// Wallpaper Engine one that is 1000 units away from the middle keeps 89 % of its width.
const TRAIL_ORTHO_EYE_Z: f32 = 2000.0;

/// Part of its width that a stroke shows on screen, as it turns its flat side to the eye. Those away
/// from the middle look thinner, and more so the ones that go into the scene.
fn trail_width(model: &[f32; 16], eye: [f32; 3], pos: [f32; 3], vel: [f32; 3]) -> f32 {
    let turn = |v: [f32; 3]| -> [f32; 3] {
        std::array::from_fn(|i| model[i] * v[0] + model[4 + i] * v[1] + model[8 + i] * v[2])
    };
    let (place, vel) = (turn(pos), turn(vel));
    let to_particle: [f32; 3] = std::array::from_fn(|i| place[i] + model[12 + i] - eye[i]);
    let right = cross3(to_particle, vel);
    let sizes = length3(right) * vel[0].hypot(vel[1]);
    if sizes <= 1e-6 {
        return 1.0;
    }
    ((right[0] * vel[1] - right[1] * vel[0]) / sizes).abs()
}

fn parse_emitters(entries: &[ParticleEntry]) -> Vec<EmitterKind> {
    let mut out = Vec::new();
    for e in entries {
        let origin = e.get_vec3("origin").unwrap_or([0.0; 3]);
        let directions = e.get_vec3("directions").unwrap_or([1.0, 1.0, 0.0]);
        let dist_min = e.get_vec3("distancemin").unwrap_or([0.0; 3]);
        let dist_max = e.get_vec3("distancemax").unwrap_or([256.0, 256.0, 0.0]);
        let sign = e.get_vec3("sign").unwrap_or([0.0; 3]);
        let rate = e.get_f32("rate").unwrap_or(10.0).max(0.0);
        let instantaneous = e.get_f32("instantaneous").unwrap_or(0.0).max(0.0) as u32;
        if e.name.eq_ignore_ascii_case("boxrandom") {
            out.push(EmitterKind::BoxRandom {
                origin,
                directions,
                dist_min,
                dist_max,
                sign,
                rate,
                instantaneous,
            });
        } else {
            out.push(EmitterKind::SphereRandom {
                origin,
                directions,
                dist_min,
                dist_max,
                sign,
                rate,
                instantaneous,
            });
        }
    }
    out
}

/// Pieces that each segment of a `rope` is drawn in, along a curve through the particles.
const ROPE_STEPS: usize = 4;

/// Instances that one system can need in a frame.
fn instance_capacity(kind: RendererKind, max_count: usize) -> usize {
    let per_particle = if matches!(kind, RendererKind::Rope) {
        ROPE_STEPS
    } else {
        1
    };
    max_count.max(1) * per_particle
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

/// Point at `t` (0 to 1) of the Catmull-Rom curve from `b` to `c`, with `a` and `d` around them.
fn catmull_rom(a: [f32; 3], b: [f32; 3], c: [f32; 3], d: [f32; 3], t: f32) -> [f32; 3] {
    let (t2, t3) = (t * t, t * t * t);
    std::array::from_fn(|i| {
        0.5 * (2.0 * b[i]
            + (c[i] - a[i]) * t
            + (2.0 * a[i] - 5.0 * b[i] + 4.0 * c[i] - d[i]) * t2
            + (3.0 * b[i] - a[i] - 3.0 * c[i] + d[i]) * t3)
    })
}

/// Direction of that curve at `t`.
fn catmull_rom_direction(a: [f32; 3], b: [f32; 3], c: [f32; 3], d: [f32; 3], t: f32) -> [f32; 3] {
    std::array::from_fn(|i| {
        0.5 * ((c[i] - a[i])
            + 2.0 * (2.0 * a[i] - 5.0 * b[i] + 4.0 * c[i] - d[i]) * t
            + 3.0 * (3.0 * b[i] - a[i] - 3.0 * c[i] + d[i]) * t * t)
    })
}

fn parse_renderer(entries: &[ParticleEntry]) -> RendererKind {
    for r in entries {
        if r.name.eq_ignore_ascii_case("spritetrail") {
            let length = r.get_f32("length").unwrap_or(0.05).max(0.0001);
            let min_length = r.get_f32("minlength").unwrap_or(0.0).max(0.0);
            // Wallpaper Engine's defaults, measured with particles of known speed.
            let max_length = r.get_f32("maxlength").unwrap_or(10.0).max(0.0);
            return RendererKind::SpriteTrail {
                length,
                min_length,
                max_length,
            };
        }
        if r.name.eq_ignore_ascii_case("rope") {
            return RendererKind::Rope;
        }
        if r.name.eq_ignore_ascii_case("ropetrail") {
            let length = r.get_f32("length").unwrap_or(0.5).max(0.01);
            let min_length = r.get_f32("minlength").unwrap_or(0.0).max(0.0);
            let max_length = r.get_f32("maxlength").unwrap_or(256.0).max(1.0);
            return RendererKind::RopeTrail {
                length,
                min_length,
                max_length,
            };
        }
    }
    RendererKind::Sprite
}

fn sprite_frame_to_uv_rect(frame: &TexSpriteFrame, tex_w: f32, tex_h: f32) -> [f32; 4] {
    let u0 = (frame.x / tex_w).clamp(0.0, 1.0);
    let v0 = (frame.y / tex_h).clamp(0.0, 1.0);
    let w = (frame.width.abs().max(frame.width_y.abs()) / tex_w).clamp(1e-4, 1.0);
    let h = (frame.height.abs().max(frame.height_x.abs()) / tex_h).clamp(1e-4, 1.0);
    [u0, v0, (u0 + w).min(1.0), (v0 + h).min(1.0)]
}

fn particle_blend_state(blending: Option<&str>) -> wgpu::BlendState {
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
                src_factor: wgpu::BlendFactor::Zero,
                dst_factor: wgpu::BlendFactor::One,
                operation: wgpu::BlendOperation::Add,
            },
        },
        "screen" => wgpu::BlendState {
            color: wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::One,
                dst_factor: wgpu::BlendFactor::OneMinusSrc,
                operation: wgpu::BlendOperation::Add,
            },
            alpha: wgpu::BlendComponent::OVER,
        },
        _ => wgpu::BlendState::ALPHA_BLENDING,
    }
}

fn effective_particle_max_count(base_max: f32, density: f32) -> usize {
    ((base_max * density).floor() as usize).clamp(1, 4096)
}

fn rng_exp_range(rng: &mut FastRng, lo: f32, hi: f32, exponent: f32) -> f32 {
    let u = rng.f01().powf(exponent);
    lo + (hi - lo) * u
}

fn hsv_to_rgb(h: f32, s: f32, v: f32) -> [f32; 3] {
    let h6 = h.rem_euclid(1.0) * 6.0;
    let c = v * s;
    let x = c * (1.0 - ((h6 % 2.0) - 1.0).abs());
    let m = v - c;
    let (r, g, b) = if h6 < 1.0 {
        (c, x, 0.0)
    } else if h6 < 2.0 {
        (x, c, 0.0)
    } else if h6 < 3.0 {
        (0.0, c, x)
    } else if h6 < 4.0 {
        (0.0, x, c)
    } else if h6 < 5.0 {
        (x, 0.0, c)
    } else {
        (c, 0.0, x)
    };
    [r + m, g + m, b + m]
}

fn mat4_mul(a: [f32; 16], b: [f32; 16]) -> [f32; 16] {
    let mut out = [0.0f32; 16];
    for col in 0..4 {
        for row in 0..4 {
            out[col * 4 + row] = a[row] * b[col * 4]
                + a[4 + row] * b[col * 4 + 1]
                + a[8 + row] * b[col * 4 + 2]
                + a[12 + row] * b[col * 4 + 3];
        }
    }
    out
}

fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn length3(v: [f32; 3]) -> f32 {
    dot3(v, v).sqrt()
}

fn cross3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

/// Reads `controlpoint0..7` from a scene object's `instanceoverride`: where the object moves its
/// control points, in place of the offsets of the particle system.
fn parse_control_point_positions(
    instance_override: Option<&serde_json::Value>,
) -> Vec<(u32, [f32; 3])> {
    let Some(map) = instance_override.and_then(serde_json::Value::as_object) else {
        return Vec::new();
    };
    (0..8u32)
        .filter_map(|id| {
            let raw = map.get(&format!("controlpoint{id}"))?;
            let at = raw.get("value").unwrap_or(raw).as_str()?;
            Some((id, parse_vec3_str(at)?))
        })
        .collect()
}

/// Reads `controlpointangle0..7` from a scene object's `instanceoverride`.
fn parse_control_point_angles(
    instance_override: Option<&serde_json::Value>,
) -> Vec<(u32, [f32; 3], Option<TimelineTrack>)> {
    let Some(map) = instance_override.and_then(serde_json::Value::as_object) else {
        return Vec::new();
    };
    (0..8u32)
        .filter_map(|id| {
            let raw = map.get(&format!("controlpointangle{id}"))?;
            let base = raw
                .get("value")
                .unwrap_or(raw)
                .as_str()
                .and_then(parse_vec3_str)?;
            let track = raw
                .get("animation")
                .and_then(TimelineTrack::from_animation_json);
            Some((id, base, track))
        })
        .collect()
}

fn mat4_trs(origin: [f32; 3], angles: [f32; 3], scale: [f32; 3]) -> [f32; 16] {
    let (sx, cx) = angles[0].sin_cos();
    let (sy, cy) = angles[1].sin_cos();
    let (sz, cz) = angles[2].sin_cos();
    // Standard column-major T * Rz * Ry * Rx * S.
    let r00 = cz * cy;
    let r10 = sz * cy;
    let r20 = -sy;
    let r01 = cz * sy * sx - sz * cx;
    let r11 = sz * sy * sx + cz * cx;
    let r21 = cy * sx;
    let r02 = cz * sy * cx + sz * sx;
    let r12 = sz * sy * cx - cz * sx;
    let r22 = cy * cx;
    [
        r00 * scale[0],
        r10 * scale[0],
        r20 * scale[0],
        0.0,
        r01 * scale[1],
        r11 * scale[1],
        r21 * scale[1],
        0.0,
        r02 * scale[2],
        r12 * scale[2],
        r22 * scale[2],
        0.0,
        origin[0],
        origin[1],
        origin[2],
        1.0,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_parsed_operator_answers_like_the_preset_entry() {
        let entry: ParticleEntry = serde_json::from_str(
            r#"{"id": 3, "name": "movement", "gravity": "0 -9.5 0", "drag": "0.25", "speed": 4,
                "startvalue": "255 128 0", "behavior": "delete", "broken": "1 x", "flag": true,
                "none": null}"#,
        )
        .expect("entry");
        let operator = ParticleOperator::new(&entry);
        assert_eq!(operator.name, entry.name);
        assert_eq!(operator.get_vec3("gravity"), Some([0.0, -9.5, 0.0]));
        assert_eq!(operator.get_str("behavior"), Some("delete"));
        for key in entry.params.keys().map(String::as_str).chain(["missing"]) {
            assert_eq!(operator.get_f32(key), entry.get_f32(key), "{key}");
            assert_eq!(operator.get_vec3(key), entry.get_vec3(key), "{key}");
            assert_eq!(
                operator.get_color_rgb(key),
                entry.get_color_rgb(key),
                "{key}"
            );
            assert_eq!(operator.get_str(key), entry.get_str(key), "{key}");
        }
    }

    #[test]
    fn particles_take_their_places_in_line_as_in_wallpaper_engine() {
        let places = |mirror| -> Vec<f32> {
            (0..12)
                .map(|i| (sequence_position(i, 6, mirror) * 10.0).round())
                .collect()
        };
        let there_and_back = [0., 2., 4., 6., 8., 10., 8., 6., 4., 2., 0., 2.];
        assert_eq!(places(true), there_and_back);
        assert_eq!(
            places(false),
            [0., 2., 4., 6., 8., 0., 2., 4., 6., 8., 0., 2.]
        );
        assert_eq!(sequence_position(7, 1, true), 1.0);
        assert_eq!(sequence_position(7, 0, false), 0.0);
    }

    #[test]
    fn a_vortex_turns_clockwise_and_pushes_less_near_its_axis() {
        let near = |a: [f32; 3], b: [f32; 3]| a.iter().zip(b).all(|(a, b)| (a - b).abs() < 1e-4);
        let right = [250.0, 0.0, 0.0];
        for infinite in [false, true] {
            let (push, distance) = vortex_push(right, [0.0, 0.0, 1.0], infinite);
            assert!(near(push, [0.0, -1.0, 0.0]) && (distance - 250.0).abs() < 1e-3);
        }
        // Measured with this axis: 60 % of the push, or all of it with an infinite axis.
        let leaning = [0.8, 0.0, 0.6];
        assert!(near(vortex_push(right, leaning, false).0, [0.0, -0.6, 0.0]));
        assert!(near(vortex_push(right, leaning, true).0, [0.0, -1.0, 0.0]));
    }

    #[test]
    fn a_stroke_turns_its_flat_side_to_the_eye() {
        let model = mat4_trs([1920.0, 1080.0, 0.0], [0.0; 3], [5.0; 3]);
        let eye = [1920.0, 1080.0, TRAIL_ORTHO_EYE_Z];
        let width = |pos, vel| trail_width(&model, eye, pos, vel);
        let right = [60.0, 0.0, 0.0];
        assert!((width([0.0; 3], right) - 1.0).abs() < 1e-4);
        // Measured: 12.8 pixels in the middle and 11.4 at 1000 units from it.
        assert!((width([0.0, 200.0, 0.0], right) - 11.4 / 12.8).abs() < 0.01);
        // Moving away from the middle it is flat, wherever it is.
        assert!((width([200.0, 0.0, 0.0], right) - 1.0).abs() < 1e-4);
    }

    #[test]
    fn the_fade_goes_in_and_out() {
        assert!((fade(0.35, 0.7, 0.7) - 0.5).abs() < 1e-6);
        assert!((fade(0.85, 0.7, 0.7) - 0.5).abs() < 1e-6);
        assert_eq!(fade(0.3, 0.1, 0.5), 1.0);
        assert!((fade(0.05, 0.6, 0.1) - 0.05 / 0.6).abs() < 1e-6);
        assert!(
            fade(0.4, 0.6, 0.1) >= 1.0,
            "both at once is not a dim particle"
        );
    }

    #[test]
    fn an_emitter_can_use_one_side_only() {
        assert_eq!(on_side(-0.5, 0.0), -0.5);
        assert_eq!(on_side(-0.5, 1.0), 0.5);
        assert_eq!(on_side(0.5, -1.0), -0.5);
    }

    #[test]
    fn a_fast_orbit_does_not_drift() {
        let mut pos = [200.0, 0.0, 0.0];
        let mut speed = [0.0, 2500.0, 0.0];
        for _ in 0..120 {
            pos = std::array::from_fn(|i| pos[i] + speed[i] / 30.0);
            keep_distance(&mut pos, [0.0; 3], 200.0);
            speed = [-pos[1] * 12.5, pos[0] * 12.5, 0.0];
        }
        assert!((length3(pos) - 200.0).abs() < 0.01, "{pos:?}");
    }

    #[test]
    fn a_rope_curves_through_its_particles() {
        let (a, b, c, d) = ([0.0; 3], [1.0, 0.0, 0.0], [2.0, 1.0, 0.0], [3.0, 1.0, 0.0]);
        assert_eq!(catmull_rom(a, b, c, d, 0.0), b);
        assert_eq!(catmull_rom(a, b, c, d, 1.0), c);
        // The pieces on both sides of a particle leave it in the same direction.
        let e = [4.0, 0.0, 0.0];
        assert_eq!(
            catmull_rom_direction(a, b, c, d, 1.0),
            catmull_rom_direction(b, c, d, e, 0.0)
        );
        // Between them it bends towards where the neighbours lead.
        let quarter = catmull_rom(a, b, c, d, 0.25);
        assert!(quarter[1] < 0.25 && quarter[0] > 1.0);
        assert_eq!(instance_capacity(RendererKind::Rope, 10), 10 * ROPE_STEPS);
        assert_eq!(instance_capacity(RendererKind::Sprite, 0), 1);
    }

    #[test]
    fn the_initial_direction_swings_within_a_quarter_turn() {
        let turns: Vec<f32> = (0..200)
            .map(|i| velocity_turn(i as f32 * 0.02, 0.0))
            .collect();
        let (low, high) = turns
            .iter()
            .fold((0.0f32, 0.0f32), |(l, h), &t| (l.min(t), h.max(t)));
        assert!(low < -1.2 && high > 1.2, "{low} {high}");
        assert!(low >= -std::f32::consts::FRAC_PI_2 && high <= std::f32::consts::FRAC_PI_2);
    }

    #[test]
    fn a_trail_is_as_long_as_its_speed_says() {
        assert_eq!(trail_stretch(0.0, 0.007, 1.0, 10.0), None);
        assert_eq!(trail_stretch(10.0, 0.007, 0.0, 10.0), Some(10.0 * 0.007));
        assert_eq!(trail_stretch(10.0, 0.007, 0.5, 10.0), Some(0.5));
        assert_eq!(trail_stretch(3000.0, 0.007, 0.0, 10.0), Some(10.0));
    }

    #[test]
    fn hsv_to_rgb_and_exp_range_produce_expected_distributions() {
        let red = hsv_to_rgb(0.0, 1.0, 1.0);
        assert!((red[0] - 1.0).abs() < 1e-5 && red[1].abs() < 1e-5 && red[2].abs() < 1e-5);
        let cyan = hsv_to_rgb(0.5, 1.0, 1.0);
        assert!(
            cyan[0].abs() < 1e-5 && (cyan[1] - 1.0).abs() < 1e-5 && (cyan[2] - 1.0).abs() < 1e-5
        );

        let mut rng = FastRng::new(42);
        let mut sum_exp5 = 0.0f32;
        for _ in 0..1000 {
            sum_exp5 += rng_exp_range(&mut rng, 50.0, 450.0, 5.0);
        }
        let avg = sum_exp5 / 1000.0;
        // E[50 + 400 * U^5] = 50 + 400/6 = 116.7 (much smaller than uniform 250.0).
        assert!(
            avg > 90.0 && avg < 150.0,
            "expected skewed avg ~117, got {avg}"
        );

        assert_eq!(effective_particle_max_count(500.0, 1.0), 500);
        assert_eq!(effective_particle_max_count(500.0, 0.5), 250);
        // The density setting must not empty a 1-particle system.
        assert_eq!(effective_particle_max_count(1.0, 0.5), 1);
    }

    #[test]
    fn parses_rope_and_ropetrail_renderers_distinctly() {
        let rope_entry: ParticleEntry = serde_json::from_str(r#"{"name":"rope"}"#).unwrap();
        assert!(matches!(parse_renderer(&[rope_entry]), RendererKind::Rope));

        let entry: ParticleEntry =
            serde_json::from_str(r#"{"name":"ropetrail","length":0.5}"#).unwrap();
        match parse_renderer(&[entry]) {
            RendererKind::RopeTrail {
                length,
                min_length,
                max_length,
            } => {
                assert!((length - 0.5).abs() < 1e-5);
                assert!(min_length >= 0.0);
                assert!(max_length >= 1.0);
            }
            other => panic!("expected RopeTrail, got {other:?}"),
        }
    }
}
