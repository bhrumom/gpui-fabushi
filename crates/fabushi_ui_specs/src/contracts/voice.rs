//! Pure-Rust voice playback speed contract helpers.

pub const SPEECH_SPEEDS: [f64; 5] = [0.75, 1.0, 1.25, 1.5, 2.0];
const SPEECH_SPEED_CYCLE: [f64; 5] = [1.0, 1.25, 1.5, 2.0, 0.75];
pub const VOICE_TURN_PAUSES: [u32; 4] = [1_500, 2_000, 3_000, 5_000];

pub fn next_speech_speed(speed: f64) -> f64 {
    if let Some(idx) = SPEECH_SPEED_CYCLE
        .iter()
        .position(|&s| (s - speed).abs() < f64::EPSILON)
    {
        SPEECH_SPEED_CYCLE[(idx + 1) % SPEECH_SPEED_CYCLE.len()]
    } else {
        1.0
    }
}
