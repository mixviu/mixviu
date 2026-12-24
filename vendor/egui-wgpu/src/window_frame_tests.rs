// SPDX-License-Identifier: MIT OR Apache-2.0
// Private renderer tests, reached through the historical offscreen include.
use std::sync::{Arc, mpsc};
use std::task::{Context, Poll, Wake, Waker};
use std::time::Duration;

fn ready<T>(future: impl std::future::Future<Output = T>) -> T {
    struct Thread(std::thread::Thread);
    impl Wake for Thread {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }
    let waker = Waker::from(Arc::new(Thread(std::thread::current())));
    let mut context = Context::from_waker(&waker);
    let mut future = std::pin::pin!(future);
    loop {
        match future.as_mut().poll(&mut context) {
            Poll::Ready(value) => return value,
            Poll::Pending => std::thread::park_timeout(Duration::from_secs(1)),
        }
    }
}

fn pixels(device: &wgpu::Device, queue: &wgpu::Queue, alpha: u8, mask: bool) -> Vec<[u8; 4]> {
    let extent = wgpu::Extent3d {
        width: 32,
        height: 32,
        depth_or_array_layers: 1,
    };
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("corner-owner-test"),
        size: extent,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::COPY_DST
            | wgpu::TextureUsages::COPY_SRC
            | wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    queue.write_texture(
        texture.as_image_copy(),
        &vec![alpha; 32 * 32 * 4],
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(128),
            rows_per_image: Some(32),
        },
        extent,
    );
    let readback = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("corner-owner-readback"),
        size: 256 * 32,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let frame = crate::window_frame::WindowFrame::new(device, wgpu::TextureFormat::Rgba8Unorm);
    let mut encoder = device.create_command_encoder(&Default::default());
    frame.paint(
        queue,
        &mut encoder,
        &texture.create_view(&Default::default()),
        [32, 32],
        (16.0, 0.0, [1.0; 4]),
        mask,
    );
    encoder.copy_texture_to_buffer(
        texture.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &readback,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(256),
                rows_per_image: Some(32),
            },
        },
        extent,
    );
    queue.submit([encoder.finish()]);
    let (send, receive) = mpsc::sync_channel(1);
    readback
        .slice(..)
        .map_async(wgpu::MapMode::Read, move |result| {
            send.send(result).unwrap();
        });
    device
        .poll(wgpu::PollType::Wait {
            submission_index: None,
            timeout: Some(Duration::from_secs(10)),
        })
        .unwrap();
    receive
        .recv_timeout(Duration::from_secs(10))
        .unwrap()
        .unwrap();
    let mapped = readback.slice(..).get_mapped_range().unwrap();
    let result = mapped
        .chunks_exact(256)
        .flat_map(|row| row[..128].chunks_exact(4).map(|p| p.try_into().unwrap()))
        .collect();
    drop(mapped);
    readback.unmap();
    result
}

#[test]
fn native_corner_mask_can_be_released_without_changing_source_translucency() {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    let adapter = match ready(instance.request_adapter(&Default::default())) {
        Ok(adapter) => adapter,
        Err(error) => {
            eprintln!("skipping native corner mask GPU test: no adapter: {error}");
            return;
        }
    };
    let (device, queue) = ready(adapter.request_device(&Default::default())).unwrap();
    let unmasked = pixels(&device, &queue, 128, false);
    assert!(
        unmasked.iter().all(|pixel| *pixel == [128; 4]),
        "viud ownership must leave all source alpha/colour intact"
    );
    let coverage = pixels(&device, &queue, 255, true);
    let masked = pixels(&device, &queue, 128, true);
    assert_eq!(masked[0], [0; 4]);
    assert_eq!(masked[16 * 32 + 16], [128; 4]);
    assert!(
        masked
            .iter()
            .filter(|pixel| pixel[3] > 0 && pixel[3] < 128)
            .count()
            >= 4
    );
    for (pixel, coverage) in masked.iter().zip(coverage) {
        for channel in 0..4 {
            let product = (u16::from(coverage[channel]) * 128 + 127) / 255;
            assert!(
                i32::from(pixel[channel]).abs_diff(i32::from(product)) <= 1,
                "the client mask must multiply genuine premultiplied translucency"
            );
        }
    }
}
