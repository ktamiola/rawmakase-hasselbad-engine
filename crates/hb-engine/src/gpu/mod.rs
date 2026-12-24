//! The GPU port of the pipeline's hot path — the evaluation's winning
//! demosaic (Zhang–Wu LMMSE) and false-color suppression — on wgpu 30
//! compute shaders, the same wgpu line the host app builds.
//!
//! The image runs in horizontal strips with 16 rows of real context on
//! each side (the pipeline's full vertical reach), so buffers stay under
//! default binding limits whatever the sensor size; at image edges the
//! shaders mirror exactly as the CPU does. The CPU path is the reference
//! implementation and the fallback.

use crate::demosaic::Algo;
use crate::noise::NoiseModel;
use crate::{Mosaic, RgbImage};
use anyhow::{Context, Result, bail};
use std::sync::OnceLock;

mod shaders;

pub struct Gpu {
    device: wgpu::Device,
    queue: wgpu::Queue,
    prep: wgpu::ComputePipeline,
    smooth: wgpu::ComputePipeline,
    green: wgpu::ComputePipeline,
    chroma: wgpu::ComputePipeline,
    detect: wgpu::ComputePipeline,
    suppress: wgpu::ComputePipeline,
    layout: wgpu::BindGroupLayout,
    pub adapter_name: String,
}

static GPU: OnceLock<Option<Gpu>> = OnceLock::new();

/// The process-wide GPU context, created on first use; `None` when no
/// adapter exists.
pub fn context() -> Option<&'static Gpu> {
    GPU.get_or_init(|| match Gpu::new() {
        Ok(gpu) => Some(gpu),
        Err(e) => {
            eprintln!("GPU init failed: {e:#}");
            None
        }
    })
    .as_ref()
}

impl Gpu {
    fn new() -> Result<Gpu> {
        let instance =
            wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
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
            label: Some("hb-lmmse"),
            source: wgpu::ShaderSource::Wgsl(shaders::LMMSE_WGSL.into()),
        });
        let storage = |binding: u32, read_only: bool| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Storage { read_only },
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        };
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
                storage(1, true),
                storage(2, false),
                storage(3, false),
                storage(4, false),
                storage(5, false),
                storage(6, false),
                storage(7, false),
                storage(8, false),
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
            prep: make("prep_pass"),
            smooth: make("smooth_pass"),
            green: make("green_pass"),
            chroma: make("chroma_pass"),
            detect: make("detect_pass"),
            suppress: make("suppress_pass"),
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
    cfa0: u32,
    cfa1: u32,
    cfa2: u32,
    cfa3: u32,
    suppress: f32,
    noise_n0: f32,
    noise_n1: f32,
    sup_n0: f32,
    sup_n1: f32,
    pad1: u32,
}

/// Demosaics on the GPU; only the ported algorithm (LMMSE) is accepted.
pub fn demosaic(m: &Mosaic, algo: Algo, noise: &NoiseModel) -> Result<RgbImage> {
    demosaic_with(m, algo, noise, 0.0)
}

/// Demosaic plus false-color suppression (three iterations, as the CPU
/// runs them) in one GPU submission per strip. `suppress` 0 skips it.
pub fn demosaic_with(
    m: &Mosaic,
    algo: Algo,
    noise: &NoiseModel,
    suppress: f32,
) -> Result<RgbImage> {
    if algo != Algo::Lmmse {
        bail!("{} is not ported to the GPU; the CPU path runs it", algo.name());
    }
    let Some(gpu) = context() else {
        bail!("no GPU adapter");
    };
    let (w, h) = (m.width, m.height);
    // The pooled noise terms the CPU uses for the LMMSE floor, and the
    // green-channel terms the detector uses.
    let noise_floor = (noise.n0[0] + 2.0 * noise.n0[1] + noise.n0[2]) as f32 / 4.0;
    let noise_slope = (noise.n1[0] + 2.0 * noise.n1[1] + noise.n1[2]) as f32 / 4.0;

    const STRIP: usize = 768;
    const PAD: usize = 16;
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
            noise_n0: noise_floor,
            noise_n1: noise_slope,
            sup_n0: noise.n0[1] as f32,
            sup_n1: noise.n1[1] as f32,
            pad1: 0,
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
        let plane = |label: &str| {
            gpu.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: (rows * w * 4) as u64,
                usage: wgpu::BufferUsages::STORAGE,
                mapped_at_creation: false,
            })
        };
        let dh = plane("dh");
        let dvb = plane("dv");
        let ghb = plane("gh");
        let gvb = plane("gv");
        let greenb = plane("green");
        let rgba_size = (rows * w * 16) as u64;
        let rgb = |label: &str| {
            gpu.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: rgba_size,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
                mapped_at_creation: false,
            })
        };
        let rgb_a = rgb("rgb-a");
        let rgb_b = rgb("rgb-b");
        let read_buf = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: rgba_size,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let bind = |src_rgb: &wgpu::Buffer, dst_rgb: &wgpu::Buffer| {
            gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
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
                        resource: dh.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 3,
                        resource: dvb.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 4,
                        resource: ghb.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 5,
                        resource: gvb.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 6,
                        resource: greenb.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 7,
                        resource: src_rgb.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 8,
                        resource: dst_rgb.as_entire_binding(),
                    },
                ],
            })
        };
        let bg_ab = bind(&rgb_a, &rgb_b);
        let bg_ba = bind(&rgb_b, &rgb_a);

        let mut enc = gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
        let final_in_b;
        {
            let mut pass = enc.begin_compute_pass(&wgpu::ComputePassDescriptor::default());
            let (gx, gy) = (w.div_ceil(16) as u32, rows.div_ceil(16) as u32);
            let mut run = |p: &wgpu::ComputePipeline, bg: &wgpu::BindGroup| {
                pass.set_pipeline(p);
                pass.set_bind_group(0, bg, &[]);
                pass.dispatch_workgroups(gx, gy, 1);
            };
            run(&gpu.prep, &bg_ab);
            run(&gpu.smooth, &bg_ab);
            run(&gpu.green, &bg_ab);
            run(&gpu.chroma, &bg_ab); // writes rgb_a
            if suppress > 0.0 {
                run(&gpu.detect, &bg_ab); // k over the dead dh buffer
                run(&gpu.suppress, &bg_ab); // a → b
                run(&gpu.suppress, &bg_ba); // b → a
                run(&gpu.suppress, &bg_ab); // a → b
                final_in_b = true;
            } else {
                final_in_b = false;
            }
        }
        let final_buf = if final_in_b { &rgb_b } else { &rgb_a };
        enc.copy_buffer_to_buffer(final_buf, 0, &read_buf, 0, rgba_size);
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
