//! 三端系统能力适配层（Windows / macOS / Linux）。
//!
//! 统一封装单实例互斥、反截屏、输入法隔离、内存流音视频解码。

pub mod capture;
pub mod ime;
pub mod instance;
#[cfg(windows)]
pub mod media;
#[cfg(not(windows))]
#[path = "media_gstreamer.rs"]
pub mod media;
pub mod window;
