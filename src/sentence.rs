// SPDX-License-Identifier: GPL-3.0-only

//! A small neural network that tells how likely each word follows the words before it.
//!
//! It was trained by others on web pages and short sentences, see `res/words/README.md`, and knows
//! about 23,800 words without their apostrophes. The pairs of words in [`crate::spell`] know the
//! rest. Its weights stay in the file of the program until they are needed.

use crate::{
    encoder::{Aligned, add_product, read_ahead, sigmoid},
    spell::Dictionary,
};

const VECTOR: usize = 128;
const CELLS: usize = 1024;
const START: usize = 1;
/// Words that are read at most
const MOST: usize = 8;

static ENGLISH: &Aligned<[u8]> = &Aligned(*include_bytes!("../res/words/en.context"));

/// Rows of small numbers, and what each output has to be multiplied by
struct Matrix {
    rows: &'static [i8],
    scales: &'static [f32],
}

impl Matrix {
    /// Add the product with a vector to `sums`, before they are multiplied
    fn add(&self, vector: &[f32], sums: &mut [f32]) {
        for (row, value) in self.rows.chunks_exact(sums.len()).zip(vector) {
            for (sum, weight) in sums.iter_mut().zip(row) {
                *sum = add_product(*sum, f32::from(*weight), *value);
            }
        }
    }
}

struct Model {
    tokens: &'static [u16],
    vectors: Matrix,
    vector_bias: &'static [f32],
    word: Matrix,
    state: Matrix,
    bias: &'static [f32],
    output: Matrix,
}

/// Takes one part of the file after the other
struct Reader(&'static [u8]);

impl Reader {
    fn take<T>(&mut self, count: usize) -> &'static [T] {
        let size = count * size_of::<T>();
        let part = &self.0[..size];
        self.0 = &self.0[size.next_multiple_of(4)..];
        // SAFETY: only used for numbers, for which every pattern of bits is valid
        let (before, numbers, after) = unsafe { part.align_to::<T>() };
        assert!(before.is_empty() && after.is_empty());
        numbers
    }

    fn matrix(&mut self, inputs: usize, outputs: usize) -> Matrix {
        Matrix {
            rows: self.take(inputs * outputs),
            scales: self.take(outputs),
        }
    }
}

impl Model {
    fn load(words: usize) -> Self {
        let mut reader = Reader(&ENGLISH.0);
        let tokens = reader.take(words);
        let rest = VECTOR * 4 * CELLS * 2 + 3 * 4 * 4 * CELLS + CELLS * VECTOR + 4 * VECTOR;
        let count = (reader.0.len() - rest) / (VECTOR + 8);
        Self {
            tokens,
            // Here each row is multiplied, and not each output
            vectors: Matrix {
                rows: reader.take(count * VECTOR),
                scales: reader.take(count),
            },
            vector_bias: reader.take(count),
            word: reader.matrix(VECTOR, 4 * CELLS),
            state: reader.matrix(VECTOR, 4 * CELLS),
            bias: reader.take(4 * CELLS),
            output: reader.matrix(CELLS, VECTOR),
        }
    }

    fn vector(&self, token: usize) -> impl Iterator<Item = f32> {
        let scale = self.vectors.scales[token];
        (self.vectors.rows[token * VECTOR..][..VECTOR].iter())
            .map(move |value| f32::from(*value) * scale)
    }

    fn read(&self, tokens: impl Iterator<Item = usize>) -> [f32; VECTOR] {
        let mut state = [0.0; VECTOR];
        let mut cells = [0.0; CELLS];
        for token in tokens {
            let mut vector = [0.0; VECTOR];
            (vector.iter_mut().zip(self.vector(token))).for_each(|(to, from)| *to = from);
            let (mut gates, mut more) = ([0.0; 4 * CELLS], [0.0; 4 * CELLS]);
            self.word.add(&vector, &mut gates);
            self.state.add(&state, &mut more);
            for n in 0..4 * CELLS {
                gates[n] =
                    gates[n] * self.word.scales[n] + more[n] * self.state.scales[n] + self.bias[n];
            }
            let (input, rest) = gates.split_at(CELLS);
            let (forget, rest) = rest.split_at(CELLS);
            let (new, output) = rest.split_at(CELLS);
            let mut shown = [0.0; CELLS];
            for n in 0..CELLS {
                cells[n] = sigmoid(forget[n]) * cells[n] + sigmoid(input[n]) * tanh(new[n]);
                shown[n] = sigmoid(output[n]) * tanh(cells[n]);
            }
            state = [0.0; VECTOR];
            self.output.add(&shown, &mut state);
            (state.iter_mut().zip(self.output.scales)).for_each(|(value, scale)| *value *= scale);
        }
        state
    }
}

fn tanh(x: f32) -> f32 {
    2.0 * sigmoid(2.0 * x) - 1.0
}

/// Read the weights from the disk before the first word needs them
pub fn warm() {
    read_ahead(&ENGLISH.0);
}

/// How likely words are after a text
pub struct Sentence {
    tokens: &'static [u16],
    /// The logarithm of the probability of each token
    likely: Vec<f32>,
}

impl Sentence {
    /// `text` is what comes before the word
    pub fn new(words: &Dictionary, text: &str) -> Self {
        let model = Model::load(words.count());
        let sentence = (text.rsplit(['.', '!', '?', ';', ':', '\n']).next()).unwrap_or_default();
        let mut tokens: Vec<usize> = (sentence.split_whitespace().rev())
            .map(|word| word.trim_matches(|c: char| !c.is_alphabetic()))
            .filter(|word| !word.is_empty())
            .take(MOST)
            .map(|word| (words.number(word)).map_or(0, |word| usize::from(model.tokens[word])))
            .collect();
        tokens.push(START);
        let state = model.read(tokens.into_iter().rev());

        let mut likely = Vec::with_capacity(model.vector_bias.len());
        for (row, (scale, bias)) in (model.vectors.rows.chunks_exact(VECTOR))
            .zip(model.vectors.scales.iter().zip(model.vector_bias))
        {
            // In parts, so that several are added at once
            let mut sums = [0.0; 8];
            for (row, state) in row.chunks_exact(8).zip(state.chunks_exact(8)) {
                for ((sum, weight), value) in sums.iter_mut().zip(row).zip(state) {
                    *sum = add_product(*sum, f32::from(*weight), *value);
                }
            }
            likely.push(sums.iter().sum::<f32>() * scale + bias);
        }
        let most = likely.iter().copied().fold(f32::NEG_INFINITY, f32::max);
        let all = likely.iter().map(|value| (value - most).exp()).sum::<f32>();
        let all = most + all.ln();
        likely.iter_mut().for_each(|value| *value -= all);
        Self {
            tokens: model.tokens,
            likely,
        }
    }

    /// What the network calls a word, if it knows it. Words that differ only in an apostrophe have
    /// the same name.
    pub fn token(&self, word: usize) -> Option<usize> {
        Some(usize::from(self.tokens[word])).filter(|token| *token != 0)
    }

    /// The negative logarithm of the probability that a word follows
    pub fn cost(&self, token: usize) -> f32 {
        -self.likely[token]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_tells_what_follows() {
        let words = Dictionary::load("English (US)").unwrap();
        let cost = |text: &str, word: &str| {
            let word = words.number(word).unwrap();
            let sentence = Sentence::new(&words, text);
            sentence.cost(sentence.token(word).unwrap())
        };
        // The example of the author, "i would like to": thank, know, see
        let after: Vec<f32> = ["thank", "know", "see", "the", "of"]
            .iter()
            .map(|word| cost("I would like to", word))
            .collect();
        assert!(after.is_sorted(), "{after:?}");
        assert!(cost("I", "am") < cost("I", "an"));
        // Only the last sentence counts
        assert_eq!(cost("Who are you? I", "am"), cost("I", "am"));
    }
}
