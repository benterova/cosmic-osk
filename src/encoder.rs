// SPDX-License-Identifier: GPL-3.0-only

//! A small neural network that tells which letters a finger meant on its way over the keys.
//!
//! It was trained by others with recordings of real fingers, see `res/words/README.md`. It looks at
//! 64 points at equal times and gives, for each two of them, how likely each letter is, and how
//! likely no new letter. [`crate::swipe`] finds the word in that.
//!
//! The network has never seen this keyboard: it describes a pattern over the plane, and the
//! letters are read from it at the places of their keys. So the same weights fit any layout.
//!
//! The weights stay in the file of the program until they are needed.

use std::f32::consts::{PI, TAU};

use crate::words::Place;

/// Points that the network looks at
pub const POINTS: usize = 64;
/// Steps for which it tells the letters
pub const STEPS: usize = POINTS / 2;
pub const LETTERS: usize = 26;
/// Points in a millisecond of the path that is made even first
const RATE: f32 = 60.0 / 1000.0;

const FEATURES: usize = 8;
const WIDTH: usize = 128;
const HIDDEN: usize = 256;
const SQUEEZED: usize = 32;
const WAVES: usize = 8;
const KERNEL: usize = 7;
const STEM: usize = 5;
/// How far apart the points are that each block compares
const DILATIONS: [usize; 5] = [1, 2, 3, 5, 8];
/// Outputs that are computed together
const STRIP: usize = 8;

#[repr(C, align(16))]
pub struct Aligned<T: ?Sized>(pub T);

static WEIGHTS: &Aligned<[u8]> = &Aligned(*include_bytes!("../res/words/swipe.net"));

/// Takes one part of the weights after the other
struct Reader(&'static [f32]);

impl Reader {
    fn new() -> Self {
        #[cfg(target_endian = "big")]
        compile_error!("the weights are little endian");
        // SAFETY: every pattern of bits is a number
        let (before, weights, after) = unsafe { WEIGHTS.0.align_to::<f32>() };
        assert!(before.is_empty() && after.is_empty());
        Self(weights)
    }

    fn take(&mut self, count: usize) -> &'static [f32] {
        let (part, rest) = self.0.split_at(count);
        self.0 = rest;
        part
    }

    fn dense(&mut self, inputs: usize, outputs: usize) -> Dense {
        Dense {
            weights: self.take(inputs * outputs),
            bias: self.take(outputs),
        }
    }
}

pub fn add_product(sum: f32, a: f32, b: f32) -> f32 {
    // Elsewhere this would be a function call
    if cfg!(target_arch = "aarch64") {
        a.mul_add(b, sum)
    } else {
        sum + a * b
    }
}

/// e to the power of x, close enough and without a function call
fn exp(x: f32) -> f32 {
    let x = x.clamp(-87.0, 87.0) * std::f32::consts::LOG2_E;
    let whole = (x + 127.5) as i32 - 127;
    let part = (x - whole as f32) * std::f32::consts::LN_2;
    let terms = 1.0
        + part
            * (1.0
                + part * (0.5 + part * (1.0 / 6.0 + part * (1.0 / 24.0 + part * (1.0 / 120.0)))));
    terms * f32::from_bits(((whole + 127) as u32) << 23)
}

pub fn sigmoid(x: f32) -> f32 {
    1.0 / (1.0 + exp(-x))
}

/// A matrix that is multiplied by each point
struct Dense {
    weights: &'static [f32],
    bias: &'static [f32],
}

impl Dense {
    fn apply(&self, input: &[f32], output: &mut [f32]) {
        let outputs = self.bias.len();
        let inputs = self.weights.len() / outputs;
        // Several points at once, because reading the weights takes longest
        const ROWS: usize = 4;
        let strips = || {
            (self.weights.chunks_exact(inputs * STRIP))
                .zip(self.bias.chunks_exact(STRIP))
                .enumerate()
        };
        let mut rows = input.chunks_exact(inputs * ROWS);
        let mut outs = output.chunks_exact_mut(outputs * ROWS);
        for (input, output) in (&mut rows).zip(&mut outs) {
            let (a, rest) = input.split_at(inputs);
            let (b, rest) = rest.split_at(inputs);
            let (c, d) = rest.split_at(inputs);
            for (strip, (weights, bias)) in strips() {
                let mut sums = [[0.0; STRIP]; ROWS];
                sums.iter_mut().for_each(|sum| sum.copy_from_slice(bias));
                let columns = weights.chunks_exact(STRIP).zip(a).zip(b).zip(c).zip(d);
                for ((((weights, a), b), c), d) in columns {
                    for (sum, value) in sums.iter_mut().zip([a, b, c, d]) {
                        for (sum, weight) in sum.iter_mut().zip(weights) {
                            *sum = add_product(*sum, *weight, *value);
                        }
                    }
                }
                for (row, sum) in sums.iter().enumerate() {
                    output[row * outputs + strip * STRIP..][..STRIP].copy_from_slice(sum);
                }
            }
        }
        let rows = rows.remainder().chunks_exact(inputs);
        for (input, output) in rows.zip(outs.into_remainder().chunks_exact_mut(outputs)) {
            for (strip, (weights, bias)) in strips() {
                let sum = &mut output[strip * STRIP..][..STRIP];
                sum.copy_from_slice(bias);
                for (weights, value) in weights.chunks_exact(STRIP).zip(input) {
                    for (sum, weight) in sum.iter_mut().zip(weights) {
                        *sum = add_product(*sum, *weight, *value);
                    }
                }
            }
        }
    }
}

/// One of the layers that look at some points around each point
fn block(reader: &mut Reader, dilation: usize, points: &mut [f32]) {
    let near = reader.take(KERNEL * WIDTH);
    let near_bias = reader.take(WIDTH);
    let widen = reader.dense(WIDTH, 2 * HIDDEN);
    let (scale, shift) = (reader.take(HIDDEN), reader.take(HIDDEN));
    let narrow = reader.dense(HIDDEN, WIDTH);
    let (squeeze, excite) = (reader.dense(WIDTH, SQUEEZED), reader.dense(SQUEEZED, WIDTH));

    let mut mixed = [0.0; POINTS * WIDTH];
    for (at, sum) in mixed.chunks_exact_mut(WIDTH).enumerate() {
        sum.copy_from_slice(near_bias);
        for (n, weights) in near.chunks_exact(WIDTH).enumerate() {
            let Some(from) = (at + n * dilation).checked_sub(KERNEL / 2 * dilation) else {
                continue;
            };
            let Some(point) = points.get(from * WIDTH..(from + 1) * WIDTH) else {
                continue;
            };
            for ((sum, weight), value) in sum.iter_mut().zip(weights).zip(point) {
                *sum = add_product(*sum, *weight, *value);
            }
        }
    }

    let mut wide = [0.0; POINTS * 2 * HIDDEN];
    widen.apply(&mixed, &mut wide);
    let mut gated = [0.0; POINTS * HIDDEN];
    let mut norms = [0.0; HIDDEN];
    for (wide, gated) in (wide.chunks_exact(2 * HIDDEN)).zip(gated.chunks_exact_mut(HIDDEN)) {
        let (values, gates) = wide.split_at(HIDDEN);
        for ((out, value), gate) in gated.iter_mut().zip(values).zip(gates) {
            *out = value * sigmoid(*gate);
        }
        for (norm, value) in norms.iter_mut().zip(gated.iter()) {
            *norm = add_product(*norm, *value, *value);
        }
    }
    norms.iter_mut().for_each(|norm| *norm = norm.sqrt());
    let mean = norms.iter().sum::<f32>() / HIDDEN as f32 + 1e-6;
    for (norm, scale) in norms.iter_mut().zip(scale) {
        *norm = 1.0 + scale * *norm / mean;
    }
    for point in gated.chunks_exact_mut(HIDDEN) {
        for ((value, norm), shift) in point.iter_mut().zip(&norms).zip(shift) {
            *value = *value * norm + shift;
        }
    }

    narrow.apply(&gated, &mut mixed);
    let mut means = [0.0; WIDTH];
    for point in mixed.chunks_exact(WIDTH) {
        for (mean, value) in means.iter_mut().zip(point) {
            *mean += value / POINTS as f32;
        }
    }
    let mut squeezed = [0.0; SQUEEZED];
    squeeze.apply(&means, &mut squeezed);
    squeezed
        .iter_mut()
        .for_each(|value| *value = value.max(0.0));
    excite.apply(&squeezed, &mut means);
    means.iter_mut().for_each(|value| *value = sigmoid(*value));
    for (point, mixed) in (points.chunks_exact_mut(WIDTH)).zip(mixed.chunks_exact(WIDTH)) {
        for ((value, mixed), weight) in point.iter_mut().zip(mixed).zip(&means) {
            *value += mixed * weight;
        }
    }
}

/// Place, speed, acceleration and turning at each point
fn features(kernels: &[f32], path: &[Place; POINTS]) -> [f32; POINTS * FEATURES] {
    let mut features = [0.0; POINTS * FEATURES];
    let mut last = None;
    for (at, out) in features.chunks_exact_mut(FEATURES).enumerate() {
        for (n, kernel) in kernels.chunks_exact(KERNEL).enumerate() {
            for (k, weight) in kernel.iter().enumerate() {
                let (x, y) = path[(at + k).saturating_sub(KERNEL / 2).min(POINTS - 1)];
                out[2 * n] += weight * x;
                out[2 * n + 1] += weight * y;
            }
        }
        out[6] = (out[2].powi(2) + out[3].powi(2) + 1e-8).sqrt();
        let heading = out[3].atan2(out[2]);
        let turned = heading - last.replace(heading).unwrap_or(heading);
        out[7] = ((turned + PI).rem_euclid(TAU) - PI).clamp(-2.0, 2.0);
    }
    features
}

/// All of the weights
pub fn weights() -> &'static [u8] {
    &WEIGHTS.0
}

/// Read the weights from the disk before the first word needs them
pub fn warm() {
    read_ahead(&WEIGHTS.0);
}

pub fn read_ahead(data: &'static [u8]) {
    std::thread::spawn(move || {
        for page in data.chunks(4096) {
            std::hint::black_box(page[0]);
        }
    });
}

/// How likely each letter is at each step, and after them how likely it is that no letter follows
pub type Emissions = [[f32; LETTERS + 1]; STEPS];

/// Points at equal times, from a path with the milliseconds since its start
pub fn even(path: &[(Place, f32)]) -> Option<[Place; POINTS]> {
    let (first, last) = (path.first()?, path.last()?);
    let time = last.1 - first.1;
    if time <= 0.0 {
        return None;
    }
    // The recordings that the network was trained with had 60 points in a second
    let count = ((time * RATE) as usize + 1).max(2);
    let mut steps = Vec::with_capacity(count);
    let mut at = 0;
    for n in 0..count {
        let wanted = first.1 + time * n as f32 / (count - 1) as f32;
        while at + 2 < path.len() && path[at + 1].1 < wanted {
            at += 1;
        }
        let ((from, start), (to, end)) = (path[at], path[(at + 1).min(path.len() - 1)]);
        let part = if end > start {
            ((wanted - start) / (end - start)).clamp(0.0, 1.0)
        } else {
            1.0
        };
        steps.push(between(from, to, part));
    }
    Some(std::array::from_fn(|n| {
        let at = n as f32 * (count - 1) as f32 / (POINTS - 1) as f32;
        let whole = (at as usize).min(count - 2);
        between(steps[whole], steps[whole + 1], at - whole as f32)
    }))
}

fn between(from: Place, to: Place, part: f32) -> Place {
    (
        from.0 + part * (to.0 - from.0),
        from.1 + part * (to.1 - from.1),
    )
}

/// `path` and `keys` are shares of the area that the letters cover. A letter without a key is
/// never told.
pub fn read(path: &[Place; POINTS], keys: &[Option<Place>; LETTERS]) -> Box<Emissions> {
    let mut reader = Reader::new();
    let features = features(reader.take(3 * KERNEL), path);

    // Each point with the two before and after it. The weights go through the points first.
    let mut around = [0.0; POINTS * FEATURES * STEM];
    for (at, out) in around.chunks_exact_mut(FEATURES * STEM).enumerate() {
        for n in 0..STEM {
            let Some(from) = (at + n).checked_sub(STEM / 2).filter(|from| *from < POINTS) else {
                continue;
            };
            for feature in 0..FEATURES {
                out[feature * STEM + n] = features[from * FEATURES + feature];
            }
        }
    }
    let mut points = [0.0; POINTS * WIDTH];
    (reader.dense(FEATURES * STEM, WIDTH)).apply(&around, &mut points);
    for dilation in DILATIONS {
        block(&mut reader, dilation, &mut points);
    }

    let mut steps = [0.0; STEPS * HIDDEN];
    reader.dense(2 * WIDTH, HIDDEN).apply(&points, &mut steps);
    let mut waves = [0.0; STEPS * WAVES * WAVES];
    (reader.dense(HIDDEN, WAVES * WAVES)).apply(&steps, &mut waves);
    let (gate, gate_bias) = (reader.take(HIDDEN), reader.take(1)[0]);

    let patterns = keys.map(|key| {
        key.map(|(x, y)| {
            std::array::from_fn::<f32, { WAVES * WAVES }, _>(|n| {
                (PI * x * (n / WAVES) as f32).cos() * (PI * y * (n % WAVES) as f32).cos()
            })
        })
    });
    let mut emissions = Box::new([[0.0; LETTERS + 1]; STEPS]);
    let steps = steps
        .chunks_exact(HIDDEN)
        .zip(waves.chunks_exact(WAVES * WAVES));
    for (out, (step, waves)) in emissions.iter_mut().zip(steps) {
        let product = |a: &[f32], b: &[f32]| a.iter().zip(b).map(|(a, b)| a * b).sum::<f32>();
        let scores = (patterns.each_ref())
            .map(|pattern| (pattern.as_ref()).map(|pattern| product(waves, pattern)));
        let most =
            (scores.iter().flatten()).fold(f32::NEG_INFINITY, |most, score| most.max(*score));
        let shares = scores.map(|score| score.map_or(0.0, |score| (score - most).exp()));
        let sum: f32 = shares.iter().sum();
        let letter = sigmoid(product(step, gate) + gate_bias);
        for (out, share) in out.iter_mut().zip(shares) {
            *out = letter * share / sum.max(f32::MIN_POSITIVE);
        }
        out[LETTERS] = 1.0 - letter;
    }
    emissions
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The numbers come from the program that the network was trained with
    #[test]
    fn it_computes_the_same_as_the_original() {
        let data = include_bytes!("../res/words/test/swipe-reference.bin");
        let mut numbers = data[8..]
            .chunks_exact(4)
            .map(|bytes| <[u8; 4]>::try_from(bytes).unwrap());
        let mut part = || -> Vec<f32> {
            let count = i32::from_le_bytes(numbers.next().unwrap());
            (0..count)
                .map(|_| f32::from_le_bytes(numbers.next().unwrap()))
                .collect()
        };
        let (path, keys, _, expected) = (part(), part(), part(), part());
        let path = std::array::from_fn(|n| (path[n], path[POINTS + n]));
        let keys = std::array::from_fn(|n| Some((keys[2 * n], keys[2 * n + 1])));
        let found = read(&path, &keys);
        for (found, expected) in found.iter().flatten().zip(expected) {
            assert!(
                (found.ln() - expected).abs() < 2e-3,
                "{} {expected}",
                found.ln()
            );
        }
    }

    #[test]
    fn points_are_at_equal_times() {
        let path = [((0.0, 0.0), 0.0), ((1.0, 0.0), 100.0), ((1.0, 1.0), 400.0)];
        let even = even(&path).unwrap();
        assert_eq!(even[0], (0.0, 0.0));
        assert_eq!(even[POINTS - 1], (1.0, 1.0));
        assert!((even[POINTS / 2].1 - 0.34).abs() < 0.03);
        assert!(super::even(&path[..1]).is_none());
    }
}
