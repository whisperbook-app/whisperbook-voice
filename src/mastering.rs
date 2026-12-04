//! Pure-Rust ITU-R BS.1770-4 loudness measurement, silence trim, normalization,
//! true-peak safety limiting, and boundary micro-fades for Whisperbook Voice v2.0.

use std::f64::consts::PI;
use whisperbook_wire::MasteringOptions;

/// Default audiobook loudness target (-16.0 LUFS, Apple/EBU mobile spoken-word sweet spot).
pub const DEFAULT_TARGET_LUFS: f64 = -16.0;
/// Default leading/trailing silence margin preserved when trimming (milliseconds).
pub const DEFAULT_TRIM_MS: u64 = 20;
/// Default raised-cosine fade-in/out duration to eliminate splice clicks (milliseconds).
pub const DEFAULT_FADE_MS: u64 = 5;
/// True-peak ceiling (-1.0 dBFS ≈ 0.89125 full scale) enforced by the soft-knee limiter.
const PEAK_CEILING: f64 = 0.891_250_938_133_745_6;
/// Soft-knee onset below the ceiling (~ -1.6 dBFS) so loud transients round smoothly.
const KNEE_START: f64 = 0.83;
/// Maximum linear gain boost (+24 dB) to prevent blowing up near-silent noise floors.
const MAX_GAIN_LINEAR: f64 = 15.848_931_924_611_133;
/// Relative amplitude threshold (1% of take peak) used to detect speech bounds for trimming.
const TRIM_PEAK_RATIO: f64 = 0.01;
/// Schema lower/upper LUFS clamp (`take.schema.json`: -70.0 ..= 0.0).
pub const MIN_LUFS: f64 = -70.0;
pub const MAX_LUFS: f64 = 0.0;

#[derive(Clone, Copy, Debug)]
struct Biquad {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
    z1: f64,
    z2: f64,
}

impl Biquad {
    fn new(b0: f64, b1: f64, b2: f64, a1: f64, a2: f64) -> Self {
        Self {
            b0,
            b1,
            b2,
            a1,
            a2,
            z1: 0.0,
            z2: 0.0,
        }
    }

    #[inline]
    fn process(&mut self, x: f64) -> f64 {
        // Direct Form II transposed (numerically stable for low-frequency high-pass filters).
        let y = self.b0 * x + self.z1;
        self.z1 = self.b1 * x - self.a1 * y + self.z2;
        self.z2 = self.b2 * x - self.a2 * y;
        y
    }
}

/// Construct the two cascaded ITU-R BS.1770-4 K-weighting filters for any sample rate
/// `8000..=48000` Hz using the exact bilinear transform of the BS.1770 analog prototypes.
fn k_weighting_filters(sample_rate: u32) -> (Biquad, Biquad) {
    let fs = f64::from(sample_rate);

    // Stage 1: Acoustic head-effects high-shelf pre-filter (+4 dB above ~1681.97 Hz).
    const F0_SHELF: f64 = 1_681.974_450_955_533;
    const GAIN_DB: f64 = 3.999_843_853_973_347;
    const Q_SHELF: f64 = 0.707_175_236_955_419_6;
    let k1 = (PI * F0_SHELF / fs).tan();
    let vh = 10.0_f64.powf(GAIN_DB / 20.0);
    let vb = vh.powf(0.499_666_774_154_541_6);
    let a0_1 = 1.0 + k1 / Q_SHELF + k1 * k1;
    let stage1 = Biquad::new(
        (vh + vb * k1 / Q_SHELF + k1 * k1) / a0_1,
        2.0 * (k1 * k1 - vh) / a0_1,
        (vh - vb * k1 / Q_SHELF + k1 * k1) / a0_1,
        2.0 * (k1 * k1 - 1.0) / a0_1,
        (1.0 - k1 / Q_SHELF + k1 * k1) / a0_1,
    );

    // Stage 2: Revised low-frequency B-weighting (RLB) 2nd-order high-pass (~38.14 Hz).
    const F0_HP: f64 = 38.135_470_876_024_44;
    const Q_HP: f64 = 0.500_327_037_323_877_3;
    let k2 = (PI * F0_HP / fs).tan();
    let a0_2 = 1.0 + k2 / Q_HP + k2 * k2;
    let stage2 = Biquad::new(
        1.0 / a0_2,
        -2.0 / a0_2,
        1.0 / a0_2,
        2.0 * (k2 * k2 - 1.0) / a0_2,
        (1.0 - k2 / Q_HP + k2 * k2) / a0_2,
    );

    (stage1, stage2)
}

/// Measure ITU-R BS.1770-4 K-weighted integrated loudness (LUFS) of mono PCM16 audio.
///
/// Uses 400 ms gating blocks with 75% overlap (100 ms hop), absolute gate at -70 LUFS,
/// and relative gate at -10 LU below the ungated block mean. For takes shorter than
/// 400 ms, computes K-weighted loudness directly over the available samples.
/// Always returns a finite value clamped to `[-70.0, 0.0]`.
pub fn measure_lufs(pcm: &[i16], sample_rate: u32) -> f64 {
    if pcm.is_empty() || sample_rate == 0 {
        return MIN_LUFS;
    }

    let (mut shelf, mut hp) = k_weighting_filters(sample_rate);
    let mut k_sq = Vec::with_capacity(pcm.len());
    for &sample in pcm {
        let x = f64::from(sample) / 32768.0;
        let y = hp.process(shelf.process(x));
        k_sq.push(y * y);
    }

    let block_len = ((u64::from(sample_rate) * 400) / 1000).max(1) as usize;
    let hop_len = ((u64::from(sample_rate) * 100) / 1000).max(1) as usize;

    let mean_sq = if k_sq.len() < block_len {
        k_sq.iter().sum::<f64>() / k_sq.len() as f64
    } else {
        // Prefix sums give exact O(N) block averages for all 400 ms overlapping blocks.
        let mut prefix = Vec::with_capacity(k_sq.len() + 1);
        prefix.push(0.0_f64);
        let mut acc = 0.0_f64;
        for &sq in &k_sq {
            acc += sq;
            prefix.push(acc);
        }

        let abs_gate_sq = 10.0_f64.powf((-70.0 + 0.691) / 10.0);
        let mut above_abs = Vec::new();
        let mut start = 0;
        while start + block_len <= k_sq.len() {
            let energy = (prefix[start + block_len] - prefix[start]) / block_len as f64;
            if energy > abs_gate_sq {
                above_abs.push(energy);
            }
            start += hop_len;
        }
        if above_abs.is_empty() {
            // Fall back to whole-take energy when all blocks sit below the absolute gate.
            acc / k_sq.len() as f64
        } else {
            let ungated_mean = above_abs.iter().sum::<f64>() / above_abs.len() as f64;
            let rel_gate_sq = ungated_mean * 10.0_f64.powf(-10.0 / 10.0);
            let mut gated_sum = 0.0_f64;
            let mut gated_count = 0usize;
            for energy in above_abs {
                if energy > rel_gate_sq {
                    gated_sum += energy;
                    gated_count += 1;
                }
            }
            if gated_count > 0 {
                gated_sum / gated_count as f64
            } else {
                ungated_mean
            }
        }
    };

    if !mean_sq.is_finite() || mean_sq <= 1e-12 {
        return MIN_LUFS;
    }
    let lufs = -0.691 + 10.0 * mean_sq.log10();
    if !lufs.is_finite() {
        MIN_LUFS
    } else {
        lufs.clamp(MIN_LUFS, MAX_LUFS)
    }
}

/// Soft-knee true-peak limiter capping normalized samples smoothly below [`PEAK_CEILING`].
#[inline]
fn soft_limit(x: f64) -> f64 {
    let mag = x.abs();
    if mag <= KNEE_START {
        x
    } else {
        let headroom = PEAK_CEILING - KNEE_START;
        let shaped = KNEE_START + headroom * ((mag - KNEE_START) / headroom).tanh();
        shaped.copysign(x)
    }
}

fn frames_in(sample_rate: u32, ms: u64) -> usize {
    ((u128::from(sample_rate) * u128::from(ms)) / 1000) as usize
}

fn sound_bounds(pcm: &[i16]) -> Option<(usize, usize)> {
    let peak = pcm.iter().map(|s| i32::from(*s).abs()).max().unwrap_or(0);
    if peak == 0 {
        return None;
    }
    let threshold = TRIM_PEAK_RATIO * f64::from(peak);
    let loud = |s: &i16| f64::from(i32::from(*s).abs()) > threshold;
    Some((pcm.iter().position(loud)?, pcm.iter().rposition(loud)?))
}

/// Apply Contracts v2.0 mastering (silence trim, integrated loudness normalization with
/// true-peak safety limiting, and raised-cosine fade-in/out) to mono PCM16 audio.
///
/// If `preserve_tail_ms` is `Some(ms)`, trailing silence is kept/padded up to `ms`
/// (e.g., to preserve sentence-end cadence) rather than cut down to `trim_ms`.
///
/// Returns `(mastered_pcm, final_loudness_lufs)` where `final_loudness_lufs` is measured
/// on the exact output samples and clamped to `[-70.0, 0.0]`.
pub fn master_pcm(
    pcm: &[i16],
    sample_rate: u32,
    opts: &MasteringOptions,
    preserve_tail_ms: Option<u64>,
) -> (Vec<i16>, f64) {
    if pcm.is_empty() || sample_rate == 0 {
        return (pcm.to_vec(), MIN_LUFS);
    }

    // 1. Optional silence trimming around detected speech bounds.
    let mut work: Vec<i16> = if let Some(trim_ms) = opts.trim_ms {
        if let Some((first, last)) = sound_bounds(pcm) {
            let lead = frames_in(sample_rate, trim_ms);
            let tail = frames_in(sample_rate, preserve_tail_ms.unwrap_or(trim_ms));
            let start = first.saturating_sub(lead);
            let desired_end = last + 1 + tail;
            let mut slice = pcm[start..desired_end.min(pcm.len())].to_vec();
            if preserve_tail_ms.is_some() && desired_end > pcm.len() {
                slice.resize(desired_end - start, 0);
            }
            slice
        } else {
            pcm.to_vec()
        }
    } else {
        pcm.to_vec()
    };

    if work.is_empty() {
        return (work, MIN_LUFS);
    }

    // 2. Loudness normalization toward target_lufs with smooth peak limiting.
    if let Some(target_lufs) = opts.target_lufs {
        let current = measure_lufs(&work, sample_rate);
        if current > MIN_LUFS + 0.5 {
            let gain = 10.0_f64
                .powf((target_lufs - current) / 20.0)
                .clamp(0.01, MAX_GAIN_LINEAR);
            for sample in &mut work {
                let scaled = soft_limit((f64::from(*sample) / 32768.0) * gain);
                *sample = (scaled * 32767.0).round().clamp(-32767.0, 32767.0) as i16;
            }
        }
    }

    // 3. Raised-cosine boundary fades to prevent splice clicks.
    let fade_ms = opts.fade_ms.unwrap_or(0);
    if fade_ms > 0 && work.len() >= 2 {
        let fade_frames = frames_in(sample_rate, fade_ms).min(work.len() / 2);
        if fade_frames > 0 {
            let len = work.len();
            for i in 0..fade_frames {
                let w = 0.5 * (1.0 - (PI * i as f64 / fade_frames as f64).cos());
                work[i] = (f64::from(work[i]) * w).round() as i16;
                work[len - 1 - i] = (f64::from(work[len - 1 - i]) * w).round() as i16;
            }
        }
    }

    let final_lufs = measure_lufs(&work, sample_rate);
    (work, final_lufs)
}

/// Default mastering configuration for speech synthesis takes.
pub fn default_speech_mastering() -> MasteringOptions {
    MasteringOptions {
        target_lufs: Some(DEFAULT_TARGET_LUFS),
        trim_ms: None,
        fade_ms: Some(DEFAULT_FADE_MS),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine_pcm(freq_hz: f64, sample_rate: u32, seconds: f64, amplitude: f64) -> Vec<i16> {
        let n = (f64::from(sample_rate) * seconds).round() as usize;
        (0..n)
            .map(|i| {
                let t = i as f64 / f64::from(sample_rate);
                ((2.0 * PI * freq_hz * t).sin() * amplitude * 32767.0).round() as i16
            })
            .collect()
    }

    #[test]
    fn k_weighting_48khz_matches_itu_bs1770_4_table() {
        let (s1, s2) = k_weighting_filters(48_000);
        // ITU-R BS.1770-4 Tables 1 & 2 exact reference coefficients at 48 kHz:
        assert!((s1.b0 - 1.535_124_859_586_97).abs() < 1e-6, "b0={}", s1.b0);
        assert!((s1.b1 - -2.691_696_189_406_38).abs() < 1e-6, "b1={}", s1.b1);
        assert!((s1.b2 - 1.198_392_810_852_85).abs() < 1e-6, "b2={}", s1.b2);
        assert!((s1.a1 - -1.690_659_293_182_41).abs() < 1e-6, "a1={}", s1.a1);
        assert!((s1.a2 - 0.732_480_774_215_85).abs() < 1e-6, "a2={}", s1.a2);

        assert!((s2.a1 - -1.990_047_454_833_98).abs() < 1e-6, "a1={}", s2.a1);
        assert!((s2.a2 - 0.990_072_250_366_21).abs() < 1e-6, "a2={}", s2.a2);
    }

    #[test]
    fn full_scale_1khz_sine_reads_near_minus_3_lufs() {
        // A 0 dBFS 1 kHz sine has RMS -3.01 dBFS and ~0 dB K-weighting gain => ~ -3.01 LUFS.
        for rate in [22_050, 44_100, 48_000] {
            let pcm = sine_pcm(997.0, rate, 1.0, 1.0);
            let lufs = measure_lufs(&pcm, rate);
            assert!(
                (-4.0..-2.0).contains(&lufs),
                "rate={rate} lufs={lufs} expected ~ -3.0"
            );
        }
    }

    #[test]
    fn mastering_hits_target_lufs_without_clipping_and_applies_trim_and_fades() {
        let rate = 44_100;
        let mut raw = vec![0i16; rate as usize / 2]; // 500 ms silence lead
        raw.extend(sine_pcm(440.0, rate, 1.0, 0.08)); // quiet tone (~ -25 LUFS)
        raw.extend(vec![0i16; rate as usize / 2]); // 500 ms silence tail

        let opts = MasteringOptions {
            target_lufs: Some(-16.0),
            trim_ms: Some(25),
            fade_ms: Some(5),
        };
        let (mastered, final_lufs) = master_pcm(&raw, rate, &opts, None);

        // Trimmed to ~1.05s instead of 2.0s.
        assert!(mastered.len() < (rate as usize) * 12 / 10);
        assert!(mastered.len() > rate as usize);
        // Normalized close to -16 LUFS.
        assert!(
            (final_lufs - -16.0).abs() < 0.8,
            "final_lufs={final_lufs} expected ~ -16.0"
        );
        // Soft limiter prevents any full-scale clipping.
        let peak = mastered.iter().map(|s| i32::from(*s).abs()).max().unwrap();
        assert!(peak <= (PEAK_CEILING * 32768.0).ceil() as i32);
        // Fade-in starts at 0 and fade-out ends at 0.
        assert_eq!(mastered[0], 0);
        assert_eq!(*mastered.last().unwrap(), 0);
    }

    #[test]
    fn silence_returns_min_lufs_and_survives_mastering() {
        let silent = vec![0i16; 8000];
        let (out, lufs) = master_pcm(&silent, 16_000, &default_speech_mastering(), None);
        assert_eq!(out.len(), 8000);
        assert_eq!(lufs, MIN_LUFS);
    }
}
