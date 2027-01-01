//! Нативный вывод звука через `libpulse` (PulseAudio / PipeWire) на Linux.
//!
//! Загружаем `libpulse.so.0` во время работы, чтобы не требовать dev-пакеты при сборке
//! и откатываться на `cpal`, если звукового сервера нет.
//!
//! Главная задача — двусторонняя синхронизация громкости потока с внутренним ползунком:
//! скролл по значку приложения в таскбаре и системный микшер двигают громкость Kamerton,
//! а ползунок Kamerton двигает громкость потока без двойного ослабления звука.

use crate::{
    output::{Format, Opened, VolumeCallback, VolumeControl},
    render::Lease,
};
use kamerton_core::Error;
use libloading::Library;
use std::{
    ffi::{CStr, c_char, c_int, c_uint, c_void},
    mem::{align_of, size_of},
    ptr::{self, null, null_mut},
    slice,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering::*},
    },
};

const PA_CHANNELS_MAX: usize = 32;
const PA_VOLUME_NORM: u32 = 0x10000;
const PA_INVALID_INDEX: u32 = u32::MAX;
/// Допуск при сравнении с ответом сервера: PipeWire пересчитывает громкость через `f32`,
/// из-за чего обратное чтение может отличаться на несколько единиц из 65536 (~0.4%).
const PA_VOLUME_EPS: u32 = 256;

#[cfg(target_endian = "little")]
const PA_SAMPLE_FLOAT32NE: c_int = 5;
#[cfg(target_endian = "big")]
const PA_SAMPLE_FLOAT32NE: c_int = 6;

const PA_CONTEXT_READY: c_int = 4;
const PA_CONTEXT_FAILED: c_int = 5;
const PA_CONTEXT_TERMINATED: c_int = 6;

const PA_STREAM_READY: c_int = 2;
const PA_STREAM_FAILED: c_int = 3;
const PA_STREAM_TERMINATED: c_int = 4;

const PA_STREAM_INTERPOLATE_TIMING: c_uint = 0x0002;
const PA_STREAM_AUTO_TIMING_UPDATE: c_uint = 0x0008;
const PA_STREAM_FIX_RATE: c_uint = 0x0080;
const PA_STREAM_ADJUST_LATENCY: c_uint = 0x2000;
const PA_STREAM_START_UNMUTED: c_uint = 0x10000;

const PA_SEEK_RELATIVE: c_int = 0;
const PA_SUBSCRIPTION_MASK_SINK_INPUT: c_uint = 0x0004;
const PA_SUBSCRIPTION_EVENT_SINK_INPUT: c_uint = 0x0002;
const PA_SUBSCRIPTION_EVENT_FACILITY_MASK: c_uint = 0x000F;
const PA_SUBSCRIPTION_EVENT_NEW: c_uint = 0x0000;
const PA_SUBSCRIPTION_EVENT_CHANGE: c_uint = 0x0010;
const PA_SUBSCRIPTION_EVENT_TYPE_MASK: c_uint = 0x0030;

/// Целевой буфер около 80 мс для стерео `f32` при 48 кГц: отзывчивые пауза/перемотка без треска.
const TARGET_BUFFER_BYTES: u32 = 48_000 * 2 * 4 * 80 / 1000;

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
struct PaStream {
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
#[derive(Clone, Copy)]
struct PaBufferAttr {
    maxlength: u32,
    tlength: u32,
    prebuf: u32,
    minreq: u32,
    fragsize: u32,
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
type PaStreamNotifyCb = extern "C" fn(*mut PaStream, *mut c_void);
type PaStreamRequestCb = extern "C" fn(*mut PaStream, usize, *mut c_void);
type PaFreeCb = extern "C" fn(*mut c_void);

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
    context_new_with_proplist: unsafe extern "C" fn(*mut PaMainloopApi, *const c_char, *const PaProplist) -> *mut PaContext,
    context_unref: unsafe extern "C" fn(*mut PaContext),
    context_set_state_callback: unsafe extern "C" fn(*mut PaContext, Option<PaContextNotifyCb>, *mut c_void),
    context_connect: unsafe extern "C" fn(*mut PaContext, *const c_char, c_uint, *const c_void) -> c_int,
    context_disconnect: unsafe extern "C" fn(*mut PaContext),
    context_get_state: unsafe extern "C" fn(*const PaContext) -> c_int,
    context_set_subscribe_callback: unsafe extern "C" fn(*mut PaContext, Option<PaContextSubscribeCb>, *mut c_void),
    context_subscribe: unsafe extern "C" fn(*mut PaContext, c_uint, Option<PaContextSuccessCb>, *mut c_void) -> *mut PaOperation,
    context_get_sink_input_info: unsafe extern "C" fn(*mut PaContext, u32, Option<PaSinkInputInfoCb>, *mut c_void) -> *mut PaOperation,
    context_set_sink_input_volume:
        unsafe extern "C" fn(*mut PaContext, u32, *const PaCvolume, Option<PaContextSuccessCb>, *mut c_void) -> *mut PaOperation,
    context_set_sink_input_mute:
        unsafe extern "C" fn(*mut PaContext, u32, c_int, Option<PaContextSuccessCb>, *mut c_void) -> *mut PaOperation,
    stream_new_with_proplist: unsafe extern "C" fn(
        *mut PaContext,
        *const c_char,
        *const PaSampleSpec,
        *const PaChannelMap,
        *mut PaProplist,
    ) -> *mut PaStream,
    stream_unref: unsafe extern "C" fn(*mut PaStream),
    stream_set_state_callback: unsafe extern "C" fn(*mut PaStream, Option<PaStreamNotifyCb>, *mut c_void),
    stream_set_write_callback: unsafe extern "C" fn(*mut PaStream, Option<PaStreamRequestCb>, *mut c_void),
    stream_connect_playback: unsafe extern "C" fn(
        *mut PaStream,
        *const c_char,
        *const PaBufferAttr,
        c_uint,
        *const PaCvolume,
        *mut PaStream,
    ) -> c_int,
    stream_disconnect: unsafe extern "C" fn(*mut PaStream) -> c_int,
    stream_get_state: unsafe extern "C" fn(*const PaStream) -> c_int,
    stream_get_index: unsafe extern "C" fn(*const PaStream) -> u32,
    stream_get_sample_spec: unsafe extern "C" fn(*mut PaStream) -> *const PaSampleSpec,
    stream_get_latency: unsafe extern "C" fn(*mut PaStream, *mut u64, *mut c_int) -> c_int,
    stream_begin_write: unsafe extern "C" fn(*mut PaStream, *mut *mut c_void, *mut usize) -> c_int,
    stream_cancel_write: unsafe extern "C" fn(*mut PaStream) -> c_int,
    stream_write: unsafe extern "C" fn(*mut PaStream, *const c_void, usize, Option<PaFreeCb>, i64, c_int) -> c_int,
    operation_unref: unsafe extern "C" fn(*mut PaOperation),
}

// Указатели на функции из динамической библиотеки `libpulse.so.0` неизменны до конца процесса.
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
                context_new_with_proplist: sym!(b"pa_context_new_with_proplist\0"),
                context_unref: sym!(b"pa_context_unref\0"),
                context_set_state_callback: sym!(b"pa_context_set_state_callback\0"),
                context_connect: sym!(b"pa_context_connect\0"),
                context_disconnect: sym!(b"pa_context_disconnect\0"),
                context_get_state: sym!(b"pa_context_get_state\0"),
                context_set_subscribe_callback: sym!(b"pa_context_set_subscribe_callback\0"),
                context_subscribe: sym!(b"pa_context_subscribe\0"),
                context_get_sink_input_info: sym!(b"pa_context_get_sink_input_info\0"),
                context_set_sink_input_volume: sym!(b"pa_context_set_sink_input_volume\0"),
                context_set_sink_input_mute: sym!(b"pa_context_set_sink_input_mute\0"),
                stream_new_with_proplist: sym!(b"pa_stream_new_with_proplist\0"),
                stream_unref: sym!(b"pa_stream_unref\0"),
                stream_set_state_callback: sym!(b"pa_stream_set_state_callback\0"),
                stream_set_write_callback: sym!(b"pa_stream_set_write_callback\0"),
                stream_connect_playback: sym!(b"pa_stream_connect_playback\0"),
                stream_disconnect: sym!(b"pa_stream_disconnect\0"),
                stream_get_state: sym!(b"pa_stream_get_state\0"),
                stream_get_index: sym!(b"pa_stream_get_index\0"),
                stream_get_sample_spec: sym!(b"pa_stream_get_sample_spec\0"),
                stream_get_latency: sym!(b"pa_stream_get_latency\0"),
                stream_begin_write: sym!(b"pa_stream_begin_write\0"),
                stream_cancel_write: sym!(b"pa_stream_cancel_write\0"),
                stream_write: sym!(b"pa_stream_write\0"),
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

/// Двусторонняя синхронизация громкости без эха и с поддержкой системного mute.
#[derive(Debug, Clone, Copy)]
struct VolumeSync {
    pa_volume: u32,
    muted: bool,
}

impl VolumeSync {
    fn new(initial: f32) -> Self {
        Self { pa_volume: volume_to_pa(initial), muted: false }
    }

    /// Пользователь изменил громкость внутри Kamerton.
    /// Возвращает целевую громкость PA и флаг «надо снять системный mute».
    fn on_internal(&mut self, volume: f32) -> (u32, bool) {
        let target = volume_to_pa(volume);
        let unmute = self.muted;
        self.pa_volume = target;
        self.muted = false;
        (target, unmute)
    }

    /// Изменение пришло от звукового сервера (таскбар, pavucontrol, wpctl).
    /// Возвращает `Some(0.0..=1.0)`, если нужно обновить ползунок Kamerton.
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

/// Состояние, к которому обращаются только под замком `pa_threaded_mainloop`.
struct CallbackState {
    lib: &'static LibPulse,
    mainloop: *mut PaThreadedMainloop,
    lease: Lease,
    broken: Arc<AtomicBool>,
    on_volume: VolumeCallback,
    sync: VolumeSync,
    sink_input_idx: u32,
    channels: u8,
    configured: bool,
    closing: bool,
    /// Сколько наших собственных записей громкости/mute ещё обрабатывает сервер.
    in_flight: u32,
    /// Запасной буфер на случай невыровненного указателя из `pa_stream_begin_write`.
    scratch: Vec<f32>,
}

impl CallbackState {
    unsafe fn ensure_configured(&mut self, stream: *mut PaStream) {
        if self.configured {
            return;
        }
        let spec = unsafe { (self.lib.stream_get_sample_spec)(stream) };
        if !spec.is_null() {
            let spec = unsafe { *spec };
            self.channels = spec.channels.max(1);
            self.lease.renderer().configure(spec.rate, u16::from(self.channels));
        }
        self.sink_input_idx = unsafe { (self.lib.stream_get_index)(stream) };
        self.configured = true;
    }
}

extern "C" fn init_context_state_cb(_ctx: *mut PaContext, userdata: *mut c_void) {
    let (lib, mainloop) = unsafe { &*userdata.cast::<(&'static LibPulse, *mut PaThreadedMainloop)>() };
    unsafe { (lib.threaded_mainloop_signal)(*mainloop, 0) };
}

extern "C" fn context_state_cb(ctx: *mut PaContext, userdata: *mut c_void) {
    let state = unsafe { &mut *userdata.cast::<CallbackState>() };
    let ctx_state = unsafe { (state.lib.context_get_state)(ctx) };
    if matches!(ctx_state, PA_CONTEXT_FAILED | PA_CONTEXT_TERMINATED) && !state.closing {
        state.broken.store(true, Release);
    }
    unsafe { (state.lib.threaded_mainloop_signal)(state.mainloop, 0) };
}

extern "C" fn stream_state_cb(stream: *mut PaStream, userdata: *mut c_void) {
    let state = unsafe { &mut *userdata.cast::<CallbackState>() };
    let stream_state = unsafe { (state.lib.stream_get_state)(stream) };
    match stream_state {
        PA_STREAM_READY => unsafe { state.ensure_configured(stream) },
        PA_STREAM_FAILED | PA_STREAM_TERMINATED if !state.closing => state.broken.store(true, Release),
        _ => {}
    }
    unsafe { (state.lib.threaded_mainloop_signal)(state.mainloop, 0) };
}

extern "C" fn stream_write_cb(stream: *mut PaStream, mut nbytes: usize, userdata: *mut c_void) {
    let state = unsafe { &mut *userdata.cast::<CallbackState>() };
    if state.closing {
        return;
    }
    unsafe { state.ensure_configured(stream) };
    let frame_bytes = usize::from(state.channels.max(1)) * size_of::<f32>();
    while nbytes >= frame_bytes {
        let mut ptr: *mut c_void = null_mut();
        let mut chunk = nbytes;
        let rc = unsafe { (state.lib.stream_begin_write)(stream, &mut ptr, &mut chunk) };
        if rc < 0 || ptr.is_null() {
            break;
        }
        let usable = chunk - (chunk % frame_bytes);
        if usable == 0 {
            unsafe { (state.lib.stream_cancel_write)(stream) };
            break;
        }
        let samples = usable / size_of::<f32>();
        if ptr.align_offset(align_of::<f32>()) == 0 {
            let out = unsafe { slice::from_raw_parts_mut(ptr.cast::<f32>(), samples) };
            state.lease.renderer().render(out);
        } else {
            if state.scratch.len() < samples {
                state.scratch.resize(samples, 0.0);
            }
            let out = &mut state.scratch[..samples];
            state.lease.renderer().render(out);
            unsafe { ptr::copy_nonoverlapping(out.as_ptr().cast::<u8>(), ptr.cast::<u8>(), usable) };
        }
        if unsafe { (state.lib.stream_write)(stream, ptr, usable, None, 0, PA_SEEK_RELATIVE) } < 0 {
            break;
        }
        nbytes = nbytes.saturating_sub(usable);
    }
    let mut usec = 0u64;
    let mut neg: c_int = 0;
    if unsafe { (state.lib.stream_get_latency)(stream, &mut usec, &mut neg) } == 0 {
        let latency_us = if neg != 0 { 0 } else { usec.min(2_000_000) as u32 };
        state.lease.renderer().controls.latency_us.store(latency_us, Relaxed);
    }
}

extern "C" fn subscribe_cb(ctx: *mut PaContext, event: c_uint, idx: u32, userdata: *mut c_void) {
    let state = unsafe { &mut *userdata.cast::<CallbackState>() };
    if state.closing || state.sink_input_idx == PA_INVALID_INDEX || idx != state.sink_input_idx {
        return;
    }
    let facility = event & PA_SUBSCRIPTION_EVENT_FACILITY_MASK;
    let kind = event & PA_SUBSCRIPTION_EVENT_TYPE_MASK;
    if facility == PA_SUBSCRIPTION_EVENT_SINK_INPUT && matches!(kind, PA_SUBSCRIPTION_EVENT_CHANGE | PA_SUBSCRIPTION_EVENT_NEW) {
        let op = unsafe { (state.lib.context_get_sink_input_info)(ctx, idx, Some(sink_input_info_cb), userdata) };
        if !op.is_null() {
            unsafe { (state.lib.operation_unref)(op) };
        }
    }
}

extern "C" fn sink_input_info_cb(_ctx: *mut PaContext, info: *const PaSinkInputInfo, eol: c_int, userdata: *mut c_void) {
    if eol != 0 || info.is_null() {
        return;
    }
    let state = unsafe { &mut *userdata.cast::<CallbackState>() };
    if state.closing || state.in_flight > 0 {
        return;
    }
    let info = unsafe { &*info };
    if info.index != state.sink_input_idx || info.has_volume == 0 {
        return;
    }
    let pa_vol = cvolume_avg(&info.volume);
    if let Some(next) = state.sync.on_external(pa_vol, info.mute != 0) {
        (state.on_volume)(next);
    }
}

extern "C" fn write_done_cb(_ctx: *mut PaContext, _success: c_int, userdata: *mut c_void) {
    let state = unsafe { &mut *userdata.cast::<CallbackState>() };
    state.in_flight = state.in_flight.saturating_sub(1);
}

struct LiveHandle {
    lib: &'static LibPulse,
    mainloop: *mut PaThreadedMainloop,
    ctx: *mut PaContext,
    state: *mut CallbackState,
}

// Доступ к указателям внутри `LiveHandle` всегда синхронизирован замками `control.live` и `pa_threaded_mainloop_lock`.
unsafe impl Send for LiveHandle {}

struct PulseVolumeControl {
    live: Mutex<Option<LiveHandle>>,
}

impl VolumeControl for PulseVolumeControl {
    fn set_volume(&self, volume: f32) {
        let guard = self.live.lock().unwrap_or_else(|e| e.into_inner());
        let Some(live) = guard.as_ref() else {
            return;
        };
        unsafe {
            (live.lib.threaded_mainloop_lock)(live.mainloop);
            let state = &mut *live.state;
            if !state.closing && state.sink_input_idx != PA_INVALID_INDEX {
                let (pa_vol, unmute) = state.sync.on_internal(volume);
                let cv = cvolume_set(state.channels.max(1), pa_vol);
                let op = (live.lib.context_set_sink_input_volume)(
                    live.ctx,
                    state.sink_input_idx,
                    &cv,
                    Some(write_done_cb),
                    live.state.cast(),
                );
                if !op.is_null() {
                    state.in_flight = state.in_flight.saturating_add(1);
                    (live.lib.operation_unref)(op);
                }
                if unmute {
                    let op = (live.lib.context_set_sink_input_mute)(
                        live.ctx,
                        state.sink_input_idx,
                        0,
                        Some(write_done_cb),
                        live.state.cast(),
                    );
                    if !op.is_null() {
                        state.in_flight = state.in_flight.saturating_add(1);
                        (live.lib.operation_unref)(op);
                    }
                }
            }
            (live.lib.threaded_mainloop_unlock)(live.mainloop);
        }
    }
}

struct PulseStream {
    lib: &'static LibPulse,
    mainloop: *mut PaThreadedMainloop,
    ctx: *mut PaContext,
    stream: *mut PaStream,
    state: *mut CallbackState,
    control: Arc<PulseVolumeControl>,
}

impl Drop for PulseStream {
    fn drop(&mut self) {
        // Сначала отрезаем `set_volume` из других потоков, потом спокойно останавливаем mainloop.
        let _ = self.control.live.lock().unwrap_or_else(|e| e.into_inner()).take();
        unsafe {
            (self.lib.threaded_mainloop_lock)(self.mainloop);
            (*self.state).closing = true;
            (self.lib.stream_set_write_callback)(self.stream, None, null_mut());
            (self.lib.stream_set_state_callback)(self.stream, None, null_mut());
            (self.lib.stream_disconnect)(self.stream);
            (self.lib.stream_unref)(self.stream);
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

unsafe fn set_prop(lib: &LibPulse, proplist: *mut PaProplist, key: &CStr, value: &CStr) {
    unsafe { (lib.proplist_sets)(proplist, key.as_ptr(), value.as_ptr()) };
}

fn pulse_err(msg: &str) -> Error {
    Error::Other(format!("вывод звука (PulseAudio): {msg}"))
}

/// Открыть нативный поток PulseAudio/PipeWire. При ошибке возвращает `lease` для отката на `cpal`.
pub(crate) fn try_open(
    lease: Lease,
    broken: Arc<AtomicBool>,
    initial_volume: f32,
    on_volume: VolumeCallback,
) -> std::result::Result<Opened, (Lease, Error)> {
    let Some(lib) = LibPulse::load() else {
        return Err((lease, pulse_err("libpulse.so.0 не найдена")));
    };

    unsafe {
        let mainloop = (lib.threaded_mainloop_new)();
        if mainloop.is_null() {
            return Err((lease, pulse_err("не удалось создать цикл событий")));
        }

        let props = (lib.proplist_new)();
        if !props.is_null() {
            set_prop(lib, props, c"application.name", c"Kamerton");
            set_prop(lib, props, c"application.id", c"kamerton");
            set_prop(lib, props, c"application.icon_name", c"kamerton");
            set_prop(lib, props, c"media.role", c"music");
        }
        let api = (lib.threaded_mainloop_get_api)(mainloop);
        let ctx = (lib.context_new_with_proplist)(api, c"Kamerton".as_ptr(), props);
        if !props.is_null() {
            (lib.proplist_free)(props);
        }
        if ctx.is_null() {
            (lib.threaded_mainloop_free)(mainloop);
            return Err((lease, pulse_err("не удалось создать контекст")));
        }

        let mut init_ud = (lib, mainloop);
        (lib.context_set_state_callback)(ctx, Some(init_context_state_cb), (&raw mut init_ud).cast());

        if (lib.threaded_mainloop_start)(mainloop) < 0 {
            (lib.context_set_state_callback)(ctx, None, null_mut());
            (lib.context_unref)(ctx);
            (lib.threaded_mainloop_free)(mainloop);
            return Err((lease, pulse_err("не удалось запустить поток")));
        }

        (lib.threaded_mainloop_lock)(mainloop);
        if (lib.context_connect)(ctx, null(), 0, null()) < 0 {
            (lib.context_set_state_callback)(ctx, None, null_mut());
            (lib.context_unref)(ctx);
            (lib.threaded_mainloop_unlock)(mainloop);
            (lib.threaded_mainloop_stop)(mainloop);
            (lib.threaded_mainloop_free)(mainloop);
            return Err((lease, pulse_err("нет подключения к серверу звука")));
        }

        let ctx_ok = loop {
            match (lib.context_get_state)(ctx) {
                PA_CONTEXT_READY => break true,
                PA_CONTEXT_FAILED | PA_CONTEXT_TERMINATED => break false,
                _ => (lib.threaded_mainloop_wait)(mainloop),
            }
        };
        if !ctx_ok {
            (lib.context_set_state_callback)(ctx, None, null_mut());
            (lib.context_disconnect)(ctx);
            (lib.context_unref)(ctx);
            (lib.threaded_mainloop_unlock)(mainloop);
            (lib.threaded_mainloop_stop)(mainloop);
            (lib.threaded_mainloop_free)(mainloop);
            return Err((lease, pulse_err("сервер звука отклонил подключение")));
        }

        // Переходим на постоянное состояние колбэков.
        let state_ptr = Box::into_raw(Box::new(CallbackState {
            lib,
            mainloop,
            lease,
            broken,
            on_volume,
            sync: VolumeSync::new(initial_volume),
            sink_input_idx: PA_INVALID_INDEX,
            channels: 2,
            configured: false,
            closing: false,
            in_flight: 0,
            scratch: Vec::new(),
        }));

        (lib.context_set_state_callback)(ctx, Some(context_state_cb), state_ptr.cast());
        (lib.context_set_subscribe_callback)(ctx, Some(subscribe_cb), state_ptr.cast());
        let sub_op = (lib.context_subscribe)(ctx, PA_SUBSCRIPTION_MASK_SINK_INPUT, None, null_mut());
        if !sub_op.is_null() {
            (lib.operation_unref)(sub_op);
        }

        let spec = PaSampleSpec { format: PA_SAMPLE_FLOAT32NE, rate: 48_000, channels: 2 };
        let stream_props = (lib.proplist_new)();
        if !stream_props.is_null() {
            set_prop(lib, stream_props, c"media.role", c"music");
            set_prop(lib, stream_props, c"media.name", c"Kamerton");
        }
        let stream = (lib.stream_new_with_proplist)(ctx, c"Playback".as_ptr(), &spec, null(), stream_props);
        if !stream_props.is_null() {
            (lib.proplist_free)(stream_props);
        }
        if stream.is_null() {
            let recovered = abort_with_state(lib, mainloop, ctx, null_mut(), state_ptr);
            return Err((recovered, pulse_err("не удалось создать поток")));
        }

        (lib.stream_set_state_callback)(stream, Some(stream_state_cb), state_ptr.cast());
        (lib.stream_set_write_callback)(stream, Some(stream_write_cb), state_ptr.cast());

        let attr = PaBufferAttr {
            maxlength: u32::MAX,
            tlength: TARGET_BUFFER_BYTES,
            prebuf: u32::MAX,
            minreq: u32::MAX,
            fragsize: u32::MAX,
        };
        let flags = PA_STREAM_INTERPOLATE_TIMING
            | PA_STREAM_AUTO_TIMING_UPDATE
            | PA_STREAM_FIX_RATE
            | PA_STREAM_ADJUST_LATENCY
            | PA_STREAM_START_UNMUTED;
        let cvol = cvolume_set(spec.channels, volume_to_pa(initial_volume));
        if (lib.stream_connect_playback)(stream, null(), &attr, flags, &cvol, null_mut()) < 0 {
            let recovered = abort_with_state(lib, mainloop, ctx, stream, state_ptr);
            return Err((recovered, pulse_err("не удалось подключить поток воспроизведения")));
        }

        let stream_ok = loop {
            match (lib.stream_get_state)(stream) {
                PA_STREAM_READY => break true,
                PA_STREAM_FAILED | PA_STREAM_TERMINATED => break false,
                _ => (lib.threaded_mainloop_wait)(mainloop),
            }
        };
        if !stream_ok {
            let recovered = abort_with_state(lib, mainloop, ctx, stream, state_ptr);
            return Err((recovered, pulse_err("поток воспроизведения не запустился")));
        }

        (*state_ptr).ensure_configured(stream);
        let actual = *(lib.stream_get_sample_spec)(stream);
        let format = Format { rate: actual.rate, channels: u16::from(actual.channels) };
        (lib.threaded_mainloop_unlock)(mainloop);

        let control = Arc::new(PulseVolumeControl {
            live: Mutex::new(Some(LiveHandle { lib, mainloop, ctx, state: state_ptr })),
        });
        let handle = PulseStream { lib, mainloop, ctx, stream, state: state_ptr, control: control.clone() };
        Ok(Opened { stream: Box::new(handle), format, volume: Some(control) })
    }
}

/// Вызывается при удержанном замке `mainloop`: корректно останавливает всё и возвращает `Lease`.
unsafe fn abort_with_state(
    lib: &'static LibPulse,
    mainloop: *mut PaThreadedMainloop,
    ctx: *mut PaContext,
    stream: *mut PaStream,
    state_ptr: *mut CallbackState,
) -> Lease {
    unsafe {
        (*state_ptr).closing = true;
        if !stream.is_null() {
            (lib.stream_set_write_callback)(stream, None, null_mut());
            (lib.stream_set_state_callback)(stream, None, null_mut());
            (lib.stream_disconnect)(stream);
            (lib.stream_unref)(stream);
        }
        (lib.context_set_subscribe_callback)(ctx, None, null_mut());
        (lib.context_set_state_callback)(ctx, None, null_mut());
        (lib.context_disconnect)(ctx);
        (lib.context_unref)(ctx);
        (lib.threaded_mainloop_unlock)(mainloop);
        (lib.threaded_mainloop_stop)(mainloop);
        (lib.threaded_mainloop_free)(mainloop);
        Box::from_raw(state_ptr).lease
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::offset_of;

    #[test]
    fn pulse_abi_layout_matches_headers() {
        assert_eq!(size_of::<PaSampleSpec>(), 12);
        assert_eq!(size_of::<PaChannelMap>(), 132);
        assert_eq!(size_of::<PaCvolume>(), 132);
        assert_eq!(size_of::<PaBufferAttr>(), 20);
        assert_eq!(size_of::<PaSinkInputInfo>(), 376);
        assert_eq!(offset_of!(PaSinkInputInfo, index), 0);
        assert_eq!(offset_of!(PaSinkInputInfo, sample_spec), 28);
        assert_eq!(offset_of!(PaSinkInputInfo, channel_map), 40);
        assert_eq!(offset_of!(PaSinkInputInfo, volume), 172);
        assert_eq!(offset_of!(PaSinkInputInfo, mute), 336);
        assert_eq!(offset_of!(PaSinkInputInfo, has_volume), 356);
    }

    #[test]
    fn volume_sync_suppresses_echo_and_handles_external_changes_and_mute() {
        let mut sync = VolumeSync::new(0.7);
        // Эхо с небольшим округлением PipeWire игнорируется.
        assert_eq!(sync.on_external(volume_to_pa(0.7) + 3, false), None);

        // Скролл на таскбаре (+5%) обновляет внутреннюю громкость.
        let next = sync.on_external(volume_to_pa(0.75), false).expect("external scroll");
        assert!((next - 0.75).abs() < 0.002);

        // Внутренний ползунок обновляет состояние без лишнего unmute.
        let (pa, unmute) = sync.on_internal(0.4);
        assert_eq!(pa, volume_to_pa(0.4));
        assert!(!unmute);
        assert_eq!(sync.on_external(pa.saturating_sub(2), false), None);

        // Системный mute даёт 0.0, а системный unmute возвращает прежнюю громкость.
        assert_eq!(sync.on_external(pa, true), Some(0.0));
        assert_eq!(sync.on_external(pa, true), None);
        let restored = sync.on_external(pa, false).expect("unmuted");
        assert!((restored - 0.4).abs() < 0.002);

        // Если сняли звук внутри Kamerton после системного mute — просим снять mute на сервере.
        assert_eq!(sync.on_external(pa, true), Some(0.0));
        let (pa2, unmute2) = sync.on_internal(0.5);
        assert_eq!(pa2, volume_to_pa(0.5));
        assert!(unmute2);

        // Громкость выше 100% в системе зажимается к 1.0 и не спамит повторно.
        assert_eq!(sync.on_external(PA_VOLUME_NORM + 10_000, false), Some(1.0));
        assert_eq!(sync.on_external(PA_VOLUME_NORM + 20_000, false), None);
    }

    #[test]
    fn cvolume_set_and_avg_roundtrip() {
        let cv = cvolume_set(2, 32_768);
        assert_eq!(cv.channels, 2);
        assert_eq!(cvolume_avg(&cv), 32_768);
        assert_eq!(cvolume_avg(&cvolume_set(0, 100)), 0);
    }
}
