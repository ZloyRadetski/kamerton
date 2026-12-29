//! Наш плеер: играет потоки по адресу от `StreamResolver`.
//!
//! Путь звука: HTTP диапазонами → разбор и декодер в своём потоке → очередь без блокировок →
//! колбэк устройства. Целый трек в памяти не держится.

mod decode;
mod engine;
mod http;
mod mp4;
mod output;
mod render;
mod resample;
#[cfg(test)]
mod tests;

pub use engine::StreamEngine;
