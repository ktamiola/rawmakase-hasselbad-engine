//! The GPU port of the pipeline's hot path (demosaic and false-color
//! suppression), on wgpu 30 compute shaders — the same wgpu line the host
//! app builds, so the live hook shares one GPU stack.
//!
//! The image is processed in horizontal strips with mirrored overlap, so
//! buffers stay under default binding limits whatever the sensor size.
//! Only the algorithm the evaluation selected is ported; the CPU path is
//! the reference implementation and the fallback.

use crate::demosaic::Algo;
use crate::noise::NoiseModel;
use crate::{Mosaic, RgbImage};
use anyhow::{Context, Result, bail};
use std::sync::OnceLock;

mod shaders;

pub struct Gpu {
    device: wgpu::Device,
    queue: wgpu::Queue,
    pipeline_g: wgpu::ComputePipeline,
    pipeline_rb: wgpu::ComputePipeline,
    pipeline_fc: wgpu::ComputePipeline,
    layout: wgpu::BindGroupLayout,
    pub adapter_name: String,
}

static GPU: OnceLock<Option<Gpu>> = OnceLock::new();

/// The process-wide GPU context, created on first use; `None` when no
/// adapter exists.
pub fn context() -> Option<&'static Gpu> {
    GPU.get_or_init(|| Gpu::new().ok()).as_ref()
}

impl Gpu {
    fn new() -> Result<Gpu> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            ..Default::default()
        }))
        .context("no GPU adapter")?;
        let name = adapter.get_info().name;
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("hb-engine"),
            ..Default::default()
        }))
        .context("request device")?;
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("hb-demosaic"),
            source: wgpu::ShaderSource::Wgsl(shaders::RCD_WGSL.into()),
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: None,
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: true },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: false },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: false },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        });
        let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let make = |entry: &str| -> wgpu::ComputePipeline {
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(entry),
                layout: Some(&pl),
                module: &module,
                entry_point: Some(entry),
                compilation_options: Default::default(),
                cache: None,
            })
        };
        Ok(Gpu {
            pipeline_g: make("green_pass"),
            pipeline_rb: make("chroma_pass"),
            pipeline_fc: make("suppress_pass"),
            device,
            queue,
            layout,
            adapter_name: name,
        })
    }
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Params {
    width: u32,
    height: u32,
    // CFA color per 2×2 cell position.
    cfa0: u32,
    cfa1: u32,
    cfa2: u32,
    cfa3: u32,
    suppress: f32,
    noise_n0: f32,
    noise_n1: f32,
    pass_extra: u32,
    _pad: [u32; 2],
}

/// Demosaics on the GPU; only the ported algorithm (RCD) is accepted.
/// Suppression strength 0 skips that pass.
pub fn demosaic(m: &Mosaic, algo: Algo, noise: &NoiseModel) -> Result<RgbImage> {
    demosaic_with(m, algo, noise, 0.0)
}

/// Demosaic plus optional false-color suppression in one GPU submission.
pub fn demosaic_with(
    m: &Mosaic,
    algo: Algo,
    noise: &NoiseModel,
    suppress: f32,
) -> Result<RgbImage> {
    if algo != Algo::Rcd {
        bail!("{} is not ported to the GPU; the CPU path runs it", algo.name());
    }
    let Some(gpu) = context() else {
        bail!("no GPU adapter");
    };
    let (w, h) = (m.width, m.height);

    // Strips of up to 512 rows with 8 rows of real context on each side.
    const STRIP: usize = 512;
    const PAD: usize = 8;
    let mut out = RgbImage::new(w, h);
    let mut y0 = 0usize;
    while y0 < h {
        let y1 = (y0 + STRIP).min(h);
        let top = y0.saturating_sub(PAD);
        let bottom = (y1 + PAD).min(h);
        let rows = bottom - top;
        let src = &m.data[top * w..bottom * w];

        let params = Params {
            width: w as u32,
            height: rows as u32,
            cfa0: m.cfa.color(0, top) as u32,
            cfa1: m.cfa.color(1, top) as u32,
            cfa2: m.cfa.color(0, top + 1) as u32,
            cfa3: m.cfa.color(1, top + 1) as u32,
            suppress,
            noise_n0: noise.n0[1] as f32,
            noise_n1: noise.n1[1] as f32,
            pass_extra: 0,
            _pad: [0; 2],
        };
        use wgpu::util::DeviceExt;
        let ubuf = gpu
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: None,
                contents: bytemuck::bytes_of(&params),
                usage: wgpu::BufferUsages::UNIFORM,
            });
        let mosaic_buf = gpu
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: None,
                contents: bytemuck::cast_slice(src),
                usage: wgpu::BufferUsages::STORAGE,
            });
        let rgba_size = (rows * w * 4 * 4) as u64;
        let green_buf = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: (rows * w * 4) as u64,
            usage: wgpu::BufferUsages::STORAGE,
            mapped_at_creation: false,
        });
        let rgb_buf = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: rgba_size,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let read_buf = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: rgba_size,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let bind = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &gpu.layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: ubuf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: mosaic_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: green_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: rgb_buf.as_entire_binding(),
                },
            ],
        });
        let mut enc = gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
        {
            let mut pass = enc.begin_compute_pass(&wgpu::ComputePassDescriptor::default());
            pass.set_bind_group(0, &bind, &[]);
            let (gx, gy) = (w.div_ceil(16) as u32, rows.div_ceil(16) as u32);
            pass.set_pipeline(&gpu.pipeline_g);
            pass.dispatch_workgroups(gx, gy, 1);
            pass.set_pipeline(&gpu.pipeline_rb);
            pass.dispatch_workgroups(gx, gy, 1);
            if suppress > 0.0 {
                pass.set_pipeline(&gpu.pipeline_fc);
                pass.dispatch_workgroups(gx, gy, 1);
            }
        }
        enc.copy_buffer_to_buffer(&rgb_buf, 0, &read_buf, 0, rgba_size);
        gpu.queue.submit([enc.finish()]);
        let slice = read_buf.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        gpu.device
            .poll(wgpu::PollType::Wait {
                submission_index: None,
                timeout: None,
            })
            .map_err(|e| anyhow::anyhow!("device poll: {e:?}"))?;
        rx.recv()
            .context("map result lost")?
            .map_err(|e| anyhow::anyhow!("map failed: {e:?}"))?;
        {
            let view = slice
                .get_mapped_range()
                .map_err(|e| anyhow::anyhow!("mapped range: {e:?}"))?;
            let vals: &[f32] = bytemuck::cast_slice(&view);
            for y in y0..y1 {
                let sy = y - top;
                for x in 0..w {
                    let i = (sy * w + x) * 4;
                    out.data[y * w + x] = [vals[i], vals[i + 1], vals[i + 2]];
                }
            }
        }
        read_buf.unmap();
        y0 = y1;
    }
    Ok(out)
}
