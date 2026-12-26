//! Render pipelines whose shaders can come already compiled from the wallpaper cache.
//!
//! `wgpu` receives WGSL and, on DirectX 12, turns it into HLSL and compiles that on every load. It
//! also takes shaders that are already compiled (`PASSTHROUGH_SHADERS`), so with the wallpaper cache
//! on, those two steps happen here and the result is kept. Without the cache, or if anything does
//! not fit, the pipeline is created from the WGSL as always.

/// One stage of a pipeline.
pub(crate) struct Stage<'a> {
    pub wgsl: &'a str,
    /// Only the compiled shaders of Windows need it.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub entry_point: &'a str,
}

/// The shaders of a pipeline, and the layout entries of its bind groups in order.
pub(crate) struct Shaders<'a> {
    pub label: &'a str,
    pub vertex: Stage<'a>,
    pub fragment: Stage<'a>,
    /// Only the compiled shaders of Windows need it.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub groups: &'a [&'a [wgpu::BindGroupLayoutEntry]],
}

/// Creates the pipeline that `build` describes for the modules of its vertex and fragment stages.
pub(crate) fn create(
    device: &wgpu::Device,
    shaders: &Shaders<'_>,
    build: impl Fn(&wgpu::ShaderModule, &wgpu::ShaderModule) -> wgpu::RenderPipeline,
) -> wgpu::RenderPipeline {
    #[cfg(windows)]
    if let Some(pipeline) = precompiled::create(device, shaders, &build) {
        return pipeline;
    }
    let module = |stage: &Stage<'_>, kind: &str| {
        device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some(&format!("{}-{kind}", shaders.label)),
            source: wgpu::ShaderSource::Wgsl(stage.wgsl.into()),
        })
    };
    let vertex = module(&shaders.vertex, "vs");
    if shaders.vertex.wgsl == shaders.fragment.wgsl {
        return build(&vertex, &vertex);
    }
    build(&vertex, &module(&shaders.fragment, "fs"))
}

#[cfg(windows)]
mod precompiled {
    use std::sync::atomic::{AtomicBool, Ordering};

    use naga::ShaderStage;
    use naga::back::hlsl;
    use naga::back::pipeline_constants::process_overrides;
    use naga::valid::{Capabilities, ModuleInfo, ValidationFlags, Validator};
    use windows::Win32::Graphics::Direct3D::Fxc::{D3DCOMPILE_ENABLE_STRICTNESS, D3DCompile};
    use windows::Win32::Graphics::Direct3D::ID3DBlob;
    use windows::core::PCSTR;

    use super::{Shaders, Stage};
    use crate::shader_store;

    /// Set when `wgpu` refuses a pipeline made here; the rest of the process uses the normal way.
    static REFUSED: AtomicBool = AtomicBool::new(false);

    pub(super) fn create(
        device: &wgpu::Device,
        shaders: &Shaders<'_>,
        build: &impl Fn(&wgpu::ShaderModule, &wgpu::ShaderModule) -> wgpu::RenderPipeline,
    ) -> Option<wgpu::RenderPipeline> {
        let usable = shader_store::in_use()
            && !REFUSED.load(Ordering::Relaxed)
            && device
                .features()
                .contains(wgpu::Features::PASSTHROUGH_SHADERS);
        usable.then(|| compile_and_build(device, shaders, build))?
    }

    fn compile_and_build(
        device: &wgpu::Device,
        shaders: &Shaders<'_>,
        build: &impl Fn(&wgpu::ShaderModule, &wgpu::ShaderModule) -> wgpu::RenderPipeline,
    ) -> Option<wgpu::RenderPipeline> {
        let (vertex, fragment) = match bytecode(shaders) {
            Ok(both) => both,
            Err(error) => {
                tracing::debug!(label = shaders.label, %error, "shader left to wgpu");
                return None;
            }
        };
        let module = |stage: &Stage<'_>, bytecode: Vec<u8>| {
            let entry_points = [wgpu::PassthroughShaderEntryPoint {
                name: stage.entry_point.into(),
                workgroup_size: (0, 0, 0),
            }];
            let descriptor = wgpu::ShaderModuleDescriptorPassthrough {
                label: Some(shaders.label),
                entry_points: entry_points.as_slice().into(),
                dxil: Some(bytecode.into()),
                ..Default::default()
            };
            // SAFETY: The bytecode comes from HLSL that naga wrote, with its bounds checks, from a
            // validated module, for the bind groups of this pipeline.
            unsafe { device.create_shader_module_passthrough(descriptor) }
        };
        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let pipeline = build(
            &module(&shaders.vertex, vertex),
            &module(&shaders.fragment, fragment),
        );
        if let Some(error) = pollster::block_on(scope.pop()) {
            tracing::warn!(label = shaders.label, %error, "compiled shaders refused");
            REFUSED.store(true, Ordering::Relaxed);
            return None;
        }
        Some(pipeline)
    }

    type Module = (naga::Module, ModuleInfo);

    fn parse(wgsl: &str) -> Result<Module, String> {
        let module = naga::front::wgsl::parse_str(wgsl).map_err(|e| e.to_string())?;
        let info = Validator::new(ValidationFlags::all(), Capabilities::all())
            .validate(&module)
            .map_err(|e| e.to_string())?;
        Ok((module, info))
    }

    /// The compiled vertex and fragment stages.
    fn bytecode(shaders: &Shaders<'_>) -> Result<(Vec<u8>, Vec<u8>), String> {
        let options = options(shaders.groups).ok_or("a binding of a kind not handled here")?;
        let vertex = parse(shaders.vertex.wgsl)?;
        let other = (shaders.vertex.wgsl != shaders.fragment.wgsl)
            .then(|| parse(shaders.fragment.wgsl))
            .transpose()?;
        let fragment = other.as_ref().unwrap_or(&vertex);
        // The vertex stage leaves out what the fragment stage does not read.
        let reads = hlsl::FragmentEntryPoint::new(&fragment.0, shaders.fragment.entry_point);
        Ok((
            compiled(
                &vertex,
                ShaderStage::Vertex,
                shaders.vertex.entry_point,
                reads,
                &options,
            )?,
            compiled(
                fragment,
                ShaderStage::Fragment,
                shaders.fragment.entry_point,
                None,
                &options,
            )?,
        ))
    }

    fn compiled(
        (module, info): &Module,
        stage: ShaderStage,
        entry_point: &str,
        fragment: Option<hlsl::FragmentEntryPoint<'_>>,
        options: &hlsl::Options,
    ) -> Result<Vec<u8>, String> {
        let pipeline_options = hlsl::PipelineOptions {
            entry_point: Some((stage, entry_point.to_owned())),
            multisampled: false,
        };
        // Leaves only what this entry point uses.
        let (module, info) = process_overrides(
            module,
            info,
            Some((stage, entry_point)),
            &Default::default(),
        )
        .map_err(|e| e.to_string())?;
        let mut source = String::new();
        let entry_point = hlsl::Writer::new(&mut source, options, &pipeline_options)
            .write(&module, &info, fragment.as_ref())
            .map_err(|e| e.to_string())?
            .entry_point_names
            .pop()
            .ok_or("no entry point")?
            .map_err(|e| e.to_string())?;
        let profile = match stage {
            ShaderStage::Vertex => "vs_5_1",
            _ => "ps_5_1",
        };
        shader_store::get_or_compile(&source, &entry_point, profile, || {
            compile(&source, &entry_point, profile)
        })
    }

    fn compile(source: &str, entry_point: &str, profile: &str) -> Result<Vec<u8>, String> {
        let entry_point = format!("{entry_point}\0");
        let profile = format!("{profile}\0");
        let bytes = |blob: &ID3DBlob| {
            // SAFETY: The blob owns this many bytes while it lives, and they are copied here.
            unsafe {
                std::slice::from_raw_parts(
                    blob.GetBufferPointer().cast::<u8>(),
                    blob.GetBufferSize(),
                )
            }
            .to_vec()
        };
        let (mut code, mut messages) = (None, None);
        // SAFETY: The source goes with its length, both names end in a zero and all of them outlive
        // the call.
        let result = unsafe {
            D3DCompile(
                source.as_ptr().cast(),
                source.len(),
                PCSTR::null(),
                None,
                None,
                PCSTR(entry_point.as_ptr()),
                PCSTR(profile.as_ptr()),
                D3DCOMPILE_ENABLE_STRICTNESS,
                0,
                &mut code,
                Some(&mut messages),
            )
        };
        match (result, code) {
            (Ok(()), Some(code)) => Ok(bytes(&code)),
            (result, _) => Err(format!(
                "{result:?}: {}",
                messages.map_or(String::new(), |m| String::from_utf8_lossy(&bytes(&m))
                    .into_owned())
            )),
        }
    }

    /// Where each resource goes, in the order in which the DirectX 12 backend of `wgpu` numbers
    /// them (`create_pipeline_layout`). `None` with a kind of binding that no shader here uses.
    fn options(groups: &[&[wgpu::BindGroupLayoutEntry]]) -> Option<hlsl::Options> {
        let mut options = hlsl::Options {
            fake_missing_bindings: false,
            ..Default::default()
        };
        options.sampler_heap_target.comparison_samplers = hlsl::BindTarget {
            register: 2048,
            ..Default::default()
        };
        let (mut buffers, mut textures) =
            (hlsl::BindTarget::default(), hlsl::BindTarget::default());
        for (group, entries) in (0..).zip(groups) {
            let mut entries: Vec<_> = entries.iter().collect();
            entries.sort_by_key(|entry| entry.binding);
            let mut samplers = 0;
            for entry in entries {
                let target = match entry.ty {
                    _ if entry.count.is_some() => return None,
                    wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        ..
                    } => next(&mut buffers),
                    wgpu::BindingType::Texture { .. } => next(&mut textures),
                    wgpu::BindingType::Sampler(_) => {
                        samplers += 1;
                        hlsl::BindTarget {
                            space: 255,
                            register: samplers - 1,
                            ..Default::default()
                        }
                    }
                    _ => return None,
                };
                let binding = entry.binding;
                options
                    .binding_map
                    .insert(naga::ResourceBinding { group, binding }, target);
            }
            if samplers > 0 {
                options
                    .sampler_buffer_binding_map
                    .insert(hlsl::SamplerIndexBufferKey { group }, next(&mut textures));
            }
        }
        options.special_constants_binding = Some(buffers);
        Some(options)
    }

    fn next(target: &mut hlsl::BindTarget) -> hlsl::BindTarget {
        let this = *target;
        target.register += 1;
        this
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        const SIZE: wgpu::Extent3d = wgpu::Extent3d {
            width: 1,
            height: 1,
            depth_or_array_layers: 1,
        };
        const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

        const VERTEX: &str = "
            @group(0) @binding(0) var<uniform> offset: vec4<f32>;
            struct Out { @builtin(position) at: vec4<f32>, @location(0) unread: vec2<f32>, @location(1) red: f32 }
            @vertex fn main(@builtin(vertex_index) i: u32) -> Out {
                let corner = vec2(f32((i << 1u) & 2u), f32(i & 2u)) * 2.0 - 1.0;
                return Out(vec4(corner, 0.0, 1.0) + offset, corner, offset.w + 0.2);
            }";
        /// Each resource leaves its mark on one channel, so two of them swapped would show.
        const FRAGMENT: &str = "
            @group(1) @binding(0) var<uniform> alpha: vec4<f32>;
            @group(1) @binding(1) var first: texture_2d<f32>;
            @group(1) @binding(2) var first_sampler: sampler;
            @group(1) @binding(5) var second: texture_2d<f32>;
            @group(1) @binding(6) var second_sampler: sampler;
            @fragment fn main(@location(1) red: f32) -> @location(0) vec4<f32> {
                return vec4(red, textureSample(first, first_sampler, vec2(0.5)).g,
                    textureSample(second, second_sampler, vec2(1.75, 0.5)).b, alpha.a);
            }";

        fn entry(binding: u32, ty: wgpu::BindingType) -> wgpu::BindGroupLayoutEntry {
            wgpu::BindGroupLayoutEntry {
                binding,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty,
                count: None,
            }
        }

        fn uniform() -> wgpu::BindingType {
            wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: None,
            }
        }

        fn image() -> wgpu::BindingType {
            wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            }
        }

        /// The numbering of `options` copies what `wgpu` does inside. If an update of `wgpu` changes
        /// it, this pipeline is refused or reads the wrong resource.
        #[test]
        fn wgpu_finds_every_resource_where_it_is_expected() {
            let mut instance = wgpu::InstanceDescriptor::new_without_display_handle();
            instance.backends = wgpu::Backends::DX12;
            let instance = wgpu::Instance::new(instance);
            // The software adapter of Windows: it is on every machine.
            let adapter =
                pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                    force_fallback_adapter: true,
                    ..Default::default()
                }))
                .expect("software adapter");
            let (device, queue) =
                pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
                    required_features: wgpu::Features::PASSTHROUGH_SHADERS,
                    required_limits: wgpu::Limits::downlevel_defaults(),
                    ..Default::default()
                }))
                .expect("device");

            let filtering = wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering);
            let first = [entry(0, uniform())];
            // Out of order, as nothing asks for them to be sorted.
            let second = [
                entry(5, image()),
                entry(6, filtering),
                entry(0, uniform()),
                entry(1, image()),
                entry(2, filtering),
            ];
            let layouts = [&first[..], &second[..]].map(|entries| {
                device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                    label: None,
                    entries,
                })
            });
            let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: None,
                bind_group_layouts: &[Some(&layouts[0]), Some(&layouts[1])],
                immediate_size: 0,
            });
            let shaders = Shaders {
                label: "test",
                vertex: Stage {
                    wgsl: VERTEX,
                    entry_point: "main",
                },
                fragment: Stage {
                    wgsl: FRAGMENT,
                    entry_point: "main",
                },
                groups: &[&first, &second],
            };
            let pipeline = compile_and_build(&device, &shaders, &|vertex, fragment| {
                device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                    label: None,
                    layout: Some(&layout),
                    vertex: wgpu::VertexState {
                        module: vertex,
                        entry_point: Some("main"),
                        buffers: &[],
                        compilation_options: Default::default(),
                    },
                    fragment: Some(wgpu::FragmentState {
                        module: fragment,
                        entry_point: Some("main"),
                        targets: &[Some(FORMAT.into())],
                        compilation_options: Default::default(),
                    }),
                    primitive: Default::default(),
                    depth_stencil: None,
                    multisample: Default::default(),
                    multiview_mask: None,
                    cache: None,
                })
            })
            .expect("accepted by wgpu");

            let uniform = |values: [f32; 4]| {
                let buffer = device.create_buffer(&wgpu::BufferDescriptor {
                    label: None,
                    size: 16,
                    usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
                queue.write_buffer(&buffer, 0, &values.map(f32::to_le_bytes).concat());
                buffer
            };
            let texture = |width: u32, texels: &[u8], usage| {
                let size = wgpu::Extent3d { width, ..SIZE };
                let texture = device.create_texture(&wgpu::TextureDescriptor {
                    label: None,
                    size,
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: FORMAT,
                    usage,
                    view_formats: &[],
                    texture_binding_view_dimension: None,
                });
                if !texels.is_empty() {
                    let layout = wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(width * 4),
                        rows_per_image: None,
                    };
                    queue.write_texture(texture.as_image_copy(), texels, layout, size);
                }
                texture
            };
            let sampler = |mode| {
                device.create_sampler(&wgpu::SamplerDescriptor {
                    address_mode_u: mode,
                    ..Default::default()
                })
            };
            let view = |texture: &wgpu::Texture| texture.create_view(&Default::default());
            let sampled = wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST;
            let (offset, alpha) = (uniform([0.0; 4]), uniform([0.0, 0.0, 0.0, 0.8]));
            let green = view(&texture(1, &[9, 102, 9, 9], sampled));
            // Past the edge, the clamped sampler gives the second texel and the mirrored one the first.
            let blue = view(&texture(2, &[9, 9, 9, 9, 9, 9, 153, 9], sampled));
            let samplers = [
                sampler(wgpu::AddressMode::MirrorRepeat),
                sampler(wgpu::AddressMode::ClampToEdge),
            ];
            let group = |layout, entries: &[(u32, wgpu::BindingResource<'_>)]| {
                let entries: Vec<_> = entries
                    .iter()
                    .map(|(binding, resource)| wgpu::BindGroupEntry {
                        binding: *binding,
                        resource: resource.clone(),
                    })
                    .collect();
                device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: None,
                    layout,
                    entries: &entries,
                })
            };
            let groups = [
                group(&layouts[0], &[(0, offset.as_entire_binding())]),
                group(
                    &layouts[1],
                    &[
                        (0, alpha.as_entire_binding()),
                        (1, wgpu::BindingResource::TextureView(&green)),
                        (2, wgpu::BindingResource::Sampler(&samplers[0])),
                        (5, wgpu::BindingResource::TextureView(&blue)),
                        (6, wgpu::BindingResource::Sampler(&samplers[1])),
                    ],
                ),
            ];
            let usage = wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC;
            let target = texture(1, &[], usage);
            let result = device.create_buffer(&wgpu::BufferDescriptor {
                label: None,
                size: 256,
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            });
            let mut encoder = device.create_command_encoder(&Default::default());
            {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &view(&target),
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations::default(),
                    })],
                    ..Default::default()
                });
                pass.set_pipeline(&pipeline);
                pass.set_bind_group(0, &groups[0], &[]);
                pass.set_bind_group(1, &groups[1], &[]);
                pass.draw(0..3, 0..1);
            }
            encoder.copy_texture_to_buffer(
                target.as_image_copy(),
                wgpu::TexelCopyBufferInfo {
                    buffer: &result,
                    layout: wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(256),
                        rows_per_image: None,
                    },
                },
                SIZE,
            );
            queue.submit([encoder.finish()]);
            result.map_async(wgpu::MapMode::Read, .., |mapped| mapped.expect("mapped"));
            device
                .poll(wgpu::PollType::wait_indefinitely())
                .expect("drawn");
            let pixel = result.get_mapped_range(..4).expect("mapped").to_vec();
            assert_eq!(pixel, [51, 102, 153, 204]);
        }
    }
}
