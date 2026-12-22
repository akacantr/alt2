use rodio::buffer::SamplesBuffer;
use rodio::{OutputStream, Sink};
use std::f32::consts::TAU;

const SAMPLE_RATE: u32 = 44_100;

/// Plays a short, pleasant embedded notification chime asynchronously on a
/// detached thread when `play_sound_on_complete` is enabled.
/// `volume_percent` is clamped to `0..=100`.
pub fn play_completion_chime(play_sound_on_complete: bool, volume_percent: u8) {
    if !play_sound_on_complete || volume_percent == 0 {
        return;
    }
    let gain = (volume_percent.min(100) as f32) / 100.0;

    let _ = std::thread::Builder::new()
        .name("alt2-completion-audio".into())
        .spawn(move || {
            let Ok((_stream, stream_handle)) = OutputStream::try_default() else {
                return;
            };
            let Ok(sink) = Sink::try_new(&stream_handle) else {
                return;
            };

            let samples = synthesize_chime_samples();
            let source = SamplesBuffer::new(1, SAMPLE_RATE, samples);
            sink.set_volume(gain);
            sink.append(source);
            sink.sleep_until_end();
        });
}

/// Synthesizes a lightweight two-tone soft glass chime (C6 -> E6, ~340ms)
/// in memory so no external audio file is required at runtime.
fn synthesize_chime_samples() -> Vec<f32> {
    let duration_secs = 0.34_f32;
    let total_samples = (SAMPLE_RATE as f32 * duration_secs) as usize;
    let mut out = Vec::with_capacity(total_samples);

    let note1_freq = 1046.50_f32; // C6
    let note2_freq = 1318.51_f32; // E6
    let note2_start = 0.085_f32;

    for i in 0..total_samples {
        let t = i as f32 / SAMPLE_RATE as f32;

        let attack1 = (t / 0.006).min(1.0);
        let env1 = attack1 * (-t * 14.0).exp();
        let s1 = (TAU * note1_freq * t).sin() * 0.75 + (TAU * note1_freq * 2.0 * t).sin() * 0.25;

        let s2 = if t >= note2_start {
            let t2 = t - note2_start;
            let attack2 = (t2 / 0.006).min(1.0);
            let env2 = attack2 * (-t2 * 11.5).exp();
            let tone =
                (TAU * note2_freq * t2).sin() * 0.8 + (TAU * note2_freq * 2.0 * t2).sin() * 0.2;
            tone * env2
        } else {
            0.0
        };

        out.push(((s1 * env1) + s2) * 0.24);
    }

    out
}

/// Plays a soft, low-pitched descending alert tone when an analysis or
/// background download fails (if `play_error_sound` is enabled).
pub fn play_error_sound(enabled: bool, volume_percent: u8) {
    if !enabled || volume_percent == 0 {
        return;
    }
    let gain = (volume_percent.min(100) as f32) / 100.0;

    let _ = std::thread::Builder::new()
        .name("alt2-error-audio".into())
        .spawn(move || {
            let Ok((_stream, stream_handle)) = OutputStream::try_default() else {
                return;
            };
            let Ok(sink) = Sink::try_new(&stream_handle) else {
                return;
            };

            let samples = synthesize_error_samples();
            let source = SamplesBuffer::new(1, SAMPLE_RATE, samples);
            sink.set_volume(gain);
            sink.append(source);
            sink.sleep_until_end();
        });
}

fn synthesize_error_samples() -> Vec<f32> {
    let duration_secs = 0.26_f32;
    let total_samples = (SAMPLE_RATE as f32 * duration_secs) as usize;
    let mut out = Vec::with_capacity(total_samples);

    let f1 = 330.0_f32; // E4
    let f2 = 246.94_f32; // B3
    let note2_start = 0.09_f32;

    for i in 0..total_samples {
        let t = i as f32 / SAMPLE_RATE as f32;
        let a1 = (t / 0.008).min(1.0);
        let e1 = a1 * (-t * 15.0).exp();
        let s1 = (TAU * f1 * t).sin() * e1;

        let s2 = if t >= note2_start {
            let t2 = t - note2_start;
            let a2 = (t2 / 0.008).min(1.0);
            let e2 = a2 * (-t2 * 13.0).exp();
            (TAU * f2 * t2).sin() * e2
        } else {
            0.0
        };

        out.push((s1 + s2) * 0.20);
    }
    out
}
