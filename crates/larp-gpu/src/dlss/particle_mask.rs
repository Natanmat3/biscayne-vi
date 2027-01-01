//! Title particle/weather reactive mask (`R8_UNORM`) amplification pass.
//!
//! In GTA VI (`1.0.2.1`), `PS_Weather_Particle_Prepass` renders falling
//! third-person rain streaks and translucent particles into a dedicated
//! render-resolution `DXGI_FORMAT_R8_UNORM` target (`base + 0x07650408`, MRT1)
//! storing `0.5 * max(0, alpha)`. Native `TAA2`/`TAAU` binds that mask, gathers
//! a 2x2 maximum, and boosts it by `10.0x` (`saturate(m * 10.0)` in
//! `TAA2U_CS_TAA2_Resolve`), dropping temporal persistence so thin 1px rain
//! streaks survive resolution scaling. Mode 7 (`ffxDispatch` -> DLSS, FSR,
//! XeSS) omits this mask completely (`reactive=NULL`, `transparency=NULL`),
//! causing temporal upscalers to reject fast-falling rain streaks as noise.
//!
//! This module reads the title's live `R8_UNORM` particle mask (when the title
//! passed no reactive/transparency mask in `ffxDispatch`), applies a symmetric
//! 1-pixel cardinal feather + `10.0x` boost in a single ~15 us compute pass
//! into an owned `R8_UNORM` texture, and hands it to DLSS, FSR, and XeSS.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use crate::host::{HostList, transition};
use crate::object::This;

const REST: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;

const DEFAULT_SCALE: f32 = 10.0;
const DEFAULT_NEIGHBOR: f32 = 0.5;
const MAX_SCALE: f32 = 32.0;

const TABLE: u32 = 2;
const TABLES: u32 = 32;

const SHADER: &str = r#"
Texture2D<float> Src : register(t0);
RWTexture2D<unorm float> Dst : register(u0);

cbuffer Params : register(b0) {
    uint width;
    uint height;
    float scale;
    float neighbor_weight;
};

[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (id.x >= width || id.y >= height) {
        return;
    }
    int2 p = int2(id.xy);
    int2 mx = int2(width - 1, height - 1);
    float c = Src.Load(int3(p, 0));
    float l = Src.Load(int3(int2(max(p.x - 1, 0), p.y), 0));
    float r = Src.Load(int3(int2(min(p.x + 1, mx.x), p.y), 0));
    float u = Src.Load(int3(int2(p.x, max(p.y - 1, 0)), 0));
    float d = Src.Load(int3(int2(p.x, min(p.y + 1, mx.y)), 0));
    float n = max(max(l, r), max(u, d));
    float v = max(c, n * neighbor_weight);
    Dst[p] = saturate(v * scale);
}
"#;

#[repr(C)]
#[derive(Clone, Copy)]
struct Params {
    width: u32,
    height: u32,
    scale: f32,
    neighbor_weight: f32,
}

const PARAMS_DWORDS: u32 = (size_of::<Params>() / 4) as u32;
const _: () = assert!(size_of::<Params>() == 16);

#[derive(Clone, Copy, Debug, PartialEq)]
struct Config {
    enabled: bool,
    scale: f32,
    neighbor: f32,
}

impl Config {
    fn parse(enabled: Option<&str>, scale: Option<&str>, neighbor: Option<&str>) -> Self {
        let on = enabled.is_none_or(|v| {
            !matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no")
        });
        let parsed_scale = scale
            .and_then(|v| v.trim().parse::<f32>().ok())
            .filter(|v| v.is_finite() && *v >= 0.0)
            .map_or(DEFAULT_SCALE, |v| v.clamp(0.0, MAX_SCALE));
        let parsed_neighbor = neighbor
            .and_then(|v| v.trim().parse::<f32>().ok())
            .filter(|v| v.is_finite() && *v >= 0.0)
            .map_or(DEFAULT_NEIGHBOR, |v| v.clamp(0.0, 1.0));
        Self {
            enabled: on && parsed_scale > 0.0,
            scale: parsed_scale,
            neighbor: parsed_neighbor,
        }
    }
}

fn config() -> Config {
    static CONFIG: OnceLock<Config> = OnceLock::new();
    *CONFIG.get_or_init(|| {
        let enabled = std::env::var("LARP_PARTICLE_REACTIVE_MASK").ok();
        let scale = std::env::var("LARP_PARTICLE_REACTIVE_SCALE").ok();
        let neighbor = std::env::var("LARP_PARTICLE_REACTIVE_NEIGHBOR").ok();
        Config::parse(enabled.as_deref(), scale.as_deref(), neighbor.as_deref())
    })
}

type SourceFn = fn() -> Option<*mut c_void>;
static SOURCE: OnceLock<SourceFn> = OnceLock::new();

/// Registers the title-specific reader returning the current `ID3D12Resource*`
/// (`This`) of the render-resolution `R8_UNORM` particle reactive mask.
pub(crate) fn set_source(source: SourceFn) {
    let _ = SOURCE.set(source);
}

/// True when a title particle mask source is registered and not disabled by env.
pub(crate) fn enabled() -> bool {
    SOURCE.get().is_some() && config().enabled
}

fn validate_source(desc: &D3D12_RESOURCE_DESC, render: [u32; 2]) -> bool {
    if render[0] == 0
        || render[1] == 0
        || desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
        || desc.DepthOrArraySize != 1
        || desc.SampleDesc.Count != 1
        || desc.Flags.contains(D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE)
        || desc.Width < u64::from(render[0])
        || desc.Height < render[1]
    {
        return false;
    }
    matches!(desc.Format, DXGI_FORMAT_R8_UNORM | DXGI_FORMAT_R8_TYPELESS)
}

struct Tables {
    free: Mutex<Vec<u32>>,
}

impl Tables {
    fn new(count: u32, size: u32) -> Self {
        Self { free: Mutex::new((0..count).rev().map(|t| t * size).collect()) }
    }

    fn take(&'static self) -> Option<Table> {
        let mut free = self.free.lock().unwrap_or_else(|e| e.into_inner());
        free.pop().map(|slot| Table { slot, home: self })
    }
}

struct Table {
    slot: u32,
    home: &'static Tables,
}

impl Drop for Table {
    fn drop(&mut self) {
        self.home.free.lock().unwrap_or_else(|e| e.into_inner()).push(self.slot);
    }
}

struct Shared {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
    views: ID3D12DescriptorHeap,
    cpu: usize,
    gpu: u64,
    step: u32,
    tables: Tables,
}

// SAFETY: D3D12 root signatures, pipelines, and descriptor heaps are free-threaded.
unsafe impl Send for Shared {}
// SAFETY: as above.
unsafe impl Sync for Shared {}

fn shared(device: &ID3D12Device) -> Result<&'static Shared, String> {
    static SHARED: OnceLock<Result<Shared, String>> = OnceLock::new();
    SHARED.get_or_init(|| Shared::new(device)).as_ref().map_err(Clone::clone)
}

impl Shared {
    fn new(device: &ID3D12Device) -> Result<Self, String> {
        let ranges = [
            D3D12_DESCRIPTOR_RANGE {
                RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
                NumDescriptors: 1,
                BaseShaderRegister: 0,
                RegisterSpace: 0,
                OffsetInDescriptorsFromTableStart: 0,
            },
            D3D12_DESCRIPTOR_RANGE {
                RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
                NumDescriptors: 1,
                BaseShaderRegister: 0,
                RegisterSpace: 0,
                OffsetInDescriptorsFromTableStart: 1,
            },
        ];
        let params = [
            crate::host::root_param_constants(0, PARAMS_DWORDS),
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                        NumDescriptorRanges: ranges.len() as u32,
                        pDescriptorRanges: ranges.as_ptr(),
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
        ];
        let root = crate::host::root_signature_from_params(device, &params)
            .map_err(|e| format!("root signature ({e})"))?;
        let kind = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
        // SAFETY: plain shader-visible descriptor heap creation.
        let views: ID3D12DescriptorHeap = unsafe {
            device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: kind,
                NumDescriptors: TABLE * TABLES,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            })
        }
        .map_err(|e| format!("descriptor heap ({e})"))?;
        let code = crate::host::compile(SHADER, windows::core::s!("main"), windows::core::s!("cs_5_1"))
            .map_err(|e| format!("compute shader compile ({e})"))?;
        // SAFETY: live bytecode and root signature for the duration of the call.
        let pso: ID3D12PipelineState = unsafe {
            device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE {
                    pShaderBytecode: code.as_ptr().cast(),
                    BytecodeLength: code.len(),
                },
                ..Default::default()
            })
        }
        .map_err(|e| format!("compute pipeline ({e})"))?;
        // SAFETY: plain queries on live device and heap.
        unsafe {
            Ok(Self {
                cpu: views.GetCPUDescriptorHandleForHeapStart().ptr,
                gpu: views.GetGPUDescriptorHandleForHeapStart().ptr,
                step: device.GetDescriptorHandleIncrementSize(kind),
                views,
                root,
                pso,
                tables: Tables::new(TABLES, TABLE),
            })
        }
    }
}

fn create_r8_texture(
    device: &ID3D12Device,
    render: [u32; 2],
    flags: D3D12_RESOURCE_FLAGS,
    label: &str,
) -> Option<ID3D12Resource> {
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: u64::from(render[0]),
        Height: render[1],
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: DXGI_FORMAT_R8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
        Flags: flags,
        ..Default::default()
    };
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: valid default-heap R8_UNORM 2D texture starting in NON_PIXEL_SHADER_RESOURCE.
    let result = unsafe {
        device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, REST, None, &mut made)
    };
    let made = match (result, made) {
        (Ok(()), Some(t)) => t,
        (err, _) => {
            tracing::warn!(?err, width = render[0], height = render[1], "particle reactive mask: failed to create {label}");
            return None;
        }
    };
    crate::hostmem::committed(crate::hostmem::Pool::Sharpen, &heap, &made);
    crate::host::name(&made, || format!("particle reactive mask {label} {}x{}", render[0], render[1]));
    Some(made)
}

fn ensure_output(device: &ID3D12Device, render: [u32; 2]) -> Option<ID3D12Resource> {
    static OUTPUT: Mutex<Option<([u32; 2], ID3D12Resource)>> = Mutex::new(None);
    let mut slot = OUTPUT.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((size, res)) = slot.as_ref()
        && *size == render
    {
        return Some(res.clone());
    }
    let made = create_r8_texture(device, render, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, "boosted")?;
    *slot = Some((render, made.clone()));
    Some(made)
}

/// Returns a committed all-zero `R8_UNORM` mask resting in `NON_PIXEL_SHADER_RESOURCE`,
/// kept alive for `list`. Used by XeSS when initialized with `RESPONSIVE_PIXEL_MASK`
/// during transient frames before the title's weather mask is initialized.
pub(crate) fn zero_mask(list: &HostList, render: [u32; 2]) -> Option<ID3D12Resource> {
    if render[0] == 0 || render[1] == 0 {
        return None;
    }
    let host = crate::host::host()?;
    static ZERO: Mutex<Option<([u32; 2], ID3D12Resource)>> = Mutex::new(None);
    let mut slot = ZERO.lock().unwrap_or_else(|e| e.into_inner());
    let tex = if let Some((size, res)) = slot.as_ref()
        && *size == render
    {
        res.clone()
    } else {
        let made = create_r8_texture(&host.device, render, D3D12_RESOURCE_FLAG_NONE, "zero")?;
        *slot = Some((render, made.clone()));
        made
    };
    list.keep(&tex);
    Some(tex)
}

pub(crate) struct Prepared {
    pub texture: ID3D12Resource,
    pub src_format: i32,
    pub src_size: [u32; 2],
}

/// Reads the title's `R8_UNORM` particle reactive mask, amplifies it to match
/// `TAA2U_CS_TAA2_Resolve`, and returns the resulting `R8_UNORM` texture in
/// `NON_PIXEL_SHADER_RESOURCE` (already held alive on `list`).
pub(crate) fn prepare(
    list: &HostList,
    state: &mut crate::draw::State,
    render: [u32; 2],
) -> Option<Prepared> {
    let cfg = config();
    if !cfg.enabled || render[0] == 0 || render[1] == 0 {
        return None;
    }
    let source_fn = *SOURCE.get()?;
    let title_res = source_fn()? as This;
    if title_res.is_null() {
        return None;
    }
    let held = crate::resource::held_texture(title_res as usize)?;
    let copy = crate::resource::host_copy_made(held.get())?;
    // SAFETY: `copy.texture` is a live D3D12 texture held through this dispatch.
    let desc = unsafe { copy.texture.GetDesc() };
    if !validate_source(&desc, render) {
        static WARNED: AtomicBool = AtomicBool::new(false);
        if !WARNED.swap(true, Relaxed) {
            tracing::warn!(
                format = desc.Format.0,
                width = desc.Width,
                height = desc.Height,
                render = format_args!("{}x{}", render[0], render[1]),
                "particle reactive mask: title target description did not match R8_UNORM render rect (said once)"
            );
        }
        return None;
    }
    let host = crate::host::host()?;
    let shared = match shared(&host.device) {
        Ok(s) => s,
        Err(why) => {
            static WARNED: AtomicBool = AtomicBool::new(false);
            if !WARNED.swap(true, Relaxed) {
                tracing::warn!(%why, "particle reactive mask: compute pass unavailable (said once)");
            }
            return None;
        }
    };
    let dst = ensure_output(&host.device, render)?;
    let Some(table) = shared.tables.take() else {
        return None;
    };

    let mut enter = None;
    let mut leave = None;
    let observed_layout;
    if copy.rest().is_none() {
        list.flush_pending_barriers();
        let layout = list.layout_of_now(&copy, 0)?;
        if layout == crate::barriers::LAYOUT_UNDEFINED {
            return None;
        }
        observed_layout = layout;
        if !crate::barriers::holds(layout, crate::barriers::ACCESS_SHADER_RESOURCE) {
            let [to, back] = crate::barriers::around(
                &copy.texture,
                [0, 0, 0, 0, 0, 0],
                layout,
                crate::barriers::ACCESS_SHADER_RESOURCE,
            );
            enter = Some(to);
            leave = Some(back);
        }
    } else {
        observed_layout = crate::barriers::LAYOUT_SHADER_RESOURCE;
        crate::list::uses(list, title_res, 0x40);
        list.flush_pending_barriers();
    }

    let slot = table.slot;
    let cpu = |at: u32| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: shared.cpu + ((slot + at) * shared.step) as usize };
    let gpu = D3D12_GPU_DESCRIPTOR_HANDLE { ptr: shared.gpu + u64::from(slot * shared.step) };
    let srv_desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT_R8_UNORM,
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_SRV {
                MostDetailedMip: 0,
                MipLevels: 1,
                PlaneSlice: 0,
                ..Default::default()
            },
        },
    };
    let uav_desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: DXGI_FORMAT_R8_UNORM,
        ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_UAV { MipSlice: 0, PlaneSlice: 0 },
        },
    };
    // SAFETY: live textures and descriptor slots owned by `table` until list retirement.
    unsafe {
        host.device.CreateShaderResourceView(&copy.texture, Some(&srv_desc), cpu(0));
        host.device.CreateUnorderedAccessView(&dst, None::<&ID3D12Resource>, Some(&uav_desc), cpu(1));
    }

    let params = Params {
        width: render[0],
        height: render[1],
        scale: cfg.scale,
        neighbor_weight: cfg.neighbor,
    };
    list.note_gpu_work();
    if let Some(to) = enter {
        crate::barriers::record_textures(&list.list, &[to]);
    }
    // SAFETY: open command list, valid PSO/root signature/heap/descriptors, and
    // explicit barriers bracketing both `copy.texture` and `dst`.
    unsafe {
        list.list.ResourceBarrier(&[transition(&dst, REST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)]);
        list.list.SetDescriptorHeaps(&[Some(shared.views.clone())]);
        list.list.SetComputeRootSignature(&shared.root);
        list.list.SetComputeRoot32BitConstants(0, PARAMS_DWORDS, (&raw const params).cast(), 0);
        list.list.SetComputeRootDescriptorTable(1, gpu);
        list.list.SetPipelineState(&shared.pso);
        list.list.Dispatch(render[0].div_ceil(8), render[1].div_ceil(8), 1);
        list.list.ResourceBarrier(&[transition(&dst, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, REST)]);
    }
    if let Some(back) = leave {
        crate::barriers::record_textures(&list.list, &[back]);
    }
    state.after_foreign(list);
    list.keep(&copy.texture);
    list.keep(&dst);
    list.hold(Box::new(table));

    let src_size = [desc.Width as u32, desc.Height];
    static LOGGED_ACTIVE: AtomicBool = AtomicBool::new(false);
    if !LOGGED_ACTIVE.swap(true, Relaxed) {
        tracing::info!(
            src_format = desc.Format.0,
            src_size = format_args!("{}x{}", src_size[0], src_size[1]),
            render = format_args!("{}x{}", render[0], render[1]),
            layout = observed_layout,
            transitioned = enter.is_some(),
            scale = cfg.scale,
            neighbor = cfg.neighbor,
            "particle reactive mask: bound title R8_UNORM prepass mask for temporal upscaler"
        );
    }

    Some(Prepared { texture: dst, src_format: desc.Format.0, src_size })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_defaults_match_taau_resolve_and_env_overrides_clamp() {
        let def = Config::parse(None, None, None);
        assert_eq!(def, Config { enabled: true, scale: 10.0, neighbor: 0.5 });

        for off in ["0", "off", "FALSE", " no "] {
            assert!(!Config::parse(Some(off), None, None).enabled);
        }
        let custom = Config::parse(Some("1"), Some("14.5"), Some("0.75"));
        assert_eq!(custom, Config { enabled: true, scale: 14.5, neighbor: 0.75 });

        let clamped = Config::parse(Some("1"), Some("999.0"), Some("5.0"));
        assert_eq!(clamped, Config { enabled: true, scale: MAX_SCALE, neighbor: 1.0 });

        assert!(!Config::parse(Some("1"), Some("0.0"), None).enabled);
        let bad = Config::parse(Some("1"), Some("nan"), Some("-1"));
        assert_eq!(bad, Config { enabled: true, scale: DEFAULT_SCALE, neighbor: DEFAULT_NEIGHBOR });
    }

    #[test]
    fn source_validation_accepts_r8_render_targets_and_rejects_mismatches() {
        let mut desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 742,
            Height: 418,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_R8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            ..Default::default()
        };
        assert!(validate_source(&desc, [742, 418]));
        desc.Format = DXGI_FORMAT_R8_TYPELESS;
        assert!(validate_source(&desc, [742, 418]));

        desc.Format = DXGI_FORMAT_R16G16_FLOAT;
        assert!(!validate_source(&desc, [742, 418]));

        desc.Format = DXGI_FORMAT_R8_UNORM;
        assert!(!validate_source(&desc, [1280, 720]));
        assert!(!validate_source(&desc, [0, 418]));

        desc.Flags = D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE;
        assert!(!validate_source(&desc, [742, 418]));
    }

    #[test]
    fn descriptor_tables_recycle_on_drop() {
        let tables: &'static Tables = Box::leak(Box::new(Tables::new(4, TABLE)));
        let held: Vec<_> = (0..4).map(|_| tables.take().unwrap()).collect();
        assert!(tables.take().is_none());
        let slots: Vec<_> = held.iter().map(|t| t.slot).collect();
        assert_eq!(slots, vec![0, 2, 4, 6]);
        drop(held);
        assert!(tables.take().is_some());
    }

    #[test]
    fn compute_shader_compiles_for_cs_5_1() {
        let bytecode = crate::host::compile(SHADER, windows::core::s!("main"), windows::core::s!("cs_5_1"))
            .expect("particle reactive mask HLSL must compile under D3DCompile cs_5_1");
        assert!(bytecode.len() > 64, "compiled DXBC too small: {} bytes", bytecode.len());
        assert_eq!(&bytecode[..4], b"DXBC");
    }

    #[test]
    #[ignore = "requires a D3D12 GPU adapter"]
    fn d3d12_particle_mask_boost_on_gpu() {
        crate::directslab::tests::isolated_gpu_test(|host| {
            let device = &host.device;
            let shared = shared(device).expect("Shared compute pipeline");
            let src = create_r8_texture(device, [16, 16], D3D12_RESOURCE_FLAG_NONE, "test-src")
                .expect("src texture");
            let dst = create_r8_texture(device, [16, 16], D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, "test-dst")
                .expect("dst texture");

            let make_buf = |heap_type, state| {
                let heap = D3D12_HEAP_PROPERTIES { Type: heap_type, ..Default::default() };
                let desc = D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                    Width: 256 * 16,
                    Height: 1,
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    Format: DXGI_FORMAT_UNKNOWN,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                    ..Default::default()
                };
                let mut res: Option<ID3D12Resource> = None;
                // SAFETY: valid 4096-byte buffer on upload/readback heap.
                unsafe {
                    device
                        .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut res)
                        .expect("buffer creation");
                }
                res.unwrap()
            };
            let upload = make_buf(D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
            let readback = make_buf(D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST);

            // Seed a single faint raindrop pixel (13/255 ≈ 0.051 = 0.5 * 0.102 alpha) at (8, 8).
            let mut ptr = std::ptr::null_mut();
            unsafe {
                upload.Map(0, None, Some(&mut ptr)).expect("map upload");
                std::ptr::write_bytes(ptr.cast::<u8>(), 0, 256 * 16);
                *ptr.cast::<u8>().add(8 * 256 + 8) = 13;
                upload.Unmap(0, None);
            }

            let table = shared.tables.take().expect("free descriptor table");
            let slot = table.slot;
            let cpu = |at: u32| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: shared.cpu + ((slot + at) * shared.step) as usize };
            let gpu = D3D12_GPU_DESCRIPTOR_HANDLE { ptr: shared.gpu + u64::from(slot * shared.step) };
            let srv_desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT_R8_UNORM,
                ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture2D: D3D12_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1, PlaneSlice: 0, ..Default::default() },
                },
            };
            let uav_desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: DXGI_FORMAT_R8_UNORM,
                ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                    Texture2D: D3D12_TEX2D_UAV { MipSlice: 0, PlaneSlice: 0 },
                },
            };
            unsafe {
                device.CreateShaderResourceView(&src, Some(&srv_desc), cpu(0));
                device.CreateUnorderedAccessView(&dst, None::<&ID3D12Resource>, Some(&uav_desc), cpu(1));
            }

            let footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                Offset: 0,
                Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                    Format: DXGI_FORMAT_R8_UNORM,
                    Width: 16,
                    Height: 16,
                    Depth: 1,
                    RowPitch: 256,
                },
            };
            let tex_loc = |res: &ID3D12Resource| D3D12_TEXTURE_COPY_LOCATION {
                pResource: unsafe { std::mem::transmute_copy(res) },
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };
            let buf_loc = |res: &ID3D12Resource| D3D12_TEXTURE_COPY_LOCATION {
                pResource: unsafe { std::mem::transmute_copy(res) },
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
            };

            let list = host.new_list().expect("gpu test list");
            let params = Params { width: 16, height: 16, scale: DEFAULT_SCALE, neighbor_weight: DEFAULT_NEIGHBOR };
            list.note_gpu_work();
            unsafe {
                list.list.ResourceBarrier(&[
                    transition(&src, REST, D3D12_RESOURCE_STATE_COPY_DEST),
                    transition(&dst, REST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
                ]);
                list.list.CopyTextureRegion(&tex_loc(&src), 0, 0, 0, &buf_loc(&upload), None);
                list.list.ResourceBarrier(&[transition(&src, D3D12_RESOURCE_STATE_COPY_DEST, REST)]);
                list.list.SetDescriptorHeaps(&[Some(shared.views.clone())]);
                list.list.SetComputeRootSignature(&shared.root);
                list.list.SetComputeRoot32BitConstants(0, PARAMS_DWORDS, (&raw const params).cast(), 0);
                list.list.SetComputeRootDescriptorTable(1, gpu);
                list.list.SetPipelineState(&shared.pso);
                list.list.Dispatch(2, 2, 1);
                list.list.ResourceBarrier(&[transition(
                    &dst,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                )]);
                list.list.CopyTextureRegion(&buf_loc(&readback), 0, 0, 0, &tex_loc(&dst), None);
            }
            list.close();
            host.execute(&[&list]);
            drop(table);

            let mut out_ptr = std::ptr::null_mut();
            unsafe {
                readback.Map(0, None, Some(&mut out_ptr)).expect("map readback");
                let bytes = std::slice::from_raw_parts(out_ptr.cast::<u8>(), 256 * 16);
                for y in 0..16usize {
                    for x in 0..16usize {
                        let actual = bytes[y * 256 + x];
                        let dist = x.abs_diff(8) + y.abs_diff(8);
                        if dist == 0 {
                            assert!((129..=131).contains(&actual), "center (8,8)={actual}, expected ~130");
                        } else if dist == 1 {
                            assert!((64..=66).contains(&actual), "neighbor ({x},{y})={actual}, expected ~65");
                        } else {
                            assert_eq!(actual, 0, "opaque pixel ({x},{y})={actual}, expected 0");
                        }
                    }
                }
                readback.Unmap(0, None);
            }
        });
    }
}
