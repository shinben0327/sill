//! The Sill hosts' encoding, through GStreamer: a desktop's picture into HEVC access units
//! ([`video`]: the Mac's ScreenCaptureKit + VideoToolbox pipeline) and its sound into AAC-ELD
//! packets ([`sound`]: AudioPipeline and AudioEncoder). Each platform says where the picture and
//! the sound come from (a PipeWire node on Linux); the encoders and their tuning are shared.

pub mod sound;
pub mod video;
