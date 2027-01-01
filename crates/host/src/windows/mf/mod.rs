//! Hardware H.264 encoding through Media Foundation.

mod api;
mod encoder;
mod sample;

pub use encoder::hardware_encoder;
