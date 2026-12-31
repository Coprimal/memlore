//! Streaming resampler to the recognizer's 16 kHz: a windowed-sinc filter at the
//! exact ratio of the two rates.

use std::f64::consts::PI;
use std::ops::RangeInclusive;

use super::SpeechError;

const OUT_RATE: u32 = tinyasr::SAMPLE_RATE;

/// Input rates taken. The upper end bounds the filter table: under 200 KB for
/// the rates devices use, about 40 MB for a rate that shares no factor with
/// 16000.
const RATES: RangeInclusive<u32> = 8_000..=192_000;

/// Middle of the filter's slope, as a part of the lower Nyquist frequency. With
/// [`ZERO_CROSSINGS`] the slope ends about at that frequency, so nothing above
/// it folds back into the speech.
const CUTOFF: f64 = 0.9;
/// Half the filter's length, in samples of the lower rate.
const ZERO_CROSSINGS: f64 = 26.0;

/// Mono samples at one rate in, 16 kHz out, in chunks of any length. The output
/// does not depend on the chunks and is not delayed against the input.
///
/// This is the only way audio reaches the recognizer, so it also guarantees that
/// every output sample is finite and within [-1, 1].
pub struct Resampler {
    /// Output sample n lies at input position n * down / up.
    up: usize,
    down: usize,
    /// Input samples the filter reads on each side.
    half: usize,
    /// `up` rows of `2 * half` coefficients, one row per position between two
    /// input samples. Empty at 16 kHz: samples pass through.
    taps: Vec<f32>,
    /// Input still needed. Starts with silence, so that the first output sample
    /// has a left side.
    buf: Vec<f32>,
    /// Position of the next output sample: `buf` index plus `phase / up`.
    centre: usize,
    phase: usize,
}

impl Resampler {
    pub fn new(rate: u32) -> Result<Self, SpeechError> {
        if !RATES.contains(&rate) {
            return Err(SpeechError::AudioUnsupported);
        }
        let divisor = gcd(rate, OUT_RATE);
        let (up, down) = ((OUT_RATE / divisor) as usize, (rate / divisor) as usize);
        let lower = (up as f64 / down as f64).min(1.0);
        let half = (ZERO_CROSSINGS / lower).ceil() as usize;
        let taps = if rate == OUT_RATE {
            Vec::new()
        } else {
            filter(up, half, CUTOFF * lower)
        };
        Ok(Self {
            up,
            down,
            half,
            taps,
            buf: vec![0.0; half - 1],
            centre: half - 1,
            phase: 0,
        })
    }

    pub fn process(&mut self, input: &[f32]) -> Vec<f32> {
        // Cleaned before the filter: it would spread one NaN over its whole length.
        let input = input.iter().map(|&s| clean(s));
        if self.taps.is_empty() {
            return input.collect();
        }
        self.buf.extend(input);
        let width = 2 * self.half;
        let mut out = Vec::new();
        while self.centre + self.half < self.buf.len() {
            let row = &self.taps[self.phase * width..][..width];
            let from = self.centre + 1 - self.half;
            let sum: f32 = row.iter().zip(&self.buf[from..]).map(|(t, s)| t * s).sum();
            // Cleaned again: the filter overshoots next to a loud edge.
            out.push(clean(sum));
            self.phase += self.down;
            self.centre += self.phase / self.up;
            self.phase %= self.up;
        }
        let done = self.centre + 1 - self.half;
        self.buf.drain(..done);
        self.centre -= done;
        out
    }

    /// End of the input: the samples that were waiting for what follows them.
    /// Nothing may be processed after it.
    pub fn finish(&mut self) -> Vec<f32> {
        if self.taps.is_empty() {
            return Vec::new();
        }
        self.process(&vec![0.0; self.half])
    }
}

fn clean(sample: f32) -> f32 {
    if sample.is_finite() {
        sample.clamp(-1.0, 1.0)
    } else {
        0.0
    }
}

fn gcd(a: u32, b: u32) -> u32 {
    if b == 0 {
        a
    } else {
        gcd(b, a % b)
    }
}

/// Coefficients of a sinc with a Blackman window; `cutoff` is a part of the
/// input's Nyquist frequency.
fn filter(up: usize, half: usize, cutoff: f64) -> Vec<f32> {
    let mut taps = Vec::with_capacity(up * 2 * half);
    for phase in 0..up {
        let row = (0..2 * half).map(|k| {
            // Distance from the output sample to the input sample.
            let t = (k + 1) as f64 - half as f64 - phase as f64 / up as f64;
            let x = PI * cutoff * t;
            let sinc = if x == 0.0 { 1.0 } else { x.sin() / x };
            let w = PI * t / half as f64;
            sinc * (0.42 + 0.5 * w.cos() + 0.08 * (2.0 * w).cos())
        });
        // Every row passes the same level.
        let sum: f64 = row.clone().sum();
        taps.extend(row.map(|c| (c / sum) as f32));
    }
    taps
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(rate: u32, hz: f64) -> Vec<f32> {
        (0..rate)
            .map(|n| (0.5 * (2.0 * PI * hz * f64::from(n) / f64::from(rate)).sin()) as f32)
            .collect()
    }

    /// One second in one piece. Same length out also means no lost tail.
    fn resample(rate: u32, input: &[f32]) -> Vec<f32> {
        let mut resampler = Resampler::new(rate).unwrap();
        let mut out = resampler.process(input);
        out.extend(resampler.finish());
        assert_eq!(out.len(), OUT_RATE as usize, "{rate}");
        out
    }

    /// Largest difference, away from the ends of the tone.
    fn max_difference(a: &[f32], b: &[f32]) -> f32 {
        let inner = 200..OUT_RATE as usize - 200;
        a[inner.clone()]
            .iter()
            .zip(&b[inner])
            .fold(0.0, |max, (a, b)| max.max((a - b).abs()))
    }

    #[test]
    fn keeps_speech_and_rejects_what_would_alias() {
        for rate in [48_000, 44_100, 11_025] {
            // The same samples as a tone made at 16 kHz: level, pitch and no delay.
            let speech = resample(rate, &tone(rate, 1_000.0));
            let off = max_difference(&speech, &tone(OUT_RATE, 1_000.0));
            assert!(off < 0.005, "{rate}: {off}");
        }
        let silence = vec![0.0; OUT_RATE as usize];
        for (rate, hz) in [(48_000, 9_000.0), (48_000, 15_000.0), (44_100, 12_000.0)] {
            let left = max_difference(&resample(rate, &tone(rate, hz)), &silence);
            assert!(left < 0.001, "{hz} Hz at {rate}: {left}");
        }
        assert!(Resampler::new(0).is_err() && Resampler::new(4_000_000).is_err());
    }

    #[test]
    fn chunks_do_not_change_the_output_and_it_is_always_valid() {
        for rate in [48_000, 44_100, 11_025, 16_000] {
            let mut input = tone(rate, 440.0);
            input[1_000] = f32::NAN;
            input[2_000] = f32::INFINITY;
            input[3_000..3_050].fill(1e30);
            let whole = resample(rate, &input);
            assert!(whole.iter().all(|s| (-1.0..=1.0).contains(s)), "{rate}");

            let mut resampler = Resampler::new(rate).unwrap();
            let mut chunked = Vec::new();
            let mut rest = input.as_slice();
            for len in [1, 7, 480, 0, 4_801].into_iter().cycle() {
                let (chunk, after) = rest.split_at(len.min(rest.len()));
                chunked.extend(resampler.process(chunk));
                rest = after;
                if rest.is_empty() {
                    break;
                }
            }
            chunked.extend(resampler.finish());
            assert!(chunked == whole, "{rate}");
        }
    }
}
