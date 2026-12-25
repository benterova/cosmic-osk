// SPDX-License-Identifier: GPL-3.0-only

//! Finds the words that a finger may have traced over the letters without lifting.
//!
//! This follows SHARK2 (Kristensson and Zhai, 2004): the path of the finger is compared with the
//! path through the middle of the letters of each word, and frequent words are preferred. Words
//! that begin or end elsewhere are left out first. The rest is ranked by a simple distance, and
//! the best of them by how well every letter was hit and how closely the finger kept to the path.
//!
//! The words are part of the program. Nothing that is typed is remembered here.

use std::cmp::Ordering;

/// A place on the keyboard. The unit does not matter.
pub type Place = (f32, f32);

const ENGLISH: &str = include_str!("../res/words/en.txt");

/// Points in which paths are compared
const POINTS: usize = 32;
/// Points of the finger's path among which the letters are searched
const FINE: usize = 64;
/// How far the first and the last letter may be from the ends of the path, in keys
const REACH: f32 = 1.4;
/// Words that are compared closely
const SHORTLIST: usize = 120;
/// How far points may be apart in the order of two paths that are compared
const BAND: usize = 6;

/// How much the parts of the comparison count
#[derive(Clone, Copy, Debug)]
pub struct Weights {
    /// Squared distance of each letter from the path, in keys
    pub letters: f32,
    /// The same for the first and the last letter, on which a finger aims best
    pub ends: f32,
    /// Squared distance of the paths, for each key that the finger passed
    pub path: f32,
    /// Squared difference of the lengths, for each letter. Going back to a letter and forth, as
    /// in "there", hardly changes the distance from "the".
    pub length: f32,
    /// For each step in the list's logarithmic frequency
    pub frequency: f32,
}

pub const WEIGHTS: Weights = Weights {
    letters: 1.0,
    ends: 3.0,
    path: 2.5,
    length: 3.0,
    frequency: 0.07,
};

struct Entry {
    start: u32,
    len: u8,
    last: u8,
    frequency: u8,
}

/// The words of a language, by their first letter
pub struct Words {
    text: &'static str,
    entries: [Vec<Entry>; 26],
}

/// The middle of the keys with the letters a to z
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Keys {
    places: [Option<Place>; 26],
    /// Size of a key
    unit: f32,
}

impl Keys {
    pub fn new(letters: impl IntoIterator<Item = (char, Place)>, size: (f32, f32)) -> Self {
        let mut places = [None; 26];
        for (letter, place) in letters {
            if let Some(index) = letter_index(letter) {
                places[index].get_or_insert(place);
            }
        }
        Self {
            places,
            unit: (size.0 * size.1).sqrt().max(1.0),
        }
    }

    /// The middle of a key by its place in the alphabet, in keys
    pub fn place(&self, letter: usize) -> Option<Place> {
        Some(self.scaled((*self.places.get(letter)?)?))
    }

    /// A place in keys
    pub fn scaled(&self, (x, y): Place) -> Place {
        (x / self.unit, y / self.unit)
    }
}

/// A word that fits a path. A lower cost is better.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Match {
    pub word: &'static str,
    pub cost: f32,
    /// Mean distance between the letters and the path, in keys
    pub distance: f32,
}

fn letter_index(letter: char) -> Option<usize> {
    let letter = letter.to_ascii_lowercase();
    letter
        .is_ascii_lowercase()
        .then(|| usize::from(letter as u8 - b'a'))
}

fn squared(a: Place, b: Place) -> f32 {
    (a.0 - b.0).powi(2) + (a.1 - b.1).powi(2)
}

fn length(path: &[Place]) -> f32 {
    path.windows(2)
        .map(|pair| squared(pair[0], pair[1]).sqrt())
        .sum()
}

/// Points at equal distances along a path
fn resample<const N: usize>(path: &[Place], length: f32) -> [Place; N] {
    let mut points = [path[0]; N];
    let step = length / (N - 1) as f32;
    let mut index = 0;
    let mut passed = 0.0;
    let mut segment = 0.0;
    for (n, point) in points.iter_mut().enumerate() {
        let wanted = step * n as f32;
        while index + 1 < path.len() {
            segment = squared(path[index], path[index + 1]).sqrt();
            if passed + segment >= wanted {
                break;
            }
            passed += segment;
            index += 1;
        }
        *point = match path.get(index + 1) {
            Some(next) if segment > 0.0 => {
                let part = ((wanted - passed) / segment).clamp(0.0, 1.0);
                let from = path[index];
                (
                    from.0 + part * (next.0 - from.0),
                    from.1 + part * (next.1 - from.1),
                )
            }
            _ => path[index.min(path.len() - 1)],
        };
    }
    points
}

/// Mean squared distance of two paths whose points may run ahead of each other a little
fn elastic_distance(a: &[Place; POINTS], b: &[Place; POINTS]) -> f32 {
    let mut last = [f32::INFINITY; POINTS + 1];
    last[0] = 0.0;
    for (i, point) in a.iter().enumerate() {
        let mut row = [f32::INFINITY; POINTS + 1];
        for j in i.saturating_sub(BAND)..(i + BAND + 1).min(POINTS) {
            let before = last[j].min(last[j + 1]).min(row[j]);
            row[j + 1] = before + squared(*point, b[j]);
        }
        last = row;
    }
    last[POINTS] / POINTS as f32
}

/// Squared distances of the letters between the ends from the path, which passes them in order.
/// Returns their sum.
fn letter_distance(letters: &[Place], path: &[Place; FINE]) -> f32 {
    // Lowest sum up to each point of the path
    let mut sums = [0.0; FINE];
    for letter in letters {
        let mut best = f32::INFINITY;
        for (sum, point) in sums.iter_mut().zip(path) {
            best = best.min(*sum + squared(*letter, *point));
            *sum = best;
        }
    }
    sums[FINE - 1]
}

impl Words {
    /// The words of the language that the name of an xkb layout tells
    pub fn has_language(layout: &str) -> bool {
        layout.starts_with("English")
    }

    pub fn load(layout: &str) -> Option<Self> {
        Self::has_language(layout).then(|| Self::parse(ENGLISH))
    }

    fn parse(text: &'static str) -> Self {
        let mut entries: [Vec<Entry>; 26] = Default::default();
        let mut frequency = 0;
        let mut start = 0;
        for line in text.split('\n') {
            let at = start;
            start += line.len() + 1;
            if let Some(number) = line.strip_prefix('=') {
                frequency = number.parse().unwrap_or_default();
                continue;
            }
            let mut letters = line.chars().filter_map(letter_index);
            let (Some(first), false) = (letters.next(), line.starts_with('#')) else {
                continue;
            };
            let last = letters.next_back().unwrap_or(first);
            if let (Ok(start), Ok(len)) = (u32::try_from(at), u8::try_from(line.len())) {
                entries[first].push(Entry {
                    start,
                    len,
                    last: last as u8,
                    frequency,
                });
            }
        }
        for entries in &mut entries {
            entries.shrink_to_fit();
        }
        Self { text, entries }
    }

    fn word(&self, entry: &Entry) -> &'static str {
        &self.text[entry.start as usize..][..usize::from(entry.len)]
    }

    /// The words that fit a path best, at most `count`
    pub fn find(&self, path: &[Place], keys: &Keys, count: usize) -> Vec<Match> {
        self.find_with(path, keys, count, &WEIGHTS)
    }

    fn find_with(
        &self,
        path: &[Place],
        keys: &Keys,
        count: usize,
        weights: &Weights,
    ) -> Vec<Match> {
        let path: Vec<Place> = path
            .iter()
            .map(|(x, y)| (x / keys.unit, y / keys.unit))
            .collect();
        let (Some(&start), Some(&end)) = (path.first(), path.last()) else {
            return Vec::new();
        };
        let path_length = length(&path);
        let keys_passed = path_length + 1.0;
        let coarse: [Place; POINTS] = resample(&path, path_length);
        let fine: [Place; FINE] = resample(&path, path_length);

        let near = |to: Place| {
            let mut near = [None; 26];
            for (letter, distance) in near.iter_mut().enumerate() {
                *distance = keys
                    .place(letter)
                    .map(|place| squared(place, to))
                    .filter(|distance| *distance <= REACH * REACH);
            }
            near
        };
        let (starts, ends) = (near(start), near(end));

        let mut letters: Vec<Place> = Vec::with_capacity(32);
        // The places of a word's letters, without repeated ones
        let trace = |word: &str, letters: &mut Vec<Place>| -> Option<()> {
            letters.clear();
            for letter in word.chars().filter_map(letter_index) {
                let place = keys.place(letter)?;
                if letters.last() != Some(&place) {
                    letters.push(place);
                }
            }
            Some(())
        };

        let mut shortlist: Vec<(f32, &Entry)> = Vec::new();
        for (first, entries) in self.entries.iter().enumerate() {
            let Some(from_start) = starts[first] else {
                continue;
            };
            for entry in entries {
                let Some(from_end) = ends[usize::from(entry.last)] else {
                    continue;
                };
                if trace(self.word(entry), &mut letters).is_none() {
                    continue;
                }
                let word_length = length(&letters);
                // A finger cuts corners and overshoots, but not without limits
                if (path_length + 1.0) / (word_length + 1.0) > 2.0
                    || (word_length + 1.0) / (path_length + 1.0) > 1.7
                {
                    continue;
                }
                let points: [Place; POINTS] = resample(&letters, word_length);
                let apart = points
                    .iter()
                    .zip(&coarse)
                    .map(|(a, b)| squared(*a, *b))
                    .sum::<f32>()
                    / POINTS as f32;
                let cost = weights.path * apart * keys_passed * 0.5
                    + weights.ends * (from_start + from_end)
                    - weights.frequency * f32::from(entry.frequency);
                shortlist.push((cost, entry));
            }
        }
        let by_cost = |a: &(f32, &Entry), b: &(f32, &Entry)| a.0.total_cmp(&b.0);
        if shortlist.len() > SHORTLIST {
            shortlist.select_nth_unstable_by(SHORTLIST, by_cost);
            shortlist.truncate(SHORTLIST);
        }

        let mut matches: Vec<Match> = shortlist
            .into_iter()
            .filter_map(|(_, entry)| {
                let word = self.word(entry);
                trace(word, &mut letters)?;
                let word_length = length(&letters);
                let points: [Place; POINTS] = resample(&letters, word_length);
                let apart = elastic_distance(&coarse, &points);
                let middle = letters.get(1..letters.len() - 1).unwrap_or_default();
                let hits = letter_distance(middle, &fine);
                let at_ends = squared(letters[0], start) + squared(letters[letters.len() - 1], end);
                let count = letters.len() as f32;
                Some(Match {
                    word,
                    cost: weights.letters * hits
                        + weights.ends * at_ends
                        + weights.path * apart * keys_passed
                        + weights.length * (path_length - word_length).powi(2) / count
                        - weights.frequency * f32::from(entry.frequency),
                    distance: ((hits + at_ends) / count).sqrt().max(apart.sqrt()),
                })
            })
            .collect();
        matches.sort_by(|a, b| a.cost.partial_cmp(&b.cost).unwrap_or(Ordering::Equal));
        matches.truncate(count);
        matches
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::time::Instant;

    /// Repeatable random numbers
    pub struct Random(pub u64);

    impl Random {
        pub fn uniform(&mut self) -> f32 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 >> 40) as f32 / (1u64 << 24) as f32
        }

        pub fn normal(&mut self) -> f32 {
            let radius = (-2.0 * self.uniform().max(1e-7).ln()).sqrt();
            radius * (std::f32::consts::TAU * self.uniform()).cos()
        }
    }

    /// Keys of a US layout with this size, as the keyboard places them
    pub fn keys(size: (f32, f32)) -> Keys {
        let rows = [(0.0, "qwertyuiop"), (0.5, "asdfghjkl"), (1.5, "zxcvbnm")];
        let letters = rows.iter().enumerate().flat_map(|(row, (left, letters))| {
            letters.chars().enumerate().map(move |(column, letter)| {
                let x = (left + column as f32 + 0.5) * size.0;
                (letter, (x, (row as f32 + 0.5) * size.1))
            })
        });
        Keys::new(letters, size)
    }

    /// How an artificial finger misses
    #[derive(Clone, Copy)]
    pub struct Finger {
        /// Standard deviation around each letter, in keys
        miss: f32,
        /// How far it rounds corners, in keys
        round: f32,
    }

    pub const FINGERS: [(&str, Finger); 4] = [
        (
            "exact",
            Finger {
                miss: 0.0,
                round: 0.0,
            },
        ),
        (
            "careful",
            Finger {
                miss: 0.15,
                round: 0.2,
            },
        ),
        (
            "normal",
            Finger {
                miss: 0.25,
                round: 0.35,
            },
        ),
        (
            "sloppy",
            Finger {
                miss: 0.35,
                round: 0.5,
            },
        ),
    ];

    /// The path of a finger over a word: it aims beside each letter, the whole word is shifted,
    /// corners are rounded and slow, and a touch screen reports it 60 times a second
    pub fn finger_path(word: &str, keys: &Keys, finger: Finger, random: &mut Random) -> Vec<Place> {
        let shift = (
            random.normal() * finger.miss * 0.4,
            random.normal() * finger.miss * 0.4,
        );
        let mut aims: Vec<Place> = Vec::new();
        let mut last = None;
        for letter in word.chars().filter_map(letter_index) {
            if last.replace(letter) == Some(letter) {
                continue;
            }
            let (x, y) = keys.place(letter).unwrap();
            let miss = finger.miss;
            aims.push((
                x + shift.0 + random.normal() * miss,
                y + shift.1 + random.normal() * miss,
            ));
        }
        // Slow at the letters, fast between them
        let mut dense = vec![aims[0]];
        for pair in aims.windows(2) {
            let distance = squared(pair[0], pair[1]).sqrt();
            let frames = (4.0 + 5.0 * (distance + 1.0).log2()) as usize;
            for frame in 1..=frames {
                let t = frame as f32 / frames as f32;
                let eased = t * t * (3.0 - 2.0 * t);
                dense.push((
                    pair[0].0 + eased * (pair[1].0 - pair[0].0),
                    pair[0].1 + eased * (pair[1].1 - pair[0].1),
                ));
            }
        }
        // Each point becomes the mean of those around it, which cuts the corners
        let mut path = Vec::with_capacity(dense.len());
        for (index, point) in dense.iter().enumerate() {
            let around = index.min(dense.len() - 1 - index).min(6);
            let near: Vec<&Place> = dense[index - around..=index + around]
                .iter()
                .filter(|other| squared(**other, *point) <= finger.round * finger.round)
                .collect();
            let count = near.len().max(1) as f32;
            let mean = |axis: fn(&Place) -> f32| near.iter().map(|p| axis(p)).sum::<f32>() / count;
            let (x, y) = if near.is_empty() {
                *point
            } else {
                (mean(|p| p.0), mean(|p| p.1))
            };
            let tremor = 0.01;
            path.push((
                (x + random.normal() * tremor) * keys.unit,
                (y + random.normal() * tremor) * keys.unit,
            ));
        }
        path
    }

    /// Every `step`th word of the list from the `from`th on
    pub fn sample(from: usize, step: usize, count: usize) -> Vec<&'static str> {
        ENGLISH
            .lines()
            .filter(|line| !line.starts_with(['=', '#']) && line.len() > 1)
            .skip(from)
            .step_by(step)
            .take(count)
            .collect()
    }

    /// Shares of words that are found at once and among the first four and five
    fn accuracy(
        words: &Words,
        list: &[&str],
        size: (f32, f32),
        finger: Finger,
        seed: u64,
        weights: &Weights,
    ) -> [f32; 3] {
        let keys = keys(size);
        let mut random = Random(seed);
        let mut found = [0; 3];
        for word in list {
            let path = finger_path(word, &keys, finger, &mut random);
            let mut matches = words.find_with(&path, &keys, 5, weights);
            // The keyboard types nothing then
            if (matches.first()).is_some_and(|first| first.distance > crate::glide::FARTHEST) {
                matches.clear();
            }
            let place = matches.iter().position(|found| found.word == *word);
            for (count, limit) in found.iter_mut().zip([1, 4, 5]) {
                *count += usize::from(place.is_some_and(|place| place < limit));
            }
        }
        found.map(|count| 100.0 * count as f32 / list.len() as f32)
    }

    const LANDSCAPE: (f32, f32) = (127.0, 77.5);
    const PORTRAIT: (f32, f32) = (79.0, 77.5);

    /// Run with `--nocapture` for the numbers
    #[test]
    fn common_words_are_found() {
        let words = Words::load("English (US)").unwrap();
        for (name, from, step) in [("common", 1, 6), ("less common", 5000, 24)] {
            let list = sample(from, step, 400);
            for (view, size) in [("landscape", LANDSCAPE), ("portrait", PORTRAIT)] {
                for (hand, finger) in FINGERS {
                    let [first, four, five] =
                        accuracy(&words, &list, size, finger, 0x5eed_0002, &WEIGHTS);
                    println!(
                        "{name:<12} {view:<10} {hand:<8} top-1 {first:5.1} %  top-4 {four:5.1} %  top-5 {five:5.1} %"
                    );
                    if name == "common" && hand != "sloppy" {
                        assert!(four >= 85.0, "{view} {hand} {four}");
                    }
                }
            }
        }
    }

    #[test]
    fn a_word_takes_little_time() {
        let start = Instant::now();
        let words = Words::load("English (US)").unwrap();
        let load = start.elapsed();
        let count: usize = words.entries.iter().map(Vec::len).sum();
        let bytes = count * std::mem::size_of::<Entry>();
        let keys = keys(PORTRAIT);
        let mut random = Random(7);
        let list = sample(1, 6, 400);
        let paths: Vec<Vec<Place>> = list
            .iter()
            .map(|word| finger_path(word, &keys, FINGERS[2].1, &mut random))
            .collect();
        let mut times: Vec<_> = paths
            .iter()
            .map(|path| {
                let start = Instant::now();
                std::hint::black_box(words.find(path, &keys, 5));
                start.elapsed()
            })
            .collect();
        times.sort();
        println!(
            "{count} words, index {bytes} bytes, text {} bytes, load {load:?}, word median {:?}, 95 % {:?}, most {:?}",
            ENGLISH.len(),
            times[times.len() / 2],
            times[times.len() * 95 / 100],
            times[times.len() - 1],
        );
    }

    /// Prints the results of other weights, with other words and fingers than the accuracy test
    #[test]
    #[ignore = "only for choosing the weights"]
    fn weights() {
        let words = Words::load("English (US)").unwrap();
        let mut lists = sample(4, 6, 400);
        lists.extend(sample(5003, 24, 200));
        let mut results = Vec::new();
        for letters in [0.7, 1.5] {
            for length in [0.0, 1.0, 2.0, 3.5, 5.0] {
                for path in [2.0, 4.0, 6.0] {
                    for frequency in [0.05, 0.07, 0.09] {
                        let ends = 3.0;
                        let weights = Weights {
                            letters,
                            ends,
                            path,
                            length,
                            frequency,
                        };
                        let mut sum = 0.0;
                        for size in [LANDSCAPE, PORTRAIT] {
                            for (_, finger) in &FINGERS[1..] {
                                let [first, four, _] =
                                    accuracy(&words, &lists, size, *finger, 0xabc_0001, &weights);
                                sum += first + four;
                            }
                        }
                        results.push((sum / 12.0, weights));
                    }
                }
            }
        }
        results.sort_by(|a, b| b.0.total_cmp(&a.0));
        for (score, weights) in &results[..12] {
            println!("{score:.2} {weights:?}");
        }
    }

    /// The most frequent words must not hide each other, however the finger gets to them
    #[test]
    fn the_most_frequent_words_come_first() {
        let words = Words::load("English (US)").unwrap();
        for size in [LANDSCAPE, PORTRAIT] {
            let keys = keys(size);
            let mut random = Random(3);
            let list = sample(0, 1, 1000);
            let mut others = Vec::new();
            for word in &list {
                let path = finger_path(word, &keys, FINGERS[1].1, &mut random);
                let found = words.find(&path, &keys, 1);
                if found.first().is_none_or(|found| found.word != *word) {
                    others.push((*word, found.first().map(|found| found.word)));
                }
            }
            println!("{} of {}: {others:?}", others.len(), list.len());
            // Some have the same path, such as "of" and "off"
            assert!(others.len() <= 40);
            assert!(!others.iter().any(|(word, _)| *word == "there"));
        }
    }

    #[test]
    fn only_known_languages_and_keys_have_words() {
        assert!(Words::load("English (Dvorak)").is_some());
        assert!(Words::load("German").is_none());
        assert!(Words::load("Russian").is_none());
        let words = Words::load("English (US)").unwrap();
        // Paths without a place, without keys and beside all letters
        assert!(words.find(&[], &keys(PORTRAIT), 5).is_empty());
        assert!(
            words
                .find(&[(1.0, 1.0), (90.0, 1.0)], &Keys::default(), 5)
                .is_empty()
        );
        assert!(
            words
                .find(&[(9e3, 9e3), (9e3, 8e3)], &keys(PORTRAIT), 5)
                .is_empty()
        );
        // A path without a length
        words.find(&[(40.0, 40.0)], &keys(PORTRAIT), 5);
    }
}
