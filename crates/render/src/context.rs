//! `wgpu` instance, adapter, device, and presentation strategy management.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use raw_window_handle::{HasDisplayHandle, HasWindowHandle};

use crate::error::{RenderError, Result};

/// Flush threshold for staged `queue.write_texture` uploads during scene loading.
///
/// Keeping pending upload batches bounded (~8 MiB) prevents `wgpu`'s DX12 `UPLOAD` heap
/// (counted as Shared GPU Memory on discrete GPUs) from ballooning to the entire scene's
/// combined texture payload before frame 1 submits.
const TEXTURE_UPLOAD_FLUSH_BYTES: usize = 8 * 1024 * 1024;

/// DX12 swapchain presentation mechanism.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dx12PresentationMode {
    /// DirectComposition visual (`IDCompositionVisual`) automatically attached to the HWND.
    /// Preferred on Windows 11 24H2 `Raised Desktop` (`WS_EX_NOREDIRECTIONBITMAP`) for
    /// flip-model zero-redirection composition and transparency compatibility.
    DirectCompositionVisual,
    /// Traditional DXGI swapchain bound directly to the HWND (`CreateSwapChainForHwnd`).
    HwndSwapchain,
    /// Legacy D3D11 Blt-model swapchain (`DXGI_SWAP_EFFECT_DISCARD`) sharing frames zero-copy
    /// from D3D12 (`--presentation blt`). Always copies through DWM's redirection surface and can
    /// never promote to DirectFlip / Independent Flip (issue #30 workaround for Windows 10 NVIDIA).
    BltSwapchain,
}

/// GPU adapter power preference.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GpuPowerProfile {
    /// Prefer integrated / low-power GPU (e.g., AMD Radeon 780M / Intel iGPU) to avoid
    /// waking a laptop's discrete GPU for wallpapers. Default for maximum efficiency.
    LowPower,
    /// Prefer discrete / high-performance GPU (opt-in for heavy 3D scene wallpapers).
    HighPerformance,
}

/// Graphics backend selection preference.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GraphicsBackendPreference {
    /// DirectX 12 only (native Windows 10/11 backend supporting DirectComposition visuals).
    Dx12,
    /// Vulkan only.
    Vulkan,
    /// Prefer DX12, allow Vulkan fallback if DX12 is unavailable.
    Dx12WithVulkanFallback,
}

/// Resource descriptors (textures and buffers in bind groups) a device can hold at once.
const MAX_NON_SAMPLER_BINDINGS: u32 = 1 << 17;

/// Configuration for creating a `GpuContext`.
#[derive(Debug, Clone, Copy)]
pub struct GpuContextConfig {
    /// Graphics backend preference.
    pub backend: GraphicsBackendPreference,
    /// DX12 swapchain presentation strategy.
    pub dx12_presentation: Dx12PresentationMode,
    /// Preferred GPU power class.
    pub power_profile: GpuPowerProfile,
    /// Allow falling back to software rasterizer (WARP) when no hardware adapter matches.
    pub allow_software_fallback: bool,
}

impl Default for GpuContextConfig {
    fn default() -> Self {
        Self {
            #[cfg(windows)]
            backend: GraphicsBackendPreference::Dx12,
            #[cfg(not(windows))]
            backend: GraphicsBackendPreference::Vulkan,
            dx12_presentation: Dx12PresentationMode::DirectCompositionVisual,
            power_profile: GpuPowerProfile::LowPower,
            allow_software_fallback: true,
        }
    }
}

/// Metadata about the active GPU adapter.
#[derive(Debug, Clone)]
pub struct AdapterSummary {
    /// Adapter human-readable name.
    pub name: String,
    /// Graphics backend (e.g., `Dx12`, `Vulkan`).
    pub backend: wgpu::Backend,
    /// Device class (`IntegratedGpu`, `DiscreteGpu`, `Cpu`, ...).
    pub device_type: wgpu::DeviceType,
    /// Presentation strategy configured on the instance.
    pub dx12_presentation: Dx12PresentationMode,
}

/// Shared GPU context (`wgpu::Instance`, `Adapter`, `Device`, `Queue`) serving all monitors.
pub struct GpuContext {
    instance: wgpu::Instance,
    adapter: wgpu::Adapter,
    device: wgpu::Device,
    queue: wgpu::Queue,
    summary: AdapterSummary,
    device_lost: Arc<AtomicBool>,
    pending_upload_bytes: AtomicUsize,
    upload_flush_lock: Mutex<()>,
}

/// Guard of [`GpuContext::keep_awake`].
pub struct KeepAwake {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for KeepAwake {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// A graphics adapter and the instance it belongs to.
#[derive(Clone, Debug)]
pub struct ChosenAdapter {
    instance: wgpu::Instance,
    adapter: wgpu::Adapter,
}

impl ChosenAdapter {
    /// The instance the adapter belongs to; its surfaces have to come from it.
    #[must_use]
    pub const fn instance(&self) -> &wgpu::Instance {
        &self.instance
    }
}

impl GpuContext {
    /// Creates a `wgpu::Instance` configured for Windows efficiency and DX12 presentation mode.
    #[must_use]
    pub fn create_instance(config: GpuContextConfig) -> wgpu::Instance {
        let presentation_system = match config.dx12_presentation {
            Dx12PresentationMode::DirectCompositionVisual => {
                wgpu::Dx12SwapchainKind::DxgiFromVisual
            }
            Dx12PresentationMode::HwndSwapchain | Dx12PresentationMode::BltSwapchain => {
                wgpu::Dx12SwapchainKind::DxgiFromHwnd
            }
        };

        let mut backend_options = wgpu::BackendOptions::default();
        backend_options.dx12.presentation_system = presentation_system;

        let backends = match config.backend {
            GraphicsBackendPreference::Dx12 => wgpu::Backends::DX12,
            GraphicsBackendPreference::Vulkan => wgpu::Backends::VULKAN,
            GraphicsBackendPreference::Dx12WithVulkanFallback => {
                wgpu::Backends::DX12 | wgpu::Backends::VULKAN
            }
        };

        let desc = wgpu::InstanceDescriptor {
            backends,
            flags: wgpu::InstanceFlags::default(),
            memory_budget_thresholds: wgpu::MemoryBudgetThresholds::default(),
            backend_options,
            display: None,
        };
        wgpu::Instance::new(desc)
    }

    /// Creates a `wgpu::Surface<'static>` from any window exposing `HasWindowHandle` + `HasDisplayHandle`.
    ///
    /// # Safety
    /// The caller must ensure the underlying Win32 `HWND` outlives the returned `wgpu::Surface<'static>`.
    pub unsafe fn create_surface_for_window<W>(
        instance: &wgpu::Instance,
        window: &W,
    ) -> Result<wgpu::Surface<'static>>
    where
        W: HasWindowHandle + HasDisplayHandle,
    {
        let raw_window_handle = window
            .window_handle()
            .map_err(|e| RenderError::InvalidWindowHandle(e.to_string()))?
            .as_raw();
        let raw_display_handle = window
            .display_handle()
            .map_err(|e| RenderError::InvalidWindowHandle(e.to_string()))?
            .as_raw();

        let target = wgpu::SurfaceTargetUnsafe::RawHandle {
            raw_display_handle: Some(raw_display_handle),
            raw_window_handle,
        };

        // SAFETY: Caller guarantees the native HWND outlives the returned `wgpu::Surface<'static>`.
        unsafe { instance.create_surface_unsafe(target) }
            .map_err(|e| RenderError::SurfaceCreation(e.to_string()))
    }

    /// Initializes a `GpuContext`, optionally ensuring adapter compatibility with `compatible_surface`.
    pub fn new(
        instance: wgpu::Instance,
        compatible_surface: Option<&wgpu::Surface<'_>>,
        config: GpuContextConfig,
    ) -> Result<Self> {
        let power_preference = match config.power_profile {
            GpuPowerProfile::LowPower => wgpu::PowerPreference::LowPower,
            GpuPowerProfile::HighPerformance => wgpu::PowerPreference::HighPerformance,
        };

        let adapter_res =
            pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                power_preference,
                compatible_surface,
                force_fallback_adapter: false,
                apply_limit_buckets: false,
            }));

        let adapter = match adapter_res {
            Ok(a) => a,
            Err(primary_err) if config.allow_software_fallback => {
                tracing::warn!(
                    error = %primary_err,
                    "primary GPU adapter unavailable; falling back to software rasterizer"
                );
                pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                    power_preference,
                    compatible_surface,
                    force_fallback_adapter: true,
                    apply_limit_buckets: false,
                }))
                .map_err(|e| RenderError::AdapterNotFound(e.to_string()))?
            }
            Err(err) => return Err(RenderError::AdapterNotFound(err.to_string())),
        };
        Self::on_adapter(ChosenAdapter { instance, adapter }, config)
    }

    /// The adapter in use, to open it again later.
    #[must_use]
    pub fn chosen_adapter(&self) -> ChosenAdapter {
        ChosenAdapter {
            instance: self.instance.clone(),
            adapter: self.adapter.clone(),
        }
    }

    /// Opens a device on an adapter chosen before. Choosing creates a device on every GPU of the
    /// machine, which is slow and wakes up the ones that are not going to be used.
    pub fn on_adapter(chosen: ChosenAdapter, config: GpuContextConfig) -> Result<Self> {
        let ChosenAdapter { instance, adapter } = chosen;
        let info = adapter.get_info();
        tracing::info!(
            adapter = %info.name,
            backend = ?info.backend,
            device_type = ?info.device_type,
            dx12_presentation = ?config.dx12_presentation,
            "initialized wgpu adapter"
        );

        let mut required_features = wgpu::Features::empty();
        if adapter
            .features()
            .contains(wgpu::Features::TEXTURE_COMPRESSION_BC)
        {
            required_features |= wgpu::Features::TEXTURE_COMPRESSION_BC;
        }
        // For the compiled shaders of the wallpaper cache.
        #[cfg(windows)]
        if info.backend == wgpu::Backend::Dx12 && crate::shader_store::in_use() {
            required_features |= adapter.features() & wgpu::Features::PASSTHROUGH_SHADERS;
        }

        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("frame-rust-device"),
            required_features,
            required_limits: wgpu::Limits {
                // Effects passing a neighbourhood of UVs (outlines, oscilloscopes) need more
                // varyings than the downlevel default allows.
                max_inter_stage_shader_variables: adapter.limits().max_inter_stage_shader_variables,
                // Direct3D 12 allocates a heap for this many resource descriptors up front, and
                // the default of a million costs some 30 MB that no scene uses. The heaviest
                // scene tried needs a few thousand.
                max_non_sampler_bindings: MAX_NON_SAMPLER_BINDINGS,
                ..wgpu::Limits::downlevel_defaults().using_resolution(adapter.limits())
            },
            default_queue: wgpu::QueueDescriptor {
                label: Some("frame-rust-queue"),
            },
            memory_hints: wgpu::MemoryHints::Manual {
                suballocated_device_memory_block_size: (4 * 1024 * 1024)..(8 * 1024 * 1024),
            },
            trace: wgpu::Trace::Off,
            experimental_features: wgpu::ExperimentalFeatures::disabled(),
        }))
        .map_err(|e| RenderError::DeviceRequest(e.to_string()))?;

        let device_lost = Arc::new(AtomicBool::new(false));
        let lost_flag = Arc::clone(&device_lost);
        device.set_device_lost_callback(move |reason, message| {
            tracing::error!(?reason, %message, "GPU device lost");
            lost_flag.store(true, Ordering::Release);
        });

        Ok(Self {
            instance,
            adapter,
            device,
            queue,
            summary: AdapterSummary {
                name: info.name,
                backend: info.backend,
                device_type: info.device_type,
                dx12_presentation: config.dx12_presentation,
            },
            device_lost,
            pending_upload_bytes: AtomicUsize::new(0),
            upload_flush_lock: Mutex::new(()),
        })
    }

    /// Returns the underlying `wgpu::Instance`.
    #[must_use]
    pub const fn instance(&self) -> &wgpu::Instance {
        &self.instance
    }

    /// Returns the active `wgpu::Adapter`.
    #[must_use]
    pub const fn adapter(&self) -> &wgpu::Adapter {
        &self.adapter
    }

    /// Returns the active `wgpu::Device`.
    #[must_use]
    pub const fn device(&self) -> &wgpu::Device {
        &self.device
    }

    /// Every GPU allocation wgpu holds, largest first, for memory investigations. `None` where
    /// the backend cannot say. Video decoders and swapchains are not part of it.
    #[must_use]
    pub fn memory_report(&self) -> Option<String> {
        use std::fmt::Write as _;
        let report = self.device.generate_allocator_report()?;
        let mib = |bytes: u64| bytes as f64 / (1024.0 * 1024.0);
        let mut allocations = report.allocations;
        allocations.sort_by_key(|a| std::cmp::Reverse(a.size));
        let mut text = format!(
            "gpu memory: {:.1} MB allocated, {:.1} MB reserved, {} allocations\n",
            mib(report.total_allocated_bytes),
            mib(report.total_reserved_bytes),
            allocations.len()
        );
        for allocation in allocations.iter().take(60) {
            let _ = writeln!(
                text,
                "  {:8.2} MB  {}",
                mib(allocation.size),
                allocation.name
            );
        }
        Some(text)
    }

    /// Keeps an integrated GPU busy with next to nothing until the guard is dropped.
    ///
    /// The Intel driver waits for the GPU inside some allocations. With the GPU idle, nobody tells
    /// it that the work is done until the next tick of a slow timer, so loading a scene stopped for
    /// up to 500 ms several times, at a different allocation each time (seen with a UHD 770 and
    /// driver 32.0.101.7095). With other work going through, the wait ends at once.
    #[must_use]
    pub fn keep_awake(&self) -> Option<KeepAwake> {
        let idles = cfg!(windows)
            && self.summary.backend == wgpu::Backend::Dx12
            && self.summary.device_type == wgpu::DeviceType::IntegratedGpu;
        if !idles {
            return None;
        }
        let (device, queue) = (self.device.clone(), self.queue.clone());
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("keep-awake"),
            size: 64 * 1024,
            usage: wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        let lost = Arc::clone(&self.device_lost);
        let thread = std::thread::Builder::new()
            .name("gpu-keep-awake".into())
            .spawn(move || {
                while !stopped.load(Ordering::Acquire) && !lost.load(Ordering::Acquire) {
                    let mut encoder = device.create_command_encoder(&Default::default());
                    encoder.clear_buffer(&buffer, 0, None);
                    queue.submit([encoder.finish()]);
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
            })
            .ok()?;
        Some(KeepAwake {
            stop,
            thread: Some(thread),
        })
    }

    /// Returns the active `wgpu::Queue`.
    #[must_use]
    pub const fn queue(&self) -> &wgpu::Queue {
        &self.queue
    }

    /// Returns metadata about the selected GPU adapter.
    #[must_use]
    pub const fn summary(&self) -> &AdapterSummary {
        &self.summary
    }

    /// PCI vendor id of the active adapter, for decoding video on the same GPU.
    #[cfg(target_os = "linux")]
    #[must_use]
    pub(crate) fn adapter_vendor(&self) -> u32 {
        self.adapter.get_info().vendor
    }

    /// Returns `true` if `DXGI_ERROR_DEVICE_REMOVED` / `DeviceLost` has been observed.
    #[must_use]
    pub fn is_device_lost(&self) -> bool {
        self.device_lost.load(Ordering::Acquire)
    }

    /// Drains in-flight GPU submissions cleanly (bounded wait) so completed command buffers
    /// and transient staging memory can be reclaimed when pausing for fullscreen apps.
    pub fn wait_idle(&self) {
        let _ = self.device.poll(wgpu::PollType::Wait {
            submission_index: None,
            timeout: Some(std::time::Duration::from_millis(200)),
        });
    }

    /// Accounts for bytes staged via `queue.write_texture` and flushes once the pending batch
    /// reaches [`TEXTURE_UPLOAD_FLUSH_BYTES`] so D3D12 `UPLOAD` heaps stay compact during load.
    pub(crate) fn record_texture_upload_bytes(&self, bytes: usize) {
        if bytes == 0 {
            return;
        }
        let total = self.pending_upload_bytes.fetch_add(bytes, Ordering::AcqRel) + bytes;
        if total >= TEXTURE_UPLOAD_FLUSH_BYTES
            && let Ok(_guard) = self.upload_flush_lock.lock()
            && self.pending_upload_bytes.load(Ordering::Acquire) >= TEXTURE_UPLOAD_FLUSH_BYTES
        {
            self.pending_upload_bytes.store(0, Ordering::Release);
            self.queue.submit(std::iter::empty());
            let _ = self.device.poll(wgpu::PollType::wait_indefinitely());
        }
    }

    /// Flushes all pending staged texture/buffer uploads and waits for GPU copy completion
    /// so `wgpu` reclaims load-time staging buffers immediately.
    pub fn flush_uploads(&self) {
        if let Ok(_guard) = self.upload_flush_lock.lock() {
            self.pending_upload_bytes.store(0, Ordering::Release);
            self.queue.submit(std::iter::empty());
            let _ = self.device.poll(wgpu::PollType::wait_indefinitely());
        }
    }

    /// Returns `true` if the active GPU device supports hardware BC1/BC2/BC3 texture compression.
    #[must_use]
    pub fn supports_bc_compression(&self) -> bool {
        self.device
            .features()
            .contains(wgpu::Features::TEXTURE_COMPRESSION_BC)
    }

    /// Builds a low-latency `SurfaceConfiguration` preferring non-sRGB `Unorm` formats
    /// (`Bgra8Unorm` / `Rgba8Unorm`), matching Wallpaper Engine's sRGB-space scene shaders.
    pub fn build_unorm_surface_config(
        &self,
        surface: &wgpu::Surface<'_>,
        width: u32,
        height: u32,
    ) -> Result<wgpu::SurfaceConfiguration> {
        let caps = surface.get_capabilities(&self.adapter);
        let format = caps
            .formats
            .iter()
            .copied()
            .find(|fmt| {
                matches!(
                    fmt,
                    wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Rgba8Unorm
                )
            })
            .or_else(|| caps.formats.first().copied())
            .ok_or(RenderError::UnsupportedSurface)?;

        let alpha_mode = caps
            .alpha_modes
            .iter()
            .copied()
            .find(|&m| m == wgpu::CompositeAlphaMode::Opaque)
            .or_else(|| caps.alpha_modes.first().copied())
            .unwrap_or(wgpu::CompositeAlphaMode::Auto);

        Ok(wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            color_space: wgpu::SurfaceColorSpace::Auto,
            width: width.max(1),
            height: height.max(1),
            present_mode: present_mode(&caps.present_modes),
            // Double-buffered flip-model latency prevents DWM/DirectComposition tearing on rapid motion.
            desired_maximum_frame_latency: 2,
            alpha_mode,
            view_formats: vec![],
        })
    }

    /// Builds a low-latency, memory-efficient `SurfaceConfiguration` for a monitor surface.
    pub fn build_surface_config(
        &self,
        surface: &wgpu::Surface<'_>,
        width: u32,
        height: u32,
    ) -> Result<wgpu::SurfaceConfiguration> {
        let caps = surface.get_capabilities(&self.adapter);
        let format = caps
            .formats
            .iter()
            .copied()
            .find(|fmt| {
                matches!(
                    fmt,
                    wgpu::TextureFormat::Bgra8UnormSrgb | wgpu::TextureFormat::Rgba8UnormSrgb
                )
            })
            .or_else(|| caps.formats.first().copied())
            .ok_or(RenderError::UnsupportedSurface)?;

        let alpha_mode = caps
            .alpha_modes
            .iter()
            .copied()
            .find(|&m| m == wgpu::CompositeAlphaMode::Opaque)
            .or_else(|| caps.alpha_modes.first().copied())
            .unwrap_or(wgpu::CompositeAlphaMode::Auto);

        Ok(wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            color_space: wgpu::SurfaceColorSpace::Auto,
            width: width.max(1),
            height: height.max(1),
            // Windows: Fifo is VSync-paced and guarantees low GPU/power usage (see `present_mode`).
            present_mode: present_mode(&caps.present_modes),
            // Double-buffered flip-model latency avoids mid-frame tearing on DirectComposition visuals.
            desired_maximum_frame_latency: 2,
            alpha_mode,
            view_formats: vec![],
        })
    }
}

/// Returns the swapchain present mode: `Fifo` on Windows.
#[cfg(windows)]
const fn present_mode(_offered: &[wgpu::PresentMode]) -> wgpu::PresentMode {
    wgpu::PresentMode::Fifo
}

/// Returns the swapchain present mode: `Mailbox` when `offered`, else `Fifo`.
///
/// Mesa's Wayland `Fifo` queues `wp_fifo_v1` / `wp_commit_timer_v1` commits, and GNOME 50 and 51
/// can stop applying them after a monitor layout change, which leaves the window stuck. `Mailbox`
/// queues none. The wallpaper loops pace themselves, so the frame rate stays the configured one.
#[cfg(not(windows))]
fn present_mode(offered: &[wgpu::PresentMode]) -> wgpu::PresentMode {
    if offered.contains(&wgpu::PresentMode::Mailbox) {
        wgpu::PresentMode::Mailbox
    } else {
        wgpu::PresentMode::Fifo
    }
}

#[cfg(test)]
mod tests {
    use super::present_mode;
    use wgpu::PresentMode::{Fifo, Mailbox};

    #[cfg(not(windows))]
    #[test]
    fn mailbox_is_used_when_the_surface_offers_it() {
        assert_eq!(present_mode(&[Fifo, Mailbox]), Mailbox);
        assert_eq!(present_mode(&[Fifo]), Fifo);
        assert_eq!(present_mode(&[]), Fifo);
    }

    #[cfg(windows)]
    #[test]
    fn windows_always_presents_with_fifo() {
        assert_eq!(present_mode(&[Fifo, Mailbox]), Fifo);
    }
}
