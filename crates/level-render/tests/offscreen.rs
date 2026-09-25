//! Offscreen rendering on the software adapter: the foundation the render tests build on.

use level_render::{GpuContext, GpuOptions, OffscreenTarget};

fn software_gpu() -> GpuContext {
    GpuContext::new(&GpuOptions { force_software: true, ..Default::default() }).expect("software GPU (WARP)")
}

#[test]
fn clear_and_read_back() {
    let ctx = software_gpu();
    let target = OffscreenTarget::new(&ctx, 67, 31); // odd sizes exercise row padding
    let mut encoder = ctx.device.create_command_encoder(&Default::default());
    {
        let views = target.views();
        let clear = wgpu::Color { r: 243.0 / 255.0, g: 243.0 / 255.0, b: 243.0 / 255.0, a: 1.0 };
        let _pass = views.begin_pass(&mut encoder, clear);
    }
    ctx.queue.submit([encoder.finish()]);
    let image = target.read(&ctx).expect("read back");
    assert_eq!((image.width, image.height), (67, 31));
    assert_eq!(image.rgba.len(), 67 * 31 * 4);
    for pixel in image.rgba.chunks_exact(4) {
        assert_eq!(pixel, [243, 243, 243, 255], "clear colour must come back exactly (gamma-space target)");
    }
}

#[test]
fn software_adapter_reports_capabilities() {
    let ctx = software_gpu();
    assert!(ctx.caps.max_texture_side >= 2048);
    assert!(matches!(ctx.caps.sample_count, 1 | 4));
}
