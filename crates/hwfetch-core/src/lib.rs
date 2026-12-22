//! The platform-independent half of HWFetch: register decoders, value parsers and the sensor
//! thresholds. Nothing here calls the OS, so it builds and tests on Linux / WSL as well as
//! Windows (`cargo test -p hwfetch-core`), while the app itself is Windows-only.

pub mod decode;
pub mod thresholds;
