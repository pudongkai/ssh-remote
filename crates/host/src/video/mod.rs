//! Video path: capture writes into a latest-frame slot, one encoder thread
//! encodes whenever the send queue has video room.

mod async_events;
mod change;
mod encoder;
mod fake_source;
mod frame;
mod h264;
mod link;
#[cfg(test)]
mod link_sim;
#[cfg(test)]
mod recovery_sim;
mod pacing;
mod pipeline;
mod prefer_hardware;
mod refine;
pub(crate) mod scale;
mod size;
mod slot;
mod stream;
#[cfg(test)]
pub(crate) mod test_support;

pub use async_events::{AsyncEncoder, Event, FrameLoop, Output};
pub use change::is_minor_change;
#[cfg(target_os = "macos")]
pub(crate) use encoder::signed_bitrate;
pub use encoder::{
    bitrate_for_frame_bytes, frame_bytes_for_bitrate, openh264_factory, target_bitrate, EncodedFrame, EncoderFactory,
    EncoderSettings, OpenH264Encoder, VideoEncoder, ENCODER_GOP_FRAMES,
};
pub use fake_source::FakeSource;
#[cfg(test)]
pub(crate) use frame::FakePicture;
pub use frame::{nv12_to_i420, yuv420_len, GpuPicture, PixelFormat, RawFrame};
#[cfg(test)]
#[cfg_attr(not(windows), allow(unused_imports))]
pub(crate) use h264::has_b_slice;
pub use h264::{has_idr, profile_and_level, ParameterSets};
pub use link::LinkControl;
pub use pacing::next_due;
pub use pipeline::{spawn_encoder, EncoderHandle};
pub use prefer_hardware::{prefer_hardware_factory, HardwareEncoder, HardwareFactory, HardwareGate};
#[cfg(test)]
pub(crate) use prefer_hardware::test_support::{FakeHardware, HARDWARE_MARK};
pub use scale::GpuScaler;
pub use size::output_size;
pub use slot::{FrameSlot, SlotWait};
pub use stream::StreamSettings;
