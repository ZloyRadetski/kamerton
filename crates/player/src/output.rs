//! Выход звука за маленьким трейтом: настоящий — cpal, в тестах — подставной.

use crate::render::Lease;
use cpal::{
    ErrorKind, FromSample, SampleFormat, SizedSample,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use kamerton_core::{Error, Result};
use std::{
    any::Any,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::*},
    },
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Format {
    pub rate: u32,
    pub channels: u16,
}

/// Уведомление об изменении громкости потока снаружи (`0.0..=1.0`).
pub(crate) type VolumeCallback = Arc<dyn Fn(f32) + Send + Sync>;

/// Потокобезопасная ручка для отправки внутренней громкости на сервер звука.
pub(crate) trait VolumeControl: Send + Sync {
    fn set_volume(&self, volume: f32);
}

pub(crate) struct Opened {
    /// Живой поток. Пока он не сброшен, `Lease` принадлежит выводу.
    pub stream: Box<dyn Any>,
    pub format: Format,
    /// Если задан — громкостью управляет сам сервер звука (PulseAudio/PipeWire),
    /// а программный `Renderer` держит усиление `1.0`.
    pub volume: Option<Arc<dyn VolumeControl>>,
}

pub(crate) trait Output: Send + Sync + 'static {
    /// Открыть устройство по умолчанию. `broken` поднимается, когда поток надо открыть заново.
    /// Поток живёт, пока жив возвращённый объект, и должен отпустить `lease` при закрытии.
    fn open(
        &self,
        lease: Lease,
        broken: Arc<AtomicBool>,
        initial_volume: f32,
        on_volume: VolumeCallback,
    ) -> Result<Opened>;
}

pub(crate) fn default_output() -> Arc<dyn Output> {
    #[cfg(target_os = "linux")]
    {
        Arc::new(LinuxOutput)
    }
    #[cfg(not(target_os = "linux"))]
    {
        Arc::new(CpalOutput)
    }
}

#[cfg(target_os = "linux")]
struct LinuxOutput;

#[cfg(target_os = "linux")]
impl Output for LinuxOutput {
    fn open(
        &self,
        lease: Lease,
        broken: Arc<AtomicBool>,
        initial_volume: f32,
        on_volume: VolumeCallback,
    ) -> Result<Opened> {
        match crate::pulse::try_open(lease, broken.clone(), initial_volume, on_volume.clone()) {
            Ok(opened) => Ok(opened),
            Err((lease, error)) => {
                tracing::debug!(%error, "PulseAudio недоступен, откатываемся на cpal");
                CpalOutput.open(lease, broken, initial_volume, on_volume)
            }
        }
    }
}

pub(crate) struct CpalOutput;

fn device_error(e: cpal::Error) -> Error {
    Error::Other(format!("вывод звука: {e}"))
}

impl Output for CpalOutput {
    fn open(
        &self,
        mut lease: Lease,
        broken: Arc<AtomicBool>,
        _initial_volume: f32,
        _on_volume: VolumeCallback,
    ) -> Result<Opened> {
        let device = cpal::default_host().default_output_device().ok_or_else(|| Error::Other("нет устройства вывода звука".into()))?;
        let supported = device.default_output_config().map_err(device_error)?;
        let config = supported.config();
        let format = Format { rate: config.sample_rate, channels: config.channels };
        lease.renderer().configure(format.rate, format.channels);
        let stream = match supported.sample_format() {
            SampleFormat::F32 => build::<f32>(&device, config, lease, broken),
            SampleFormat::F64 => build::<f64>(&device, config, lease, broken),
            SampleFormat::I16 => build::<i16>(&device, config, lease, broken),
            SampleFormat::U16 => build::<u16>(&device, config, lease, broken),
            SampleFormat::I24 => build::<cpal::I24>(&device, config, lease, broken),
            SampleFormat::I32 => build::<i32>(&device, config, lease, broken),
            SampleFormat::I8 => build::<i8>(&device, config, lease, broken),
            SampleFormat::U8 => build::<u8>(&device, config, lease, broken),
            _ => Err(Error::Other("неизвестный формат устройства".into())),
        }?;
        stream.play().map_err(device_error)?;
        Ok(Opened { stream: Box::new(stream), format, volume: None })
    }
}

fn build<T: SizedSample + FromSample<f32>>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    mut lease: Lease,
    broken: Arc<AtomicBool>,
) -> Result<cpal::Stream> {
    let channels = usize::from(config.channels);
    let rate = f64::from(config.sample_rate);
    let mut scratch = vec![0.0f32; 1024 * channels];
    device
        .build_output_stream::<T, _, _>(
            config,
            move |data, info| {
                let time = info.timestamp();
                let buffer = (data.len() / channels) as f64 / rate;
                let latency = time.playback.duration_since(time.callback).as_secs_f64() + buffer;
                lease.renderer().controls.latency_us.store((latency.min(2.0) * 1e6) as u32, Relaxed);
                for chunk in data.chunks_mut(scratch.len()) {
                    let part = &mut scratch[..chunk.len()];
                    lease.renderer().render(part);
                    for (out, sample) in chunk.iter_mut().zip(part.iter()) {
                        *out = T::from_sample(*sample);
                    }
                }
            },
            move |e| {
                if matches!(
                    e.kind(),
                    ErrorKind::DeviceNotAvailable | ErrorKind::StreamInvalidated | ErrorKind::HostUnavailable | ErrorKind::BackendError
                ) {
                    broken.store(true, Release);
                }
            },
            None,
        )
        .map_err(device_error)
}
