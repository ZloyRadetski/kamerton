//! Наш плеер: играет потоки по адресу от `StreamResolver`.
//!
//! Путь звука: HTTP диапазонами → разбор и декодер в своём потоке → очередь без блокировок →
//! колбэк устройства. Целый трек в памяти не держится.

mod decode;
mod download;
mod engine;
mod http;
mod mp4;
mod output;
#[cfg(target_os = "linux")]
mod pulse;
mod render;
mod resample;
#[cfg(test)]
mod tests;

pub use download::{download_in_background, download_in_background_with_client};
pub use engine::StreamEngine;
