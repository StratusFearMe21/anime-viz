//! MIDI timing and offline PCM conversion shared by the Oscili applications.

pub mod midi;
#[cfg(feature = "resample")]
pub mod resample;
