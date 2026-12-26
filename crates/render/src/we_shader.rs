//! Clean-room Wallpaper Engine shader dialect -> GLSL 450 -> `naga` IR -> WGSL translator.
//!
//! Translates WE's GLSL/HLSL hybrid (`#include`, `// [COMBO]`, `CAST2/3/4`, `mul()`,
//! `texSample2D`, `attribute`, `varying`, `gl_FragColor`, standalone `uniform`s)
//! into strict Vulkan GLSL 450 and validates + emits WGSL via `naga`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::path::PathBuf;
use std::sync::OnceLock;

use naga::back::wgsl;
use naga::front::glsl::{self, Frontend};
use naga::valid::{Capabilities, ValidationFlags, Validator};
use serde::{Deserialize, Serialize};

/// Bump whenever `we_shader.rs` translation/reflection semantics change so stale disk entries invalidate.
const SHADER_CACHE_VERSION: &str = "v4";

/// wgpu passes the module label to DXC as a source filename. Non-ASCII names
/// can fail to compile, so escape them here and keep the original scene names.
pub(crate) fn shader_module_label(prefix: &str, name: &str) -> String {
    if name.is_ascii() {
        format!("{prefix}-{name}")
    } else {
        format!("{prefix}-{}", name.escape_default())
    }
}

/// Shader pipeline stage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WeShaderStage {
    /// Vertex shader (`.vert`).
    Vertex,
    /// Fragment shader (`.frag`).
    Fragment,
}

/// Extracted metadata for a non-sampler uniform hoisted into `layout(std140, binding = 0)`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReflectedUniform {
    /// Uniform identifier (e.g. `g_ModelViewProjectionMatrix`, `g_Time`, `g_Brightness`).
    pub name: String,
    /// GLSL type string (e.g. `mat4`, `vec4`, `float`).
    pub glsl_type: String,
    /// Optional array suffix (e.g. `[4]`).
    pub array_suffix: Option<String>,
    /// Exact byte offset inside the `std140` uniform buffer (reflected from `naga` IR).
    pub offset: u32,
    /// Exact byte size of this member (reflected from `naga` IR).
    pub size: u32,
    /// Optional `"material"` key from trailing WE JSON comment (`// {"material":"raylength",...}`).
    pub material_key: Option<String>,
    /// Optional `"default"` value from trailing WE JSON comment (`// {"default":0.4}`).
    pub default_value: Option<serde_json::Value>,
}

/// Extracted metadata for a `sampler2D`/`samplerCube` split into `(texture, sampler)` bindings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReflectedSampler {
    /// Sampler identifier (e.g. `g_Texture0`).
    pub name: String,
    /// Bind group (`set`) index (`0` for vertex, `1` for fragment).
    pub group: u32,
    /// Binding index for `texture2D`/`textureCube`.
    pub texture_binding: u32,
    /// Binding index for `sampler`.
    pub sampler_binding: u32,
    /// Whether this binding is a cubemap (`samplerCube`).
    pub is_cube: bool,
    /// Optional `"default"` texture path from trailing WE JSON comment (e.g. `"util/noise"`).
    pub default_texture: Option<String>,
    /// Optional `"combo"` macro activated when this texture slot is bound (e.g. `"MASK"`).
    pub combo_name: Option<String>,
}

/// Lightweight sampler annotation discovered before full preprocessing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SamplerAnnotation {
    /// Sampler slot index (`0` for `g_Texture0`, `1` for `g_Texture1`, ...).
    pub slot: usize,
    /// Optional `"combo"` macro name (e.g. `"MASK"`).
    pub combo_name: Option<String>,
    /// Optional `"default"` texture path (e.g. `"util/noise"`, `"util/clouds_256"`).
    pub default_texture: Option<String>,
    /// `"components"`: macro of each channel of a packed mask (metallic, roughness, ...).
    pub component_combos: Vec<Option<String>>,
    /// `"require"`: macros that must have these values for the slot to count.
    pub require: Vec<(String, i64)>,
    /// `"requireany"`: one match in `require` is enough.
    pub require_any: bool,
}

impl SamplerAnnotation {
    /// Whether the slot applies with these macros.
    #[must_use]
    pub fn is_enabled(&self, combos: &BTreeMap<String, i64>) -> bool {
        let mut checks = self
            .require
            .iter()
            .map(|(name, value)| combos.get(name).copied().unwrap_or(0) == *value);
        if self.require.is_empty() {
            true
        } else if self.require_any {
            checks.any(|ok| ok)
        } else {
            checks.all(|ok| ok)
        }
    }
}

/// Scans vertex + fragment WE shader sources for `uniform sampler2D g_TextureN; // { ... }`
/// annotations so callers can resolve default textures and texture-driven combo toggles
/// (such as `MASK=1` when slot 1 is bound) before translation.
#[must_use]
pub fn extract_sampler_annotations(vert_source: &str, frag_source: &str) -> Vec<SamplerAnnotation> {
    let mut by_slot: BTreeMap<usize, SamplerAnnotation> = BTreeMap::new();
    for src in [vert_source, frag_source] {
        for raw_line in src.lines() {
            let code_only = strip_line_comment(raw_line).trim();
            if let Some(rest) = code_only.strip_prefix("uniform ")
                && let Some((ty, name, _)) = parse_simple_decl(rest)
                && matches!(
                    ty.as_str(),
                    "sampler2D" | "samplerCube" | "sampler2DBackBuffer" | "sampler2DComparison"
                )
                && let Some(slot) = name
                    .strip_prefix("g_Texture")
                    .and_then(|s| s.parse::<usize>().ok())
            {
                let meta = parse_inline_json_comment(raw_line);
                let combo_name = meta
                    .as_ref()
                    .and_then(|v| v.get("combo"))
                    .and_then(|v| v.as_str())
                    .map(ToString::to_string);
                let default_texture = meta
                    .as_ref()
                    .and_then(|v| v.get("default"))
                    .and_then(|v| v.as_str())
                    .map(ToString::to_string);
                let entry = by_slot.entry(slot).or_insert_with(|| SamplerAnnotation {
                    slot,
                    combo_name: None,
                    default_texture: None,
                    component_combos: Vec::new(),
                    require: Vec::new(),
                    require_any: false,
                });
                if let Some(meta) = &meta {
                    if let Some(list) = meta.get("components").and_then(|v| v.as_array()) {
                        entry.component_combos = list
                            .iter()
                            .map(|c| c.get("combo").and_then(|v| v.as_str()).map(Into::into))
                            .collect();
                    }
                    if let Some(map) = meta.get("require").and_then(|v| v.as_object()) {
                        entry.require = map
                            .iter()
                            .filter_map(|(k, v)| Some((k.clone(), v.as_i64()?)))
                            .collect();
                    }
                    if let Some(any) = meta.get("requireany").and_then(|v| v.as_bool()) {
                        entry.require_any = any;
                    }
                }
                if entry.combo_name.is_none() {
                    entry.combo_name = combo_name;
                }
                if entry.default_texture.is_none() {
                    entry.default_texture = default_texture;
                }
            }
        }
    }
    by_slot.into_values().collect()
}

/// Successfully translated and `naga`-validated shader output.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TranslatedShader {
    /// Generated GLSL 450 source fed into `naga` (omitted from disk cache for compactness).
    #[serde(default, skip_serializing)]
    pub glsl_450: String,
    /// Validated WGSL output ready for `wgpu::ShaderSource::Wgsl`.
    pub wgsl: String,
    /// Bind group index (`0` for vertex, `1` for fragment).
    pub bind_group: u32,
    /// Non-sampler uniforms packed in binding 0 (`_WeUniforms`).
    pub uniforms: Vec<ReflectedUniform>,
    /// Total byte span of the `std140` uniform buffer (`0` if `uniforms` is empty).
    pub uniform_buffer_size: u32,
    /// Split `texture2D`/`sampler` bindings.
    pub samplers: Vec<ReflectedSampler>,
    /// Extracted `// [COMBO]` defaults.
    pub discovered_combos: BTreeMap<String, i64>,
    /// Assigned inter-stage `@location(N)` map for `varying`s (pass VS map into FS).
    pub varying_locations: BTreeMap<String, u32>,
    /// Declared GLSL type for each `varying` (used to adapt VS `vec4` -> FS `vec2`/`vec3` mismatches).
    pub varying_types: BTreeMap<String, String>,
    /// Assigned vertex input `@location(N)` map for `attribute`s (vertex stage only).
    pub attribute_locations: BTreeMap<String, u32>,
}

/// Error returned during WE shader translation or `naga` validation.
#[derive(Debug)]
pub enum ShaderTranslateError {
    /// Failed to resolve an `#include` file.
    MissingInclude(String),
    /// `naga` GLSL 450 parser error.
    GlslParse {
        /// Human-readable error message.
        message: String,
        /// Generated GLSL 450 (for diagnostics).
        glsl_450: String,
    },
    /// `naga` IR validation error.
    NagaValidate {
        /// Validation error string.
        message: String,
        /// Generated GLSL 450.
        glsl_450: String,
    },
    /// `naga` WGSL codegen error.
    WgslEmit(String),
}

impl fmt::Display for ShaderTranslateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingInclude(inc) => write!(f, "Missing shader #include `{inc}`"),
            Self::GlslParse { message, .. } => write!(f, "GLSL parse error: {message}"),
            Self::NagaValidate { message, .. } => write!(f, "naga validation error: {message}"),
            Self::WgslEmit(msg) => write!(f, "WGSL emit error: {msg}"),
        }
    }
}

impl std::error::Error for ShaderTranslateError {}

/// Translates a Wallpaper Engine shader source string into validated WGSL via `naga`.
///
/// `include_resolver` resolves `#include "foo.h"` paths against scene `.pkg` + local WE `assets/shaders/`.
pub fn translate_we_shader<F>(
    source: &str,
    stage: WeShaderStage,
    combos: &BTreeMap<String, i64>,
    varying_locations: Option<&BTreeMap<String, u32>>,
    include_resolver: F,
) -> Result<TranslatedShader, ShaderTranslateError>
where
    F: Fn(&str) -> Option<String>,
{
    translate_we_shader_with_vs_types(
        source,
        stage,
        combos,
        varying_locations,
        None,
        include_resolver,
    )
}

fn translate_we_shader_with_vs_types<F>(
    source: &str,
    stage: WeShaderStage,
    combos: &BTreeMap<String, i64>,
    varying_locations: Option<&BTreeMap<String, u32>>,
    vs_varying_types: Option<&BTreeMap<String, String>>,
    include_resolver: F,
) -> Result<TranslatedShader, ShaderTranslateError>
where
    F: Fn(&str) -> Option<String>,
{
    // 1. Expand `#include` directives recursively & collect `// [COMBO]` default macros.
    let mut visited = HashSet::new();
    let expanded = expand_includes(source, &include_resolver, &mut visited, 0)?;

    // Fast path: check disk-backed translated WGSL + reflection cache (bypassed in unit tests
    // and when `FRAME_DISABLE_SHADER_CACHE=1` is set).
    let cache_path = shader_cache_file_path(
        stage,
        &expanded,
        combos,
        varying_locations,
        vs_varying_types,
    );
    if let Some(ref path) = cache_path
        && let Ok(bytes) = std::fs::read(path)
        && let Ok(cached) = serde_json::from_slice::<TranslatedShader>(&bytes)
    {
        return Ok(cached);
    }

    let discovered_combos = extract_combo_defaults(&expanded);
    let mut defines: HashMap<String, i64> = HashMap::new();
    defines.insert("GLSL".to_string(), 1);
    defines.insert("HLSL".to_string(), 0);
    defines.insert("HIGHPRECISION".to_string(), 1);
    for (k, v) in &discovered_combos {
        defines.insert(k.clone(), *v);
    }
    for (k, v) in combos {
        defines.insert(k.clone(), *v);
    }

    // 2. Evaluate `#if` / `#ifdef` / `#ifndef` / `#elif` / `#else` / `#endif` conditionals
    //    so only active declarations get rewritten into UBOs / inputs / outputs.
    let active_src = preprocess_conditionals(&expanded, &mut defines);

    // 3. Rewrite legacy WE declarations (`uniform`, `attribute`, `varying`, `gl_FragColor`)
    //    into Vulkan GLSL 450 layout qualifiers.
    let bind_group = match stage {
        WeShaderStage::Vertex => 0,
        WeShaderStage::Fragment => 1,
    };
    let rewritten = rewrite_to_glsl_450(
        &active_src,
        stage,
        bind_group,
        varying_locations,
        vs_varying_types,
        &discovered_combos,
        combos,
    );
    let glsl_450 = rewritten.glsl;
    let mut uniforms = rewritten.uniforms;
    let samplers = rewritten.samplers;
    let final_varyings = rewritten.varying_locations;
    let final_varying_types = rewritten.varying_types;
    let attribute_locations = rewritten.attribute_locations;

    // 4. Parse GLSL 450 -> naga IR -> validate -> emit WGSL.
    let naga_stage = match stage {
        WeShaderStage::Vertex => naga::ShaderStage::Vertex,
        WeShaderStage::Fragment => naga::ShaderStage::Fragment,
    };
    let (glsl_450, module, info) = match parse_and_validate(naga_stage, &glsl_450) {
        Ok((module, info)) => (glsl_450, module, info),
        // Workshop effects lean on HLSL implicit conversions that GLSL rejects: spell them out
        // and retry, keeping the original diagnostics if that does not help either.
        Err(err) => {
            let retry = crate::hlsl_implicit::legalize(&glsl_450).and_then(|fixed| {
                parse_and_validate(naga_stage, &fixed)
                    .map(|(module, info)| (fixed, module, info))
                    .map_err(|e| e.to_string())
            });
            match retry {
                Ok(fixed) => fixed,
                Err(why) => {
                    tracing::debug!("HLSL implicit-conversion retry failed: {why}");
                    return Err(err);
                }
            }
        }
    };

    // Extract exact std140 offsets and total uniform buffer span directly from naga IR.
    let uniform_buffer_size = reflect_ubo_layout(&module, &mut uniforms);

    let raw_wgsl = wgsl::write_string(&module, &info, wgsl::WriterFlags::empty())
        .map_err(|e| ShaderTranslateError::WgslEmit(e.to_string()))?;
    let wgsl = patch_wgsl_uniform_scalar_arrays(&raw_wgsl, &uniforms);

    let translated = TranslatedShader {
        glsl_450,
        wgsl,
        bind_group,
        uniforms,
        uniform_buffer_size,
        samplers,
        discovered_combos,
        varying_locations: final_varyings,
        varying_types: final_varying_types,
        attribute_locations,
    };
    if let Some(ref path) = cache_path
        && let Some(parent) = path.parent()
        && std::fs::create_dir_all(parent).is_ok()
        && let Ok(json) = serde_json::to_vec(&translated)
    {
        let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
        if std::fs::write(&tmp, &json).is_ok() {
            let _ = std::fs::rename(&tmp, path);
        }
    }
    Ok(translated)
}

fn parse_and_validate(
    stage: naga::ShaderStage,
    glsl_450: &str,
) -> Result<(naga::Module, naga::valid::ModuleInfo), ShaderTranslateError> {
    let module = Frontend::default()
        .parse(&glsl::Options::from(stage), glsl_450)
        .map_err(|errs| ShaderTranslateError::GlslParse {
            message: errs
                .errors
                .iter()
                .take(3)
                .map(|e| format!("{:?}: {}", e.meta, e.kind))
                .collect::<Vec<_>>()
                .join("; "),
            glsl_450: glsl_450.to_string(),
        })?;
    let info = Validator::new(ValidationFlags::all(), Capabilities::all())
        .validate(&module)
        .map_err(|err| ShaderTranslateError::NagaValidate {
            message: err.emit_to_string(glsl_450),
            glsl_450: glsl_450.to_string(),
        })?;
    Ok((module, info))
}

fn shader_cache_dir() -> Option<&'static PathBuf> {
    static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
    DIR.get_or_init(|| {
        if cfg!(test) || std::env::var_os("FRAME_DISABLE_SHADER_CACHE").is_some() {
            return None;
        }
        #[cfg(not(target_os = "linux"))]
        let base = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        #[cfg(target_os = "linux")]
        let base = frame_scene::linux_paths::cache_home()?;
        Some(base.join("frame-rust").join("shader-cache"))
    })
    .as_ref()
}

fn shader_cache_file_path(
    stage: WeShaderStage,
    expanded: &str,
    combos: &BTreeMap<String, i64>,
    varying_locations: Option<&BTreeMap<String, u32>>,
    vs_varying_types: Option<&BTreeMap<String, String>>,
) -> Option<PathBuf> {
    let dir = shader_cache_dir()?;
    let (h1, h2) =
        compute_shader_cache_hash(stage, expanded, combos, varying_locations, vs_varying_types);
    let prefix = match stage {
        WeShaderStage::Vertex => "vs",
        WeShaderStage::Fragment => "fs",
    };
    Some(dir.join(format!(
        "{SHADER_CACHE_VERSION}_{prefix}_{h1:016x}{h2:016x}.json"
    )))
}

fn compute_shader_cache_hash(
    stage: WeShaderStage,
    expanded: &str,
    combos: &BTreeMap<String, i64>,
    varying_locations: Option<&BTreeMap<String, u32>>,
    vs_varying_types: Option<&BTreeMap<String, String>>,
) -> (u64, u64) {
    let mut h1: u64 = 0xcbf2_9ce4_8422_2325;
    let mut h2: u64 = 0x8422_2325_cbf2_9ce4;
    let mut feed = |bytes: &[u8]| {
        for &b in bytes {
            h1 ^= u64::from(b);
            h1 = h1.wrapping_mul(0x0100_0000_01b3);
            h2 = h2.wrapping_mul(0x0000_0100_0000_01b3) ^ u64::from(b).wrapping_add(0x9e37);
        }
        h1 ^= 0xff;
        h2 ^= 0x55;
    };
    feed(SHADER_CACHE_VERSION.as_bytes());
    feed(&[match stage {
        WeShaderStage::Vertex => 1,
        WeShaderStage::Fragment => 2,
    }]);
    feed(&(expanded.len() as u64).to_le_bytes());
    feed(expanded.as_bytes());
    for (k, v) in combos {
        feed(k.as_bytes());
        feed(&v.to_le_bytes());
    }
    if let Some(vlocs) = varying_locations {
        for (k, v) in vlocs {
            feed(k.as_bytes());
            feed(&v.to_le_bytes());
        }
    }
    if let Some(vtypes) = vs_varying_types {
        for (k, v) in vtypes {
            feed(k.as_bytes());
            feed(v.as_bytes());
        }
    }
    (h1, h2)
}

/// Convenience helper that translates a vertex + fragment shader pair while aligning
/// discovered `// [COMBO]` defaults and inter-stage `varying` `@location` indices between them.
pub fn translate_we_shader_pair<F>(
    vert_source: &str,
    frag_source: &str,
    combos: &BTreeMap<String, i64>,
    include_resolver: F,
) -> Result<(TranslatedShader, TranslatedShader), ShaderTranslateError>
where
    F: Fn(&str) -> Option<String>,
{
    // Merge `// [COMBO]` defaults across both stages so VS and FS never diverge on conditional varyings.
    let mut shared_combos = extract_combo_defaults(vert_source);
    for (k, v) in extract_combo_defaults(frag_source) {
        shared_combos.entry(k).or_insert(v);
    }
    for (k, v) in combos {
        shared_combos.insert(k.clone(), *v);
    }

    let vs = translate_we_shader(
        vert_source,
        WeShaderStage::Vertex,
        &shared_combos,
        None,
        &include_resolver,
    )?;
    let fs = translate_we_shader_with_vs_types(
        frag_source,
        WeShaderStage::Fragment,
        &shared_combos,
        Some(&vs.varying_locations),
        Some(&vs.varying_types),
        &include_resolver,
    )?;
    Ok((vs, fs))
}

fn reflect_ubo_layout(module: &naga::Module, uniforms: &mut [ReflectedUniform]) -> u32 {
    if uniforms.is_empty() {
        return 0;
    }
    for (_, ty) in module.types.iter() {
        if ty.name.as_deref() == Some("_WeUniforms")
            && let naga::TypeInner::Struct { members, span } = &ty.inner
        {
            for member in members {
                if let Some(m_name) = member.name.as_deref()
                    && let Some(u) = uniforms.iter_mut().find(|u| {
                        u.name == m_name || m_name.strip_prefix("_we_ubo_") == Some(u.name.as_str())
                    })
                {
                    u.offset = member.offset;
                    u.size = module.types[member.ty].inner.size(module.to_ctx());
                }
            }
            return *span;
        }
    }
    0
}

fn expand_includes<F>(
    source: &str,
    resolver: &F,
    visited: &mut HashSet<String>,
    depth: usize,
) -> Result<String, ShaderTranslateError>
where
    F: Fn(&str) -> Option<String>,
{
    if depth > 16 {
        return Ok(String::new());
    }
    let mut out = String::with_capacity(source.len());
    for line in source.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("#include") {
            let inc = rest
                .trim()
                .trim_matches('"')
                .trim_matches('<')
                .trim_matches('>');
            if !inc.is_empty() && visited.insert(inc.to_string()) {
                let inc_src = resolver(inc)
                    .ok_or_else(|| ShaderTranslateError::MissingInclude(inc.to_string()))?;
                let expanded = expand_includes(&inc_src, resolver, visited, depth + 1)?;
                out.push_str("// --- begin include ");
                out.push_str(inc);
                out.push_str(" ---\n");
                out.push_str(&expanded);
                out.push_str("\n// --- end include ");
                out.push_str(inc);
                out.push_str(" ---\n");
            }
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    Ok(out)
}

fn extract_combo_defaults(source: &str) -> BTreeMap<String, i64> {
    let mut combos = BTreeMap::new();
    for line in source.lines() {
        if let Some(idx) = line.find("[COMBO]") {
            let after = &line[idx + "[COMBO]".len()..];
            if let Some(brace) = after.find('{')
                && let Ok(val) = serde_json::from_str::<serde_json::Value>(&after[brace..])
                && let Some(name) = val.get("combo").and_then(|v| v.as_str())
            {
                let default_val = val.get("default").and_then(|v| v.as_i64()).unwrap_or(0);
                combos.entry(name.to_string()).or_insert(default_val);
            }
        }
    }
    combos
}

struct CondFrame {
    parent_active: bool,
    branch_taken: bool,
    currently_active: bool,
}

/// Matches `#if EXPR` as well as `#if(EXPR)` / `#if!EXPR`, but not `#ifdef`.
fn strip_directive<'a>(line: &'a str, directive: &str) -> Option<&'a str> {
    line.strip_prefix(directive)
        .filter(|rest| rest.starts_with([' ', '\t', '(', '!']))
}

fn preprocess_conditionals(source: &str, defines: &mut HashMap<String, i64>) -> String {
    let mut stack: Vec<CondFrame> = Vec::new();
    let mut out = String::with_capacity(source.len());

    for line in source.lines() {
        let trimmed = line.trim();
        let active = stack.last().is_none_or(|f| f.currently_active);

        if let Some(rest) = trimmed.strip_prefix("#ifdef ") {
            let sym = rest.split_whitespace().next().unwrap_or("");
            let cond = defines.contains_key(sym);
            stack.push(CondFrame {
                parent_active: active,
                branch_taken: active && cond,
                currently_active: active && cond,
            });
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("#ifndef ") {
            let sym = rest.split_whitespace().next().unwrap_or("");
            let cond = !defines.contains_key(sym);
            stack.push(CondFrame {
                parent_active: active,
                branch_taken: active && cond,
                currently_active: active && cond,
            });
            continue;
        }
        if let Some(rest) = strip_directive(trimmed, "#if") {
            let cond = active && eval_pp_expr(rest, defines) != 0;
            stack.push(CondFrame {
                parent_active: active,
                branch_taken: cond,
                currently_active: cond,
            });
            continue;
        }
        if let Some(rest) = strip_directive(trimmed, "#elif") {
            if let Some(top) = stack.last_mut() {
                if top.parent_active && !top.branch_taken {
                    let clean_expr = rest.trim().trim_end_matches(';').trim();
                    let cond = eval_pp_expr(clean_expr, defines) != 0;
                    top.currently_active = cond;
                    if cond {
                        top.branch_taken = true;
                    }
                } else {
                    top.currently_active = false;
                }
            }
            continue;
        }
        if trimmed == "#else" || trimmed.starts_with("#else ") || trimmed.starts_with("#else/") {
            if let Some(top) = stack.last_mut() {
                top.currently_active = top.parent_active && !top.branch_taken;
                if top.currently_active {
                    top.branch_taken = true;
                }
            }
            continue;
        }
        if trimmed == "#endif" || trimmed.starts_with("#endif ") || trimmed.starts_with("#endif/") {
            let _ = stack.pop();
            continue;
        }

        if !active {
            continue;
        }

        // Track simple integer `#define NAME VALUE` for subsequent `#if` directives, while
        // still emitting `#define` into GLSL so value/function macros work in code.
        if let Some(rest) = trimmed.strip_prefix("#define ") {
            let mut parts = rest.split_whitespace();
            if let Some(name) = parts.next()
                && !name.contains('(')
            {
                let val = parts
                    .next()
                    .and_then(|s| s.parse::<i64>().ok())
                    .unwrap_or(1);
                defines.insert(name.to_string(), val);
            }
        } else if let Some(rest) = trimmed.strip_prefix("#undef ")
            && let Some(name) = rest.split_whitespace().next()
        {
            defines.remove(name);
        }

        // Expand clean-room `#require LightingV1` when lighting is active so WE 3D PBR shaders
        // (`generic4`, `generic3`) evaluate direct dynamic scene lights cleanly via `naga`.
        if let Some(req) = trimmed.strip_prefix("#require ") {
            if req.trim() == "LightingV1" && defines.get("LIGHTING").copied().unwrap_or(0) != 0 {
                out.push_str(CLEAN_ROOM_LIGHTING_V1_GLSL);
                out.push('\n');
            }
            continue;
        }

        // Drop legacy `#version`, `precision`, and `#region`/`#endregion` directives.
        if trimmed.starts_with("#version ")
            || trimmed.starts_with("precision ")
            || trimmed.starts_with("#region")
            || trimmed.starts_with("#endregion")
        {
            continue;
        }

        out.push_str(line);
        out.push('\n');
    }

    out
}

/// Clean-room direct PBR lighting helper injected when a WE shader declares `#require LightingV1`
/// with `LIGHTING=1`. Evaluates up to 4 dynamic scene lights from `g_LightsPosition` and
/// `g_LightsColorPremultiplied` (`.rgb = color * intensity * r^2`, `.w = radius`).
const CLEAN_ROOM_LIGHTING_V1_GLSL: &str = r#"
uniform vec3 g_LightsPosition[4];
uniform vec4 g_LightsColorPremultiplied[4];
#if FRAME_SHADOW_MAP
uniform mat4 g_ShadowMatrices[4];
uniform vec4 g_ShadowAtlasInfo;
uniform sampler2D g_Texture7;

float ComputeShadowFactor(int lightIdx, vec3 worldPos, vec3 normal, vec3 lightDir) {
    int mask = int(g_ShadowAtlasInfo.z + 0.5);
    if ((mask & (1 << lightIdx)) == 0) return 1.0;
    vec4 ls = mul(vec4(worldPos + normal * 0.05, 1.0), g_ShadowMatrices[lightIdx]);
    if (ls.w <= 0.0001) return 1.0;
    vec3 proj = ls.xyz / ls.w;
    vec2 uv = vec2(proj.x * 0.5 + 0.5, 0.5 - proj.y * 0.5);
    float z = proj.z;
    if (uv.x <= 0.002 || uv.x >= 0.998 || uv.y <= 0.002 || uv.y >= 0.998 || z <= 0.0 || z >= 1.0) {
        return 1.0;
    }
    vec2 tileScale = g_ShadowAtlasInfo.xy;
    vec2 tileOff = vec2(float(lightIdx & 1), float((lightIdx >> 1) & 1)) * tileScale;
    vec2 tileMin = tileOff + vec2(g_ShadowAtlasInfo.w);
    vec2 tileMax = tileOff + tileScale - vec2(g_ShadowAtlasInfo.w);
    vec2 atlasUv = clamp(tileOff + uv * tileScale, tileMin, tileMax);
    float bias = max(0.004 * (1.0 - max(dot(normal, lightDir), 0.0)), 0.001);
    vec2 texel = vec2(g_ShadowAtlasInfo.w);
    float lit = 0.0;
    for (int dy = -1; dy <= 1; ++dy) {
        for (int dx = -1; dx <= 1; ++dx) {
            vec2 sUv = clamp(atlasUv + vec2(float(dx), float(dy)) * texel, tileMin, tileMax);
            float depth = texSample2D(g_Texture7, sUv).r;
            lit += ((z - bias) <= depth) ? 1.0 : 0.0;
        }
    }
    return lit / 9.0;
}
#endif

vec3 PerformLighting_V1(vec3 worldPos, vec3 albedo, vec3 normal, vec3 viewDir, vec3 specMask, vec3 f0, float roughness, float metallic) {
    vec3 acc = vec3(0.0);
    float r = clamp(roughness, 0.05, 1.0);
    vec3 N = normalize(normal);
    vec3 V = normalize(viewDir);
    float NdotV = max(dot(N, V), 0.001);
    for (int i = 0; i < 4; ++i) {
        vec3 lightRgb = g_LightsColorPremultiplied[i].rgb;
        float lightRadius = max(g_LightsColorPremultiplied[i].w, 0.001);
        vec3 toLight = g_LightsPosition[i] - worldPos;
        float distSq = max(dot(toLight, toLight), 0.0001);
        float dist = sqrt(distSq);
        vec3 L = toLight / dist;
        float NdotL = max(dot(N, L), 0.0);
        float atten = 1.0 / (1.0 + distSq * 0.25);
        float smoothCut = clamp(1.0 - (dist / (lightRadius * 2.0)), 0.0, 1.0);
        vec3 radiance = (lightRgb / (lightRadius * lightRadius)) * (atten * smoothCut * smoothCut);
#if FRAME_SHADOW_MAP
        radiance *= ComputeShadowFactor(i, worldPos, N, L);
#endif
        vec3 H = normalize(V + L);
        float NdotH = max(dot(N, H), 0.0);
        float HdotV = max(dot(H, V), 0.0);
        float alpha = r * r;
        float alpha2 = alpha * alpha;
        float denom = NdotH * NdotH * (alpha2 - 1.0) + 1.0;
        float D = alpha2 / (3.14159265 * denom * denom + 0.0001);
        vec3 F = f0 + (vec3(1.0) - f0) * pow(clamp(1.0 - HdotV, 0.0, 1.0), 5.0);
        float k = ((r + 1.0) * (r + 1.0)) / 8.0;
        float G = (NdotV / (NdotV * (1.0 - k) + k)) * (NdotL / (NdotL * (1.0 - k) + k));
        vec3 spec = (D * G * F) / max(4.0 * NdotV * NdotL, 0.001) * specMask;
        vec3 kD = (vec3(1.0) - F) * (1.0 - metallic);
        acc += (kD * albedo / 3.14159265 + spec) * radiance * NdotL;
    }
    return acc;
}
"#;

/// Lightweight recursive-descent integer expression evaluator for `#if` / `#elif`.
fn eval_pp_expr(expr: &str, defines: &HashMap<String, i64>) -> i64 {
    let expr_no_comment = expr.split("//").next().unwrap_or(expr);
    let tokens = tokenize_pp(expr_no_comment);
    let mut pos = 0;
    parse_or(&tokens, &mut pos, defines)
}

#[derive(Debug, PartialEq, Eq)]
enum PpTok {
    Ident(String),
    Num(i64),
    LParen,
    RParen,
    Or,
    And,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Not,
    Plus,
    Minus,
    BitOr,
    BitAnd,
}

fn tokenize_pp(s: &str) -> Vec<PpTok> {
    let bytes = s.as_bytes();
    let mut i = 0;
    let mut out = Vec::new();
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            out.push(PpTok::Ident(s[start..i].to_string()));
            continue;
        }
        if b.is_ascii_digit() {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'x') {
                i += 1;
            }
            let txt = &s[start..i];
            let num = if let Some(hex) = txt.strip_prefix("0x") {
                i64::from_str_radix(hex, 16).unwrap_or(0)
            } else {
                txt.parse::<i64>().unwrap_or(0)
            };
            out.push(PpTok::Num(num));
            continue;
        }
        let next = bytes.get(i + 1).copied();
        match (b, next) {
            (b'|', Some(b'|')) => {
                out.push(PpTok::Or);
                i += 2;
            }
            (b'&', Some(b'&')) => {
                out.push(PpTok::And);
                i += 2;
            }
            (b'=', Some(b'=')) => {
                out.push(PpTok::Eq);
                i += 2;
            }
            (b'!', Some(b'=')) => {
                out.push(PpTok::Ne);
                i += 2;
            }
            (b'<', Some(b'=')) => {
                out.push(PpTok::Le);
                i += 2;
            }
            (b'>', Some(b'=')) => {
                out.push(PpTok::Ge);
                i += 2;
            }
            (b'(', _) => {
                out.push(PpTok::LParen);
                i += 1;
            }
            (b')', _) => {
                out.push(PpTok::RParen);
                i += 1;
            }
            (b'!', _) => {
                out.push(PpTok::Not);
                i += 1;
            }
            (b'<', _) => {
                out.push(PpTok::Lt);
                i += 1;
            }
            (b'>', _) => {
                out.push(PpTok::Gt);
                i += 1;
            }
            (b'+', _) => {
                out.push(PpTok::Plus);
                i += 1;
            }
            (b'-', _) => {
                out.push(PpTok::Minus);
                i += 1;
            }
            (b'|', _) => {
                out.push(PpTok::BitOr);
                i += 1;
            }
            (b'&', _) => {
                out.push(PpTok::BitAnd);
                i += 1;
            }
            _ => i += 1,
        }
    }
    out
}

fn parse_or(t: &[PpTok], p: &mut usize, d: &HashMap<String, i64>) -> i64 {
    let mut lhs = parse_and(t, p, d);
    while matches!(t.get(*p), Some(PpTok::Or | PpTok::BitOr)) {
        *p += 1;
        let rhs = parse_and(t, p, d);
        lhs = i64::from(lhs != 0 || rhs != 0);
    }
    lhs
}

fn parse_and(t: &[PpTok], p: &mut usize, d: &HashMap<String, i64>) -> i64 {
    let mut lhs = parse_cmp(t, p, d);
    while matches!(t.get(*p), Some(PpTok::And | PpTok::BitAnd)) {
        *p += 1;
        let rhs = parse_cmp(t, p, d);
        lhs = i64::from(lhs != 0 && rhs != 0);
    }
    lhs
}

fn parse_cmp(t: &[PpTok], p: &mut usize, d: &HashMap<String, i64>) -> i64 {
    let mut lhs = parse_add(t, p, d);
    while let Some(op) = t.get(*p) {
        match op {
            PpTok::Eq => {
                *p += 1;
                lhs = i64::from(lhs == parse_add(t, p, d));
            }
            PpTok::Ne => {
                *p += 1;
                lhs = i64::from(lhs != parse_add(t, p, d));
            }
            PpTok::Lt => {
                *p += 1;
                lhs = i64::from(lhs < parse_add(t, p, d));
            }
            PpTok::Le => {
                *p += 1;
                lhs = i64::from(lhs <= parse_add(t, p, d));
            }
            PpTok::Gt => {
                *p += 1;
                lhs = i64::from(lhs > parse_add(t, p, d));
            }
            PpTok::Ge => {
                *p += 1;
                lhs = i64::from(lhs >= parse_add(t, p, d));
            }
            _ => break,
        }
    }
    lhs
}

fn parse_add(t: &[PpTok], p: &mut usize, d: &HashMap<String, i64>) -> i64 {
    let mut lhs = parse_unary(t, p, d);
    while let Some(op) = t.get(*p) {
        match op {
            PpTok::Plus => {
                *p += 1;
                lhs = lhs.saturating_add(parse_unary(t, p, d));
            }
            PpTok::Minus => {
                *p += 1;
                lhs = lhs.saturating_sub(parse_unary(t, p, d));
            }
            _ => break,
        }
    }
    lhs
}

fn parse_unary(t: &[PpTok], p: &mut usize, d: &HashMap<String, i64>) -> i64 {
    match t.get(*p) {
        Some(PpTok::Not) => {
            *p += 1;
            i64::from(parse_unary(t, p, d) == 0)
        }
        Some(PpTok::Minus) => {
            *p += 1;
            -parse_unary(t, p, d)
        }
        Some(PpTok::LParen) => {
            *p += 1;
            let v = parse_or(t, p, d);
            if matches!(t.get(*p), Some(PpTok::RParen)) {
                *p += 1;
            }
            v
        }
        Some(PpTok::Num(n)) => {
            *p += 1;
            *n
        }
        Some(PpTok::Ident(id)) if id == "defined" => {
            *p += 1;
            let has_paren = matches!(t.get(*p), Some(PpTok::LParen));
            if has_paren {
                *p += 1;
            }
            let exists = match t.get(*p) {
                Some(PpTok::Ident(sym)) => {
                    *p += 1;
                    d.contains_key(sym)
                }
                _ => false,
            };
            if has_paren && matches!(t.get(*p), Some(PpTok::RParen)) {
                *p += 1;
            }
            i64::from(exists)
        }
        Some(PpTok::Ident(id)) => {
            *p += 1;
            d.get(id).copied().unwrap_or(0)
        }
        _ => 0,
    }
}

const WE_GLSL_450_PRELUDE: &str = r#"#version 450

#define GLSL 1
#define HLSL 0
#define HIGHPRECISION 1
#define CAST2(x) vec2(x)
#define CAST3(x) vec3(x)
#define CAST4(x) vec4(x)
#define CAST3X3(x) mat3(x)
#define CASTF(x) float(x)
#define CASTI(x) int(x)
#define CASTU(x) uint(x)
#define float2 vec2
#define float3 vec3
#define float4 vec4
#define half2 vec2
#define half3 vec3
#define half4 vec4
#define int2 ivec2
#define int3 ivec3
#define int4 ivec4
#define uint2 uvec2
#define uint3 uvec3
#define uint4 uvec4
#define bool2 bvec2
#define bool3 bvec3
#define bool4 bvec4
#define float2x2 mat2
#define float3x3 mat3
#define float4x4 mat4
#define frac fract
#define lerp mix
#define saturate(x) clamp((x), 0.0, 1.0)
#define atan2 atan
#define ddx dFdx
#define ddy dFdy
#define fmod mod
#define rsqrt inversesqrt
#define gl_VertexID gl_VertexIndex
#define gl_InstanceID gl_InstanceIndex

vec4 mul(vec4 v, mat4 m) { return m * v; }
vec4 mul(mat4 m, vec4 v) { return m * v; }
vec3 mul(vec3 v, mat3 m) { return m * v; }
vec3 mul(mat3 m, vec3 v) { return v * m; }
vec2 mul(vec2 v, mat2 m) { return m * v; }
vec2 mul(mat2 m, vec2 v) { return v * m; }
vec3 mul(vec4 v, mat4x3 m) { return m * v; }
vec4 mul(vec3 v, mat3x4 m) { return m * v; }
mat4 mul(mat4 a, mat4 b) { return b * a; }
mat3 mul(mat3 a, mat3 b) { return b * a; }
mat2 mul(mat2 a, mat2 b) { return b * a; }
vec2 pow(vec2 a, float b) { return pow(a, vec2(b)); }
vec3 pow(vec3 a, float b) { return pow(a, vec3(b)); }
vec4 pow(vec4 a, float b) { return pow(a, vec4(b)); }
float max(float a, int b) { return max(a, float(b)); }
float max(int a, float b) { return max(float(a), b); }
vec3 max(int a, vec3 b) { return max(vec3(float(a)), b); }
vec3 max(vec3 a, int b) { return max(a, vec3(float(b))); }
float min(float a, int b) { return min(a, float(b)); }
float min(int a, float b) { return min(float(a), b); }
vec3 min(int a, vec3 b) { return min(vec3(float(a)), b); }
vec3 min(vec3 a, int b) { return min(a, vec3(float(b))); }
vec2 mix(float a, vec2 b, float t) { return mix(vec2(a), b, t); }
vec2 mix(vec2 a, float b, float t) { return mix(a, vec2(b), t); }
vec3 mix(float a, vec3 b, float t) { return mix(vec3(a), b, t); }
vec3 mix(vec3 a, float b, float t) { return mix(a, vec3(b), t); }
vec3 mix(float a, vec3 b, vec3 t) { return mix(vec3(a), b, t); }
vec3 mix(vec3 a, float b, vec3 t) { return mix(a, vec3(b), t); }
vec4 mix(float a, vec4 b, float t) { return mix(vec4(a), b, t); }
vec4 mix(vec4 a, float b, float t) { return mix(a, vec4(b), t); }

float _we_smoothstep(float e0, float e1, float x) {
    float d = e1 - e0;
    if (abs(d) < 1e-6) {
        return (e0 <= e1) ? step(e0, x) : (1.0 - step(e1, x));
    }
    float t = clamp((x - e0) / d, 0.0, 1.0);
    return t * t * (3.0 - 2.0 * t);
}
vec2 _we_smoothstep(vec2 e0, vec2 e1, vec2 x) {
    return vec2(_we_smoothstep(e0.x, e1.x, x.x), _we_smoothstep(e0.y, e1.y, x.y));
}
vec2 _we_smoothstep(float e0, float e1, vec2 x) {
    return vec2(_we_smoothstep(e0, e1, x.x), _we_smoothstep(e0, e1, x.y));
}
vec3 _we_smoothstep(vec3 e0, vec3 e1, vec3 x) {
    return vec3(_we_smoothstep(e0.x, e1.x, x.x), _we_smoothstep(e0.y, e1.y, x.y), _we_smoothstep(e0.z, e1.z, x.z));
}
vec3 _we_smoothstep(float e0, float e1, vec3 x) {
    return vec3(_we_smoothstep(e0, e1, x.x), _we_smoothstep(e0, e1, x.y), _we_smoothstep(e0, e1, x.z));
}
vec4 _we_smoothstep(vec4 e0, vec4 e1, vec4 x) {
    return vec4(_we_smoothstep(e0.x, e1.x, x.x), _we_smoothstep(e0.y, e1.y, x.y), _we_smoothstep(e0.z, e1.z, x.z), _we_smoothstep(e0.w, e1.w, x.w));
}
vec4 _we_smoothstep(float e0, float e1, vec4 x) {
    return vec4(_we_smoothstep(e0, e1, x.x), _we_smoothstep(e0, e1, x.y), _we_smoothstep(e0, e1, x.z), _we_smoothstep(e0, e1, x.w));
}
#define smoothstep _we_smoothstep
"#;

struct RewrittenGlsl {
    glsl: String,
    uniforms: Vec<ReflectedUniform>,
    samplers: Vec<ReflectedSampler>,
    varying_locations: BTreeMap<String, u32>,
    varying_types: BTreeMap<String, String>,
    attribute_locations: BTreeMap<String, u32>,
}

/// Locations at or above this value are slots shared by packed varyings.
const PACKED_VARYING_BASE: u32 = 1 << 16;
/// Varying slots every desktop adapter accepts without packing.
const MAX_UNPACKED_VARYING_SLOTS: u32 = 28;

/// One `varying` declaration that may be packed into shared `vec4` slots.
struct VaryingDecl {
    line: usize,
    name: String,
    ty: String,
    suffix: String,
    count: u32,
}

fn float_width(ty: &str) -> Option<u32> {
    match ty {
        "float" => Some(1),
        "vec2" => Some(2),
        "vec3" => Some(3),
        "vec4" => Some(4),
        _ => None,
    }
}

impl VaryingDecl {
    /// Components each array element occupies so that none straddles two slots.
    fn stride(&self) -> Option<u32> {
        float_width(&self.ty).map(|w| if w == 3 { 4 } else { w })
    }

    fn packed_slots(&self) -> u32 {
        (self.count * self.stride().unwrap_or(4)).div_ceil(4)
    }

    /// Returns the slot + global declarations and the statements copying between them.
    /// `local_ty` is the type this stage declares, which may differ from the vertex output type.
    fn packed(&self, slot: u32, stage: WeShaderStage, local_ty: &str) -> (String, String) {
        let stride = self.stride().unwrap_or(4);
        let width = float_width(&self.ty).unwrap_or(4);
        let local = float_width(local_ty).unwrap_or(width);
        let dir = match stage {
            WeShaderStage::Vertex => "out",
            WeShaderStage::Fragment => "in",
        };
        let mut decls = String::new();
        let mut copies = String::new();
        for s in slot..slot + self.packed_slots() {
            decls.push_str(&format!("layout(location = {s}) {dir} vec4 _we_pack{s};\n"));
            if stage == WeShaderStage::Vertex {
                copies.push_str(&format!("    _we_pack{s} = vec4(0.0);\n"));
            }
        }
        decls.push_str(&format!("{local_ty} {}{};", self.name, self.suffix));
        for i in 0..self.count {
            let first = (i * stride % 4) as usize;
            let shared = width.min(local) as usize;
            let part = format!(
                "_we_pack{}.{}",
                slot + i * stride / 4,
                &"xyzw"[first..first + shared]
            );
            let element = if self.suffix.is_empty() {
                self.name.clone()
            } else {
                format!("{}[{i}]", self.name)
            };
            copies.push_str(&match stage {
                WeShaderStage::Vertex => format!("    {part} = {element};\n"),
                WeShaderStage::Fragment if local > width => {
                    let zeros = ", 0.0".repeat((local - width) as usize);
                    format!("    {element} = {local_ty}({part}{zeros});\n")
                }
                WeShaderStage::Fragment => format!("    {element} = {part};\n"),
            });
        }
        (decls, copies)
    }
}

fn rewrite_to_glsl_450(
    src: &str,
    stage: WeShaderStage,
    bind_group: u32,
    varying_locations: Option<&BTreeMap<String, u32>>,
    vs_varying_types: Option<&BTreeMap<String, String>>,
    discovered_combos: &BTreeMap<String, i64>,
    override_combos: &BTreeMap<String, i64>,
) -> RewrittenGlsl {
    let mut uniforms = Vec::new();
    let mut samplers = Vec::new();
    let mut next_binding: u32 = 1;
    let mut next_attr_loc: u32 = 10;
    let mut next_varying_loc: u32 = 0;
    let mut local_varying_map: BTreeMap<String, u32> =
        varying_locations.cloned().unwrap_or_default();
    if let Some(&max_loc) = local_varying_map.values().max() {
        next_varying_loc = max_loc + 1;
    }
    let mut local_varying_types: BTreeMap<String, String> = BTreeMap::new();
    let mut attribute_locations: BTreeMap<String, u32> = BTreeMap::new();

    let mut sampler_decls = String::new();
    let mut body_lines = Vec::new();
    let mut inside_block_depth: i32 = 0;
    // Vertex outputs in declaration order, plus copies between packed slots and their globals.
    let mut vs_varyings: Vec<VaryingDecl> = Vec::new();
    let mut varying_copies = String::new();
    let array_len = |suffix: &str| -> Option<u32> {
        let len = suffix.trim_matches(|c| c == '[' || c == ']').trim();
        len.parse().ok().or_else(|| {
            let combo = override_combos
                .get(len)
                .or_else(|| discovered_combos.get(len));
            combo.and_then(|v| u32::try_from(*v).ok())
        })
    };

    for raw_line in src.lines() {
        let code_only = strip_line_comment(raw_line).trim();
        let top_level = inside_block_depth == 0;

        if top_level && let Some(rest) = code_only.strip_prefix("uniform ") {
            if let Some((ty, name, arr)) = parse_simple_decl(rest) {
                let inline_meta = parse_inline_json_comment(raw_line);
                if matches!(
                    ty.as_str(),
                    "sampler2D" | "samplerCube" | "sampler2DBackBuffer" | "sampler2DComparison"
                ) {
                    let is_cube = ty == "samplerCube";
                    let tex_ty = if is_cube { "textureCube" } else { "texture2D" };
                    let tb = next_binding;
                    let sb = next_binding + 1;
                    next_binding += 2;
                    sampler_decls.push_str(&format!(
                        "layout(set = {bind_group}, binding = {tb}) uniform {tex_ty} {name};\n\
                         layout(set = {bind_group}, binding = {sb}) uniform sampler {name}_sampler;\n"
                    ));
                    let default_texture = inline_meta
                        .as_ref()
                        .and_then(|v| v.get("default"))
                        .and_then(|v| v.as_str())
                        .map(ToString::to_string);
                    let combo_name = inline_meta
                        .as_ref()
                        .and_then(|v| v.get("combo"))
                        .and_then(|v| v.as_str())
                        .map(ToString::to_string);
                    samplers.push(ReflectedSampler {
                        name,
                        group: bind_group,
                        texture_binding: tb,
                        sampler_binding: sb,
                        is_cube,
                        default_texture,
                        combo_name,
                    });
                    continue;
                }
                let material_key = inline_meta
                    .as_ref()
                    .and_then(|v| v.get("material"))
                    .and_then(|v| v.as_str())
                    .map(ToString::to_string);
                let default_value = inline_meta.as_ref().and_then(|v| v.get("default")).cloned();
                uniforms.push(ReflectedUniform {
                    name,
                    glsl_type: ty,
                    array_suffix: arr,
                    offset: 0,
                    size: 0,
                    material_key,
                    default_value,
                });
                continue;
            }
        } else if top_level
            && stage == WeShaderStage::Vertex
            && let Some(rest) = code_only.strip_prefix("attribute ")
            && let Some((ty, name, arr)) = parse_simple_decl(rest)
        {
            let loc = match name.as_str() {
                "a_Position" => 0,
                "a_TexCoord" => 1,
                "a_Normal" => 2,
                "a_BlendIndices" => 3,
                "a_BlendWeights" => 4,
                "a_TexCoordVec4" => 5,
                "a_Tangent4" => 6,
                "a_Color" => 7,
                "a_TexCoordC2" => 8,
                "a_TexCoordVec4C1" => 9,
                _ => {
                    let l = next_attr_loc;
                    next_attr_loc += 1;
                    l
                }
            };
            attribute_locations.insert(name.clone(), loc);
            let suffix = arr.unwrap_or_default();
            body_lines.push(format!("layout(location = {loc}) in {ty} {name}{suffix};"));
            continue;
        } else if top_level
            && let Some(rest) = code_only.strip_prefix("varying ")
            && let Some((ty, mut name, arr)) = parse_simple_decl(rest)
        {
            // WE tolerates a stray swizzle in the declaration (`varying vec4 v_Size.xy;`).
            if let Some(dot) = name.find('.') {
                name.truncate(dot);
            }
            // If this is a fragment shader linked against a vertex shader, and the FS declares
            // an unused/unmatched `varying` that the VS did not output (e.g. `v_Scroll` in
            // stock `waterripple.frag`), emit a zero-initialized global instead of an unmatched
            // stage input so `wgpu` pipeline linking never fails.
            if stage == WeShaderStage::Fragment
                && let Some(vs_map) = varying_locations
                && !vs_map.contains_key(&name)
            {
                let suffix = arr.unwrap_or_default();
                body_lines.push(format!("{ty} {name}{suffix};"));
                continue;
            }
            let slots = arr.as_deref().and_then(array_len).unwrap_or(1).max(1);
            let loc = *local_varying_map.entry(name.clone()).or_insert_with(|| {
                let l = next_varying_loc;
                next_varying_loc += slots;
                l
            });
            let dir = match stage {
                WeShaderStage::Vertex => "out",
                WeShaderStage::Fragment => "in",
            };
            let suffix = arr.unwrap_or_default();
            local_varying_types.insert(name.clone(), ty.clone());
            if loc >= PACKED_VARYING_BASE {
                let vs_ty = vs_varying_types.and_then(|m| m.get(&name)).unwrap_or(&ty);
                let decl = VaryingDecl {
                    line: 0,
                    name,
                    ty: vs_ty.clone(),
                    suffix,
                    count: slots,
                };
                let (text, copies) = decl.packed(loc - PACKED_VARYING_BASE, stage, &ty);
                body_lines.push(text);
                varying_copies.push_str(&copies);
                continue;
            }
            if stage == WeShaderStage::Vertex {
                vs_varyings.push(VaryingDecl {
                    line: body_lines.len(),
                    name: name.clone(),
                    ty: ty.clone(),
                    suffix: suffix.clone(),
                    count: slots,
                });
            }
            // Adapt VS->FS vector-width mismatches (e.g. VS `varying vec4 v_TexCoord` with
            // FS `varying vec2 v_TexCoord` in community Workshop shaders like `color_grading`).
            if stage == WeShaderStage::Fragment
                && suffix.is_empty()
                && let Some(vs_ty) = vs_varying_types.and_then(|m| m.get(&name))
                && vs_ty != &ty
                && let Some((open, close)) = match (vs_ty.as_str(), ty.as_str()) {
                    ("vec4", "vec2") | ("vec3", "vec2") => Some(("(", ".xy)")),
                    ("vec4", "vec3") => Some(("(", ".xyz)")),
                    ("vec4", "float") | ("vec3", "float") | ("vec2", "float") => Some(("(", ".x)")),
                    // D3D leaves components the VS never wrote undefined; read them as zero.
                    ("vec2", "vec4") => Some(("vec4(", ", 0.0, 0.0)")),
                    ("vec3", "vec4") => Some(("vec4(", ", 0.0)")),
                    ("vec2", "vec3") => Some(("vec3(", ", 0.0)")),
                    _ => None,
                }
            {
                let backing = format!("_we_var_{name}");
                body_lines.push(format!(
                    "layout(location = {loc}) {dir} {vs_ty} {backing};\n#define {name} {open}{backing}{close}"
                ));
                continue;
            }
            body_lines.push(format!(
                "layout(location = {loc}) {dir} {ty} {name}{suffix};"
            ));
            continue;
        }

        for ch in code_only.chars() {
            if ch == '{' {
                inside_block_depth += 1;
            } else if ch == '}' {
                inside_block_depth = (inside_block_depth - 1).max(0);
            }
        }
        body_lines.push(raw_line.to_string());
    }

    // D3D exposes 32 vertex output registers. Effects sampling a large neighbourhood (a 7x7
    // outline kernel is 49 UVs) only fit once small varyings share `vec4` slots.
    if stage == WeShaderStage::Vertex
        && next_varying_loc > MAX_UNPACKED_VARYING_SLOTS
        && vs_varyings.iter().all(|v| v.stride().is_some())
    {
        let mut slot = 0;
        for v in &vs_varyings {
            let (text, copies) = v.packed(slot, stage, &v.ty);
            body_lines[v.line] = text;
            varying_copies.push_str(&copies);
            local_varying_map.insert(v.name.clone(), PACKED_VARYING_BASE + slot);
            slot += v.packed_slots();
        }
    }

    let mut glsl = String::with_capacity(src.len() + 1024);
    glsl.push_str(WE_GLSL_450_PRELUDE);
    let mut final_combos = discovered_combos.clone();
    for (k, v) in override_combos {
        final_combos.insert(k.clone(), *v);
    }
    for (k, v) in &final_combos {
        glsl.push_str(&format!("#define {k} {v}\n"));
    }
    // Emit safe WE engine-injected defaults when standalone shaders reference engine-provided
    // macros (`TEX<N>FORMAT`, `INSTANCECOUNT`, `BLENDROWCOUNT`) without declaring them locally.
    for slot in 0..=15u8 {
        let key = format!("TEX{slot}FORMAT");
        if !final_combos.contains_key(&key)
            && src.contains(&key)
            && !src.contains(&format!("#define {key}"))
        {
            glsl.push_str(&format!("#define {key} 0\n"));
        }
    }
    for (key, default_val) in [("INSTANCECOUNT", 13i64), ("BLENDROWCOUNT", 1i64)] {
        if !final_combos.contains_key(key)
            && src.contains(key)
            && !src.contains(&format!("#define {key}"))
        {
            glsl.push_str(&format!("#define {key} {default_val}\n"));
        }
    }
    // Provide WE's `rotateVec2(vec2, float)` helper when a shader calls it without `#include "common.h"`.
    if src.contains("rotateVec2(") && !src.contains("vec2 rotateVec2(") {
        glsl.push_str(
            "vec2 rotateVec2(vec2 v, float r) { float s = sin(r); float c = cos(r); return vec2(v.x * c - v.y * s, v.x * s + v.y * c); }\n",
        );
    }
    if stage == WeShaderStage::Fragment {
        glsl.push_str(
            "layout(location = 0) out vec4 _we_FragColor;\n\
             #define gl_FragColor _we_FragColor\n\
             void clip(float x) { if (x < 0.0) discard; }\n\
             void clip(vec2 x) { if (any(lessThan(x, vec2(0.0)))) discard; }\n\
             void clip(vec3 x) { if (any(lessThan(x, vec3(0.0)))) discard; }\n\
             void clip(vec4 x) { if (any(lessThan(x, vec4(0.0)))) discard; }\n",
        );
    }
    let mut body = String::with_capacity(src.len());
    for line in body_lines {
        body.push_str(&line);
        body.push('\n');
    }

    // Detect scalar uniform arrays (e.g. `uniform float g_AudioSpectrum16Left[16]`) passed by value
    // as bare arguments to helper functions (e.g. WE's official `CreateAudioResponse(g_AudioSpectrum16Left, ...)`).
    // In GLSL 450 std140 UBOs, arrays have stride 16 whereas function parameters `float a[16]` have
    // stride 4, causing `naga`'s GLSL frontend to reject the call. Unpack those arrays into a
    // private global array at the top of `main()` while keeping the UBO layout untouched. The copy
    // runs for every pixel, so it is only for the arrays that need it.
    let mut unpacked_scalar_arrays: Vec<(String, String, usize)> = Vec::new();
    for u in &uniforms {
        if matches!(u.glsl_type.as_str(), "float" | "int" | "uint")
            && let Some(arr) = u.array_suffix.as_deref()
            && let Ok(len) = arr
                .trim_matches(|c| c == '[' || c == ']')
                .trim()
                .parse::<usize>()
            && len > 0
            && is_array_used_whole(&body, &u.name)
        {
            unpacked_scalar_arrays.push((u.name.clone(), u.glsl_type.clone(), len));
        }
    }
    let unpacked_set: HashSet<&str> = unpacked_scalar_arrays
        .iter()
        .map(|(n, _, _)| n.as_str())
        .collect();

    if !uniforms.is_empty() {
        glsl.push_str(&format!(
            "layout(std140, set = {bind_group}, binding = 0) uniform _WeUniforms {{\n"
        ));
        for u in &uniforms {
            let suffix = u.array_suffix.as_deref().unwrap_or("");
            if unpacked_set.contains(u.name.as_str()) {
                glsl.push_str(&format!(
                    "    {} _we_ubo_{}{};\n",
                    u.glsl_type, u.name, suffix
                ));
            } else {
                glsl.push_str(&format!("    {} {}{};\n", u.glsl_type, u.name, suffix));
            }
        }
        glsl.push_str("};\n");
        for (name, ty, len) in &unpacked_scalar_arrays {
            glsl.push_str(&format!("{ty} {name}[{len}];\n"));
        }
    }
    glsl.push_str(&sampler_decls);

    // Collect `#define <alias> <sampler>` macros (e.g. `#define g_NormalMapSampler g_Texture1`
    // in WE's stock `generic.frag`) so `texSample2D(g_NormalMapSampler, ...)` expands cleanly to
    // `texture(sampler2D(g_Texture1, g_Texture1_sampler), ...)`.
    let mut sampler_kinds: HashMap<String, (String, bool)> = samplers
        .iter()
        .map(|s| (s.name.clone(), (s.name.clone(), s.is_cube)))
        .collect();
    for line in body.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("#define ") {
            let mut parts = rest.split_whitespace();
            if let (Some(alias), Some(target)) = (parts.next(), parts.next())
                && parts.next().is_none()
                && !alias.contains('(')
                && let Some((canon, is_cube)) = sampler_kinds.get(target).cloned()
            {
                sampler_kinds.insert(alias.to_string(), (canon, is_cube));
            }
        }
    }

    let mut known_vec4_types = local_varying_types.clone();
    for u in &uniforms {
        known_vec4_types
            .entry(u.name.clone())
            .or_insert_with(|| u.glsl_type.clone());
    }
    let mut rewritten_body = rewrite_hlsl_compat(
        &rewrite_reserved_identifiers(&rewrite_tex_sample_calls(
            &body,
            &sampler_kinds,
            &local_varying_types,
        )),
        &final_combos,
    );
    let uniform_names: HashSet<&str> = uniforms.iter().map(|u| u.name.as_str()).collect();
    rewritten_body = rewrite_runtime_global_consts(&rewritten_body, &uniform_names);
    rewritten_body = rewrite_narrowing_varying_assignments(&rewritten_body, &known_vec4_types);
    rewritten_body = rewrite_scalar_ternary_conditions(&rewritten_body);
    rewritten_body = rewrite_float_array_subscripts(&rewritten_body);
    if stage == WeShaderStage::Fragment {
        rewritten_body = rewrite_mutated_frag_varyings(&rewritten_body, &local_varying_types);
    }
    if !unpacked_scalar_arrays.is_empty() {
        rewritten_body =
            inject_scalar_array_unpack_in_main(&rewritten_body, &unpacked_scalar_arrays);
    }
    if stage == WeShaderStage::Fragment {
        let alpha_out_mode = final_combos
            .get("FRAME_ALPHA_OUTPUT_MODE")
            .copied()
            .unwrap_or(0);
        if alpha_out_mode == 1 || alpha_out_mode == 2 {
            rewritten_body = wrap_frag_main_alpha_output(&rewritten_body, alpha_out_mode);
        }
    }
    if !varying_copies.is_empty() {
        // Wrapping `main` keeps the copies correct even when the shader returns early.
        rewritten_body = rewritten_body.replacen("void main", "void _we_unpacked_main", 1);
        rewritten_body.push_str(&match stage {
            WeShaderStage::Vertex => {
                format!("\nvoid main() {{\n    _we_unpacked_main();\n{varying_copies}}}\n")
            }
            WeShaderStage::Fragment => {
                format!("\nvoid main() {{\n{varying_copies}    _we_unpacked_main();\n}}\n")
            }
        });
    }
    glsl.push_str(&rewritten_body);

    RewrittenGlsl {
        glsl,
        uniforms,
        samplers,
        varying_locations: local_varying_map,
        varying_types: local_varying_types,
        attribute_locations,
    }
}

/// Wraps a fragment shader's `void main()` so hardware blend modes that do not natively
/// weight `src.rgb` by `src.a` (`screen`, `multiply`, `lighten`, `darken`) match Wallpaper
/// Engine's `mix(dst, BlendFn(dst, src), src.a)` semantics without transparent bounding-box
/// artifacts (even when `main()` contains early `return;` statements).
fn wrap_frag_main_alpha_output(body: &str, mode: i64) -> String {
    let bytes = body.as_bytes();
    let mut main_pos = None;
    let mut i = 0usize;
    while i + 4 <= bytes.len() {
        if &bytes[i..i + 4] == b"void"
            && (i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_'))
        {
            let mut j = i + 4;
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if j + 4 <= bytes.len() && &bytes[j..j + 4] == b"main" {
                let mut k = j + 4;
                while k < bytes.len() && bytes[k].is_ascii_whitespace() {
                    k += 1;
                }
                if k < bytes.len() && bytes[k] == b'(' {
                    main_pos = Some((j, j + 4));
                    break;
                }
            }
        }
        i += 1;
    }
    let Some((m_start, m_end)) = main_pos else {
        return body.to_string();
    };
    let mut out = String::with_capacity(body.len() + 140);
    out.push_str(&body[..m_start]);
    out.push_str("_we_orig_main");
    out.push_str(&body[m_end..]);
    match mode {
        1 => out.push_str(
            "\nvoid main() {\n    _we_orig_main();\n    _we_FragColor.rgb *= _we_FragColor.a;\n}\n",
        ),
        2 => out.push_str(
            "\nvoid main() {\n    _we_orig_main();\n    _we_FragColor.rgb = mix(vec3(1.0), _we_FragColor.rgb, _we_FragColor.a);\n}\n",
        ),
        _ => {}
    }
    out
}

/// Rewrites HLSL float array subscripts (e.g. `float i = floor(...); left[i]`) into integer
/// subscripts (`left[int(i)]`) required by Vulkan GLSL 450 and `naga`.
fn rewrite_float_array_subscripts(src: &str) -> String {
    let mut float_vars: HashSet<String> = HashSet::new();
    for line in src.lines() {
        let t = line.trim();
        let rest = t
            .strip_prefix("float ")
            .or_else(|| t.strip_prefix("const float "));
        if let Some(rest) = rest {
            let var: String = rest
                .trim_start()
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect();
            let after = rest
                .trim_start()
                .strip_prefix(&var)
                .unwrap_or("")
                .trim_start();
            if !var.is_empty() && (after.starts_with('=') || after.starts_with(';')) {
                float_vars.insert(var);
            }
        }
    }
    if float_vars.is_empty() {
        return src.to_string();
    }

    let bytes = src.as_bytes();
    let n = bytes.len();
    let mut out = String::with_capacity(n + 32);
    let mut i = 0;
    while i < n {
        if bytes[i] == b'[' {
            // Check that the character before `[` is an identifier/closing paren (not a declaration
            // or start of line) and extract the simple identifier inside `[ ... ]`.
            let prev_is_expr = i > 0
                && (bytes[i - 1].is_ascii_alphanumeric()
                    || bytes[i - 1] == b'_'
                    || bytes[i - 1] == b')');
            if prev_is_expr && let Some(close_rel) = src[i + 1..].find(']') {
                let inner = src[i + 1..i + 1 + close_rel].trim();
                if float_vars.contains(inner) {
                    out.push_str("[int(");
                    out.push_str(inner);
                    out.push_str(")]");
                    i += close_rel + 2;
                    continue;
                }
            }
        }
        let ch = src[i..].chars().next().unwrap_or('\0');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Rewrites HLSL implicit narrowing assignments & vector scalar splats:
/// - `v_NoiseCoord = v_TexCoord;` (`vec2` = `vec4` varying) -> `v_NoiseCoord = v_TexCoord.xy;`
/// - `vec2 coords = v_TexCoord;` (`vec2` init from `vec4` varying/uniform) -> `vec2 coords = v_TexCoord.xy;`
/// - `albedo.rgb = g_BrushColor;` (`.rgb`/`.xyz` = `vec4` uniform/varying) -> `albedo.rgb = g_BrushColor.rgb;`
/// - `vec2 texelSize = 1;` (`vecN` init from bare numeric literal) -> `vec2 texelSize = vec2(1);`
fn rewrite_narrowing_varying_assignments(
    src: &str,
    known_types: &BTreeMap<String, String>,
) -> String {
    let mut tracked_types = known_types.clone();
    let mut out = String::with_capacity(src.len() + 64);
    for line in src.lines() {
        let trimmed = line.trim();
        let mut replaced = false;
        if let Some(stmt) = trimmed.strip_suffix(';')
            && let Some((lhs_raw, rhs_raw)) = stmt.split_once('=')
            && !rhs_raw.starts_with('=')
            && !lhs_raw.ends_with(['!', '<', '>', '+', '-', '*', '/'])
        {
            let lhs = lhs_raw.trim();
            let rhs = rhs_raw.trim();
            let indent = &line[..line.len() - line.trim_start().len()];

            // 1. Typed declaration: `vec2 x = <vec4_ident>;`, `vec2 x = <vec4_var> * <vec2_var>;`, or `vec2 x = 1;`
            let mut decl_parts = lhs.split_whitespace();
            if let (Some(decl_ty), Some(decl_name), None) =
                (decl_parts.next(), decl_parts.next(), decl_parts.next())
                && matches!(decl_ty, "vec2" | "vec3" | "vec4" | "float")
                && decl_name.bytes().all(is_ident_byte)
            {
                tracked_types.insert(decl_name.to_string(), decl_ty.to_string());
                if let Some(rhs_ty) = tracked_types.get(rhs)
                    && let Some(swizzle) = match (decl_ty, rhs_ty.as_str()) {
                        ("vec2", "vec4" | "vec3") => Some(".xy"),
                        ("vec3", "vec4") => Some(".xyz"),
                        ("float", "vec4" | "vec3" | "vec2") => Some(".x"),
                        _ => None,
                    }
                {
                    out.push_str(&format!(
                        "{indent}{decl_ty} {decl_name} = {rhs}{swizzle};\n"
                    ));
                    replaced = true;
                } else if matches!(decl_ty, "vec2" | "vec3")
                    && let Some(narrowed_rhs) =
                        narrow_wider_vars_in_vec_expr(rhs, decl_ty, &tracked_types)
                {
                    out.push_str(&format!(
                        "{indent}{decl_ty} {decl_name} = {narrowed_rhs};\n"
                    ));
                    replaced = true;
                } else if matches!(decl_ty, "vec2" | "vec3" | "vec4")
                    && !rhs.is_empty()
                    && rhs
                        .trim_start_matches(['+', '-'])
                        .trim_end_matches(['f', 'F'])
                        .parse::<f64>()
                        .is_ok()
                {
                    out.push_str(&format!(
                        "{indent}{decl_ty} {decl_name} = {decl_ty}({rhs});\n"
                    ));
                    replaced = true;
                }
            }

            // 2. Swizzled assignment from wider known symbol: `albedo.rgb = g_BrushColor;`
            if !replaced && let Some(rhs_ty) = tracked_types.get(rhs) {
                let lhs_swizzle_ty = if lhs.ends_with(".rgb") || lhs.ends_with(".xyz") {
                    Some("vec3")
                } else if lhs.ends_with(".rg") || lhs.ends_with(".xy") || lhs.ends_with(".zw") {
                    Some("vec2")
                } else {
                    tracked_types.get(lhs).map(String::as_str)
                };
                if let Some(lhs_ty) = lhs_swizzle_ty
                    && let Some(swizzle) = match (lhs_ty, rhs_ty.as_str()) {
                        ("vec2", "vec4" | "vec3") => Some(".xy"),
                        ("vec3", "vec4") => Some(".xyz"),
                        ("float", "vec4" | "vec3" | "vec2") => Some(".x"),
                        _ => None,
                    }
                {
                    out.push_str(&format!("{indent}{lhs} = {rhs}{swizzle};\n"));
                    replaced = true;
                }
            }
        }
        if !replaced {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

/// Narrows bare `vec4` (or `vec3`) identifiers inside a `vec2`/`vec3` arithmetic expression
/// (e.g. HLSL `vec2 da = transformedCursorPosition * g_CursorScale * 0.001;` where
/// `transformedCursorPosition` is `vec4` and `g_CursorScale` is `vec2`).
fn narrow_wider_vars_in_vec_expr(
    rhs: &str,
    target_ty: &str,
    tracked_types: &BTreeMap<String, String>,
) -> Option<String> {
    let swizzle = match target_ty {
        "vec2" => ".xy",
        "vec3" => ".xyz",
        _ => return None,
    };
    // Only apply to flat arithmetic expressions (avoid altering function arguments like `dot(v4, ...)`).
    if rhs.contains('(') || rhs.contains(')') {
        return None;
    }
    let bytes = rhs.as_bytes();
    let mut out = String::with_capacity(rhs.len() + 16);
    let mut i = 0usize;
    let mut changed = false;
    while i < bytes.len() {
        if bytes[i].is_ascii_alphabetic() || bytes[i] == b'_' {
            let start = i;
            i += 1;
            while i < bytes.len() && is_ident_byte(bytes[i]) {
                i += 1;
            }
            let ident = &rhs[start..i];
            let prev_is_dot = start > 0 && bytes[start - 1] == b'.';
            let next_is_dot_or_index = i < bytes.len() && matches!(bytes[i], b'.' | b'[');
            out.push_str(ident);
            if !prev_is_dot
                && !next_is_dot_or_index
                && let Some(ty) = tracked_types.get(ident)
                && matches!(
                    (target_ty, ty.as_str()),
                    ("vec2", "vec4" | "vec3") | ("vec3", "vec4")
                )
            {
                out.push_str(swizzle);
                changed = true;
            }
        } else {
            out.push(bytes[i] as char);
            i += 1;
        }
    }
    changed.then_some(out)
}

/// Rewrites global-scope `const <type> NAME = <expr>;` whose initializer references a uniform
/// (legal in HLSL, rejected as `Unexpected runtime-expression` by GLSL 450 / `naga`) into a
/// `#define NAME (<expr>)` macro so helper functions and `main()` evaluate it cleanly.
fn rewrite_runtime_global_consts(src: &str, uniform_names: &HashSet<&str>) -> String {
    if uniform_names.is_empty() {
        return src.to_string();
    }
    let mut out = String::with_capacity(src.len() + 32);
    let mut depth = 0i32;
    for line in src.lines() {
        let code = strip_line_comment(line);
        let trimmed = code.trim();
        let mut rewritten = false;
        if depth == 0
            && let Some(rest) = trimmed.strip_prefix("const ")
            && let Some(stmt) = rest.strip_suffix(';')
            && let Some((lhs_raw, rhs_raw)) = stmt.split_once('=')
        {
            let mut parts = lhs_raw.split_whitespace();
            if let (Some(_ty), Some(name), None) = (parts.next(), parts.next(), parts.next())
                && name.bytes().all(is_ident_byte)
                && !name.contains('[')
            {
                let rhs = rhs_raw.trim();
                let refs_uniform = rhs
                    .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                    .any(|tok| !tok.is_empty() && uniform_names.contains(tok));
                if refs_uniform {
                    out.push_str(&format!("#define {name} ({rhs})\n"));
                    rewritten = true;
                }
            }
        }
        if !rewritten {
            out.push_str(line);
            out.push('\n');
        }
        for ch in code.chars() {
            if ch == '{' {
                depth += 1;
            } else if ch == '}' {
                depth = (depth - 1).max(0);
            }
        }
    }
    out
}

/// Rewrites HLSL scalar ternary conditions (`float outside = ...; vec4 x = outside ? a : b;`)
/// into GLSL 450 strict boolean conditions (`(outside != 0.0) ? a : b;`).
fn rewrite_scalar_ternary_conditions(src: &str) -> String {
    let mut scalar_types: HashMap<String, &'static str> = HashMap::new();
    let mut out = String::with_capacity(src.len() + 32);
    for line in src.lines() {
        let code = strip_line_comment(line);
        let trimmed = code.trim();
        // Record simple scalar declarations, including multi-declarations like `float a = 1.0, b = 0.0;`.
        let decl_kind = trimmed
            .strip_prefix("float ")
            .map(|rest| ("float", rest))
            .or_else(|| trimmed.strip_prefix("int ").map(|rest| ("int", rest)))
            .or_else(|| trimmed.strip_prefix("uint ").map(|rest| ("uint", rest)));
        if let Some((ty, rest)) = decl_kind
            && rest.ends_with(';')
        {
            let stmt = rest.trim_end_matches(';');
            let mut paren_depth = 0i32;
            let mut part_start = 0usize;
            for (idx, ch) in stmt.char_indices() {
                match ch {
                    '(' => paren_depth += 1,
                    ')' => paren_depth = (paren_depth - 1).max(0),
                    ',' if paren_depth == 0 => {
                        let lhs = stmt[part_start..idx].split('=').next().unwrap_or("").trim();
                        if !lhs.is_empty() && lhs.bytes().all(is_ident_byte) {
                            scalar_types.insert(lhs.to_string(), ty);
                        }
                        part_start = idx + 1;
                    }
                    _ => {}
                }
            }
            let lhs = stmt[part_start..].split('=').next().unwrap_or("").trim();
            if !lhs.is_empty() && lhs.bytes().all(is_ident_byte) {
                scalar_types.insert(lhs.to_string(), ty);
            }
        }

        if code.contains('?') && !scalar_types.is_empty() {
            let mut rebuilt = String::with_capacity(line.len() + 16);
            let bytes = line.as_bytes();
            let mut i = 0usize;
            while i < bytes.len() {
                if bytes[i] == b'?' {
                    // Look backward past whitespace for a bare scalar identifier.
                    let mut j = rebuilt.len();
                    while j > 0 && rebuilt.as_bytes()[j - 1].is_ascii_whitespace() {
                        j -= 1;
                    }
                    let ident_end = j;
                    while j > 0 && is_ident_byte(rebuilt.as_bytes()[j - 1]) {
                        j -= 1;
                    }
                    let ident_start = j;
                    let ident = &rebuilt[ident_start..ident_end];
                    // Ensure the identifier is standalone (preceded by `=`, `(`, `,`, `!`, or start/whitespace after `=`).
                    let mut k = ident_start;
                    while k > 0 && rebuilt.as_bytes()[k - 1].is_ascii_whitespace() {
                        k -= 1;
                    }
                    let prev_ok = k == 0
                        || matches!(
                            rebuilt.as_bytes()[k - 1],
                            b'=' | b'(' | b',' | b':' | b'?' | b'&' | b'|'
                        );
                    let prev_not_dot =
                        ident_start == 0 || rebuilt.as_bytes()[ident_start - 1] != b'.';
                    if prev_ok
                        && prev_not_dot
                        && let Some(&ty) = scalar_types.get(ident)
                    {
                        let cmp = if ty == "float" { "!= 0.0" } else { "!= 0" };
                        let ws_tail = rebuilt[ident_end..].to_string();
                        let ident_owned = ident.to_string();
                        rebuilt.truncate(ident_start);
                        rebuilt.push_str(&format!("({ident_owned} {cmp}){ws_tail}?"));
                        i += 1;
                        continue;
                    }
                }
                rebuilt.push(bytes[i] as char);
                i += 1;
            }
            out.push_str(&rebuilt);
            out.push('\n');
        } else {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

/// In HLSL / WE fragment shaders, authors sometimes mutate `varying` inputs in place
/// (e.g. `v_TexCoord.y += offset;`). GLSL 450 forbids assigning to `in` variables (`Variable cannot
/// be used in LHS position`). For any mutated fragment `in` varying, shadow it with a writable
/// private global initialized from `_we_in_<name>` at the start of `main()`.
fn rewrite_mutated_frag_varyings(src: &str, varying_types: &BTreeMap<String, String>) -> String {
    if varying_types.is_empty() {
        return src.to_string();
    }
    let mut mutated: Vec<String> = Vec::new();
    for line in src.lines() {
        let code = strip_line_comment(line).trim();
        if code.starts_with("layout(") || code.starts_with('#') {
            continue;
        }
        // Check each statement, including ones sharing a line with a block's braces.
        for stmt in code.split([';', '{', '}']) {
            let s = stmt.trim();
            let Some(eq_idx) = s.find('=') else {
                continue;
            };
            let after_eq = s.as_bytes().get(eq_idx + 1).copied();
            if after_eq == Some(b'=') {
                continue;
            }
            let before_eq = if eq_idx > 0 {
                s.as_bytes()[eq_idx - 1]
            } else {
                0
            };
            if matches!(before_eq, b'!' | b'<' | b'>') {
                continue;
            }
            let lhs = s[..eq_idx].trim_end_matches(['+', '-', '*', '/']).trim();
            let root = lhs.split(['.', '[']).next().unwrap_or("").trim();
            if varying_types.contains_key(root) && !mutated.iter().any(|m| m == root) {
                mutated.push(root.to_string());
            }
        }
    }
    if mutated.is_empty() {
        return src.to_string();
    }

    let mut init_stmts: Vec<String> = Vec::new();
    let mut out = String::with_capacity(src.len() + mutated.len() * 64);
    let mut skip_next_define: Option<String> = None;
    for line in src.lines() {
        let trimmed = line.trim();
        if let Some(ref target_name) = skip_next_define
            && trimmed.starts_with(&format!("#define {target_name} "))
        {
            skip_next_define = None;
            continue;
        }
        skip_next_define = None;

        let mut handled = false;
        if trimmed.starts_with("layout(") && trimmed.contains(" in ") && trimmed.ends_with(';') {
            for name in &mutated {
                let exact_tail = format!(" {name};");
                let adapted_tail = format!(" _we_var_{name};");
                if let Some(prefix) = trimmed.strip_suffix(&exact_tail) {
                    let ty = varying_types.get(name).map_or("vec4", String::as_str);
                    out.push_str(&format!("{prefix} _we_in_{name};\n{ty} {name};\n"));
                    init_stmts.push(format!("    {name} = _we_in_{name};\n"));
                    handled = true;
                    break;
                } else if trimmed.ends_with(&adapted_tail) {
                    let ty = varying_types.get(name).map_or("vec2", String::as_str);
                    // `#define NAME <adapted expression>` follows the adapted declaration.
                    let define = format!("#define {name} ");
                    let adapted = src
                        .lines()
                        .find_map(|l| l.trim().strip_prefix(&define))
                        .map_or_else(|| format!("_we_var_{name}"), ToString::to_string);
                    out.push_str(line);
                    out.push('\n');
                    out.push_str(&format!("{ty} {name};\n"));
                    init_stmts.push(format!("    {name} = {adapted};\n"));
                    skip_next_define = Some(name.clone());
                    handled = true;
                    break;
                }
            }
        }
        if !handled {
            out.push_str(line);
            out.push('\n');
        }
    }

    if init_stmts.is_empty() {
        return out;
    }

    // Inject initialization at the top of `void main()`.
    let Some(main_pos) = out.find("void main") else {
        return out;
    };
    let Some(rel_brace) = out[main_pos..].find('{') else {
        return out;
    };
    let insert_at = main_pos + rel_brace + 1;
    let mut final_out = String::with_capacity(out.len() + init_stmts.len() * 32);
    final_out.push_str(&out[..insert_at]);
    final_out.push('\n');
    for stmt in &init_stmts {
        final_out.push_str(stmt);
    }
    final_out.push_str(&out[insert_at..]);
    final_out
}

/// Renames identifiers that are legal in GLSL 120 / HLSL but reserved keywords in GLSL 450
/// (e.g., `sample` is a Vulkan/GLSL 450 interpolation qualifier).
fn rewrite_reserved_identifiers(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    for line in src.lines() {
        let (code, comment) = match line.find("//") {
            Some(idx) => (&line[..idx], &line[idx..]),
            None => (line, ""),
        };
        let bytes = code.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i].is_ascii_alphabetic() || bytes[i] == b'_' {
                let start = i;
                while i < bytes.len() && is_ident_byte(bytes[i]) {
                    i += 1;
                }
                let ident = &code[start..i];
                let prev_is_dot = start > 0 && bytes[start - 1] == b'.';
                if !prev_is_dot && ident == "sample" {
                    out.push_str("_we_sample");
                } else {
                    out.push_str(ident);
                }
            } else {
                let ch = code[i..].chars().next().unwrap();
                out.push(ch);
                i += ch.len_utf8();
            }
        }
        out.push_str(comment);
        out.push('\n');
    }
    out
}

/// Rewrites `texSample2D*` / `texSample2DCube` calls without C `##` token pasting,
/// which `naga`'s GLSL preprocessor (`pp-rs`) does not support.
fn rewrite_tex_sample_calls(
    src: &str,
    sampler_kinds: &HashMap<String, (String, bool)>,
    varying_types: &BTreeMap<String, String>,
) -> String {
    const CALLS: &[(&str, &str, bool)] = &[
        ("texSample2DBackBuffer", "texture", true),
        ("texLoad2D", "texture", true),
        ("texSample2DGrad", "textureGrad", false),
        ("texSample2DLod", "textureLod", false),
        ("texSample2DBias", "texture", false),
        ("texSample2DCompare", "texture", false),
        ("texSample2D", "texture", false),
        ("texSampleCube", "texture", false),
        ("texture2D", "texture", false),
        ("texture", "texture", false),
    ];
    let vec4_varyings: HashSet<&str> = varying_types
        .iter()
        .filter_map(|(k, v)| (v == "vec4").then_some(k.as_str()))
        .collect();
    let bytes = src.as_bytes();
    let mut out = String::with_capacity(src.len() + 256);
    let mut i = 0;

    while i < bytes.len() {
        let mut matched = None;
        // Ensure we are on an identifier boundary.
        let prev_is_ident = i > 0 && is_ident_byte(bytes[i - 1]);
        if !prev_is_ident {
            for &(we_name, glsl_fn, drop_third_arg) in CALLS {
                if src[i..].starts_with(we_name) {
                    let after = i + we_name.len();
                    let next_is_ident = after < bytes.len() && is_ident_byte(bytes[after]);
                    if !next_is_ident {
                        // Look ahead past whitespace for `(`.
                        let mut k = after;
                        while k < bytes.len() && bytes[k].is_ascii_whitespace() {
                            k += 1;
                        }
                        if k < bytes.len() && bytes[k] == b'(' {
                            matched = Some((glsl_fn, k, drop_third_arg));
                            break;
                        }
                    }
                }
            }
        }

        if let Some((glsl_fn, lparen, drop_third_arg)) = matched {
            // Find the first comma at parenthesis depth 0 inside `(...)`.
            let arg_start = lparen + 1;
            let mut k = arg_start;
            let mut depth = 0usize;
            let mut first_comma = None;
            while k < bytes.len() {
                match bytes[k] {
                    b'(' => depth += 1,
                    b')' => {
                        if depth == 0 {
                            break;
                        }
                        depth -= 1;
                    }
                    b',' if depth == 0 => {
                        first_comma = Some(k);
                        break;
                    }
                    _ => {}
                }
                k += 1;
            }
            if let Some(comma) = first_comma {
                let first_arg = src[arg_start..comma].trim();
                let sampler_hit = sampler_kinds.get(first_arg);
                // Only rewrite raw `texture(...)` when arg0 is a known bare sampler identifier;
                // leave already-combined `texture(sampler2D(...), ...)` calls untouched.
                if sampler_hit.is_some() || !src[i..lparen].trim().eq("texture") {
                    out.push_str(glsl_fn);
                    out.push('(');
                    let is_2d_sampler = if let Some((canon, is_cube)) = sampler_hit {
                        let ctor = if *is_cube { "samplerCube" } else { "sampler2D" };
                        out.push_str(ctor);
                        out.push('(');
                        out.push_str(canon);
                        out.push_str(", ");
                        out.push_str(canon);
                        out.push_str("_sampler)");
                        !*is_cube
                    } else {
                        out.push_str(first_arg);
                        false
                    };
                    if drop_third_arg || (is_2d_sampler && !vec4_varyings.is_empty()) {
                        // Find end of the 2nd (UV) argument so bare `vec4` varyings narrow cleanly
                        // and 3-arg `texSample2DBackBuffer(s, uv, res)` / `texLoad2D(s, uv, res)`
                        // drop the trailing resolution parameter for GLSL 450 `texture()`.
                        let mut end_k = comma + 1;
                        let mut d = 0usize;
                        while end_k < bytes.len() {
                            match bytes[end_k] {
                                b'(' => d += 1,
                                b')' => {
                                    if d == 0 {
                                        break;
                                    }
                                    d -= 1;
                                }
                                b',' if d == 0 => break,
                                _ => {}
                            }
                            end_k += 1;
                        }
                        let uv_arg = &src[comma + 1..end_k];
                        let fixed_uv = if is_2d_sampler && !vec4_varyings.is_empty() {
                            narrow_bare_vec4_idents_to_xy(uv_arg, &vec4_varyings)
                        } else {
                            uv_arg.to_string()
                        };
                        out.push(',');
                        out.push_str(&fixed_uv);
                        if drop_third_arg && end_k < bytes.len() && bytes[end_k] == b',' {
                            // Skip everything up to the closing `)` of this call.
                            let mut close_k = end_k + 1;
                            let mut cd = 0usize;
                            while close_k < bytes.len() {
                                match bytes[close_k] {
                                    b'(' => cd += 1,
                                    b')' => {
                                        if cd == 0 {
                                            break;
                                        }
                                        cd -= 1;
                                    }
                                    _ => {}
                                }
                                close_k += 1;
                            }
                            i = close_k;
                            continue;
                        }
                        i = end_k;
                        continue;
                    }
                    // Resume right at `,` so nested calls in remaining arguments are also rewritten.
                    i = comma;
                    continue;
                }
            }
        }

        let ch = src[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }

    out
}

/// Replaces bare `vec4` varying identifiers (not followed by `.`) inside a 2D UV expression
/// with `<ident>.xy` so HLSL calls like `texSample2D(g_Texture0, v_TexCoord - vec2(0, v_TexCoord.w))`
/// compile cleanly in Vulkan GLSL 450 (`naga`).
fn narrow_bare_vec4_idents_to_xy(expr: &str, vec4_idents: &HashSet<&str>) -> String {
    let bytes = expr.as_bytes();
    let n = bytes.len();
    let mut out = String::with_capacity(n + 16);
    let mut i = 0;
    while i < n {
        if bytes[i].is_ascii_alphabetic() || bytes[i] == b'_' {
            let start = i;
            while i < n && is_ident_byte(bytes[i]) {
                i += 1;
            }
            let ident = &expr[start..i];
            let prev_is_dot = start > 0 && bytes[start - 1] == b'.';
            let mut next_non_ws = i;
            while next_non_ws < n && bytes[next_non_ws].is_ascii_whitespace() {
                next_non_ws += 1;
            }
            let next_is_dot = next_non_ws < n && bytes[next_non_ws] == b'.';
            out.push_str(ident);
            if !prev_is_dot && !next_is_dot && vec4_idents.contains(ident) {
                out.push_str(".xy");
            }
        } else {
            let ch = expr[i..].chars().next().unwrap_or('\0');
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn strip_line_comment(line: &str) -> &str {
    line.split("//").next().unwrap_or(line)
}

/// Parses a trailing WE JSON metadata comment on a uniform line, e.g.:
/// `uniform float g_Speed; // {"material":"speed","default":5,"range":[0.01,20]}`
fn parse_inline_json_comment(line: &str) -> Option<serde_json::Value> {
    let idx = line.find("//")?;
    let comment = line[idx + 2..].trim();
    let brace = comment.find('{')?;
    serde_json::from_str(&comment[brace..]).ok()
}

/// Parses `<type> <name>[optional_array] [= default];` from a declaration body.
fn parse_simple_decl(rest: &str) -> Option<(String, String, Option<String>)> {
    let before_semi = rest.split(';').next()?.trim();
    let before_eq = before_semi.split('=').next()?.trim();
    let mut parts = before_eq.split_whitespace();
    let mut first = parts.next()?;
    // Skip optional precision / interpolation qualifiers (`highp`, `mediump`, `lowp`, `flat`, `centroid`).
    while matches!(
        first,
        "highp" | "mediump" | "lowp" | "flat" | "centroid" | "noperspective"
    ) {
        first = parts.next()?;
    }
    let glsl_type = first.to_string();
    let name_and_arr = parts.next()?;
    if let Some(bracket) = name_and_arr.find('[') {
        let name = name_and_arr[..bracket].to_string();
        let arr = name_and_arr[bracket..].to_string();
        Some((glsl_type, name, Some(arr)))
    } else {
        Some((glsl_type, name_and_arr.to_string(), None))
    }
}

/// Rewrites common HLSL/GLSL-120 idioms used in community Workshop shaders into strict GLSL 450:
/// 1. Parenthesized boolean comparisons multiplied/added with scalars: `(a < b) * 6.0` -> `float(a < b) * 6.0`.
/// 2. Implicit `vec4 -> float` truncation on texture sample initializers:
///    `float mask = texture(...);` -> `float mask = texture(...).r;`.
/// 3. Implicit `vec4 -> vec3` overloads for user-defined single-argument `vec3 fn(vec3 x)` helpers
///    (e.g. `HillACES(texSample2D(...) * str)`), emitting `vec3 fn(vec4 v) { return fn(v.rgb); }`.
fn rewrite_hlsl_compat(src: &str, combos: &BTreeMap<String, i64>) -> String {
    let mut vec3_helpers: Vec<String> = Vec::new();
    let mut existing_vec4_helpers: HashSet<String> = HashSet::new();
    let mut bool_vars: HashSet<String> = HashSet::new();
    let mut int_vars: HashSet<String> = HashSet::new();
    let mut uint_vars: HashSet<String> = HashSet::new();
    let mut out = String::with_capacity(src.len() + 256);

    for raw_line in src.lines() {
        let (code, comment) = match raw_line.find("//") {
            Some(idx) => (&raw_line[..idx], &raw_line[idx..]),
            None => (raw_line, ""),
        };

        // Track local `bool`, `int`, and `uint` variable names for HLSL implicit bool-multiply casts.
        collect_local_scalar_decls(code, &mut bool_vars, &mut int_vars, &mut uint_vars);

        // Detect `vec3 <fn>(vec3 <param>)` and existing `vec3 <fn>(vec4 <param>)` definitions.
        let trimmed = code.trim();
        if let Some(after_ret) = trimmed.strip_prefix("vec3 ")
            && let Some(lparen) = after_ret.find('(')
            && let Some(rparen) = after_ret[lparen + 1..].find(')')
        {
            let fn_name = after_ret[..lparen].trim();
            let params = after_ret[lparen + 1..lparen + 1 + rparen].trim();
            if !fn_name.is_empty()
                && fn_name.bytes().all(is_ident_byte)
                && !params.contains(',')
                && (after_ret[lparen + 1 + rparen + 1..].contains('{') || !trimmed.ends_with(';'))
            {
                let first_ty = params
                    .split_whitespace()
                    .find(|tok| !matches!(*tok, "in" | "const" | "highp" | "mediump" | "lowp"));
                if first_ty == Some("vec3") && !vec3_helpers.iter().any(|h| h == fn_name) {
                    vec3_helpers.push(fn_name.to_string());
                } else if first_ty == Some("vec4") {
                    existing_vec4_helpers.insert(fn_name.to_string());
                }
            }
        }

        // Before `void main()`, inject `vec3 <fn>(vec4 v)` wrappers and HLSL `rotateVec2(vec4, float)` narrowing.
        if trimmed.starts_with("void main") {
            for fn_name in vec3_helpers.drain(..) {
                if !existing_vec4_helpers.contains(&fn_name) {
                    out.push_str(&format!(
                        "vec3 {fn_name}(vec4 _we_v4) {{ return {fn_name}(_we_v4.rgb); }}\n"
                    ));
                }
            }
            if src.contains("rotateVec2(") && !src.contains("rotateVec2(vec4") {
                out.push_str("vec2 rotateVec2(vec4 _we_v4, float _we_r) { return rotateVec2(_we_v4.xy, _we_r); }\n");
            }
        }

        let mut line = rewrite_bool_arith_in_line(code);
        line = rewrite_static_const_in_line(&line);
        line = rewrite_bool_var_mul_assign_in_line(&line, &bool_vars, &int_vars, &uint_vars);
        line = rewrite_vec3_mul_vec4_uniform_in_line(&line);
        line = rewrite_combo_ternary_in_line(&line, combos);
        line = rewrite_float_texture_init(&line);
        line = rewrite_int_float_builtin_init(&line);
        line = rewrite_int_for_loop_float_bounds(&line);
        line = rewrite_uint_modulo_in_line(&line);
        out.push_str(&line);
        out.push_str(comment);
        out.push('\n');
    }

    out
}

/// Collects local `bool`, `int`, and `uint` variable names declared on a line
/// (supporting comma-separated and semicolon-separated declarations like `int a = 0, b = 1;`).
fn collect_local_scalar_decls(
    code: &str,
    bool_vars: &mut HashSet<String>,
    int_vars: &mut HashSet<String>,
    uint_vars: &mut HashSet<String>,
) {
    for stmt in code.split(';') {
        let s = stmt.trim();
        let (target_set, rest) = if let Some(r) = s.strip_prefix("bool ") {
            (&mut *bool_vars, r)
        } else if let Some(r) = s.strip_prefix("int ") {
            (&mut *int_vars, r)
        } else if let Some(r) = s.strip_prefix("uint ") {
            (&mut *uint_vars, r)
        } else {
            continue;
        };
        if rest.contains('(') && !rest.contains('=') {
            // Skip function declarations/definitions like `bool foo(...)`.
            continue;
        }
        // Split top-level comma-separated declarators (depth 0).
        let mut depth = 0usize;
        let mut start = 0usize;
        let bytes = rest.as_bytes();
        for (idx, &b) in bytes.iter().enumerate() {
            match b {
                b'(' | b'[' => depth += 1,
                b')' | b']' => depth = depth.saturating_sub(1),
                b',' if depth == 0 => {
                    if let Some(name) = extract_decl_ident(&rest[start..idx]) {
                        target_set.insert(name);
                    }
                    start = idx + 1;
                }
                _ => {}
            }
        }
        if let Some(name) = extract_decl_ident(&rest[start..]) {
            target_set.insert(name);
        }
    }
}

fn extract_decl_ident(part: &str) -> Option<String> {
    let lhs = part.split('=').next()?.trim();
    let ident = lhs
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .next()?;
    if !ident.is_empty()
        && (ident.as_bytes()[0].is_ascii_alphabetic() || ident.as_bytes()[0] == b'_')
    {
        Some(ident.to_string())
    } else {
        None
    }
}

/// Rewrites HLSL implicit boolean multiplication assignments like `barLeft *= isLeftChannel;`
/// into strict GLSL 450 `barLeft *= int(isLeftChannel);` (or `uint(...)` / `float(...)`).
fn rewrite_bool_var_mul_assign_in_line(
    code: &str,
    bool_vars: &HashSet<String>,
    int_vars: &HashSet<String>,
    uint_vars: &HashSet<String>,
) -> String {
    if bool_vars.is_empty() || !code.contains("*=") {
        return code.to_string();
    }
    let mut parts: Vec<String> = Vec::new();
    for raw_stmt in code.split(';') {
        if let Some((lhs_raw, rhs_raw)) = raw_stmt.split_once("*=") {
            let rhs_trim = rhs_raw.trim();
            if bool_vars.contains(rhs_trim) {
                let lhs_ident = lhs_raw
                    .trim()
                    .rsplit(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                    .next()
                    .unwrap_or("");
                let cast = if int_vars.contains(lhs_ident) {
                    "int"
                } else if uint_vars.contains(lhs_ident) {
                    "uint"
                } else {
                    "float"
                };
                parts.push(format!("{lhs_raw}*= {cast}({rhs_trim})"));
                continue;
            }
        }
        parts.push(raw_stmt.to_string());
    }
    parts.join(";")
}

/// Rewrites HLSL implicit `vec3 *= g_Color4 ...` narrowing (e.g. `puppettexturechannels.frag`:
/// `albedo.rgb *= g_Color4 * max(1.0, v_TexCoordBlend.z);`) into `g_Color4.rgb`.
fn rewrite_vec3_mul_vec4_uniform_in_line(code: &str) -> String {
    if !code.contains("g_Color4") || code.contains("g_Color4.") {
        return code.to_string();
    }
    if let Some((lhs, _)) = code.split_once("*=") {
        let lhs_trim = lhs.trim();
        if lhs_trim.ends_with(".rgb") || lhs_trim.ends_with(".xyz") {
            return code.replace("g_Color4", "g_Color4.rgb");
        }
    }
    code.to_string()
}

/// Rewrites HLSL `static const ...` declarations into GLSL `const ...`.
fn rewrite_static_const_in_line(code: &str) -> String {
    let trimmed = code.trim_start();
    if let Some(rest) = trimmed.strip_prefix("static const ") {
        let indent = &code[..code.len() - trimmed.len()];
        return format!("{indent}const {rest}");
    }
    code.to_string()
}

/// Rewrites HLSL-style `for (int i = u_FloatUniform; i < u_OtherFloat; ...)` loop headers
/// into strict GLSL 450 `for (int i = int(u_FloatUniform); i < int(u_OtherFloat); ...)`
/// so workshop shaders with `"int": true` float uniforms compile cleanly via `naga`.
fn rewrite_int_for_loop_float_bounds(code: &str) -> String {
    let trimmed = code.trim_start();
    if !trimmed.starts_with("for") {
        return code.to_string();
    }
    let Some(open) = code.find('(') else {
        return code.to_string();
    };
    let Some(close) = code.rfind(')') else {
        return code.to_string();
    };
    if close <= open {
        return code.to_string();
    }
    let header = &code[open + 1..close];
    let mut parts = header.split(';');
    let (Some(init), Some(cond), Some(step), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return code.to_string();
    };
    let init_trim = init.trim();
    if !init_trim.starts_with("int ") {
        return code.to_string();
    }
    let cast_if_uniform = |expr: &str| -> String {
        let e = expr.trim();
        let is_plain_uniform =
            (e.starts_with("u_") || e.starts_with("g_")) && e.bytes().all(is_ident_byte);
        if is_plain_uniform {
            format!("int({e})")
        } else {
            e.to_string()
        }
    };
    let new_init = if let Some((lhs, rhs)) = init_trim.split_once('=') {
        format!("{} = {}", lhs.trim(), cast_if_uniform(rhs))
    } else {
        init_trim.to_string()
    };
    let cond_trim = cond.trim();
    let new_cond = if let Some((lhs, op, rhs)) = ["<=", ">=", "<", ">"]
        .iter()
        .find_map(|&op| cond_trim.split_once(op).map(|(l, r)| (l, op, r)))
    {
        format!("{} {op} {}", lhs.trim(), cast_if_uniform(rhs))
    } else {
        cond_trim.to_string()
    };
    format!(
        "{}({}; {}; {}){}",
        &code[..open],
        new_init,
        new_cond,
        step.trim(),
        &code[close + 1..]
    )
}

/// Rewrites integer combo macros used directly as ternary conditions (`INVERT ? a : b` ->
/// `((INVERT) != 0) ? a : b`), which HLSL/GLSL-120 allow but strict GLSL 450 rejects.
fn rewrite_combo_ternary_in_line(code: &str, combos: &BTreeMap<String, i64>) -> String {
    if combos.is_empty() || !code.contains('?') {
        return code.to_string();
    }
    let bytes = code.as_bytes();
    let mut out = String::with_capacity(code.len() + 16);
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_alphabetic() || bytes[i] == b'_' {
            let start = i;
            while i < bytes.len() && is_ident_byte(bytes[i]) {
                i += 1;
            }
            let ident = &code[start..i];
            let prev_is_dot = start > 0 && bytes[start - 1] == b'.';
            if !prev_is_dot && combos.contains_key(ident) {
                let mut after = i;
                while after < bytes.len() && bytes[after].is_ascii_whitespace() {
                    after += 1;
                }
                if bytes.get(after) == Some(&b'?') {
                    out.push_str("((");
                    out.push_str(ident);
                    out.push_str(") != 0)");
                    continue;
                }
            }
            out.push_str(ident);
        } else {
            let ch = code[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

/// Rewrites HLSL implicit float-to-int initializers such as `int barLeft = step(a, b);`
/// or `int idx = floor(x);` into strict GLSL 450 `int barLeft = int(step(a, b));`.
fn rewrite_int_float_builtin_init(code: &str) -> String {
    let trimmed = code.trim();
    let is_int = trimmed.starts_with("int ");
    let is_uint = trimmed.starts_with("uint ");
    if (!is_int && !is_uint) || !trimmed.ends_with(");") {
        return code.to_string();
    }
    let Some(eq_idx) = code.find('=') else {
        return code.to_string();
    };
    let rhs = code[eq_idx + 1..].trim();
    let is_float_builtin = [
        "step(",
        "smoothstep(",
        "floor(",
        "ceil(",
        "round(",
        "trunc(",
        "fract(",
        "frac(",
        "saturate(",
        "mix(",
        "lerp(",
    ]
    .iter()
    .any(|prefix| rhs.starts_with(prefix));
    if !is_float_builtin {
        return code.to_string();
    }
    let Some(semi_idx) = code.rfind(';') else {
        return code.to_string();
    };
    let cast = if is_uint { "uint" } else { "int" };
    let expr = code[eq_idx + 1..semi_idx].trim();
    format!(
        "{} = {cast}({expr});{}",
        code[..eq_idx].trim_end(),
        &code[semi_idx + 1..]
    )
}

/// Rewrites `float|vec2|vec3 <ident> = <vec-producing call>(...);` (with no swizzle) ->
/// `.r` / `.rg` / `.rgb` / `.x`, covering HLSL implicit narrowing on `texture(...)`, `CAST*`, `vec*`.
fn rewrite_float_texture_init(code: &str) -> String {
    let trimmed = code.trim();
    if !trimmed.ends_with(");") {
        return code.to_string();
    }
    let tex_suffix = if trimmed.starts_with("float ") {
        ".r"
    } else if trimmed.starts_with("vec2 ") {
        ".rg"
    } else if trimmed.starts_with("vec3 ") {
        ".rgb"
    } else {
        return code.to_string();
    };
    let Some(eq_idx) = code.find('=') else {
        return code.to_string();
    };
    let rhs = code[eq_idx + 1..].trim();
    let suffix = if rhs.starts_with("texture(")
        || rhs.starts_with("textureLod(")
        || rhs.starts_with("textureGrad(")
    {
        tex_suffix
    } else if trimmed.starts_with("float ")
        && (rhs.starts_with("CAST2(")
            || rhs.starts_with("CAST3(")
            || rhs.starts_with("CAST4(")
            || rhs.starts_with("vec2(")
            || rhs.starts_with("vec3(")
            || rhs.starts_with("vec4("))
    {
        ".x"
    } else {
        return code.to_string();
    };
    // Verify the opening `(` of the call matches the final `)` right before `;`.
    if let Some(open_rel) = rhs.find('(') {
        let mut depth = 0usize;
        let mut closes_at_end = false;
        for (idx, b) in rhs.bytes().enumerate().skip(open_rel) {
            match b {
                b'(' => depth += 1,
                b')' => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        closes_at_end = idx + 2 == rhs.len() && rhs.ends_with(");");
                        break;
                    }
                }
                _ => {}
            }
        }
        if closes_at_end && let Some(semi_idx) = code.rfind(';') {
            let mut fixed = String::with_capacity(code.len() + suffix.len());
            fixed.push_str(&code[..semi_idx]);
            fixed.push_str(suffix);
            fixed.push_str(&code[semi_idx..]);
            return fixed;
        }
    }
    code.to_string()
}

/// Rewrites HLSL parenthesized boolean arithmetic `(a < b) * x` -> `float(a < b) * x`.
fn rewrite_bool_arith_in_line(code: &str) -> String {
    let bytes = code.as_bytes();
    let mut out = String::with_capacity(code.len() + 16);
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] == b'(' {
            // Check token before `(`: must NOT be an identifier (`if(`, `float(`, `foo(`).
            let mut prev = i;
            while prev > 0 && bytes[prev - 1].is_ascii_whitespace() {
                prev -= 1;
            }
            let prev_is_ident = prev > 0 && is_ident_byte(bytes[prev - 1]);
            let prev_is_arith = prev > 0 && matches!(bytes[prev - 1], b'*' | b'/' | b'+' | b'-');

            if !prev_is_ident {
                // Find matching `)` and scan top-level operators inside `(...)`.
                let mut depth = 0usize;
                let mut close = None;
                let mut has_cmp = false;
                let mut has_disallowed = false;
                let mut k = i + 1;
                while k < bytes.len() {
                    match bytes[k] {
                        b'(' => depth += 1,
                        b')' => {
                            if depth == 0 {
                                close = Some(k);
                                break;
                            }
                            depth -= 1;
                        }
                        b'<' | b'>' if depth == 0 => {
                            has_cmp = true;
                        }
                        b'=' | b'!' if depth == 0 && bytes.get(k + 1) == Some(&b'=') => {
                            has_cmp = true;
                            k += 1;
                        }
                        b'?' | b',' | b';' if depth == 0 => {
                            has_disallowed = true;
                        }
                        _ => {}
                    }
                    k += 1;
                }

                if let Some(close_idx) = close
                    && has_cmp
                    && !has_disallowed
                {
                    let mut after = close_idx + 1;
                    while after < bytes.len() && bytes[after].is_ascii_whitespace() {
                        after += 1;
                    }
                    let next_ch = bytes.get(after).copied();
                    let next_is_arith = matches!(next_ch, Some(b'*' | b'/' | b'+' | b'-'));
                    let next_is_ternary = next_ch == Some(b'?');
                    if (prev_is_arith || next_is_arith) && !next_is_ternary {
                        out.push_str("float(");
                        out.push_str(&code[i + 1..close_idx]);
                        out.push(')');
                        i = close_idx + 1;
                        continue;
                    }
                }
            }
        }
        let ch = code[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }

    out
}

/// Rewrites HLSL-style modulo expressions inside `uint <var> = <lhs> % <rhs>;` declarations
/// (e.g. `uint barFreq1 = frequency % RESOLUTION;` and `uint barFreq2 = (barFreq1 + 1) % RESOLUTION;`
/// in Workshop audio visualizers like `Simple_Audio_Bars`) into strict GLSL 450 `uint` arithmetic.
fn rewrite_uint_modulo_in_line(code: &str) -> String {
    let trimmed = code.trim_start();
    let indent_len = code.len() - trimmed.len();
    let indent = &code[..indent_len];
    let Some(rest) = trimmed.strip_prefix("uint ") else {
        return code.to_string();
    };
    let Some(eq_idx) = rest.find('=') else {
        return code.to_string();
    };
    let lhs_decl = rest[..eq_idx].trim();
    if lhs_decl.is_empty() || !lhs_decl.bytes().all(is_ident_byte) {
        return code.to_string();
    }
    let rhs_with_semi = rest[eq_idx + 1..].trim();
    let Some(rhs) = rhs_with_semi.strip_suffix(';') else {
        return code.to_string();
    };
    let mut depth = 0usize;
    let mut mod_idx = None;
    for (idx, b) in rhs.bytes().enumerate() {
        match b {
            b'(' => depth += 1,
            b')' => depth = depth.saturating_sub(1),
            b'%' if depth == 0 => {
                mod_idx = Some(idx);
                break;
            }
            _ => {}
        }
    }
    let Some(pct) = mod_idx else {
        return code.to_string();
    };
    let left_expr = rewrite_bare_int_literals_to_uint(rhs[..pct].trim());
    let right_expr = rewrite_bare_int_literals_to_uint(rhs[pct + 1..].trim());
    format!("{indent}uint {lhs_decl} = uint({left_expr}) % uint({right_expr});")
}

fn rewrite_bare_int_literals_to_uint(expr: &str) -> String {
    let bytes = expr.as_bytes();
    let mut out = String::with_capacity(expr.len() + 16);
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit()
            && (i == 0 || (!is_ident_byte(bytes[i - 1]) && bytes[i - 1] != b'.'))
        {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            let is_float_or_suffixed = i < bytes.len()
                && matches!(bytes[i], b'.' | b'e' | b'E' | b'u' | b'U' | b'f' | b'F');
            if is_float_or_suffixed {
                out.push_str(&expr[start..i]);
            } else {
                out.push_str("uint(");
                out.push_str(&expr[start..i]);
                out.push(')');
            }
            continue;
        }
        let ch = expr[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Returns `true` if `ident` appears in `src` as a standalone identifier NOT immediately
/// followed by `[` (e.g. passed by value to a helper function like `CreateAudioResponse(arr, ...)`).
fn has_bare_array_identifier(src: &str, ident: &str) -> bool {
    let bytes = src.as_bytes();
    let needle = ident.as_bytes();
    if needle.is_empty() || bytes.len() < needle.len() {
        return false;
    }
    let mut i = 0;
    while i + needle.len() <= bytes.len() {
        if &bytes[i..i + needle.len()] == needle {
            let prev_ok = i == 0 || !is_ident_byte(bytes[i - 1]);
            let after = i + needle.len();
            let next_ok = after == bytes.len() || !is_ident_byte(bytes[after]);
            if prev_ok && next_ok {
                let mut k = after;
                while k < bytes.len() && bytes[k].is_ascii_whitespace() {
                    k += 1;
                }
                if k >= bytes.len() || bytes[k] != b'[' {
                    return true;
                }
            }
            i = after;
            continue;
        }
        i += 1;
    }
    false
}

/// Whether the array `name` is used without a subscript, itself or through a `#define` that only
/// gives it another name (`#define u_AudioSpectrumLeft g_AudioSpectrum64Left`).
fn is_array_used_whole(src: &str, name: &str) -> bool {
    let mut names = vec![name];
    let mut rest = String::with_capacity(src.len());
    for line in src.lines() {
        let code = line.split("//").next().unwrap_or_default();
        let mut words = code.split_whitespace();
        if let (Some("#define"), Some(alias), Some(target), None) =
            (words.next(), words.next(), words.next(), words.next())
            && names.contains(&target)
        {
            names.push(alias);
            continue;
        }
        rest.push_str(code);
        rest.push('\n');
    }
    names
        .iter()
        .any(|name| has_bare_array_identifier(&rest, name))
}

/// Injects scalar array copy loops at the start of `void main() {` for unpacked std140 arrays.
fn inject_scalar_array_unpack_in_main(src: &str, arrays: &[(String, String, usize)]) -> String {
    let Some(main_pos) = src.find("void main") else {
        return src.to_string();
    };
    let Some(rel_brace) = src[main_pos..].find('{') else {
        return src.to_string();
    };
    let insert_at = main_pos + rel_brace + 1;
    let mut init_code = String::new();
    init_code.push('\n');
    for (idx, (name, _, len)) in arrays.iter().enumerate() {
        init_code.push_str(&format!(
            "    for (int _we_ai{idx} = 0; _we_ai{idx} < {len}; ++_we_ai{idx}) {{ {name}[_we_ai{idx}] = _we_ubo_{name}[_we_ai{idx}]; }}\n"
        ));
    }
    let mut out = String::with_capacity(src.len() + init_code.len());
    out.push_str(&src[..insert_at]);
    out.push_str(&init_code);
    out.push_str(&src[insert_at..]);
    out
}

/// Rewrites scalar/vec2 uniform arrays inside `_WeUniforms` from `array<f32, N>`
/// (illegal in WGSL `var<uniform>` due to the 16-byte uniform array stride rule)
/// into `array<vec4<f32>, N>` (exact same `std140` 16-byte element stride!) and
/// appends `.x` (or `.xy`) to indexed reads of those members.
fn patch_wgsl_uniform_scalar_arrays(wgsl: &str, uniforms: &[ReflectedUniform]) -> String {
    let mut scalar_arrays: Vec<(String, &str, &str)> = Vec::new(); // (field_name, wgsl_elem_type, swizzle)
    for u in uniforms {
        if u.array_suffix.is_none() {
            continue;
        }
        let info = match u.glsl_type.as_str() {
            "float" => Some(("f32", "vec4<f32>", ".x")),
            "int" => Some(("i32", "vec4<i32>", ".x")),
            "uint" => Some(("u32", "vec4<u32>", ".x")),
            "vec2" => Some(("vec2<f32>", "vec4<f32>", ".xy")),
            _ => None,
        };
        if let Some((from_ty, _to_ty, swizzle)) = info {
            scalar_arrays.push((u.name.clone(), from_ty, swizzle));
            scalar_arrays.push((format!("_we_ubo_{}", u.name), from_ty, swizzle));
        }
    }
    if scalar_arrays.is_empty() {
        return wgsl.to_string();
    }

    // Detect the WGSL uniform variable name (`var<uniform> <var>: _WeUniforms;`).
    let mut uniform_var = String::from("global");
    for line in wgsl.lines() {
        if let Some(after) = line.split("var<uniform>").nth(1)
            && let Some(colon) = after.find(':')
        {
            let rest = after[colon + 1..].trim();
            if rest.starts_with("_WeUniforms") {
                uniform_var = after[..colon].trim().to_string();
                break;
            }
        }
    }

    let mut out = wgsl.to_string();
    for (name, from_ty, swizzle) in scalar_arrays {
        let to_ty = match from_ty {
            "i32" => "vec4<i32>",
            "u32" => "vec4<u32>",
            _ => "vec4<f32>",
        };
        // 1. Patch member declaration ONLY inside `struct _WeUniforms { ... }` (never `var<private>`):
        //    `    name: array<f32, 64>` -> `    name: array<vec4<f32>, 64>`
        if let Some(struct_start) = out.find("struct _WeUniforms")
            && let Some(rel_end) = out[struct_start..].find('}')
        {
            let struct_end = struct_start + rel_end;
            let decl_needle = format!(" {name}: array<{from_ty},");
            let decl_repl = format!(" {name}: array<{to_ty},");
            let patched_struct = out[struct_start..struct_end].replace(&decl_needle, &decl_repl);
            out.replace_range(struct_start..struct_end, &patched_struct);
        }

        // 2. Patch indexed reads: `<uniform_var>.<name>[...]` -> `<uniform_var>.<name>[...].x`
        let access_needle = format!("{uniform_var}.{name}[");
        let mut patched = String::with_capacity(out.len() + 64);
        let bytes = out.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if out[i..].starts_with(&access_needle) {
                let bracket_start = i + access_needle.len() - 1;
                let mut depth = 0usize;
                let mut j = bracket_start;
                while j < bytes.len() {
                    match bytes[j] {
                        b'[' => depth += 1,
                        b']' => {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                        _ => {}
                    }
                    j += 1;
                }
                if j < bytes.len() && bytes[j] == b']' {
                    patched.push_str(&out[i..=j]);
                    patched.push_str(swizzle);
                    i = j + 1;
                    continue;
                }
            }
            let ch = out[i..].chars().next().unwrap();
            patched.push(ch);
            i += ch.len_utf8();
        }
        out = patched;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shader_module_labels_keep_ascii_names() {
        assert_eq!(
            shader_module_label("vs", "eff-sky-effects/depthparallax"),
            "vs-eff-sky-effects/depthparallax"
        );
    }

    #[test]
    fn shader_module_labels_escape_unicode_for_dxc() {
        assert_eq!(
            shader_module_label("fs", "eff-心-effects/depthparallax"),
            r"fs-eff-\u{5fc3}-effects/depthparallax"
        );
        for name in ["さくら", "하늘", "🌙"] {
            assert!(shader_module_label("we-particle-custom-vs", name).is_ascii());
        }
    }

    #[test]
    fn translates_typical_we_vertex_and_fragment_shader_to_valid_wgsl() {
        let vert = r#"
// [COMBO] {"combo":"EXTRA_FX","default":0}
uniform mat4 g_ModelViewProjectionMatrix;
attribute vec3 a_Position;
attribute vec2 a_TexCoord;
varying vec2 v_TexCoord;

void main() {
    gl_Position = mul(vec4(a_Position, 1.0), g_ModelViewProjectionMatrix);
    v_TexCoord = a_TexCoord;
}
"#;

        let frag = r#"
uniform sampler2D g_Texture0;
uniform float g_Brightness;
uniform float g_UserAlpha;
varying vec2 v_TexCoord;

void main() {
    vec4 c = texSample2D(g_Texture0, v_TexCoord);
    c.rgb = lerp(c.rgb, CAST3(saturate(g_Brightness)), smoothstep(0.5, 0.5, v_TexCoord.x));
    c.a *= g_UserAlpha;
    gl_FragColor = c;
}
"#;

        let combos = BTreeMap::new();
        let (vs, fs) = translate_we_shader_pair(vert, frag, &combos, |_| None)
            .expect("shader pair translates to valid WGSL");
        assert!(vs.wgsl.contains("@vertex"));
        assert_eq!(vs.bind_group, 0);
        assert_eq!(vs.uniforms.len(), 1);
        assert_eq!(vs.uniforms[0].offset, 0);
        assert_eq!(vs.uniforms[0].size, 64);
        assert_eq!(vs.uniform_buffer_size, 64);
        assert_eq!(vs.discovered_combos.get("EXTRA_FX"), Some(&0));

        assert!(fs.wgsl.contains("@fragment"));
        assert_eq!(fs.bind_group, 1);
        assert_eq!(fs.samplers.len(), 1);
        assert_eq!(fs.samplers[0].name, "g_Texture0");
        assert_eq!(fs.samplers[0].group, 1);
        assert_eq!(fs.uniforms.len(), 2);
        assert_eq!(fs.uniforms[0].offset, 0);
        assert_eq!(fs.uniforms[1].offset, 4);
        assert_eq!(
            vs.varying_locations.get("v_TexCoord"),
            fs.varying_locations.get("v_TexCoord")
        );
    }

    #[test]
    fn renames_reserved_sample_keyword_and_handles_pow_and_require() {
        let frag = r#"
// [COMBO] {"combo":"USE_POW","default":1}
#include "helper.h"
#require LightingV1
uniform sampler2D g_Texture0;
uniform float g_Power;
varying vec2 v_TexCoord;

void main() {
    vec4 sample = texSample2D(g_Texture0, v_TexCoord);
#if USE_POW
    sample.rgb = pow(abs(sample.rgb), g_Power);
#endif
    gl_FragColor = helper_tint(sample);
}
"#;
        let helper = "vec4 helper_tint(vec4 c) { return c; }";
        let combos = BTreeMap::new();
        let fs = translate_we_shader(frag, WeShaderStage::Fragment, &combos, None, |inc| {
            (inc == "helper.h").then(|| helper.to_string())
        })
        .expect("shader with sample keyword, pow(vec3, float), #include, and #require translates");
        assert!(fs.wgsl.contains("@fragment"));
    }

    #[test]
    fn translates_hlsl_workshop_idioms_bool_mul_mix_vec4_truncation() {
        let frag = r#"
uniform sampler2D g_Texture0;
uniform sampler2D g_Texture1;
uniform float g_Strength;
varying vec2 v_TexCoord;

const mat3 ToneMat = mat3(
    vec3(0.59719, 0.35458, 0.04823),
    vec3(0.07600, 0.90834, 0.01566),
    vec3(0.02840, 0.13383, 0.83777)
);

vec3 ToneMap(vec3 c) {
    return saturate(mul(ToneMat, c));
}

void main() {
    float mask = texSample2D(g_Texture1, v_TexCoord);
    float depth = mask;
    depth *= (depth < 0.6) * 6.0;
    vec3 graded = mix(0.5, ToneMap(texSample2D(g_Texture0, v_TexCoord) * g_Strength), saturate(depth));
    gl_FragColor = vec4(graded, 1.0);
}
"#;
        let fs = translate_we_shader(
            frag,
            WeShaderStage::Fragment,
            &BTreeMap::new(),
            None,
            |_| None,
        )
        .expect("Workshop HLSL idioms translate cleanly to valid WGSL");
        assert!(fs.wgsl.contains("@fragment"));
    }

    #[test]
    fn patches_uniform_scalar_arrays_to_vec4_for_wgsl_uniform_stride_compliance() {
        let frag = r#"
uniform sampler2D g_Texture0;
uniform float g_AudioSpectrum64Left[64];
uniform float g_AudioSpectrum64Right[64];
varying vec2 v_TexCoord;

void main() {
    int idx = int(clamp(v_TexCoord.x * 63.0, 0.0, 63.0));
    float amp = (g_AudioSpectrum64Left[idx] + g_AudioSpectrum64Right[idx]) * 0.5;
    vec4 base = texSample2D(g_Texture0, v_TexCoord);
    gl_FragColor = vec4(base.rgb + vec3(amp), 1.0);
}
"#;
        let fs = translate_we_shader(
            frag,
            WeShaderStage::Fragment,
            &BTreeMap::new(),
            None,
            |_| None,
        )
        .expect("audio spectrum shader translates cleanly");
        assert!(
            fs.wgsl
                .contains("g_AudioSpectrum64Left: array<vec4<f32>, 64>"),
            "expected vec4 uniform array in WGSL:\n{}",
            fs.wgsl
        );
        assert!(
            fs.wgsl.contains("].x"),
            "expected .x swizzle on uniform array read in WGSL:\n{}",
            fs.wgsl
        );
    }

    /// Copying the whole spectrum for every pixel made the bars of a scene take half of its frame.
    #[test]
    fn an_array_that_is_only_read_by_index_is_not_copied() {
        let bars = |read: &str| {
            let frag = format!(
                "uniform float g_AudioSpectrum64Left[64]; // {{\"hidden\":true}}\n\
                 varying vec2 v_TexCoord;\n\
                 #define SPECTRUM g_AudioSpectrum64Left // left\n\
                 float first(float all[64]) {{ return all[0]; }}\n\
                 void main() {{ gl_FragColor = vec4(vec3({read}), 1.0); }}\n"
            );
            let options = BTreeMap::new();
            translate_we_shader(&frag, WeShaderStage::Fragment, &options, None, |_| None)
                .expect("bars")
                .wgsl
        };
        for by_index in [
            "g_AudioSpectrum64Left[int(v_TexCoord.x * 63.0)]",
            "SPECTRUM[int(v_TexCoord.x * 63.0)]",
        ] {
            let wgsl = bars(by_index);
            assert!(!wgsl.contains("loop"), "{wgsl}");
        }
        for whole in ["first(g_AudioSpectrum64Left)", "first(SPECTRUM)"] {
            assert!(bars(whole).contains("loop"), "{whole} needs the copy");
        }
    }

    #[test]
    fn resolves_sampler_define_aliases_unpacks_audio_array_args_and_rewrites_uint_modulo() {
        // 1. Sampler `#define` alias (WE stock `generic.frag` pattern).
        let frag_alias = r#"
uniform sampler2D g_Texture0;
uniform sampler2D g_Texture1;
#define g_NormalMapSampler g_Texture1
varying vec2 v_TexCoord;
void main() {
    vec4 a = texSample2D(g_Texture0, v_TexCoord);
    vec4 n = texSample2D(g_NormalMapSampler, v_TexCoord);
    gl_FragColor = vec4(a.rgb * n.rgb, 1.0);
}
"#;
        let fs_alias = translate_we_shader(
            frag_alias,
            WeShaderStage::Fragment,
            &BTreeMap::new(),
            None,
            |_| None,
        )
        .expect("sampler #define alias translates cleanly");
        assert!(fs_alias.wgsl.contains("@fragment"));

        // 2. Scalar uniform array passed by value to a helper function (WE stock `pulse.vert`).
        let vert_audio = r#"
uniform mat4 g_ModelViewProjectionMatrix;
uniform float g_AudioSpectrum16Left[16];
uniform float g_AudioSpectrum16Right[16];
attribute vec3 a_Position;
attribute vec2 a_TexCoord;
varying float v_Pulse;
float CreateAudioResponse(float l[16], float r[16]) {
    return (l[0] + r[0]) * 0.5;
}
void main() {
    gl_Position = mul(vec4(a_Position, 1.0), g_ModelViewProjectionMatrix);
    v_Pulse = CreateAudioResponse(g_AudioSpectrum16Left, g_AudioSpectrum16Right);
}
"#;
        let vs_audio = translate_we_shader(
            vert_audio,
            WeShaderStage::Vertex,
            &BTreeMap::new(),
            None,
            |_| None,
        )
        .expect("audio array passed to helper function translates cleanly");
        assert!(
            naga::front::wgsl::parse_str(&vs_audio.wgsl).is_ok(),
            "unpacked audio WGSL must parse cleanly:\n{}",
            vs_audio.wgsl
        );

        // 3. HLSL-style `uint x = float_expr % N` (Workshop `Simple_Audio_Bars` pattern).
        let frag_mod = r#"
#define RESOLUTION 16
uniform float g_AudioSpectrum16Left[16];
varying vec2 v_TexCoord;
void main() {
    float frequency = floor(v_TexCoord.x * 16.0);
    uint barFreq1 = frequency % RESOLUTION;
    uint barFreq2 = (barFreq1 + 1) % RESOLUTION;
    float v = (g_AudioSpectrum16Left[barFreq1] + g_AudioSpectrum16Left[barFreq2]) * 0.5;
    gl_FragColor = vec4(vec3(v), 1.0);
}
"#;
        let fs_mod = translate_we_shader(
            frag_mod,
            WeShaderStage::Fragment,
            &BTreeMap::new(),
            None,
            |_| None,
        )
        .expect("HLSL uint modulo translates cleanly");
        assert!(
            naga::front::wgsl::parse_str(&fs_mod.wgsl).is_ok(),
            "uint modulo WGSL must parse cleanly:\n{}",
            fs_mod.wgsl
        );

        // 4. Custom particle shader vertex/fragment attributes (`a_Color`, `a_TexCoordVec4`, `a_TexCoordC2`).
        let part_vert = r#"
uniform mat4 g_ModelViewProjectionMatrix;
uniform vec3 g_Color1; // {"material":"color1","default":"1 1 1"}
uniform vec3 g_Color2; // {"material":"color2","default":"0 0 1"}
attribute vec3 a_Position;
attribute vec4 a_TexCoordVec4;
attribute vec4 a_Color;
attribute vec2 a_TexCoordC2;
varying vec2 v_TexCoord;
varying vec4 v_Color;
varying float v_Blur;
void main() {
    v_Blur = smoothstep(-1.0, 1.0, a_Position.z);
    v_TexCoord = a_TexCoordVec4.xy;
    v_Color = vec4(mix(g_Color1, g_Color2, a_Color.r), a_Color.a * 0.5);
    gl_Position = mul(vec4(a_Position + vec3(a_TexCoordC2, 0.0), 1.0), g_ModelViewProjectionMatrix);
}
"#;
        let part_frag = r#"
uniform sampler2D g_Texture0;
varying vec2 v_TexCoord;
varying vec4 v_Color;
varying float v_Blur;
void main() {
    float a = texSample2D(g_Texture0, v_TexCoord).r;
    float blur = v_Blur * 0.4;
    a = smoothstep(0.4 - blur, 0.5 + blur, a);
    gl_FragColor = v_Color * a;
}
"#;
        let (pvs, pfs) = translate_we_shader_pair(part_vert, part_frag, &BTreeMap::new(), |_| None)
            .expect("custom particle shader pair translates cleanly");
        assert!(pvs.wgsl.contains("@location(5)"));
        assert!(pvs.wgsl.contains("@location(7)"));
        assert!(pvs.wgsl.contains("@location(8)"));
        assert!(pfs.wgsl.contains("@fragment"));

        // 5. HLSL implicit narrowing varying assignment (`vec2 = vec4` as in WE `cloudmotion.vert`).
        let narrow_vert = r#"
uniform mat4 g_ModelViewProjectionMatrix;
attribute vec3 a_Position;
attribute vec2 a_TexCoord;
varying vec4 v_TexCoord;
varying vec2 v_NoiseCoord;
void main() {
    gl_Position = mul(vec4(a_Position, 1.0), g_ModelViewProjectionMatrix);
    v_TexCoord = vec4(a_TexCoord, 0.0, 0.0);
    v_NoiseCoord = v_TexCoord;
}
"#;
        let vs_narrow = translate_we_shader(
            narrow_vert,
            WeShaderStage::Vertex,
            &BTreeMap::new(),
            None,
            |_| None,
        )
        .expect("HLSL vec2 = vec4 narrowing varying assignment translates cleanly");
        assert!(
            naga::front::wgsl::parse_str(&vs_narrow.wgsl).is_ok(),
            "narrowing varying WGSL must parse cleanly:\n{}",
            vs_narrow.wgsl
        );

        // 6. Trailing semicolon on `#elif` and HLSL float array subscript (`left[i]`).
        let float_idx_frag = r#"
uniform float g_AudioSpectrum32Left[32];
varying vec2 v_TexCoord;
void main() {
#if AUDIOSAMPLES == 16
    float v = 0.0;
#elif AUDIOSAMPLES == 32;
    float i = floor(v_TexCoord.x * 32.0);
    float v = g_AudioSpectrum32Left[i];
#endif
    gl_FragColor = vec4(vec3(v), 1.0);
}
"#;
        let mut combos = BTreeMap::new();
        combos.insert("AUDIOSAMPLES".to_string(), 32);
        let fs_fidx = translate_we_shader(
            float_idx_frag,
            WeShaderStage::Fragment,
            &combos,
            None,
            |_| None,
        )
        .expect("float array subscript + #elif semicolon translates cleanly");
        assert!(
            naga::front::wgsl::parse_str(&fs_fidx.wgsl).is_ok(),
            "float subscript WGSL must parse cleanly:\n{}",
            fs_fidx.wgsl
        );

        // 7. FXAA-style vec4 UV arithmetic inside `texSample2D` + `float x = CAST2(...)` narrowing.
        let fxaa_frag = r#"
uniform sampler2D g_Texture0;
uniform float u_spanMax;
varying vec4 v_TexCoord;
void main() {
    float mask = texSample2D(g_Texture0, v_TexCoord - vec2(0.0, v_TexCoord.w)).r;
    float span = CAST2(mask * u_spanMax);
    gl_FragColor = vec4(vec3(span), 1.0);
}
"#;
        let fs_fxaa = translate_we_shader(
            fxaa_frag,
            WeShaderStage::Fragment,
            &BTreeMap::new(),
            None,
            |_| None,
        )
        .expect("FXAA vec4 UV narrowing + float = CAST2(...) translates cleanly");
        assert!(
            naga::front::wgsl::parse_str(&fs_fxaa.wgsl).is_ok(),
            "FXAA WGSL must parse cleanly:\n{}",
            fs_fxaa.wgsl
        );

        // 8. HLSL type aliases (`float2/3/4`, `half3`, `float2x2`) + `static const`.
        let hlsl_alias_frag = r#"
uniform sampler2D g_Texture0;
varying vec2 v_TexCoord;
static const float GAIN = 1.25;
void main() {
    float2 uv = v_TexCoord;
    half3 tint = half3(1.0, 0.9, 0.8);
    float4 col = texSample2D(g_Texture0, uv);
    gl_FragColor = float4(col.rgb * tint * GAIN, col.a);
}
"#;
        let fs_alias = translate_we_shader(
            hlsl_alias_frag,
            WeShaderStage::Fragment,
            &BTreeMap::new(),
            None,
            |_| None,
        )
        .expect("HLSL floatN/halfN aliases + static const translate cleanly");
        assert!(
            naga::front::wgsl::parse_str(&fs_alias.wgsl).is_ok(),
            "HLSL alias WGSL must parse cleanly:\n{}",
            fs_alias.wgsl
        );

        // 9. HLSL `int x = step(...)` implicit float->int init + `int *= bool` multiplication.
        let int_bool_frag = r#"
varying vec2 v_TexCoord;
void main() {
    bool isLeft = v_TexCoord.x < 0.5;
    int bar = step(v_TexCoord.y, 0.5);
    bar *= isLeft;
    gl_FragColor = vec4(vec3(float(bar)), 1.0);
}
"#;
        let fs_ib = translate_we_shader(
            int_bool_frag,
            WeShaderStage::Fragment,
            &BTreeMap::new(),
            None,
            |_| None,
        )
        .expect("HLSL int=step() + int*=bool translates cleanly");
        assert!(
            naga::front::wgsl::parse_str(&fs_ib.wgsl).is_ok(),
            "int=step() + int*=bool WGSL must parse cleanly:\n{}",
            fs_ib.wgsl
        );
    }

    #[test]
    fn frame_alpha_output_mode_wraps_main_with_early_return() {
        let frag = r#"
uniform sampler2D g_Texture0;
varying vec2 v_TexCoord;
void main() {
    vec4 col = texSample2D(g_Texture0, v_TexCoord);
    if (col.a < 0.01) {
        gl_FragColor = vec4(1.0, 0.8, 0.0, 0.0);
        return;
    }
    gl_FragColor = col;
}
"#;
        // Mode 1: premultiply RGB by alpha (screen / multiply / lighten).
        let mut combos = BTreeMap::new();
        combos.insert("FRAME_ALPHA_OUTPUT_MODE".to_string(), 1);
        let fs_premul = translate_we_shader(frag, WeShaderStage::Fragment, &combos, None, |_| None)
            .expect("FRAME_ALPHA_OUTPUT_MODE=1 translates cleanly");
        assert!(
            naga::front::wgsl::parse_str(&fs_premul.wgsl).is_ok(),
            "Mode 1 WGSL must parse cleanly:\n{}",
            fs_premul.wgsl
        );
        assert!(
            fs_premul.wgsl.contains("_we_orig_main"),
            "Mode 1 should wrap original main so early returns still weight RGB by alpha:\n{}",
            fs_premul.wgsl
        );

        // Mode 2: mix(1.0, rgb, alpha) (darken).
        combos.insert("FRAME_ALPHA_OUTPUT_MODE".to_string(), 2);
        let fs_darken = translate_we_shader(frag, WeShaderStage::Fragment, &combos, None, |_| None)
            .expect("FRAME_ALPHA_OUTPUT_MODE=2 translates cleanly");
        assert!(
            naga::front::wgsl::parse_str(&fs_darken.wgsl).is_ok(),
            "Mode 2 WGSL must parse cleanly:\n{}",
            fs_darken.wgsl
        );
        assert!(
            fs_darken.wgsl.contains("_we_orig_main") && fs_darken.wgsl.contains("mix("),
            "Mode 2 should wrap original main with mix(1.0, rgb, a):\n{}",
            fs_darken.wgsl
        );
    }

    #[test]
    fn translates_issue7_workshop_hlsl_patterns() {
        // 1. Global runtime `const` referencing a uniform (e.g. `phantomtransitionfx.frag`).
        let runtime_const_frag = r#"
uniform sampler2D g_Texture0;
uniform float u_Feather;
varying vec2 v_TexCoord;
const float FEATHER = u_Feather * 0.5;
void main() {
    vec4 col = texSample2D(g_Texture0, v_TexCoord);
    gl_FragColor = vec4(col.rgb * FEATHER, col.a);
}
"#;
        let fs_const = translate_we_shader(
            runtime_const_frag,
            WeShaderStage::Fragment,
            &BTreeMap::new(),
            None,
            |_| None,
        )
        .expect("global runtime const referencing uniform translates cleanly");
        assert!(
            naga::front::wgsl::parse_str(&fs_const.wgsl).is_ok(),
            "runtime const WGSL must parse cleanly:\n{}",
            fs_const.wgsl
        );

        // 2. HLSL scalar ternary condition (e.g. `frame_builder.frag`).
        let scalar_ternary_frag = r#"
uniform sampler2D g_Texture0;
varying vec2 v_TexCoord;
void main() {
    vec4 a = texSample2D(g_Texture0, v_TexCoord);
    vec4 b = vec4(0.0, 0.0, 0.0, 1.0);
    float outside = step(0.5, v_TexCoord.x);
    vec4 final = outside ? a : b;
    gl_FragColor = final;
}
"#;
        let fs_tern = translate_we_shader(
            scalar_ternary_frag,
            WeShaderStage::Fragment,
            &BTreeMap::new(),
            None,
            |_| None,
        )
        .expect("HLSL scalar ternary condition translates cleanly");
        assert!(
            naga::front::wgsl::parse_str(&fs_tern.wgsl).is_ok(),
            "scalar ternary WGSL must parse cleanly:\n{}",
            fs_tern.wgsl
        );

        // 3. Fragment varying mutated on the LHS (e.g. `geometric_transform.frag`).
        let mutated_varying_frag = r#"
uniform sampler2D g_Texture0;
varying vec2 v_TexCoord;
void main() {
    v_TexCoord.y += 0.1;
    v_TexCoord.x = fract(v_TexCoord.x);
    gl_FragColor = texSample2D(g_Texture0, v_TexCoord);
}
"#;
        let fs_mut = translate_we_shader(
            mutated_varying_frag,
            WeShaderStage::Fragment,
            &BTreeMap::new(),
            None,
            |_| None,
        )
        .expect("mutated fragment varying translates cleanly");
        assert!(
            naga::front::wgsl::parse_str(&fs_mut.wgsl).is_ok(),
            "mutated fragment varying WGSL must parse cleanly:\n{}",
            fs_mut.wgsl
        );

        // 4. Local `vec4` implicitly narrowed inside a `vec2` expression (e.g. `iris_movement__.vert`).
        let narrow_local_vert = r#"
uniform mat4 g_ModelViewProjectionMatrix;
uniform vec2 g_CursorScale;
attribute vec3 a_Position;
attribute vec2 a_TexCoord;
varying vec2 v_TexCoord;
void main() {
    vec4 transformedCursorPosition = vec4(a_Position, 1.0);
    vec2 da = transformedCursorPosition * g_CursorScale * 0.001;
    v_TexCoord = a_TexCoord + da;
    gl_Position = mul(vec4(a_Position, 1.0), g_ModelViewProjectionMatrix);
}
"#;
        let vs_narrow_local = translate_we_shader(
            narrow_local_vert,
            WeShaderStage::Vertex,
            &BTreeMap::new(),
            None,
            |_| None,
        )
        .expect("local vec4 narrowed inside vec2 expression translates cleanly");
        assert!(
            naga::front::wgsl::parse_str(&vs_narrow_local.wgsl).is_ok(),
            "local vec4 narrowing WGSL must parse cleanly:\n{}",
            vs_narrow_local.wgsl
        );
    }

    fn frag(src: &str) -> Result<TranslatedShader, ShaderTranslateError> {
        translate_we_shader(src, WeShaderStage::Fragment, &BTreeMap::new(), None, |_| {
            None
        })
    }

    #[test]
    fn retries_hlsl_implicit_conversions() {
        let cases = [
            // vec2 -> float, vec4 -> vec2 and vec4 -> vec3 truncation.
            "uniform vec2 g_P;\nuniform sampler2D g_Texture0;\nvarying vec4 v_T;\nvoid main() {\n float p = g_P * 0.5;\n vec4 t = texSample2D(g_Texture0, v_T.xy - (0.1 * v_T + p));\n vec3 c = vec4(t.r, t.g, t.b, 0.1);\n gl_FragColor = vec4(c, 1.0);\n}",
            // Scalar splat, several declarators and an int return value.
            "varying vec2 v_T;\nfloat f(float a) { if (a > 1.0) { return 0; } return a; }\nvoid main() {\n vec2 r = 0.0, q = 1;\n float c[2], k;\n k = f(v_T.x);\n c[0] = k; c[1] = 0;\n gl_FragColor = vec4(r + q, c[0], c[1]);\n}",
            // `int *= float` and a local alias of a uniform array.
            "uniform float g_A[16];\nvarying vec2 v_T;\nvoid main() {\n float a[] = g_A;\n int bar = int(step(1 - v_T.y, a[3]));\n bar *= step(v_T.x, 0.5);\n gl_FragColor = vec4(bar);\n}",
            // Mixed intrinsic arguments and `mul` with a scalar.
            "varying vec4 v_T;\nvoid main() {\n vec3 m = mix(v_T, v_T.xyz, step(0, v_T.x));\n m *= mul(2, v_T.y);\n gl_FragColor = vec4(max(m, v_T), 1);\n}",
        ];
        for src in cases {
            if let Err(err) = frag(src) {
                panic!("{err}\n{src}");
            }
        }
    }

    #[test]
    fn retry_keeps_original_error_for_broken_shaders() {
        assert!(frag("void main() { gl_FragColor = undefined_fn(1.0); }").is_err());
    }

    #[test]
    fn directives_without_space_are_evaluated() {
        let src = "#define A 1\nvoid main() {\n#if(A == 1)\n gl_FragColor = vec4(1.0);\n#else\n broken\n#endif\n}";
        assert!(frag(src).is_ok());
    }

    #[test]
    fn packs_varyings_beyond_the_register_limit() {
        let vert = "uniform mat4 g_M;\nattribute vec3 a_Position;\nattribute vec2 a_TexCoord;\nvarying vec2 v_T;\nvarying vec2 v_K[49];\nvoid main() {\n gl_Position = mul(vec4(a_Position, 1.0), g_M);\n v_T = a_TexCoord;\n for (int i = 0; i < 49; i++) { v_K[i] = a_TexCoord + float(i); }\n}";
        let frag = "varying vec2 v_T;\nvarying vec2 v_K[49];\nvoid main() {\n vec2 s = v_T;\n for (int i = 0; i < 49; i++) { s += v_K[i]; }\n gl_FragColor = vec4(s, 0.0, 1.0);\n}";
        let (vs, fs) = translate_we_shader_pair(vert, frag, &BTreeMap::new(), |_| None)
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(vs.wgsl.contains("@location(25)") && !vs.wgsl.contains("@location(26)"));
        assert!(fs.wgsl.contains("@location(25)") && !fs.wgsl.contains("@location(26)"));
    }

    #[test]
    fn widens_vertex_outputs_narrower_than_the_fragment_input() {
        let vert = "attribute vec3 a_Position;\nvarying vec2 v_T;\nvoid main() {\n gl_Position = vec4(a_Position, 1.0);\n v_T = a_Position.xy;\n}";
        let frag = "varying vec4 v_T;\nvoid main() { v_T.x += 0.5; gl_FragColor = v_T; }";
        let (_, fs) = translate_we_shader_pair(vert, frag, &BTreeMap::new(), |_| None)
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(fs.wgsl.contains("vec2<f32>"));
    }
}
