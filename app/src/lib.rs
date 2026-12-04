//! The parts of Whisper flow that don't touch the screen: settings, history, recordings, the worker
//! protocol and keyboard typing. The binary (`main.rs`) wires them to Win32 and the WebView window.

pub mod engine;
pub mod history;
pub mod log;
pub mod recordings;
pub mod settings;
pub mod typing;
