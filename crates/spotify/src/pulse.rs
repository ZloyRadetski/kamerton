//! Синхронизация системной громкости потока дочернего процесса Soloist с Kamerton через `libpulse`.
//!
//! Подключаемся к PulseAudio/PipeWire только как контрольный клиент (свой аудиопоток не создаём),
//! отслеживаем `sink-input` по PID процесса `soloist` (и его потомков) и синхронизируем громкость
//! в обе стороны: скролл по значку Kamerton в таскбаре / системный микшер двигает ползунок в Kamerton,
//! а ползунок в Kamerton двигает системную громкость потока без двойного ослабления.

use libloading::Library;
use std::{
    collections::HashMap,
    ffi::{CStr, c_char, c_int, c_uint, c_void},
    ptr::{null, null_mut},
    sync::{Arc, OnceLock},
};

const PA_CHANNELS_MAX: usize = 32;
const PA_VOLUME_NORM: u32 = 0x10000;
/// Допуск при сравнении с ответом сервера (округление `f32` в PipeWire).
const PA_VOLUME_EPS: u32 = 256;

const PA_CONTEXT_READY: c_int = 4;
const PA_CONTEXT_FAILED: c_int = 5;
const PA_CONTEXT_TERMINATED: c_int = 6;

const PA_SUBSCRIPTION_MASK_SINK_INPUT: c_uint = 0x0004;
const PA_SUBSCRIPTION_EVENT_SINK_INPUT: c_uint = 0x0002;
const PA_SUBSCRIPTION_EVENT_FACILITY_MASK: c_uint = 0x000F;
const PA_SUBSCRIPTION_EVENT_NEW: c_uint = 0x0000;
const PA_SUBSCRIPTION_EVENT_CHANGE: c_uint = 0x0010;
const PA_SUBSCRIPTION_EVENT_REMOVE: c_uint = 0x0020;
const PA_SUBSCRIPTION_EVENT_TYPE_MASK: c_uint = 0x0030;

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum PulseEvent {
    /// У процесса Soloist появился аудиопоток, его системная громкость уже выставлена.
    Attached,
    /// Все аудиопотоки Soloist закрылись.
    Detached,
    /// Системную громкость потока изменили снаружи (`0.0..=1.0`).
    VolumeChanged(f32),
}

#[repr(C)]
struct PaThreadedMainloop {
    _opaque: [u8; 0],
}
#[repr(C)]
struct PaMainloopApi {
    _opaque: [u8; 0],
}
#[repr(C)]
struct PaContext {
    _opaque: [u8; 0],
}
#[repr(C)]
struct PaProplist {
    _opaque: [u8; 0],
}
#[repr(C)]
struct PaOperation {
    _opaque: [u8; 0],
}
#[repr(C)]
struct PaFormatInfo {
    _opaque: [u8; 0],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct PaSampleSpec {
    format: c_int,
    rate: u32,
    channels: u8,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct PaChannelMap {
    channels: u8,
    map: [c_int; PA_CHANNELS_MAX],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct PaCvolume {
    channels: u8,
    values: [u32; PA_CHANNELS_MAX],
}

#[repr(C)]
struct PaSinkInputInfo {
    index: u32,
    name: *const c_char,
    owner_module: u32,
    client: u32,
    sink: u32,
    sample_spec: PaSampleSpec,
    channel_map: PaChannelMap,
    volume: PaCvolume,
    buffer_usec: u64,
    sink_usec: u64,
    resample_method: *const c_char,
    driver: *const c_char,
    mute: c_int,
    proplist: *mut PaProplist,
    corked: c_int,
    has_volume: c_int,
    volume_writable: c_int,
    format: *mut PaFormatInfo,
}

type PaContextNotifyCb = extern "C" fn(*mut PaContext, *mut c_void);
type PaContextSuccessCb = extern "C" fn(*mut PaContext, c_int, *mut c_void);
type PaContextSubscribeCb = extern "C" fn(*mut PaContext, c_uint, u32, *mut c_void);
type PaSinkInputInfoCb = extern "C" fn(*mut PaContext, *const PaSinkInputInfo, c_int, *mut c_void);

struct LibPulse {
    _lib: Library,
    threaded_mainloop_new: unsafe extern "C" fn() -> *mut PaThreadedMainloop,
    threaded_mainloop_free: unsafe extern "C" fn(*mut PaThreadedMainloop),
    threaded_mainloop_start: unsafe extern "C" fn(*mut PaThreadedMainloop) -> c_int,
    threaded_mainloop_stop: unsafe extern "C" fn(*mut PaThreadedMainloop),
    threaded_mainloop_lock: unsafe extern "C" fn(*mut PaThreadedMainloop),
    threaded_mainloop_unlock: unsafe extern "C" fn(*mut PaThreadedMainloop),
    threaded_mainloop_wait: unsafe extern "C" fn(*mut PaThreadedMainloop),
    threaded_mainloop_signal: unsafe extern "C" fn(*mut PaThreadedMainloop, c_int),
    threaded_mainloop_get_api: unsafe extern "C" fn(*mut PaThreadedMainloop) -> *mut PaMainloopApi,
    proplist_new: unsafe extern "C" fn() -> *mut PaProplist,
    proplist_free: unsafe extern "C" fn(*mut PaProplist),
    proplist_sets: unsafe extern "C" fn(*mut PaProplist, *const c_char, *const c_char) -> c_int,
    proplist_gets: unsafe extern "C" fn(*const PaProplist, *const c_char) -> *const c_char,
    context_new_with_proplist: unsafe extern "C" fn(*mut PaMainloopApi, *const c_char, *const PaProplist) -> *mut PaContext,
    context_unref: unsafe extern "C" fn(*mut PaContext),
    context_set_state_callback: unsafe extern "C" fn(*mut PaContext, Option<PaContextNotifyCb>, *mut c_void),
    context_connect: unsafe extern "C" fn(*mut PaContext, *const c_char, c_uint, *const c_void) -> c_int,
    context_disconnect: unsafe extern "C" fn(*mut PaContext),
    context_get_state: unsafe extern "C" fn(*const PaContext) -> c_int,
    context_set_subscribe_callback: unsafe extern "C" fn(*mut PaContext, Option<PaContextSubscribeCb>, *mut c_void),
    context_subscribe: unsafe extern "C" fn(*mut PaContext, c_uint, Option<PaContextSuccessCb>, *mut c_void) -> *mut PaOperation,
    context_get_sink_input_info: unsafe extern "C" fn(*mut PaContext, u32, Option<PaSinkInputInfoCb>, *mut c_void) -> *mut PaOperation,
    context_get_sink_input_info_list: unsafe extern "C" fn(*mut PaContext, Option<PaSinkInputInfoCb>, *mut c_void) -> *mut PaOperation,
    context_set_sink_input_volume:
        unsafe extern "C" fn(*mut PaContext, u32, *const PaCvolume, Option<PaContextSuccessCb>, *mut c_void) -> *mut PaOperation,
    context_set_sink_input_mute:
        unsafe extern "C" fn(*mut PaContext, u32, c_int, Option<PaContextSuccessCb>, *mut c_void) -> *mut PaOperation,
    operation_unref: unsafe extern "C" fn(*mut PaOperation),
}

unsafe impl Send for LibPulse {}
unsafe impl Sync for LibPulse {}

impl LibPulse {
    fn load() -> Option<&'static Self> {
        static LIB: OnceLock<Option<LibPulse>> = OnceLock::new();
        LIB.get_or_init(|| unsafe {
            let lib = Library::new("libpulse.so.0").ok()?;
            macro_rules! sym {
                ($name:literal) => {
                    *lib.get($name).ok()?
                };
            }
            Some(Self {
                threaded_mainloop_new: sym!(b"pa_threaded_mainloop_new\0"),
                threaded_mainloop_free: sym!(b"pa_threaded_mainloop_free\0"),
                threaded_mainloop_start: sym!(b"pa_threaded_mainloop_start\0"),
                threaded_mainloop_stop: sym!(b"pa_threaded_mainloop_stop\0"),
                threaded_mainloop_lock: sym!(b"pa_threaded_mainloop_lock\0"),
                threaded_mainloop_unlock: sym!(b"pa_threaded_mainloop_unlock\0"),
                threaded_mainloop_wait: sym!(b"pa_threaded_mainloop_wait\0"),
                threaded_mainloop_signal: sym!(b"pa_threaded_mainloop_signal\0"),
                threaded_mainloop_get_api: sym!(b"pa_threaded_mainloop_get_api\0"),
                proplist_new: sym!(b"pa_proplist_new\0"),
                proplist_free: sym!(b"pa_proplist_free\0"),
                proplist_sets: sym!(b"pa_proplist_sets\0"),
                proplist_gets: sym!(b"pa_proplist_gets\0"),
                context_new_with_proplist: sym!(b"pa_context_new_with_proplist\0"),
                context_unref: sym!(b"pa_context_unref\0"),
                context_set_state_callback: sym!(b"pa_context_set_state_callback\0"),
                context_connect: sym!(b"pa_context_connect\0"),
                context_disconnect: sym!(b"pa_context_disconnect\0"),
                context_get_state: sym!(b"pa_context_get_state\0"),
                context_set_subscribe_callback: sym!(b"pa_context_set_subscribe_callback\0"),
                context_subscribe: sym!(b"pa_context_subscribe\0"),
                context_get_sink_input_info: sym!(b"pa_context_get_sink_input_info\0"),
                context_get_sink_input_info_list: sym!(b"pa_context_get_sink_input_info_list\0"),
                context_set_sink_input_volume: sym!(b"pa_context_set_sink_input_volume\0"),
                context_set_sink_input_mute: sym!(b"pa_context_set_sink_input_mute\0"),
                operation_unref: sym!(b"pa_operation_unref\0"),
                _lib: lib,
            })
        })
        .as_ref()
    }
}

fn volume_to_pa(volume: f32) -> u32 {
    (volume.clamp(0.0, 1.0) * PA_VOLUME_NORM as f32).round() as u32
}

fn pa_to_volume(pa_volume: u32) -> f32 {
    (pa_volume.min(PA_VOLUME_NORM) as f32 / PA_VOLUME_NORM as f32).clamp(0.0, 1.0)
}

fn cvolume_set(channels: u8, value: u32) -> PaCvolume {
    let count = usize::from(channels).min(PA_CHANNELS_MAX);
    let mut values = [0u32; PA_CHANNELS_MAX];
    values[..count].fill(value);
    PaCvolume { channels: count as u8, values }
}

fn cvolume_avg(cv: &PaCvolume) -> u32 {
    let count = usize::from(cv.channels).min(PA_CHANNELS_MAX);
    if count == 0 {
        return 0;
    }
    let sum: u64 = cv.values[..count].iter().map(|&v| u64::from(v)).sum();
    (sum / count as u64) as u32
}

#[derive(Debug, Clone, Copy)]
struct VolumeSync {
    pa_volume: u32,
    muted: bool,
}

impl VolumeSync {
    fn new(initial: f32) -> Self {
        Self { pa_volume: volume_to_pa(initial), muted: false }
    }

    fn on_internal(&mut self, volume: f32) -> (u32, bool) {
        let target = volume_to_pa(volume);
        let unmute = self.muted;
        self.pa_volume = target;
        self.muted = false;
        (target, unmute)
    }

    fn on_external(&mut self, pa_volume: u32, muted: bool) -> Option<f32> {
        let clamped = pa_volume.min(PA_VOLUME_NORM);
        if muted != self.muted {
            self.muted = muted;
            self.pa_volume = clamped;
            return Some(if muted { 0.0 } else { pa_to_volume(clamped) });
        }
        if muted {
            self.pa_volume = clamped;
            return None;
        }
        if clamped.abs_diff(self.pa_volume) <= PA_VOLUME_EPS {
            return None;
        }
        self.pa_volume = clamped;
        Some(pa_to_volume(clamped))
    }
}

/// Достать `ppid` из `/proc/<pid>/stat` (корректно переживает пробелы и скобки в имени процесса).
fn parse_proc_stat_ppid(stat: &str) -> Option<u32> {
    let after = stat.rsplit_once(')')?.1;
    let mut parts = after.split_whitespace();
    let _state = parts.next()?;
    parts.next()?.parse().ok()
}

fn pid_matches(stream_pid: u32, target_pid: u32) -> bool {
    let mut cur = stream_pid;
    for _ in 0..8 {
        if cur == target_pid {
            return true;
        }
        if cur <= 1 {
            return false;
        }
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{cur}/stat")) else {
            return false;
        };
        let Some(ppid) = parse_proc_stat_ppid(&stat) else {
            return false;
        };
        if ppid == cur {
            return false;
        }
        cur = ppid;
    }
    false
}

struct State {
    lib: &'static LibPulse,
    target_pid: u32,
    sync: VolumeSync,
    /// Индексы `sink-input`, принадлежащих Soloist, и число каналов каждого.
    tracked: HashMap<u32, u8>,
    on_event: Arc<dyn Fn(PulseEvent) + Send + Sync>,
    in_flight: u32,
    closing: bool,
}

impl State {
    unsafe fn apply_to_stream(&mut self, ctx: *mut PaContext, idx: u32, channels: u8, unmute: bool, state_ptr: *mut c_void) {
        let cv = cvolume_set(channels.max(1), self.sync.pa_volume);
        let op = unsafe { (self.lib.context_set_sink_input_volume)(ctx, idx, &cv, Some(write_done_cb), state_ptr) };
        if !op.is_null() {
            self.in_flight = self.in_flight.saturating_add(1);
            unsafe { (self.lib.operation_unref)(op) };
        }
        if unmute {
            let op = unsafe { (self.lib.context_set_sink_input_mute)(ctx, idx, 0, Some(write_done_cb), state_ptr) };
            if !op.is_null() {
                self.in_flight = self.in_flight.saturating_add(1);
                unsafe { (self.lib.operation_unref)(op) };
            }
        }
    }
}

extern "C" fn init_state_cb(_ctx: *mut PaContext, userdata: *mut c_void) {
    let (lib, mainloop) = unsafe { &*userdata.cast::<(&'static LibPulse, *mut PaThreadedMainloop)>() };
    unsafe { (lib.threaded_mainloop_signal)(*mainloop, 0) };
}

extern "C" fn subscribe_cb(ctx: *mut PaContext, event: c_uint, idx: u32, userdata: *mut c_void) {
    let state = unsafe { &mut *userdata.cast::<State>() };
    if state.closing {
        return;
    }
    let facility = event & PA_SUBSCRIPTION_EVENT_FACILITY_MASK;
    if facility != PA_SUBSCRIPTION_EVENT_SINK_INPUT {
        return;
    }
    match event & PA_SUBSCRIPTION_EVENT_TYPE_MASK {
        PA_SUBSCRIPTION_EVENT_REMOVE => {
            if state.tracked.remove(&idx).is_some() && state.tracked.is_empty() {
                (state.on_event)(PulseEvent::Detached);
            }
        }
        PA_SUBSCRIPTION_EVENT_NEW | PA_SUBSCRIPTION_EVENT_CHANGE => {
            let op = unsafe { (state.lib.context_get_sink_input_info)(ctx, idx, Some(sink_input_info_cb), userdata) };
            if !op.is_null() {
                unsafe { (state.lib.operation_unref)(op) };
            }
        }
        _ => {}
    }
}

extern "C" fn sink_input_info_cb(ctx: *mut PaContext, info: *const PaSinkInputInfo, eol: c_int, userdata: *mut c_void) {
    if eol != 0 || info.is_null() {
        return;
    }
    let state = unsafe { &mut *userdata.cast::<State>() };
    if state.closing {
        return;
    }
    let info = unsafe { &*info };
    if info.has_volume == 0 || info.proplist.is_null() {
        return;
    }
    let pid_ptr = unsafe { (state.lib.proplist_gets)(info.proplist, c"application.process.id".as_ptr()) };
    if pid_ptr.is_null() {
        return;
    }
    let Ok(pid_str) = unsafe { CStr::from_ptr(pid_ptr) }.to_str() else {
        return;
    };
    let Ok(stream_pid) = pid_str.trim().parse::<u32>() else {
        return;
    };
    if !pid_matches(stream_pid, state.target_pid) {
        return;
    }

    let channels = info.volume.channels.max(1);
    let was_empty = state.tracked.is_empty();
    let is_new = state.tracked.insert(info.index, channels).is_none();

    if is_new {
        // Новый поток Soloist: сразу ставим на нём громкость Kamerton, чтобы не проскочил чужой уровень.
        let need_unmute = !state.sync.muted && info.mute != 0;
        unsafe { state.apply_to_stream(ctx, info.index, channels, need_unmute, userdata) };
        if was_empty {
            (state.on_event)(PulseEvent::Attached);
        }
        return;
    }

    if state.in_flight > 0 {
        return;
    }
    let pa_vol = cvolume_avg(&info.volume);
    if let Some(next) = state.sync.on_external(pa_vol, info.mute != 0) {
        (state.on_event)(PulseEvent::VolumeChanged(next));
    }
}

extern "C" fn write_done_cb(_ctx: *mut PaContext, _success: c_int, userdata: *mut c_void) {
    let state = unsafe { &mut *userdata.cast::<State>() };
    state.in_flight = state.in_flight.saturating_sub(1);
}

pub(crate) struct PidVolumeSync {
    lib: &'static LibPulse,
    mainloop: *mut PaThreadedMainloop,
    ctx: *mut PaContext,
    state: *mut State,
}

// Все обращения к `mainloop`/`ctx`/`state` через `&self` синхронизированы `pa_threaded_mainloop_lock`.
unsafe impl Send for PidVolumeSync {}
unsafe impl Sync for PidVolumeSync {}

impl PidVolumeSync {
    pub(crate) fn connect(target_pid: u32, initial_volume: f32, on_event: Arc<dyn Fn(PulseEvent) + Send + Sync>) -> Option<Self> {
        let lib = LibPulse::load()?;
        unsafe {
            let mainloop = (lib.threaded_mainloop_new)();
            if mainloop.is_null() {
                return None;
            }
            let props = (lib.proplist_new)();
            if !props.is_null() {
                (lib.proplist_sets)(props, c"application.name".as_ptr(), c"Kamerton".as_ptr());
                (lib.proplist_sets)(props, c"application.id".as_ptr(), c"kamerton".as_ptr());
            }
            let api = (lib.threaded_mainloop_get_api)(mainloop);
            let ctx = (lib.context_new_with_proplist)(api, c"Kamerton".as_ptr(), props);
            if !props.is_null() {
                (lib.proplist_free)(props);
            }
            if ctx.is_null() {
                (lib.threaded_mainloop_free)(mainloop);
                return None;
            }

            let mut init_ud = (lib, mainloop);
            (lib.context_set_state_callback)(ctx, Some(init_state_cb), (&raw mut init_ud).cast());
            if (lib.threaded_mainloop_start)(mainloop) < 0 {
                (lib.context_set_state_callback)(ctx, None, null_mut());
                (lib.context_unref)(ctx);
                (lib.threaded_mainloop_free)(mainloop);
                return None;
            }

            (lib.threaded_mainloop_lock)(mainloop);
            if (lib.context_connect)(ctx, null(), 0, null()) < 0 {
                (lib.context_set_state_callback)(ctx, None, null_mut());
                (lib.context_unref)(ctx);
                (lib.threaded_mainloop_unlock)(mainloop);
                (lib.threaded_mainloop_stop)(mainloop);
                (lib.threaded_mainloop_free)(mainloop);
                return None;
            }

            let ready = loop {
                match (lib.context_get_state)(ctx) {
                    PA_CONTEXT_READY => break true,
                    PA_CONTEXT_FAILED | PA_CONTEXT_TERMINATED => break false,
                    _ => (lib.threaded_mainloop_wait)(mainloop),
                }
            };
            if !ready {
                (lib.context_set_state_callback)(ctx, None, null_mut());
                (lib.context_disconnect)(ctx);
                (lib.context_unref)(ctx);
                (lib.threaded_mainloop_unlock)(mainloop);
                (lib.threaded_mainloop_stop)(mainloop);
                (lib.threaded_mainloop_free)(mainloop);
                return None;
            }

            let state = Box::into_raw(Box::new(State {
                lib,
                target_pid,
                sync: VolumeSync::new(initial_volume),
                tracked: HashMap::new(),
                on_event,
                in_flight: 0,
                closing: false,
            }));

            (lib.context_set_state_callback)(ctx, None, null_mut());
            (lib.context_set_subscribe_callback)(ctx, Some(subscribe_cb), state.cast());
            let sub = (lib.context_subscribe)(ctx, PA_SUBSCRIPTION_MASK_SINK_INPUT, None, null_mut());
            if !sub.is_null() {
                (lib.operation_unref)(sub);
            }
            let list = (lib.context_get_sink_input_info_list)(ctx, Some(sink_input_info_cb), state.cast());
            if !list.is_null() {
                (lib.operation_unref)(list);
            }
            (lib.threaded_mainloop_unlock)(mainloop);

            Some(Self { lib, mainloop, ctx, state })
        }
    }

    /// Установить громкость на всех активных потоках Soloist.
    /// Возвращает `true`, если у Soloist сейчас есть хотя бы один живой системный поток.
    pub(crate) fn set_volume(&self, volume: f32) -> bool {
        unsafe {
            (self.lib.threaded_mainloop_lock)(self.mainloop);
            let state = &mut *self.state;
            let (_pa_vol, unmute) = state.sync.on_internal(volume);
            let streams: Vec<(u32, u8)> = state.tracked.iter().map(|(&idx, &ch)| (idx, ch)).collect();
            for &(idx, ch) in &streams {
                state.apply_to_stream(self.ctx, idx, ch, unmute, self.state.cast());
            }
            (self.lib.threaded_mainloop_unlock)(self.mainloop);
            !streams.is_empty()
        }
    }
}

impl Drop for PidVolumeSync {
    fn drop(&mut self) {
        unsafe {
            (self.lib.threaded_mainloop_lock)(self.mainloop);
            (*self.state).closing = true;
            (self.lib.context_set_subscribe_callback)(self.ctx, None, null_mut());
            (self.lib.context_set_state_callback)(self.ctx, None, null_mut());
            (self.lib.context_disconnect)(self.ctx);
            (self.lib.context_unref)(self.ctx);
            (self.lib.threaded_mainloop_unlock)(self.mainloop);
            (self.lib.threaded_mainloop_stop)(self.mainloop);
            (self.lib.threaded_mainloop_free)(self.mainloop);
            drop(Box::from_raw(self.state));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{offset_of, size_of};

    #[test]
    fn pulse_abi_layout_matches_headers() {
        assert_eq!(size_of::<PaSinkInputInfo>(), 376);
        assert_eq!(offset_of!(PaSinkInputInfo, volume), 172);
        assert_eq!(offset_of!(PaSinkInputInfo, mute), 336);
        assert_eq!(offset_of!(PaSinkInputInfo, proplist), 344);
        assert_eq!(offset_of!(PaSinkInputInfo, has_volume), 356);
    }

    #[test]
    fn parses_proc_stat_ppid_even_with_spaces_and_parens() {
        assert_eq!(parse_proc_stat_ppid("1234 (soloist) S 999 1234"), Some(999));
        assert_eq!(parse_proc_stat_ppid("1234 (foo (bar) baz) S 42 1234"), Some(42));
        assert_eq!(parse_proc_stat_ppid("broken"), None);
    }

    #[test]
    fn volume_sync_roundtrip_and_mute() {
        let mut sync = VolumeSync::new(0.6);
        assert_eq!(sync.on_external(volume_to_pa(0.6) + 2, false), None);
        let next = sync.on_external(volume_to_pa(0.8), false).expect("external");
        assert!((next - 0.8).abs() < 0.002);
        assert_eq!(sync.on_external(volume_to_pa(0.8), true), Some(0.0));
        let (pa, unmute) = sync.on_internal(0.5);
        assert_eq!(pa, volume_to_pa(0.5));
        assert!(unmute);
    }
}
