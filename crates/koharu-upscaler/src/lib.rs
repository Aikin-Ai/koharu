//! 2× upscaling of manga pages with a compact single-image super-resolution
//! net.
//!
//! The net is spandrel's `SRVGGNetCompact`: 17 conv–PReLU pairs at 64
//! channels, a 64→12 head, and a 2× pixel shuffle. The checkpoint is
//! `Phips/2xNomosUni_compact_multijpg` on the Hub.

use std::io::Cursor;

use anyhow::{Context, Result, bail};
use koharu_runtime::{Backend, Device, Library, Repository, Turn};
use koharu_torch::{Kind, Tensor};
use safetensors::{Dtype, SafeTensors};

/// The checkpoint's Hub repository, pinned.
const REPOSITORY: Repository = Repository::model(
    "Phips/2xNomosUni_compact_multijpg",
    "4774921957bcbd222e7e4861728b02ebb3502c31",
);

/// The checkpoint's file name.
const WEIGHTS: &str = "2xNomosUni_compact_multijpg.safetensors";

/// Conv–PReLU pairs before the head; the head then shuffles 2×.
const PAIRS: usize = 17;

/// The compact net's weights on one device, in the precision it runs in.
///
/// Immutable once loaded, and libtorch's tensors are thread-safe, as
/// koharu-torch's `Send` for them already assumes.
pub struct Upscaler {
    /// One (weight, bias) per conv; the last is the 64→12 head.
    convs: Vec<(Tensor, Option<Tensor>)>,
    /// One PReLU slope per pair.
    pres: Vec<Tensor>,
    device: koharu_torch::Device,
    kind: Kind,
}

// Nothing mutates the tensors after load, so concurrent reads are safe.
unsafe impl Sync for Upscaler {}

/// libtorch's device for a runtime one, and the precision the net runs in:
/// half on the GPUs, full elsewhere.
fn libtorch(device: &Device) -> (koharu_torch::Device, Kind) {
    match device.backend {
        // libtorch has no Vulkan build, so the runtime's Vulkan device runs
        // on the CPU here too.
        Backend::Cpu | Backend::Vulkan => (koharu_torch::Device::Cpu, Kind::Float),
        // libtorch addresses HIP devices as CUDA ones.
        Backend::Cuda { .. } | Backend::Rocm { .. } => {
            (koharu_torch::Device::Cuda(device.index), Kind::Half)
        }
        Backend::Metal => (koharu_torch::Device::Mps, Kind::Float),
    }
}

/// One checkpoint weight as a tensor on `device` in `kind`.
fn tensor(
    tensors: &SafeTensors,
    name: &str,
    shape: &[i64],
    kind: Kind,
    device: koharu_torch::Device,
) -> Result<Tensor> {
    let view = tensors
        .tensor(name)
        .with_context(|| format!("{name} is missing from the checkpoint"))?;
    let file_shape = view.shape().iter().map(|&x| x as i64).collect::<Vec<_>>();
    if file_shape != shape {
        bail!("`{name}` is {file_shape:?} in the checkpoint but {shape:?} in the net");
    }
    let file_kind = match view.dtype() {
        Dtype::F32 => Kind::Float,
        Dtype::F16 => Kind::Half,
        Dtype::BF16 => Kind::BFloat16,
        dtype => bail!("`{name}` in the checkpoint is {dtype:?}, which the net doesn't take"),
    };
    let tensor = Tensor::from_data_size(view.data(), &file_shape, file_kind)?;
    let tensor = if file_kind == kind {
        tensor
    } else {
        tensor.to_kind(kind)?
    };
    Ok(tensor.to(device)?)
}

impl Upscaler {
    /// Loads the net onto `device`, fetching the checkpoint once.
    pub async fn load(device: &Device) -> Result<Self> {
        let [weights] = REPOSITORY
            .resolve([WEIGHTS])
            .await
            .context("failed to resolve the upscaler's files")?;
        let (device, kind) = libtorch(device);
        let file = std::fs::read(&weights).context("couldn't read the checkpoint")?;
        let tensors =
            SafeTensors::deserialize(&file).context("the checkpoint isn't safetensors")?;
        let mut convs = Vec::with_capacity(PAIRS + 1);
        let mut pres = Vec::with_capacity(PAIRS);
        // Layers run 0..=34: even indices are convs (the last one 64→12),
        // odd ones PReLUs.
        for layer in 0..=2 * PAIRS {
            let (in_dim, out_dim) = match layer {
                0 => (3, 64),
                _ if layer == 2 * PAIRS => (64, 12),
                _ => (64, 64),
            };
            let name = format!("body.{layer}");
            if layer % 2 == 0 {
                let weight = tensor(&tensors, &format!("{name}.weight"), &[out_dim, in_dim, 3, 3], kind, device)?;
                let bias =
                    Some(tensor(&tensors, &format!("{name}.bias"), &[out_dim], kind, device)?);
                convs.push((weight, bias));
            } else {
                pres.push(tensor(&tensors, &format!("{name}.weight"), &[64], kind, device)?);
            }
        }
        Ok(Self { convs, pres, device, kind })
    }

    /// Upscales one image 2×: decode to RGB, run the net, clamp and
    /// re-encode as PNG.
    pub fn upscale(&self, bytes: &[u8]) -> Result<Vec<u8>> {
        let image = image::ImageReader::new(Cursor::new(bytes))
            .with_guessed_format()
            .context("couldn't read the image")?
            .decode()
            .context("couldn't decode the image")?
            .to_rgb8();
        let (width, height) = image.dimensions();
        let (width, height) = (width as i64, height as i64);
        // CHW, as the net takes it, normalized to [0, 1].
        let mut input = vec![0f32; (3 * width * height) as usize];
        for (y, row) in image.rows().enumerate() {
            for (x, pixel) in row.enumerate() {
                let base = y * width as usize + x;
                input[base] = pixel[0] as f32 / 255.0;
                input[height as usize * width as usize + base] = pixel[1] as f32 / 255.0;
                input[2 * height as usize * width as usize + base] = pixel[2] as f32 / 255.0;
            }
        }
        // The residual's base: the input nearest-upsampled 2×, laid out CHW
        // as the net adds it.
        let mut base = vec![0f32; (3 * 4 * width * height) as usize];
        for c in 0..3 {
            for y in 0..height {
                for x in 0..width {
                    let src = c * (height * width) as usize + (y * width + x) as usize;
                    let dy = 2 * y as usize;
                    let dx = 2 * x as usize;
                    let dst = c * (4 * width * height) as usize;
                    base[dst + dy * (2 * width as usize) + dx] = input[src];
                    base[dst + dy * (2 * width as usize) + dx + 1] = input[src];
                    base[dst + (dy + 1) * (2 * width as usize) + dx] = input[src];
                    base[dst + (dy + 1) * (2 * width as usize) + dx + 1] = input[src];
                }
            }
        }
        let base = Tensor::from_data_size(
            bytemuck::cast_slice(&base),
            &[1, 3, 2 * height, 2 * width],
            Kind::Float,
        )?
        .to(self.device)?;
        let base = if self.kind == Kind::Float {
            base
        } else {
            base.to_kind(self.kind)?
        };
        let input = Tensor::from_data_size(
            bytemuck::cast_slice(&input),
            &[1, 3, height, width],
            Kind::Float,
        )?
        .to(self.device)?;
        let input = if self.kind == Kind::Float {
            input
        } else {
            input.to_kind(self.kind)?
        };

        let output = {
            let _turn = Turn::take(Library::Torch);
            koharu_torch::inference_mode(|| -> Result<Tensor> {
                let mut xs = input;
                for (i, (weight, bias)) in self.convs.iter().enumerate() {
                    xs = Tensor::conv2d(&xs, weight, bias.as_ref(), 1, 1, 1, 1)?;
                    if let Some(slope) = self.pres.get(i) {
                        xs = xs.prelu(slope)?;
                    }
                }
                let xs = xs.pixel_shuffle(2).map_err(anyhow::Error::from)?;
                // The net learns the residual over the nearest-upsampled
                // input, as spandrel's Compact forward does.
                xs.add_tensor(&base, koharu_torch::Scalar::from(1.0))
                    .map_err(anyhow::Error::from)
            })?
        };

        // Clamp to [0, 1], scale to bytes, lay out HWC. The byte cast
        // saturates, so the clamp is what bounds it.
        let output = output
            .clamp(Some(koharu_torch::Scalar::from(0.0)), Some(koharu_torch::Scalar::from(1.0)))?
            .mul_scalar(koharu_torch::Scalar::from(255.0))?
            .to_kind(Kind::Uint8)?
            .permute(&[0, 2, 3, 1])?
            .contiguous(koharu_torch::MemoryFormat::Contiguous)?;
        let mut pixels = vec![0u8; (4 * width * height * 3) as usize];
        let len = pixels.len();
        output.copy_data(&mut pixels, len)?;

        let image: image::ImageBuffer<image::Rgb<u8>, Vec<u8>> =
            image::ImageBuffer::from_raw((width * 2) as u32, (height * 2) as u32, pixels)
                .context("the net's output doesn't match its shape")?;
        let mut png = Cursor::new(Vec::new());
        image.write_to(&mut png, image::ImageFormat::Png)?;
        Ok(png.into_inner())
    }
}

