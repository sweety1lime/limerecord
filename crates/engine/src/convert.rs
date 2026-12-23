//! BGRA → NV12 on the GPU.
//!
//! Converting here instead of handing BGRA to the encoder keeps the colour maths identical on every
//! vendor: BT.709, limited range, chroma sited the way H.264 and HEVC decoders expect. It also
//! avoids the encoders' own converters: with an AMD driver from 2020, AMF's converter could not
//! read Desktop Duplication textures.
//!
//! A compute shader writes both planes through unordered access views. Drawing into the planes
//! through render target views works as well, but AMD drivers take a slow path for the luma
//! plane: on a Radeon Vega 10 the drawing version took 5.6 ms per 1080p frame, this one 1.0 ms.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::ffi::c_void;
use std::mem::size_of;

use windows::Win32::Graphics::Direct3D::Fxc::{D3DCOMPILE_OPTIMIZATION_LEVEL3, D3DCompile};
use windows::Win32::Graphics::Direct3D::{ID3DBlob, ID3DInclude};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_CONSTANT_BUFFER, D3D11_BUFFER_DESC, D3D11_SUBRESOURCE_DATA, D3D11_TEX2D_ARRAY_UAV1,
    D3D11_UAV_DIMENSION_TEXTURE2DARRAY, D3D11_UNORDERED_ACCESS_VIEW_DESC1,
    D3D11_UNORDERED_ACCESS_VIEW_DESC1_0, D3D11_USAGE_IMMUTABLE, ID3D11Buffer, ID3D11ClassLinkage,
    ID3D11ComputeShader, ID3D11Device, ID3D11Device3, ID3D11DeviceContext,
    ID3D11ShaderResourceView, ID3D11Texture2D, ID3D11UnorderedAccessView,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_R8_UNORM, DXGI_FORMAT_R8G8_UNORM,
};
use windows::core::{Interface, s};

use crate::{Error, Result};

const SHADER: &str = r#"
Texture2D<float4> source : register(t0);
RWTexture2D<unorm float> luma_plane : register(u0);
RWTexture2D<unorm float2> chroma_plane : register(u1);

cbuffer Conversion : register(b0)
{
    float4 luma;      // xyz: weights of R, G, B; w: offset
    float4 chroma_u;
    float4 chroma_v;
    uint2 blocks;     // output size / 2
};

float3 rgb_at(uint2 position)
{
    return source.Load(int3(position, 0)).rgb;
}

// One thread per 2x2 block of pixels: its four luma samples and its one chroma sample.
[numthreads(8, 8, 1)]
void convert(uint3 id : SV_DispatchThreadID)
{
    if (any(id.xy >= blocks))
        return;
    uint2 corner = id.xy * 2;
    float3 top_left = rgb_at(corner);
    float3 top_right = rgb_at(corner + uint2(1, 0));
    float3 bottom_left = rgb_at(corner + uint2(0, 1));
    float3 bottom_right = rgb_at(corner + uint2(1, 1));
    luma_plane[corner] = dot(top_left, luma.xyz) + luma.w;
    luma_plane[corner + uint2(1, 0)] = dot(top_right, luma.xyz) + luma.w;
    luma_plane[corner + uint2(0, 1)] = dot(bottom_left, luma.xyz) + luma.w;
    luma_plane[corner + uint2(1, 1)] = dot(bottom_right, luma.xyz) + luma.w;

    // H.264 and HEVC decoders place a chroma sample level with the block's left column and halfway
    // between its rows, so the encoder filters [1 2 1] across columns 2x-1..2x+1 and averages the
    // two rows. Left of the picture, the first column repeats.
    uint before = max(corner.x, 1) - 1;
    float3 left_column = rgb_at(uint2(before, corner.y)) + rgb_at(uint2(before, corner.y + 1));
    float3 rgb = (left_column + 2.0 * (top_left + bottom_left) + top_right + bottom_right) / 8.0;
    chroma_plane[id.xy] = float2(dot(rgb, chroma_u.xyz) + chroma_u.w, dot(rgb, chroma_v.xyz) + chroma_v.w);
}
"#;

/// Threads per group along each axis, as in `numthreads`.
const GROUP: u32 = 8;

/// Matches the `Conversion` constant buffer, padded to a multiple of 16 bytes.
#[repr(C)]
struct Constants {
    luma: [f32; 4],
    chroma_u: [f32; 4],
    chroma_v: [f32; 4],
    blocks: [u32; 2],
    _padding: [u32; 2],
}

impl Constants {
    /// BT.709 coefficients for 8-bit limited range: Y in 16..235, Cb and Cr in 16..240.
    fn bt709_limited(blocks: [u32; 2]) -> Self {
        let (kr, kb) = (0.2126f32, 0.0722f32);
        let kg = 1.0 - kr - kb;
        let y_scale = 219.0 / 255.0;
        let c_scale = 224.0 / 255.0;
        let u_scale = c_scale / (2.0 * (1.0 - kb));
        let v_scale = c_scale / (2.0 * (1.0 - kr));
        Self {
            luma: [kr * y_scale, kg * y_scale, kb * y_scale, 16.0 / 255.0],
            chroma_u: [
                -kr * u_scale,
                -kg * u_scale,
                (1.0 - kb) * u_scale,
                128.0 / 255.0,
            ],
            chroma_v: [
                (1.0 - kr) * v_scale,
                -kg * v_scale,
                -kb * v_scale,
                128.0 / 255.0,
            ],
            blocks,
            _padding: [0; 2],
        }
    }
}

pub struct Converter {
    shader: ID3D11ComputeShader,
    constants: ID3D11Buffer,
    blocks: [u32; 2],
    /// The view of the last source. Desktop Duplication hands out the same texture frame after
    /// frame, so one view serves the whole recording.
    source: Option<(ID3D11Texture2D, ID3D11ShaderResourceView)>,
    /// Plane views of the encoder's textures, keyed by texture and array slice. Encoders reuse a
    /// small pool of textures, so this stays as small as the pool.
    targets: HashMap<(usize, u32), [Option<ID3D11UnorderedAccessView>; 2]>,
}

impl Converter {
    /// Produces `width`×`height` NV12, both even, from the top left of each source.
    pub fn new(device: &ID3D11Device, width: u32, height: u32) -> Result<Self> {
        let code = compile()?;
        let blocks = [width / 2, height / 2];
        let values = Constants::bt709_limited(blocks);
        let mut shader = None;
        let mut constants = None;
        unsafe {
            device.CreateComputeShader(
                blob_bytes(&code),
                None::<&ID3D11ClassLinkage>,
                Some(&mut shader),
            )?;
            device.CreateBuffer(
                &D3D11_BUFFER_DESC {
                    ByteWidth: size_of::<Constants>() as u32,
                    Usage: D3D11_USAGE_IMMUTABLE,
                    BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                    ..Default::default()
                },
                Some(&D3D11_SUBRESOURCE_DATA {
                    pSysMem: &values as *const Constants as *const c_void,
                    ..Default::default()
                }),
                Some(&mut constants),
            )?;
        }
        Ok(Self {
            shader: shader.expect("CreateComputeShader succeeded without a shader"),
            constants: constants.expect("CreateBuffer succeeded without a buffer"),
            blocks,
            source: None,
            targets: HashMap::new(),
        })
    }

    /// Converts `source`, a BGRA texture created with `D3D11_BIND_SHADER_RESOURCE`, into array
    /// slice `slice` of the NV12 texture `target`, created with `D3D11_BIND_UNORDERED_ACCESS`.
    pub fn convert(
        &mut self,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        source: &ID3D11Texture2D,
        target: &ID3D11Texture2D,
        slice: u32,
    ) -> Result<()> {
        if self
            .source
            .as_ref()
            .is_none_or(|(texture, _)| texture != source)
        {
            let mut view = None;
            unsafe { device.CreateShaderResourceView(source, None, Some(&mut view))? };
            let view = view.expect("CreateShaderResourceView succeeded without a view");
            self.source = Some((source.clone(), view));
        }
        let (_, source_view) = self.source.as_ref().expect("set above");

        let planes = match self.targets.entry((target.as_raw() as usize, slice)) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                let device: ID3D11Device3 = device.cast()?;
                entry.insert([
                    Some(plane_view(&device, target, slice, 0, DXGI_FORMAT_R8_UNORM)?),
                    Some(plane_view(
                        &device,
                        target,
                        slice,
                        1,
                        DXGI_FORMAT_R8G8_UNORM,
                    )?),
                ])
            }
        };

        unsafe {
            context.CSSetShader(&self.shader, None);
            context.CSSetConstantBuffers(0, Some(&[Some(self.constants.clone())]));
            context.CSSetShaderResources(0, Some(&[Some(source_view.clone())]));
            context.CSSetUnorderedAccessViews(0, 2, Some(planes.as_ptr()), None);
            context.Dispatch(
                self.blocks[0].div_ceil(GROUP),
                self.blocks[1].div_ceil(GROUP),
                1,
            );
            // Unbind both textures: the source goes back to Desktop Duplication, the target to
            // the encoder.
            let unbound: [Option<ID3D11UnorderedAccessView>; 2] = [None, None];
            context.CSSetUnorderedAccessViews(0, 2, Some(unbound.as_ptr()), None);
            context.CSSetShaderResources(0, Some(&[None]));
        }
        Ok(())
    }
}

fn compile() -> Result<ID3DBlob> {
    let mut code = None;
    let mut errors = None;
    let compiled = unsafe {
        D3DCompile(
            SHADER.as_ptr() as *const c_void,
            SHADER.len(),
            None,
            None,
            None::<&ID3DInclude>,
            s!("convert"),
            s!("cs_5_0"),
            D3DCOMPILE_OPTIMIZATION_LEVEL3,
            0,
            &mut code,
            Some(&mut errors),
        )
    };
    if compiled.is_err() {
        let message = errors
            .map(|blob| String::from_utf8_lossy(blob_bytes(&blob)).into_owned())
            .unwrap_or_else(|| compiled.unwrap_err().message());
        return Err(Error::Shader(message));
    }
    Ok(code.expect("D3DCompile succeeded without bytecode"))
}

fn blob_bytes(blob: &ID3DBlob) -> &[u8] {
    // SAFETY: the blob owns this buffer for as long as it lives.
    unsafe {
        std::slice::from_raw_parts(blob.GetBufferPointer() as *const u8, blob.GetBufferSize())
    }
}

/// An unordered access view of one plane of an NV12 texture: plane 0 is luma (R8), plane 1 the
/// interleaved chroma (R8G8).
fn plane_view(
    device: &ID3D11Device3,
    texture: &ID3D11Texture2D,
    slice: u32,
    plane: u32,
    format: DXGI_FORMAT,
) -> Result<ID3D11UnorderedAccessView> {
    let desc = D3D11_UNORDERED_ACCESS_VIEW_DESC1 {
        Format: format,
        ViewDimension: D3D11_UAV_DIMENSION_TEXTURE2DARRAY,
        Anonymous: D3D11_UNORDERED_ACCESS_VIEW_DESC1_0 {
            Texture2DArray: D3D11_TEX2D_ARRAY_UAV1 {
                MipSlice: 0,
                FirstArraySlice: slice,
                ArraySize: 1,
                PlaneSlice: plane,
            },
        },
    };
    let mut view = None;
    unsafe { device.CreateUnorderedAccessView1(texture, Some(&desc), Some(&mut view))? };
    Ok(view
        .expect("CreateUnorderedAccessView1 succeeded without a view")
        .cast()?)
}

#[cfg(test)]
mod tests {
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_BIND_SHADER_RESOURCE, D3D11_BIND_UNORDERED_ACCESS, D3D11_CPU_ACCESS_READ,
        D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
    };
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12, DXGI_SAMPLE_DESC,
    };

    use super::*;
    use crate::d3d::Gpu;

    const WIDTH: usize = 8;
    const HEIGHT: usize = 4;

    /// RGB of the test image: colour bars plus a gradient row, so that both the matrix and the
    /// chroma filter across block boundaries get exercised.
    fn pixel(x: usize, y: usize) -> [f64; 3] {
        const BARS: [[f64; 3]; 8] = [
            [1.0, 1.0, 1.0],
            [1.0, 1.0, 0.0],
            [0.0, 1.0, 1.0],
            [0.0, 1.0, 0.0],
            [1.0, 0.0, 1.0],
            [1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0],
            [0.0, 0.0, 0.0],
        ];
        if y < 2 {
            BARS[x]
        } else {
            let level = (x * 32 + y * 7) as f64 / 255.0;
            [level, 1.0 - level, 0.5]
        }
    }

    fn to_u8(v: f64) -> u8 {
        (v * 255.0).round() as u8
    }

    /// The source texture holds 8-bit values, so the reference works from the same rounded ones.
    fn stored(x: usize, y: usize) -> [f64; 3] {
        pixel(x.min(WIDTH - 1), y.min(HEIGHT - 1)).map(|c| to_u8(c) as f64 / 255.0)
    }

    fn expected_luma(rgb: [f64; 3]) -> f64 {
        16.0 + 219.0 * (0.2126 * rgb[0] + 0.7152 * rgb[1] + 0.0722 * rgb[2])
    }

    fn expected_chroma(rgb: [f64; 3]) -> (f64, f64) {
        let y = 0.2126 * rgb[0] + 0.7152 * rgb[1] + 0.0722 * rgb[2];
        (
            128.0 + 224.0 * (rgb[2] - y) / (2.0 * (1.0 - 0.0722)),
            128.0 + 224.0 * (rgb[0] - y) / (2.0 * (1.0 - 0.2126)),
        )
    }

    /// [1 2 1] across columns 2x-1..2x+1 (clamped at the left edge), averaged over the two rows.
    fn filtered(cx: usize, cy: usize) -> [f64; 3] {
        let mut sum = [0.0; 3];
        for row in [2 * cy, 2 * cy + 1] {
            for (column, weight) in [
                ((2 * cx).saturating_sub(1), 0.25),
                (2 * cx, 0.5),
                (2 * cx + 1, 0.25),
            ] {
                let rgb = stored(column, row);
                for i in 0..3 {
                    sum[i] += rgb[i] * weight / 2.0;
                }
            }
        }
        sum
    }

    #[test]
    fn converts_to_bt709_limited_range_with_left_sited_chroma() {
        let gpu = Gpu::warp().expect("WARP device");

        let mut bgra = Vec::with_capacity(WIDTH * HEIGHT * 4);
        for y in 0..HEIGHT {
            for x in 0..WIDTH {
                let [r, g, b] = pixel(x, y);
                bgra.extend_from_slice(&[to_u8(b), to_u8(g), to_u8(r), 255]);
            }
        }
        let source = texture(
            &gpu,
            DXGI_FORMAT_B8G8R8A8_UNORM,
            D3D11_BIND_SHADER_RESOURCE.0 as u32,
            Some(&bgra),
        );
        let target = texture(
            &gpu,
            DXGI_FORMAT_NV12,
            D3D11_BIND_UNORDERED_ACCESS.0 as u32,
            None,
        );

        let mut converter =
            Converter::new(&gpu.device, WIDTH as u32, HEIGHT as u32).expect("converter");
        converter
            .convert(&gpu.device, &gpu.context, &source, &target, 0)
            .expect("conversion");

        let (luma, chroma) = read_nv12(&gpu, &target);
        for y in 0..HEIGHT {
            for x in 0..WIDTH {
                let want = expected_luma(stored(x, y));
                let got = luma[y * WIDTH + x] as f64;
                assert!(
                    (got - want).abs() <= 1.0,
                    "Y at ({x}, {y}): got {got}, want {want:.2}"
                );
            }
        }
        for cy in 0..HEIGHT / 2 {
            for cx in 0..WIDTH / 2 {
                let (want_u, want_v) = expected_chroma(filtered(cx, cy));
                let got_u = chroma[(cy * WIDTH / 2 + cx) * 2] as f64;
                let got_v = chroma[(cy * WIDTH / 2 + cx) * 2 + 1] as f64;
                assert!(
                    (got_u - want_u).abs() <= 1.0,
                    "Cb at ({cx}, {cy}): got {got_u}, want {want_u:.2}"
                );
                assert!(
                    (got_v - want_v).abs() <= 1.0,
                    "Cr at ({cx}, {cy}): got {got_v}, want {want_v:.2}"
                );
            }
        }
    }

    fn texture(gpu: &Gpu, format: DXGI_FORMAT, bind: u32, data: Option<&[u8]>) -> ID3D11Texture2D {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: WIDTH as u32,
            Height: HEIGHT as u32,
            MipLevels: 1,
            ArraySize: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BindFlags: bind,
            ..Default::default()
        };
        let initial = data.map(|bytes| D3D11_SUBRESOURCE_DATA {
            pSysMem: bytes.as_ptr() as *const c_void,
            SysMemPitch: (WIDTH * 4) as u32,
            SysMemSlicePitch: 0,
        });
        let mut texture = None;
        unsafe {
            gpu.device
                .CreateTexture2D(
                    &desc,
                    initial.as_ref().map(|d| d as *const _),
                    Some(&mut texture),
                )
                .expect("texture");
        }
        texture.unwrap()
    }

    /// Copies an NV12 texture to the CPU: luma rows first, then interleaved Cb/Cr rows.
    fn read_nv12(gpu: &Gpu, source: &ID3D11Texture2D) -> (Vec<u8>, Vec<u8>) {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: WIDTH as u32,
            Height: HEIGHT as u32,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_NV12,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_STAGING,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            ..Default::default()
        };
        let mut staging = None;
        unsafe {
            gpu.device
                .CreateTexture2D(&desc, None, Some(&mut staging))
                .expect("staging")
        };
        let staging = staging.unwrap();

        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        unsafe {
            gpu.context.CopyResource(&staging, source);
            gpu.context
                .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .expect("map");
        }
        let pitch = mapped.RowPitch as usize;
        let base = mapped.pData as *const u8;
        let mut luma = Vec::new();
        let mut chroma = Vec::new();
        unsafe {
            for y in 0..HEIGHT {
                luma.extend_from_slice(std::slice::from_raw_parts(base.add(y * pitch), WIDTH));
            }
            // In a mapped NV12 texture the chroma plane starts right after the luma rows.
            let chroma_base = base.add(pitch * HEIGHT);
            for y in 0..HEIGHT / 2 {
                chroma.extend_from_slice(std::slice::from_raw_parts(
                    chroma_base.add(y * pitch),
                    WIDTH,
                ));
            }
            gpu.context.Unmap(&staging, 0);
        }
        (luma, chroma)
    }
}
