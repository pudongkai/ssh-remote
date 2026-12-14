//! Video path: capture writes into a latest-frame slot, one encoder thread
//! encodes whenever the send queue has video room.

mod change;
mod encoder;
mod fake_source;
mod frame;
mod pipeline;
mod size;
mod slot;

pub use change::is_minor_change;
pub use encoder::{openh264_factory, target_bitrate, EncodedFrame, EncoderFactory, OpenH264Encoder, VideoEncoder};
pub use fake_source::FakeSource;
pub use frame::{nv12_to_i420, yuv420_len, PixelFormat, RawFrame};
pub use pipeline::{spawn_encoder, EncoderHandle, KEYFRAME_INTERVAL};
pub use size::output_size;
pub use slot::{FrameSlot, SlotWait};
