//! Native Windows capture backend.

pub mod args;
pub mod audio;
pub mod capture;
pub mod encoder;
pub mod mux;
pub mod pipeline;
pub mod probe;
pub mod replay;
pub mod rtmp;
pub mod types;

pub use pipeline::WindowsRecorder;
pub use probe::*;
