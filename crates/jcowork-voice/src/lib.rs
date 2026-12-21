//! Jcowork Voice — full-duplex speech channel clients.
//!
//! Two interchangeable backends behind one event contract:
//! - Cloud: Qwen3.8-Omni-Flash-Realtime (streaming ASR, or full-duplex
//!   foreground dialog in hybrid mode) + Qwen-Audio-3.1-TTS-Plus (streaming
//!   TTS) over the DashScope WebSocket APIs.
//! - Local: a sherpa-onnx sidecar (services/voice-lite) for fully offline
//!   speech-in / speech-out on CPU.
//!
//! In the legacy pipeline the agent answer is produced by the regular agent
//! loop; in hybrid mode [`OmniRealtimeClient`] runs the foreground dialog and
//! delegates heavy work to the daemon. This crate only handles the speech
//! transports, backend selection with cloud→local fallback, and the sentence
//! segmentation that feeds the TTS stream.

pub mod config;
pub mod local_asr;
pub mod local_tts;
pub mod omni_asr;
pub mod realtime;
pub mod segment;
pub mod session;
pub mod tts;

pub use config::VoiceConfig;
pub use local_asr::LocalAsrClient;
pub use local_tts::LocalTtsClient;
pub use omni_asr::{AsrEvent, OmniAsrClient};
pub use realtime::{OmniRealtimeClient, RealtimeEvent, RealtimeTool};
pub use segment::SpeechSegmenter;
pub use session::{AsrSession, TtsSession};
pub use tts::{TtsClient, TtsEvent};