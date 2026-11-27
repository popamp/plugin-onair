//! Resampling of interleaved stereo to the station's rate, through a
//! windowed sinc: the player plays each track at its own rate.

use std::f64::consts::PI;

/// Zero crossings of the sinc on each side, at the lower of the two rates.
const ZEROS: f64 = 16.0;
/// Points of the kernel's table per input frame.
const STEPS: usize = 512;
/// How steep the Kaiser window is: about 80 dB of stopband.
const BETA: f64 = 8.0;

pub struct Resampler {
    from: u64,
    to: u64,
    /// Frames of input on each side of an output frame that weigh in.
    reach: usize,
    /// The kernel from 0 out to `reach`, `STEPS` points per input frame.
    kernel: Vec<f32>,
    /// Input not yet used up, after `reach` frames of silence at the start.
    frames: Vec<[f32; 2]>,
    /// Frames dropped from the front of `frames`.
    dropped: u64,
    /// Frames put out: the next falls at input frame `made * from / to`.
    made: u64,
}

impl Resampler {
    pub fn new(from: u32, to: u32) -> Resampler {
        // Below the lower Nyquist frequency, a little inside it.
        let cutoff = (to as f64 / from as f64).min(1.0) * 0.95;
        let half = ZEROS / cutoff;
        let reach = half.ceil() as usize;
        let kernel = (0..=reach * STEPS)
            .map(|i| {
                let x = i as f64 / STEPS as f64;
                (cutoff * sinc(cutoff * x) * kaiser(x / half)) as f32
            })
            .collect();
        Resampler { from: from.into(), to: to.into(), reach, kernel, frames: vec![[0.0; 2]; reach], dropped: 0, made: 0 }
    }

    /// The output for `input`, interleaved stereo; at another rate the last
    /// `reach` frames of input come out with the next call.
    pub fn process(&mut self, input: &[f32]) -> Vec<f32> {
        if self.from == self.to {
            return input.to_vec();
        }
        self.frames.extend(input.as_chunks::<2>().0.iter().copied());
        let mut out = Vec::with_capacity((input.len() as u64 * self.to / self.from) as usize + 4);
        loop {
            let (i, frac) = self.next();
            if i + self.reach >= self.frames.len() {
                break;
            }
            out.extend(self.frame_at(i, frac));
            self.made += 1;
        }
        let used = self.next().0.saturating_sub(self.reach);
        self.frames.drain(..used);
        self.dropped += used as u64;
        out
    }

    /// Where the next output frame falls: a frame of `frames` and how far past it.
    fn next(&self) -> (usize, f64) {
        let at = self.made * self.from;
        let i = at / self.to - self.dropped + self.reach as u64;
        (i as usize, (at % self.to) as f64 / self.to as f64)
    }

    fn frame_at(&self, i: usize, frac: f64) -> [f32; 2] {
        let mut sum = [0.0f32; 2];
        for k in i + 1 - self.reach..=i + self.reach {
            let w = self.weight((k as f64 - i as f64 - frac).abs());
            sum[0] += self.frames[k][0] * w;
            sum[1] += self.frames[k][1] * w;
        }
        sum
    }

    /// The kernel at `x` input frames from the centre, from its table.
    fn weight(&self, x: f64) -> f32 {
        let p = x * STEPS as f64;
        let j = p as usize;
        match (self.kernel.get(j), self.kernel.get(j + 1)) {
            (Some(&a), Some(&b)) => a + (b - a) * (p - j as f64) as f32,
            _ => 0.0,
        }
    }
}

fn sinc(x: f64) -> f64 {
    if x == 0.0 {
        1.0
    } else {
        (PI * x).sin() / (PI * x)
    }
}

/// The Kaiser window at `r` from its centre, 1 at its edge.
fn kaiser(r: f64) -> f64 {
    if r >= 1.0 {
        0.0
    } else {
        bessel_i0(BETA * (1.0 - r * r).sqrt()) / bessel_i0(BETA)
    }
}

/// The modified Bessel function I0, by its series.
fn bessel_i0(x: f64) -> f64 {
    let (mut sum, mut term) = (1.0, 1.0);
    for k in 1..50 {
        term *= (x / (2.0 * k as f64)).powi(2);
        sum += term;
    }
    sum
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(rate: u32, hz: f64, frames: usize) -> Vec<f32> {
        (0..frames).flat_map(|i| [(i as f64 * hz * 2.0 * PI / rate as f64).sin() as f32 * 0.5; 2]).collect()
    }

    fn snr(want: &[f32], got: &[f32]) -> f64 {
        let noise: f64 = want.iter().zip(got).map(|(a, b)| ((a - b) as f64).powi(2)).sum();
        let signal: f64 = want.iter().map(|a| (*a as f64).powi(2)).sum();
        10.0 * (signal / noise).log10()
    }

    #[test]
    fn a_tone_comes_out_at_the_new_rate_as_it_would_have_been_recorded_there() {
        let out = Resampler::new(44_100, 48_000).process(&tone(44_100, 1000.0, 44_100));
        let frames = out.len() / 2;
        assert!((47_950..=48_000).contains(&frames), "a second in, a second out: {frames}");
        let want = tone(48_000, 1000.0, frames);
        let s = snr(&want[2000..frames * 2 - 2000], &out[2000..frames * 2 - 2000]);
        assert!(s > 60.0, "SNR {s} dB");
    }

    #[test]
    fn going_down_a_tone_above_the_new_limit_is_gone() {
        let out = Resampler::new(96_000, 48_000).process(&tone(96_000, 30_000.0, 96_000));
        let rms = (out[2000..].iter().map(|s| s * s).sum::<f32>() / (out.len() - 2000) as f32).sqrt();
        assert!(rms < 0.354 * 0.003, "30 kHz cannot be in a 48 kHz stream: RMS {rms}");
        let kept = Resampler::new(96_000, 48_000).process(&tone(96_000, 1000.0, 96_000));
        let s = snr(&tone(48_000, 1000.0, 48_000)[2000..kept.len() - 2000], &kept[2000..kept.len() - 2000]);
        assert!(s > 60.0, "what is below stays: SNR {s} dB");
    }

    #[test]
    fn pieces_come_out_as_the_whole_does() {
        let input = tone(44_100, 440.0, 10_000);
        let whole = Resampler::new(44_100, 48_000).process(&input);
        let mut r = Resampler::new(44_100, 48_000);
        let pieces: Vec<f32> = input.chunks(2 * 333).flat_map(|c| r.process(c)).collect();
        assert_eq!(pieces, whole);
    }

    #[test]
    fn at_the_same_rate_the_sound_is_unchanged() {
        let input = tone(48_000, 440.0, 4_800);
        let out = Resampler::new(48_000, 48_000).process(&input);
        let s = snr(&input[..out.len()], &out);
        assert!(s > 90.0, "SNR {s} dB");
    }
}
