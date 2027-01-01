//! Asynchronous paging for committed, read-only textures.
//! Adapted from iPixzl/larp, a0267cf.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

// Committed read-only textures can be created before paging completes.
// Submitted lists wait on the GPU. A descriptor rewritten in place may
// already be visible to an earlier list, so its writer waits on the CPU.
// Placed resources stay under their heap's existing residency policy.

struct PagingFence {
    fence: ID3D12Fence,
    value: u64,
}

/// Keep the resource alive until its fence signals. Record a wait only
/// once per queue, even across concurrent command list submissions.
struct Pending {
    resource: ID3D12Resource,
    fence: ID3D12Fence,
    value: u64,
    waited: Vec<usize>,
}

struct Paging {
    /// Fences whose last signal came, for the next enqueue (one fence per
    /// enqueue in flight: the paging queue need not signal them in order).
    free: Vec<PagingFence>,
    pending: Vec<Pending>,
}

// VODKA owns one device for the lifetime of the process.
static DEVICE: OnceLock<Option<ID3D12Device3>> = OnceLock::new();
static PAGING: Mutex<Paging> = Mutex::new(Paging {
    free: Vec::new(),
    pending: Vec::new(),
});

/// Entries in [`Paging::pending`]: 0 lets [`gate`] and [`settle`] go by
/// without the lock.
static PENDING: AtomicU64 = AtomicU64::new(0);

/// Textures made resident asynchronously, enqueues refused, CPU waits in
/// [`settle`], queue waits put by [`gate`].
static ASYNC_COUNTS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// Run totals only. Gate time includes any CPU fallback. Never add it
/// to CPU fence waits, which also include waits outside gate in settle.
static TIMING: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
const T_CPU_WAIT_US: usize = 0;
const T_GATE_US: usize = 1;
const T_GATE_BUSY: usize = 2;
const T_PEAK_PENDING: usize = 3;

// Keep the original override for both ways of backing frame targets.
fn priority_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::enabled_by_default("LARP_RESIDENCY_ALIAS_POOL"))
}

fn priority(
    device: &ID3D12Device, allocation: &ID3D12Pageable, class: &'static str,
    request: Option<D3D12_RESIDENCY_PRIORITY>, first: &std::sync::Once,
) {
    let result = if let Some(value) = request {
        device.cast::<ID3D12Device1>().and_then(|d| {
            // SAFETY: one whole heap or committed texture, never a placed
            // resource. The object and matching priority outlive the call.
            unsafe { d.SetResidencyPriority(1, [Some(allocation.clone())].as_ptr(), &value) }
        })
    } else {
        Ok(())
    };
    first.call_once(|| {
        let requested = match request {
            None => "default",
            Some(D3D12_RESIDENCY_PRIORITY_HIGH) => "high",
            Some(D3D12_RESIDENCY_PRIORITY_LOW) => "low",
            Some(_) => "normal",
        };
        tracing::info!(class, requested, applied = request.is_some() && result.is_ok(), "target residency priority");
    });
    if let Err(error) = result {
        static WARNED: std::sync::Once = std::sync::Once::new();
        WARNED.call_once(|| tracing::warn!(class, %error, "target residency priority unavailable"));
    }
}

fn heap_class(active: bool) -> Option<D3D12_RESIDENCY_PRIORITY> {
    priority_enabled().then_some(if active {
        D3D12_RESIDENCY_PRIORITY_HIGH
    } else {
        D3D12_RESIDENCY_PRIORITY_NORMAL
    })
}

fn committed_class() -> Option<D3D12_RESIDENCY_PRIORITY> {
    (priority_enabled() && crate::vendor::policy().committed_target_priority)
        .then_some(D3D12_RESIDENCY_PRIORITY_HIGH)
}

pub(crate) fn heap_priority(device: &ID3D12Device, heap: &ID3D12Heap, active: bool) {
    static ACTIVE: std::sync::Once = std::sync::Once::new();
    static RETIRED: std::sync::Once = std::sync::Once::new();
    let (name, first) = if active { ("AliasPool", &ACTIVE) } else { ("AliasPool/retired", &RETIRED) };
    priority(device, heap, name, heap_class(active), first);
}

/// The card's copy of the title's graphics heap (`crate::shadow`, some 174 MB):
/// every frame's shaders read it, but at the default priority Windows moved it to
/// the PC's memory when a nearly full card had to take a new heap at HIGH, and it
/// stayed there. After Darner pull request 1180 by Baphomet (GPL-3.0-or-later).
/// `LARP_RESIDENCY_TITLE_HEAP=0` leaves it at the default.
pub(crate) fn title_heap(device: &ID3D12Device, heap: &ID3D12Heap) {
    static FIRST: std::sync::Once = std::sync::Once::new();
    let on = title_heap_wanted(priority_enabled(), crate::enabled_by_default("LARP_RESIDENCY_TITLE_HEAP"));
    priority(device, heap, "TitleHeap", on.then_some(D3D12_RESIDENCY_PRIORITY_HIGH), &FIRST);
}

fn title_heap_wanted(all: bool, own: bool) -> bool {
    all && own
}

/// Pin fixed RT tile heaps (`CardTilesFixed`: BLAS slabs, positions, structure
/// tiles) at `HIGH` WDDM residency priority so RTGI rays stay in GDDR6.
pub(crate) fn rt_heap_priority(device: &ID3D12Device, heap: &ID3D12Heap) {
    static FIRST: std::sync::Once = std::sync::Once::new();
    let req = priority_enabled().then_some(D3D12_RESIDENCY_PRIORITY_HIGH);
    priority(device, heap, "RayTracing", req, &FIRST);
}

/// Pin standalone committed RT acceleration structures (`own` BLAS slabs) at
/// `HIGH` WDDM residency priority alongside `CardTilesFixed`.
pub(crate) fn rt_committed_priority(device: &ID3D12Device, resource: &ID3D12Resource) {
    static FIRST: std::sync::Once = std::sync::Once::new();
    let req = priority_enabled().then_some(D3D12_RESIDENCY_PRIORITY_HIGH);
    priority(device, resource, "RayTracing/own", req, &FIRST);
}

fn prioritize_committed(budget: Option<u64>, sharing: impl FnOnce() -> bool) -> bool {
    budget.is_some_and(|b| b != 0) && !sharing()
}

/// Follow the same run-wide choice as the shared heap, including an
/// explicit sharing override. A later budget dip cannot change the backing.
/// Until the first valid sample, share_pool's false is only provisional.
pub(crate) fn committed_target(device: &ID3D12Device, texture: &ID3D12Resource) {
    if prioritize_committed(crate::cardmem::figures().map(|f| f.budget), crate::cardmem::share_pool) {
        static FIRST: std::sync::Once = std::sync::Once::new();
        priority(device, texture, "Textures/writable", committed_class(), &FIRST);
    }
}

fn uav_priority_wanted(all: bool, vendor_ok: bool, own: bool) -> bool {
    all && vendor_ok && own
}

/// Opt-in (`LARP_RESIDENCY_UAV=1`) `HIGH` WDDM residency priority for committed
/// shader-written UAV textures and buffers even when `cardmem::share_pool()` is
/// active. Default OFF in Pass 21.1: RTX 3050 4 GB telemetry showed pinning all
/// committed UAV buffers (`Copies` + `Bind`) and UAV textures at `HIGH` starved
/// `Streamed` and `Geometry` above 4.1 GiB (`36.2 -> 28.6 FPS`).
pub(crate) fn committed_uav(device: &ID3D12Device, resource: &ID3D12Resource) {
    static OPT_IN: OnceLock<bool> = OnceLock::new();
    let own = *OPT_IN.get_or_init(|| std::env::var_os("LARP_RESIDENCY_UAV").is_some_and(|v| v == "1"));
    if !own {
        return;
    }
    static FIRST: std::sync::Once = std::sync::Once::new();
    let on = uav_priority_wanted(
        priority_enabled(),
        crate::vendor::policy().committed_target_priority,
        own,
    );
    priority(
        device,
        resource,
        "Textures/uav",
        on.then_some(D3D12_RESIDENCY_PRIORITY_HIGH),
        &FIRST,
    );
}

/// Frames without barrier/UAV use before a depth colour twin drops from `HIGH`
/// to `LOW` WDDM residency priority (no `ID3D12Device::Evict` call, avoiding
/// `0x887A0006` hangs noted in AMER 6.1.4 and Potato 5.0.8).
const TWIN_REST_FRAMES: u64 = 600;
static TWIN_FRAME: AtomicU64 = AtomicU64::new(0);
static TWIN_RESTS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

fn twins_rest_wanted(priority: bool, committed_target: bool, opt_in: bool) -> bool {
    priority && committed_target && opt_in
}

/// Opt-in (`LARP_TWINS_REST=1`) idle `NORMAL -> LOW` demotion for depth colour
/// twins. Off by default because on 4 GB cards over DXGI budget, WDDM evicts
/// `LOW` twins and raising `LOW -> NORMAL` does not pull them back into local
/// VRAM quickly enough when re-entering interiors (causing `on_gpu` spikes).
fn twins_rest_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        twins_rest_wanted(
            priority_enabled(),
            crate::vendor::policy().committed_target_priority,
            std::env::var_os("LARP_TWINS_REST").is_some_and(|v| v == "1"),
        )
    })
}

/// Lock-free hot-path activity tracker for a depth colour twin.
#[derive(Debug)]
pub(crate) struct TwinRest {
    last_frame: AtomicU64,
    resting: AtomicBool,
    wake_lock: Mutex<()>,
}

impl Default for TwinRest {
    fn default() -> Self {
        Self {
            last_frame: AtomicU64::new(TWIN_FRAME.load(Ordering::Relaxed)),
            resting: AtomicBool::new(false),
            wake_lock: Mutex::new(()),
        }
    }
}

impl TwinRest {
    /// Marks the twin in use on the hot barrier/UAV path. Takes no mutex unless
    /// waking a twin that previously rested at `LOW`.
    pub(crate) fn used(&self, wake: impl FnOnce()) {
        let frame = TWIN_FRAME.load(Ordering::Relaxed);
        if self.last_frame.load(Ordering::Relaxed) != frame {
            self.last_frame.store(frame, Ordering::Relaxed);
        }
        if !self.resting.load(Ordering::Acquire) {
            return;
        }
        let _guard = self.wake_lock.lock().unwrap_or_else(|e| e.into_inner());
        self.last_frame.store(TWIN_FRAME.load(Ordering::Relaxed), Ordering::Relaxed);
        if self.resting.load(Ordering::Relaxed) {
            wake();
            self.resting.store(false, Ordering::Release);
            TWIN_RESTS[1].fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Drops the twin to `LOW` once unused for at least `TWIN_REST_FRAMES`.
    pub(crate) fn rest(&self, lower: impl FnOnce()) {
        if self.resting.load(Ordering::Relaxed) {
            return;
        }
        let now = TWIN_FRAME.load(Ordering::Relaxed);
        if now.saturating_sub(self.last_frame.load(Ordering::Relaxed)) < TWIN_REST_FRAMES {
            return;
        }
        let _guard = self.wake_lock.lock().unwrap_or_else(|e| e.into_inner());
        let now = TWIN_FRAME.load(Ordering::Relaxed);
        if !self.resting.load(Ordering::Relaxed)
            && now.saturating_sub(self.last_frame.load(Ordering::Relaxed)) >= TWIN_REST_FRAMES
        {
            lower();
            self.resting.store(true, Ordering::Release);
            TWIN_RESTS[0].fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Set `NORMAL` (active, matching WDDM default without adding `HIGH` pressure
/// on 4 GB cards) or `LOW` (idle 600+ frames, so WDDM evicts unused shadow-map
/// twins before hot `Streamed` textures and `Geometry`) without calling
/// `ID3D12Device::Evict`.
pub(crate) fn set_twin_priority(device: &ID3D12Device, resource: &ID3D12Resource, active: bool) {
    static WAKE: std::sync::Once = std::sync::Once::new();
    static RESTING: std::sync::Once = std::sync::Once::new();
    if !twins_rest_enabled() {
        return;
    }
    let req = Some(if active {
        D3D12_RESIDENCY_PRIORITY_NORMAL
    } else {
        D3D12_RESIDENCY_PRIORITY_LOW
    });
    let (name, first) = if active {
        ("Textures/twin", &WAKE)
    } else {
        ("Textures/twin_idle", &RESTING)
    };
    priority(device, resource, name, req, first);
}

/// Advances the residency frame counter and sweeps idle depth twins every 120 frames.
pub(crate) fn frame_tick(frame: u64) {
    TWIN_FRAME.store(frame, Ordering::Relaxed);
    if frame != 0 && frame % 120 == 0 && twins_rest_enabled() {
        crate::resource::rest_twins();
    }
}

#[cfg(test)]
#[allow(dead_code)]
pub(crate) fn twin_rest_counts() -> [u64; 2] {
    [TWIN_RESTS[0].load(Ordering::Relaxed), TWIN_RESTS[1].load(Ordering::Relaxed)]
}

fn paging() -> std::sync::MutexGuard<'static, Paging> {
    PAGING.lock().unwrap_or_else(|e| e.into_inner())
}

/// A resource created with CREATE_NOT_RESIDENT must be enqueued before
/// publication. Older drivers keep the resident creation path.
pub(crate) fn texture_heap_flag(device: &ID3D12Device) -> D3D12_HEAP_FLAGS {
    let paging = DEVICE.get_or_init(|| {
        if !crate::perf_flags::async_resident() {
            return None;
        }
        device
            .cast::<ID3D12Device3>()
            .map_err(|err| {
                tracing::info!(%err, "ID3D12Device3 unavailable, using synchronous texture residency");
            })
            .ok()
    });
    if paging.is_some() {
        D3D12_HEAP_FLAG_CREATE_NOT_RESIDENT
    } else {
        D3D12_HEAP_FLAG_NONE
    }
}

/// Hands `resource`, created not resident ([`texture_heap_flag`]), to the
/// paging queue. `false` where that was refused: the caller lets it go and
/// creates it resident, as before.
pub(crate) fn enqueue(device: &ID3D12Device, resource: &ID3D12Resource) -> bool {
    let Ok(pageable) = resource.cast::<ID3D12Pageable>() else {
        return false;
    };
    let Some(Some(paging_device)) = DEVICE.get() else {
        return false;
    };
    // Creation and enqueue can enter the driver. Keep them out of the lock
    // used by queue submission. The caller has yet to publish the texture.
    let free = paging().free.pop();
    let mut f = match free {
        Some(f) => f,
        // SAFETY: a plain creation.
        None => match unsafe { device.CreateFence::<ID3D12Fence>(0, D3D12_FENCE_FLAG_NONE) } {
            Ok(fence) => PagingFence { fence, value: 0 },
            Err(_) => {
                ASYNC_COUNTS[1].fetch_add(1, Ordering::Relaxed);
                return false;
            }
        },
    };
    let value = f.value + 1;
    // SAFETY: a live pageable of the device and a fence of ours, used by
    // this enqueue alone; the paging queue signals `value` once it is resident.
    let asked = unsafe { paging_device.EnqueueMakeResident(D3D12_RESIDENCY_FLAG_NONE, &[Some(pageable)], &f.fence, value) };
    let mut p = paging();
    if let Err(e) = asked {
        p.free.push(f);
        ASYNC_COUNTS[1].fetch_add(1, Ordering::Relaxed);
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Ordering::Relaxed) {
            tracing::info!(error = %e, "residency: EnqueueMakeResident refused; that texture made resident at its creation (said once)");
        }
        return false;
    }
    f.value = value;
    p.pending.push(Pending {
        resource: resource.clone(),
        fence: f.fence,
        value,
        waited: Vec::new(),
    });
    PENDING.store(p.pending.len() as u64, Ordering::Release);
    TIMING[T_PEAK_PENDING].fetch_max(p.pending.len() as u64, Ordering::Relaxed);
    ASYNC_COUNTS[0].fetch_add(1, Ordering::Relaxed);
    true
}

/// Takes the entries whose fence came out of the table, their fences back
/// for the next enqueues.
fn prune(p: &mut Paging, retired: &mut Vec<ID3D12Resource>) {
    let mut i = 0;
    while i < p.pending.len() {
        // SAFETY: a plain query (`u64::MAX` once the device is removed).
        if unsafe { p.pending[i].fence.GetCompletedValue() } >= p.pending[i].value {
            let done = p.pending.swap_remove(i);
            retired.push(done.resource);
            p.free.push(PagingFence {
                fence: done.fence,
                value: done.value,
            });
        } else {
            i += 1;
        }
    }
    PENDING.store(p.pending.len() as u64, Ordering::Release);
}

/// Submit a host command list batch behind pending texture paging work.
///
/// # Safety
/// The lists must be closed, valid for this queue, and their resources
/// kept alive until the GPU completes the batch.
pub(crate) unsafe fn execute(queue: &ID3D12CommandQueue, lists: &[Option<ID3D12CommandList>]) {
    gate(queue);
    // SAFETY: the caller meets ExecuteCommandLists' requirements.
    unsafe { queue.ExecuteCommandLists(lists) };
}

// A failed queue wait must remain retryable and keep the fence alive until
// the CPU fallback runs outside the paging lock.
fn wait_once<F: Clone, E>(
    waited: &mut Vec<usize>, key: usize, fence: &F, value: u64,
    fallback: &mut Vec<(F, u64)>, submit: impl FnOnce() -> Result<(), E>,
) -> Result<bool, E> {
    if waited.contains(&key) {
        return Ok(false);
    }
    if let Err(error) = submit() {
        fallback.push((fence.clone(), value));
        return Err(error);
    }
    waited.push(key);
    Ok(true)
}

fn gate(queue: &ID3D12CommandQueue) {
    if PENDING.load(Ordering::Acquire) == 0 {
        return;
    }
    let started = std::time::Instant::now();
    TIMING[T_GATE_BUSY].fetch_add(1, Ordering::Relaxed);
    let mut retired = Vec::new(); // Release COM references outside the paging lock.
    let key = queue.as_raw() as usize;
    let mut p = paging();
    prune(&mut p, &mut retired);
    let mut fallback = Vec::new();
    for e in &mut p.pending {
        let submit = || {
            // SAFETY: our queue and a fence of ours.
            unsafe { queue.Wait(&e.fence, e.value) }
        };
        match wait_once(&mut e.waited, key, &e.fence, e.value, &mut fallback, submit) {
            Ok(true) => {
                ASYNC_COUNTS[3].fetch_add(1, Ordering::Relaxed);
            }
            Ok(false) => {}
            Err(err) => {
                static SAID: AtomicBool = AtomicBool::new(false);
                if !SAID.swap(true, Ordering::Relaxed) {
                    tracing::warn!(error = %err, "residency: a queue could not be told to wait for a texture's residency (said once)");
                }
            }
        }
    }
    drop(p);
    for (fence, value) in fallback {
        wait_for(&fence, value);
    }
    record_elapsed(&TIMING, T_GATE_US, started.elapsed(), crate::host::note_hitch_us);
}

/// Before a view of `resource` is written where a list already sent may
/// read it: waits (on this thread) until the resource is resident, if its
/// residency is still pending.
pub(crate) fn settle(resource: &ID3D12Resource) {
    if PENDING.load(Ordering::Acquire) == 0 {
        return;
    }
    let mut retired = Vec::new();
    let key = resource.as_raw() as usize;
    let wait = {
        let mut p = paging();
        prune(&mut p, &mut retired);
        p.pending
            .iter()
            .find(|e| e.resource.as_raw() as usize == key)
            .map(|e| (e.fence.clone(), e.value))
    };
    if let Some((fence, value)) = wait {
        ASYNC_COUNTS[2].fetch_add(1, Ordering::Relaxed);
        let _zone = larp_tracy::zone!("residency: a view waits for its texture");
        wait_for(&fence, value);
    }
}

fn wait_for(fence: &ID3D12Fence, value: u64) {
    let _noted = crate::stall::doing(crate::stall::Doing::PagingWait, value);
    let started = std::time::Instant::now();
    wait_for_untimed(fence, value);
    record_elapsed(&TIMING, T_CPU_WAIT_US, started.elapsed(), crate::host::note_hitch_us);
}

fn record_elapsed(timing: &[AtomicU64; 4], slot: usize, elapsed: std::time::Duration, note: impl FnOnce(usize, u64)) {
    let us = elapsed.as_micros() as u64;
    timing[slot].fetch_add(us, Ordering::Relaxed);
    if slot == T_CPU_WAIT_US {
        note(crate::host::HITCH_RESIDENCY, us);
    }
}

fn wait_for_untimed(fence: &ID3D12Fence, value: u64) {
    // SAFETY: a null event waits synchronously. On failure, poll until
    // completion or device removal (GetCompletedValue returns u64::MAX).
    unsafe {
        if fence
            .SetEventOnCompletion(value, windows::Win32::Foundation::HANDLE::default())
            .is_err()
        {
            while fence.GetCompletedValue() < value {
                std::thread::yield_now();
            }
        }
    }
}

/// For the line of `crate::made`: textures made resident asynchronously,
/// enqueues refused, views that waited, queue waits.
pub(crate) fn async_counts() -> [u64; 4] {
    ASYNC_COUNTS.each_ref().map(|c| c.load(Ordering::Relaxed))
}

/// Instrumentation for the line of `crate::made`: microseconds the CPU
/// blocked on residency, microseconds inside [`gate`], [`gate`] calls that
/// found paging pending, and the most textures pending at once.
pub(crate) fn timing_counts() -> [u64; 4] {
    TIMING.each_ref().map(|c| c.load(Ordering::Relaxed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nvidia_wine_keeps_high_priority_on_the_shared_heap_only() {
        // Both the adapter and the override are process-wide, latched at first use.
        const CHILD: &str = "TEST_RESIDENCY_CASE";
        let cases = [
            // Wine, override, shared heap enabled, committed target enabled.
            (true, None, true, false),
            (false, None, true, true),
            (true, Some(" 1 "), true, true),
            (true, Some(" Off "), false, false),
            (false, Some("0"), false, false),
        ];
        let Ok(index) = std::env::var(CHILD) else {
            for (i, (_, value, _, _)) in cases.iter().enumerate() {
                let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
                cmd.args(["--exact", "residency::tests::nvidia_wine_keeps_high_priority_on_the_shared_heap_only"])
                    .env(CHILD, i.to_string())
                    .env_remove("LARP_RESIDENCY_ALIAS_POOL");
                if let Some(value) = value {
                    cmd.env("LARP_RESIDENCY_ALIAS_POOL", value);
                }
                let result = cmd.output().unwrap();
                let stdout = String::from_utf8_lossy(&result.stdout);
                assert!(
                    result.status.success() && stdout.contains("1 passed"),
                    "case {i}: {stdout}\n{}", String::from_utf8_lossy(&result.stderr)
                );
            }
            return;
        };
        let (wine, _, heap, committed) = cases[index.parse::<usize>().unwrap()];
        crate::vendor::select_test_rtx(wine);
        // An 8 GiB card normally shares the heap. Retired heaps lose HIGH.
        assert_eq!(heap_class(true), heap.then_some(D3D12_RESIDENCY_PRIORITY_HIGH));
        assert_eq!(heap_class(false), heap.then_some(D3D12_RESIDENCY_PRIORITY_NORMAL));
        assert_eq!(committed_class(), committed.then_some(D3D12_RESIDENCY_PRIORITY_HIGH));
    }

    #[test]
    fn either_switch_leaves_the_title_heap_at_the_default() {
        assert!(title_heap_wanted(true, true));
        assert!(!title_heap_wanted(true, false));
        assert!(!title_heap_wanted(false, true));
    }

    #[test]
    fn committed_priority_tracks_the_sharing_decision_across_budget_changes() {
        for budget in [None, Some(0)] {
            assert!(!prioritize_committed(budget, || panic!("no usable figures")));
        }
        // Automatic sharing stays latched across a dip. Explicit sharing
        // and disabling sharing use the same decision at either budget.
        for budget in [12 << 30, 9953 << 20, 8 << 30, 12 << 30] {
            assert!(prioritize_committed(Some(budget), || false));
            assert!(!prioritize_committed(Some(budget), || true));
        }
    }

    #[test]
    fn failed_queue_wait_keeps_fallback_and_only_deduplicates_success() {
        let mut waited = Vec::new();
        let mut fallback = Vec::new();
        let mut submit = |key, result| wait_once(&mut waited, key, &42, 7, &mut fallback, || result);
        assert_eq!(submit(1, Err(-1)), Err(-1));
        assert_eq!(submit(1, Ok(())), Ok(true));
        assert_eq!(submit(1, Err(-2)), Ok(false));
        assert_eq!(submit(2, Ok(())), Ok(true));
        assert_eq!(waited, [1, 2]);
        assert_eq!(fallback, [(42, 7)]);
    }

    #[test]
    fn inclusive_gate_never_double_charges_the_fallback_to_a_hitch() {
        use std::time::Duration;
        let timing = [const { AtomicU64::new(0) }; 4];
        let mut charges = Vec::new();
        let mut note = |slot, us| charges.push((slot, us));
        record_elapsed(&timing, T_CPU_WAIT_US, Duration::from_micros(5000), &mut note);
        record_elapsed(&timing, T_GATE_US, Duration::from_micros(5200), &mut note);
        record_elapsed(&timing, T_CPU_WAIT_US, Duration::from_micros(300), &mut note);
        assert_eq!(timing[T_GATE_US].load(Ordering::Relaxed), 5200);
        assert_eq!(timing[T_CPU_WAIT_US].load(Ordering::Relaxed), 5300);
        assert_eq!(charges, [(crate::host::HITCH_RESIDENCY, 5000), (crate::host::HITCH_RESIDENCY, 300)]);
    }

    #[test]
    fn uav_priority_requires_all_three_gates() {
        assert!(uav_priority_wanted(true, true, true));
        assert!(!uav_priority_wanted(false, true, true));
        assert!(!uav_priority_wanted(true, false, true));
        assert!(!uav_priority_wanted(true, true, false));
    }

    #[test]
    fn twins_rest_requires_explicit_opt_in_and_priority_gates() {
        assert!(twins_rest_wanted(true, true, true));
        assert!(!twins_rest_wanted(true, true, false));
        assert!(!twins_rest_wanted(false, true, true));
        assert!(!twins_rest_wanted(true, false, true));
    }

    #[test]
    fn twin_rests_after_600_idle_frames_and_wakes_on_next_use() {
        use std::cell::Cell;
        TWIN_FRAME.store(1_000, Ordering::Relaxed);
        let rest = TwinRest::default();
        let [lowered, woken] = [Cell::new(0u32), Cell::new(0u32)];
        rest.rest(|| lowered.set(lowered.get() + 1));
        rest.used(|| woken.set(woken.get() + 1));
        assert_eq!([lowered.get(), woken.get()], [0, 0], "fresh twin stays active");
        TWIN_FRAME.store(1_000 + TWIN_REST_FRAMES - 1, Ordering::Relaxed);
        rest.rest(|| lowered.set(lowered.get() + 1));
        assert_eq!(lowered.get(), 0, "still under 600 idle frames");
        TWIN_FRAME.store(1_000 + TWIN_REST_FRAMES, Ordering::Relaxed);
        rest.rest(|| lowered.set(lowered.get() + 1));
        rest.rest(|| lowered.set(lowered.get() + 1));
        assert_eq!([lowered.get(), woken.get()], [1, 0], "lowered once at 600 idle frames");
        rest.used(|| woken.set(woken.get() + 1));
        rest.used(|| woken.set(woken.get() + 1));
        rest.rest(|| lowered.set(lowered.get() + 1));
        assert_eq!([lowered.get(), woken.get()], [1, 1], "woken once and stays active");
    }
}
