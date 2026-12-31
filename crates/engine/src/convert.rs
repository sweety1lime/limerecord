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
use std::sync::Arc;

use windows::Win32::Graphics::Direct3D::Fxc::{D3DCOMPILE_OPTIMIZATION_LEVEL3, D3DCompile};
use windows::Win32::Graphics::Direct3D::{D3D_SHADER_MACRO, ID3DBlob, ID3DInclude};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_CONSTANT_BUFFER, D3D11_BIND_SHADER_RESOURCE, D3D11_BUFFER_DESC,
    D3D11_SUBRESOURCE_DATA, D3D11_TEX2D_ARRAY_UAV1, D3D11_TEXTURE2D_DESC,
    D3D11_UAV_DIMENSION_TEXTURE2DARRAY, D3D11_UNORDERED_ACCESS_VIEW_DESC1,
    D3D11_UNORDERED_ACCESS_VIEW_DESC1_0, D3D11_USAGE_DEFAULT, D3D11_USAGE_IMMUTABLE, ID3D11Buffer,
    ID3D11ClassLinkage, ID3D11ComputeShader, ID3D11Device, ID3D11Device3, ID3D11DeviceContext,
    ID3D11ShaderResourceView, ID3D11Texture2D, ID3D11UnorderedAccessView,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_R8_UNORM, DXGI_FORMAT_R8G8_UNORM, DXGI_FORMAT_R8G8B8A8_UINT,
    DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::core::{Interface, PCSTR, s};

use crate::pointer::{Pointer, PointerShape};
use crate::window::Area;
use crate::{Error, Result};

const SHADER: &str = r#"
Texture2D<float4> source : register(t0);
Texture2D<float4> pointer_blend : register(t1);
Texture2D<uint4> pointer_invert : register(t2);
RWTexture2D<unorm float> luma_plane : register(u0);
RWTexture2D<unorm float2> chroma_plane : register(u1);

cbuffer Conversion : register(b0)
{
    float4 luma;      // xyz: weights of R, G, B; w: offset
    float4 chroma_u;
    float4 chroma_v;
    uint2 blocks;     // output size / 2
    int2 source_size;      // the part of the desktop that is shown
    int2 pointer_origin;
    int2 pointer_size; // zero without a pointer
    float2 picture_origin; // where the scaled picture starts in the output
    float2 scale;          // source pixels per output pixel
    int2 source_origin;    // where that part starts
    int2 unused;
};

// The desktop with the pointer on it. Beyond the monitor it is black.
float3 desktop_at(int2 place)
{
    int2 position = place + source_origin;
    float3 rgb = source.Load(int3(position, 0)).rgb;
    int2 inside = position - pointer_origin;
    if (all(inside >= 0) && all(inside < pointer_size))
    {
        float4 over = pointer_blend.Load(int3(inside, 0));
        uint3 flip = pointer_invert.Load(int3(inside, 0)).rgb;
        rgb = lerp(rgb, over.rgb, over.a);
        if (any(flip != 0))
            rgb = float3(uint3(round(rgb * 255.0)) ^ flip) / 255.0;
    }
    return rgb;
}

#ifdef SCALED
// The source does not have the size of the video: fit its picture, with black bars around it.
float3 rgb_at(uint2 position)
{
    float2 at = (float2(position) + 0.5 - picture_origin) * scale - 0.5;
    if (any(at < -0.5) || any(at > float2(source_size) - 0.5))
        return 0.0;
    int2 last = source_size - 1;
    int2 low = int2(floor(at));
    float2 part = at - floor(at);
    float3 top = lerp(desktop_at(clamp(low, 0, last)),
                      desktop_at(clamp(low + int2(1, 0), 0, last)), part.x);
    float3 bottom = lerp(desktop_at(clamp(low + int2(0, 1), 0, last)),
                         desktop_at(clamp(low + int2(1, 1), 0, last)), part.x);
    return lerp(top, bottom, part.y);
}
#else
float3 rgb_at(uint2 position)
{
    return desktop_at(int2(position));
}
#endif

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

/// Matches the `Conversion` constant buffer, a multiple of 16 bytes.
#[repr(C)]
#[derive(Clone, Copy, PartialEq)]
struct Constants {
    luma: [f32; 4],
    chroma_u: [f32; 4],
    chroma_v: [f32; 4],
    blocks: [u32; 2],
    source_size: [i32; 2],
    pointer_origin: [i32; 2],
    pointer_size: [i32; 2],
    picture_origin: [f32; 2],
    scale: [f32; 2],
    source_origin: [i32; 2],
    unused: [i32; 2],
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
            source_size: [0; 2],
            pointer_origin: [0; 2],
            pointer_size: [0; 2],
            picture_origin: [0.0; 2],
            scale: [1.0; 2],
            source_origin: [0; 2],
            unused: [0; 2],
        }
    }

    /// Fits this part of the desktop into the output, keeping its proportions.
    fn fit(&mut self, area: Area) {
        let source = area.size;
        self.source_origin = area.origin;
        let output = self.blocks.map(|b| (b * 2) as f32);
        self.source_size = source.map(|s| s as i32);
        if self.covers(source) {
            (self.picture_origin, self.scale) = ([0.0; 2], [1.0; 2]);
            return;
        }
        let source = source.map(|s| s as f32);
        let scale = (source[0] / output[0]).max(source[1] / output[1]);
        self.scale = [scale; 2];
        self.picture_origin = [0, 1].map(|i| (output[i] - source[i] / scale) / 2.0);
    }

    /// Whether the source maps onto the output pixel for pixel. An odd last row or column is cut.
    fn covers(&self, source: [u32; 2]) -> bool {
        source.map(|s| s / 2) == self.blocks
    }
}

pub struct Converter {
    exact: ID3D11ComputeShader,
    scaled: ID3D11ComputeShader,
    constants: ID3D11Buffer,
    values: Constants,
    /// The view of the last source. Desktop Duplication hands out the same texture frame after
    /// frame, so one view serves until the monitor changes its mode.
    source: Option<(ID3D11Texture2D, ID3D11ShaderResourceView)>,
    /// The last pointer shape and the views of its two bitmaps.
    pointer: Option<(Arc<PointerShape>, [Option<ID3D11ShaderResourceView>; 2])>,
    /// Plane views of the encoder's textures, keyed by texture and array slice. Encoders reuse a
    /// small pool of textures, so this stays as small as the pool.
    targets: HashMap<(usize, u32), [Option<ID3D11UnorderedAccessView>; 2]>,
}

impl Converter {
    /// Produces `width`×`height` NV12, both even. A source of another size is scaled to fit.
    pub fn new(device: &ID3D11Device, width: u32, height: u32) -> Result<Self> {
        let values = Constants::bt709_limited([width / 2, height / 2]);
        let mut constants = None;
        unsafe {
            device.CreateBuffer(
                &D3D11_BUFFER_DESC {
                    ByteWidth: size_of::<Constants>() as u32,
                    Usage: D3D11_USAGE_DEFAULT,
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
            exact: compute_shader(device, false)?,
            scaled: compute_shader(device, true)?,
            constants: constants.expect("CreateBuffer succeeded without a buffer"),
            values,
            source: None,
            pointer: None,
            targets: HashMap::new(),
        })
    }

    /// Converts the `area` of `source`, a BGRA texture created with `D3D11_BIND_SHADER_RESOURCE`,
    /// with `pointer` drawn on it, into an NV12 texture, created with
    /// `D3D11_BIND_UNORDERED_ACCESS`. `target` is that texture and the slice of its array.
    pub fn convert(
        &mut self,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        source: &ID3D11Texture2D,
        area: Area,
        pointer: &Pointer,
        (target, slice): (&ID3D11Texture2D, u32),
    ) -> Result<()> {
        let mut values = self.values;
        values.fit(area);
        if self
            .source
            .as_ref()
            .is_none_or(|(texture, _)| texture != source)
        {
            self.source = Some((source.clone(), shader_view(device, source)?));
        }

        values.pointer_size = [0; 2];
        if let Some(shape) = pointer.shape.as_ref().filter(|_| pointer.visible) {
            if self
                .pointer
                .as_ref()
                .is_none_or(|(uploaded, _)| !Arc::ptr_eq(uploaded, shape))
            {
                self.pointer = Some((Arc::clone(shape), pointer_views(device, shape)?));
            }
            values.pointer_origin = pointer.position;
            values.pointer_size = [shape.width as i32, shape.height as i32];
        }
        if values != self.values {
            unsafe {
                context.UpdateSubresource(
                    &self.constants,
                    0,
                    None,
                    &values as *const Constants as *const c_void,
                    0,
                    0,
                )
            };
            self.values = values;
        }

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

        let (_, source_view) = self.source.as_ref().expect("set above");
        let [blend, invert] = match &self.pointer {
            Some((_, views)) => views.clone(),
            None => [None, None],
        };
        let shader = if values.covers(values.source_size.map(|s| s as u32)) {
            &self.exact
        } else {
            &self.scaled
        };
        unsafe {
            context.CSSetShader(shader, None);
            context.CSSetConstantBuffers(0, Some(&[Some(self.constants.clone())]));
            context.CSSetShaderResources(0, Some(&[Some(source_view.clone()), blend, invert]));
            context.CSSetUnorderedAccessViews(0, 2, Some(planes.as_ptr()), None);
            context.Dispatch(
                values.blocks[0].div_ceil(GROUP),
                values.blocks[1].div_ceil(GROUP),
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

fn compute_shader(device: &ID3D11Device, scaled: bool) -> Result<ID3D11ComputeShader> {
    let code = compile(scaled)?;
    let mut shader = None;
    unsafe {
        device.CreateComputeShader(
            blob_bytes(&code),
            None::<&ID3D11ClassLinkage>,
            Some(&mut shader),
        )?
    };
    Ok(shader.expect("CreateComputeShader succeeded without a shader"))
}

fn compile(scaled: bool) -> Result<ID3DBlob> {
    let end = D3D_SHADER_MACRO {
        Name: PCSTR::null(),
        Definition: PCSTR::null(),
    };
    let macros = [
        D3D_SHADER_MACRO {
            Name: s!("SCALED"),
            Definition: s!("1"),
        },
        end,
    ];
    let mut code = None;
    let mut errors = None;
    let compiled = unsafe {
        D3DCompile(
            SHADER.as_ptr() as *const c_void,
            SHADER.len(),
            None,
            Some(macros[if scaled { 0 } else { 1 }..].as_ptr()),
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

fn shader_view(
    device: &ID3D11Device,
    texture: &ID3D11Texture2D,
) -> Result<ID3D11ShaderResourceView> {
    let mut view = None;
    unsafe { device.CreateShaderResourceView(texture, None, Some(&mut view))? };
    Ok(view.expect("CreateShaderResourceView succeeded without a view"))
}

/// Uploads a pointer shape and returns the views of its colours and of its inversion mask.
fn pointer_views(
    device: &ID3D11Device,
    shape: &PointerShape,
) -> Result<[Option<ID3D11ShaderResourceView>; 2]> {
    let upload = |pixels: &[[u8; 4]], format| -> Result<_> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: shape.width,
            Height: shape.height,
            MipLevels: 1,
            ArraySize: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_IMMUTABLE,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            ..Default::default()
        };
        let data = D3D11_SUBRESOURCE_DATA {
            pSysMem: pixels.as_ptr() as *const c_void,
            SysMemPitch: shape.width * 4,
            ..Default::default()
        };
        let mut texture = None;
        unsafe { device.CreateTexture2D(&desc, Some(&data), Some(&mut texture))? };
        shader_view(
            device,
            &texture.expect("CreateTexture2D succeeded without a texture"),
        )
        .map(Some)
    };
    Ok([
        upload(&shape.blend, DXGI_FORMAT_R8G8B8A8_UNORM)?,
        upload(&shape.invert, DXGI_FORMAT_R8G8B8A8_UINT)?,
    ])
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
        D3D11_BIND_UNORDERED_ACCESS, D3D11_CPU_ACCESS_READ, D3D11_MAP_READ,
        D3D11_MAPPED_SUBRESOURCE, D3D11_USAGE_STAGING,
    };
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12};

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
            [WIDTH, HEIGHT],
            DXGI_FORMAT_B8G8R8A8_UNORM,
            D3D11_BIND_SHADER_RESOURCE.0 as u32,
            Some(&bgra),
        );
        let target = texture(
            &gpu,
            [WIDTH, HEIGHT],
            DXGI_FORMAT_NV12,
            D3D11_BIND_UNORDERED_ACCESS.0 as u32,
            None,
        );

        let mut converter =
            Converter::new(&gpu.device, WIDTH as u32, HEIGHT as u32).expect("converter");
        converter
            .convert(
                &gpu.device,
                &gpu.context,
                &source,
                whole([WIDTH, HEIGHT]),
                &Pointer::default(),
                (&target, 0),
            )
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

    fn whole(size: [usize; 2]) -> Area {
        Area {
            origin: [0, 0],
            size: size.map(|side| side as u32),
        }
    }

    /// Luma of a grey desktop of `size` after conversion into the 8x4 output.
    fn convert_grey(size: [usize; 2], grey: u8, pointer: &Pointer) -> Vec<u8> {
        let desktop = vec![grey; size[0] * size[1]];
        convert_area(size, &desktop, whole(size), pointer)
    }

    /// The same for a part of a desktop with these levels of grey.
    fn convert_area(size: [usize; 2], greys: &[u8], area: Area, pointer: &Pointer) -> Vec<u8> {
        let pixels: Vec<u8> = greys.iter().flat_map(|&g| [g, g, g, 255]).collect();
        let gpu = Gpu::warp().expect("WARP device");
        let source = texture(
            &gpu,
            size,
            DXGI_FORMAT_B8G8R8A8_UNORM,
            D3D11_BIND_SHADER_RESOURCE.0 as u32,
            Some(&pixels),
        );
        let target = texture(
            &gpu,
            [WIDTH, HEIGHT],
            DXGI_FORMAT_NV12,
            D3D11_BIND_UNORDERED_ACCESS.0 as u32,
            None,
        );
        Converter::new(&gpu.device, WIDTH as u32, HEIGHT as u32)
            .expect("converter")
            .convert(
                &gpu.device,
                &gpu.context,
                &source,
                area,
                pointer,
                (&target, 0),
            )
            .expect("conversion");
        read_nv12(&gpu, &target).0
    }

    fn assert_luma(got: u8, grey: f64, what: &str) {
        let want = expected_luma([grey / 255.0; 3]);
        assert!(
            (got as f64 - want).abs() <= 1.0,
            "{what}: got {got}, want {want:.1}"
        );
    }

    /// Opaque white, half-transparent white, inverted, clear; hanging over the left edge by one.
    #[test]
    fn draws_the_pointer() {
        let pointer = Pointer {
            visible: true,
            position: [-1, 2],
            shape: Some(Arc::new(PointerShape {
                width: 5,
                height: 1,
                blend: vec![[255; 4], [255; 4], [255, 255, 255, 128], [0; 4], [0; 4]],
                invert: vec![[0; 4], [0; 4], [0; 4], [255, 255, 255, 0], [0; 4]],
            })),
        };
        let luma = convert_grey([WIDTH, HEIGHT], 100, &pointer);
        let row = &luma[2 * WIDTH..3 * WIDTH];
        assert_luma(row[0], 255.0, "opaque");
        assert_luma(row[1], 100.0 + 155.0 * 128.0 / 255.0, "half transparent");
        assert_luma(row[2], 155.0, "inverted");
        assert_luma(row[3], 100.0, "clear");
        assert_luma(luma[WIDTH], 100.0, "above the pointer");

        let hidden = Pointer {
            visible: false,
            ..pointer
        };
        let luma = convert_grey([WIDTH, HEIGHT], 100, &hidden);
        assert_luma(luma[2 * WIDTH], 100.0, "hidden pointer");
    }

    #[test]
    fn fits_another_size_between_black_bars() {
        // 4x4 into 8x4: the same height, so two columns are left free on either side.
        let luma = convert_grey([4, 4], 200, &Pointer::default());
        for y in 0..HEIGHT {
            for x in 0..WIDTH {
                let grey = if (2..6).contains(&x) { 200.0 } else { 0.0 };
                assert_luma(luma[y * WIDTH + x], grey, &format!("({x}, {y})"));
            }
        }
        // 16x8 into 8x4 has the same proportions and fills the output.
        let luma = convert_grey([16, 8], 200, &Pointer::default());
        assert!(luma.iter().all(|&y| y == luma[0]));
        assert_luma(luma[0], 200.0, "scaled down");
    }

    #[test]
    fn shows_only_the_window() {
        let size = [20, 10];
        let grey = |x: i32, y: i32| (x * 10 + y) as u8;
        let desktop: Vec<u8> = (0..size[1] as i32)
            .flat_map(|y| (0..size[0] as i32).map(move |x| grey(x, y)))
            .collect();
        // The pointer lies on the desktop, not on the window.
        let pointer = Pointer {
            visible: true,
            position: [7, 4],
            shape: Some(Arc::new(PointerShape {
                width: 1,
                height: 1,
                blend: vec![[255; 4]],
                invert: vec![[0; 4]],
            })),
        };
        // The second one reaches beyond the edge of the monitor.
        for origin in [[5, 3], [15, 8], [-2, -1]] {
            let area = Area {
                origin,
                size: [WIDTH as u32, HEIGHT as u32],
            };
            let luma = convert_area(size, &desktop, area, &pointer);
            for y in 0..HEIGHT {
                for x in 0..WIDTH {
                    let at = [origin[0] + x as i32, origin[1] + y as i32];
                    let want = match at {
                        [7, 4] => 255.0,
                        [x @ 0..20, y @ 0..10] => grey(x, y) as f64,
                        _ => 0.0,
                    };
                    assert_luma(luma[y * WIDTH + x], want, &format!("{at:?}"));
                }
            }
        }
        // Half the size of the output: scaled up, and nothing from outside gets in.
        let mut desktop = vec![250; size[0] * size[1]];
        for (x, y) in [
            (6, 4),
            (7, 4),
            (8, 4),
            (9, 4),
            (6, 5),
            (7, 5),
            (8, 5),
            (9, 5),
        ] {
            desktop[y * size[0] + x] = 100;
        }
        let area = Area {
            origin: [6, 4],
            size: [4, 2],
        };
        let luma = convert_area(size, &desktop, area, &Pointer::default());
        for (index, &got) in luma.iter().enumerate() {
            assert_luma(got, 100.0, &format!("pixel {index}"));
        }
    }

    fn texture(
        gpu: &Gpu,
        size: [usize; 2],
        format: DXGI_FORMAT,
        bind: u32,
        data: Option<&[u8]>,
    ) -> ID3D11Texture2D {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: size[0] as u32,
            Height: size[1] as u32,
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
            SysMemPitch: (size[0] * 4) as u32,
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
