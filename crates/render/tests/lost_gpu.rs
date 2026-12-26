//! Alone in its process: DirectX 12 has one device per GPU and process, and this one removes it.
#![cfg(windows)]

use frame_render::{GpuContext, GpuContextConfig, GraphicsBackendPreference};
use hal_windows::Win32::Graphics::Direct3D12::ID3D12Device5;
use hal_windows::core::Interface;

/// After a driver update the adapter kept from before is dead: opening it has to fail, not give a
/// device that draws nothing, and choosing again has to work.
#[test]
fn an_adapter_that_was_lost_is_not_opened_again() {
    let config = GpuContextConfig {
        backend: GraphicsBackendPreference::Dx12,
        allow_software_fallback: true,
        ..Default::default()
    };
    let new = || GpuContext::new(GpuContext::create_instance(config), None, config);
    let gpu = new().expect("a first device");
    let chosen = gpu.chosen_adapter();
    drop(gpu);
    let again = GpuContext::on_adapter(chosen.clone(), config).expect("the same adapter");
    // SAFETY: The device is live; removing it is what this call is for.
    unsafe {
        let device = again.device().as_hal::<wgpu::hal::api::Dx12>();
        let raw = device.as_ref().map(|device| device.raw_device().clone());
        drop(device);
        raw.and_then(|raw| raw.cast::<ID3D12Device5>().ok())
            .expect("a DirectX 12 device")
            .RemoveDevice();
    }
    drop(again);
    assert!(GpuContext::on_adapter(chosen, config).is_err());
    new().expect("a new device");
}
