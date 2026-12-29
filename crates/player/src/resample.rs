//! Приведение к стерео и смена частоты: оконный sinc с таблицей фаз.

const TAPS: usize = 32;
const PHASES: usize = 256;
/// Положение во входе в долях 2^-32 кадра.
const ONE: u64 = 1 << 32;

/// Любое число каналов в стерео, дописывает в `out`.
pub(crate) fn to_stereo(input: &[f32], channels: usize, out: &mut Vec<f32>) {
    match channels {
        0 => {}
        1 => out.extend(input.iter().flat_map(|&s| [s, s])),
        2 => out.extend_from_slice(input),
        _ => {
            // Порядок FL, FR, FC, LFE, задние: центр и задние подмешиваем тише.
            const K: f32 = std::f32::consts::FRAC_1_SQRT_2;
            for f in input.chunks_exact(channels) {
                let center = if channels == 4 { 0.0 } else { f[2] * K };
                let back = match channels {
                    3 => [0.0; 2],
                    4 => [f[2] * K, f[3] * K],
                    5 => [f[3] * K, f[4] * K],
                    _ => [f[4] * K, f[5] * K],
                };
                let scale = 1.0 / (1.0 + 2.0 * K);
                out.extend([(f[0] + center + back[0]) * scale, (f[1] + center + back[1]) * scale]);
            }
        }
    }
}

/// Потоковый передискретизатор стерео.
pub(crate) struct Resampler {
    step: u64,
    /// Пусто, если частоты равны.
    table: Vec<f32>,
    input: Vec<f32>,
    position: u64,
}

impl Resampler {
    pub fn new(from: u32, to: u32) -> Self {
        let step = (u64::from(from) << 32) / u64::from(to.max(1));
        if from == to {
            return Self { step, table: vec![], input: vec![], position: 0 };
        }
        let cutoff = (f64::from(to) / f64::from(from)).min(1.0) * 0.94;
        let mut table = Vec::with_capacity((PHASES + 1) * TAPS);
        for phase in 0..=PHASES {
            let frac = phase as f64 / PHASES as f64;
            let row: Vec<f64> = (0..TAPS)
                .map(|tap| {
                    let x = tap as f64 - (TAPS / 2 - 1) as f64 - frac;
                    let t = std::f64::consts::PI * x * cutoff;
                    let sinc = if t.abs() < 1e-9 { 1.0 } else { t.sin() / t };
                    // Окно Блэкмана.
                    let w = std::f64::consts::PI * x / (TAPS / 2) as f64;
                    sinc * (0.42 + 0.5 * w.cos() + 0.08 * (2.0 * w).cos())
                })
                .collect();
            let sum: f64 = row.iter().sum();
            table.extend(row.iter().map(|&c| (c / sum) as f32));
        }
        // Тишина слева, чтобы первый выходной кадр совпал с первым входным.
        Self { step, table, input: vec![0.0; (TAPS / 2 - 1) * 2], position: 0 }
    }

    pub fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        if self.table.is_empty() {
            out.extend_from_slice(input);
            return;
        }
        self.input.extend_from_slice(input);
        let frames = self.input.len() / 2;
        loop {
            let index = (self.position / ONE) as usize;
            if index + TAPS > frames {
                break;
            }
            let phase = (self.position % ONE) as f32 / ONE as f32 * PHASES as f32;
            let row = (phase as usize).min(PHASES - 1);
            let mix = phase - row as f32;
            let (a, b) = self.table[row * TAPS..(row + 2) * TAPS].split_at(TAPS);
            let (mut l, mut r) = (0.0, 0.0);
            for ((frame, &a), &b) in self.input[index * 2..(index + TAPS) * 2].as_chunks::<2>().0.iter().zip(a).zip(b) {
                let c = a + (b - a) * mix;
                l += frame[0] * c;
                r += frame[1] * c;
            }
            out.extend([l, r]);
            self.position += self.step;
        }
        let used = ((self.position / ONE) as usize).min(frames);
        self.input.drain(..used * 2);
        self.position -= used as u64 * ONE;
    }

    /// Выдать остаток в конце трека.
    pub fn flush(&mut self, out: &mut Vec<f32>) {
        if !self.table.is_empty() {
            self.process(&[0.0; TAPS], out);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_length_and_tone() {
        let tone = |rate: f32, n: usize| (n as f32 / rate * 1000.0 * std::f32::consts::TAU).sin();
        let input: Vec<f32> = (0..44_100).flat_map(|n| [tone(44_100.0, n); 2]).collect();
        let mut r = Resampler::new(44_100, 48_000);
        let mut out = vec![];
        for chunk in input.chunks(2048) {
            r.process(chunk, &mut out);
        }
        r.flush(&mut out);
        assert!((out.len() as i64 / 2 - 48_000).abs() < 40, "{}", out.len() / 2);
        let error = out.chunks(2).take(47_900).enumerate().skip(100).map(|(n, f)| (f[0] - tone(48_000.0, n)).abs()).fold(0.0, f32::max);
        assert!(error < 0.01, "{error}");
    }

    #[test]
    fn mixes_channels() {
        let mut out = vec![];
        to_stereo(&[0.5], 1, &mut out);
        assert_eq!(out, [0.5, 0.5]);
        out.clear();
        to_stereo(&[1.0, 1.0, 1.0, 1.0, 1.0, 1.0], 6, &mut out);
        assert!(out.iter().all(|&s| (s - 1.0).abs() < 1e-6));
    }
}
