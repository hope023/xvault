//! 三端系统能力适配层（Windows / macOS / Linux）。
//!
//! 统一封装单实例互斥、反截屏、输入法隔离、内存流音视频解码。

pub mod capture;
pub mod ime;
pub mod instance;
pub mod media;
pub mod window;
