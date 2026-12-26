// SPDX-License-Identifier: GPL-3.0-only

//! Compares the path of a finger over the letters with the path through the middle of the letters
//! of a word.
//!
//! This follows SHARK2 (Kristensson and Zhai, 2004). It tells how well every letter was hit and how
//! closely the finger kept to the path. [`crate::swipe`] finds the words.

/// A place on the keyboard. The unit does not matter.
pub type Place = (f32, f32);

/// Points in which paths are compared
const POINTS: usize = 32;
/// Points of the finger's path among which the letters are searched
const FINE: usize = 64;
/// How far points may be apart in the order of two paths that are compared
const BAND: usize = 6;

/// The middle of the keys with the letters a to z
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Keys {
    places: [Option<Place>; 26],
    /// Size of a key
    unit: f32,
    size: (f32, f32),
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
            size,
        }
    }

    /// Left, top, width and height of the area that the letters cover
    pub fn area(&self) -> Option<(Place, (f32, f32))> {
        let mut places = self.places.iter().flatten().copied();
        let first = places.next()?;
        let (from, to) = places.fold((first, first), |(from, to), (x, y)| {
            ((from.0.min(x), from.1.min(y)), (to.0.max(x), to.1.max(y)))
        });
        let (width, height) = self.size;
        Some((
            (from.0 - width / 2.0, from.1 - height / 2.0),
            (to.0 - from.0 + width, to.1 - from.1 + height),
        ))
    }

    /// The middle of all keys as shares of that area
    pub fn shares(&self) -> [Option<Place>; 26] {
        let area = self.area();
        self.places.map(|place| {
            let ((x, y), ((left, top), (width, height))) = (place?, area?);
            Some(((x - left) / width, (y - top) / height))
        })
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

/// The path of a finger, in keys
pub struct Path<'a> {
    keys: &'a Keys,
    coarse: [Place; POINTS],
    fine: [Place; FINE],
}

impl<'a> Path<'a> {
    pub fn new(points: impl Iterator<Item = Place>, keys: &'a Keys) -> Option<Self> {
        let path: Vec<Place> = points.map(|place| keys.scaled(place)).collect();
        path.first()?;
        let length = length(&path);
        Some(Self {
            keys,
            coarse: resample(&path, length),
            fine: resample(&path, length),
        })
    }

    /// Mean distance between it and the letters of a word, in keys. Nothing if there is no key for
    /// a letter.
    pub fn distance(&self, word: &str) -> Option<f32> {
        // Without repeated ones
        let mut letters: Vec<Place> = Vec::with_capacity(word.len());
        for letter in word.chars().filter_map(letter_index) {
            let place = self.keys.place(letter)?;
            if letters.last() != Some(&place) {
                letters.push(place);
            }
        }
        let (first, last) = (*letters.first()?, *letters.last()?);
        let apart = elastic_distance(&self.coarse, &resample(&letters, length(&letters)));
        let middle = letters.get(1..letters.len() - 1).unwrap_or_default();
        let hits = letter_distance(middle, &self.fine);
        let ends = squared(first, self.fine[0]) + squared(last, self.fine[FINE - 1]);
        let hit = ((hits + ends) / letters.len() as f32).sqrt();
        Some(hit.max(apart.sqrt()))
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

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

    #[test]
    fn the_word_that_was_traced_fits_best() {
        let keys = keys((79.0, 77.5));
        let mut random = Random(5);
        for word in ["there", "hello", "keyboard", "I'm"] {
            let path = finger_path(word, &keys, FINGERS[1].1, &mut random);
            let path = Path::new(path.into_iter(), &keys).unwrap();
            let distance = path.distance(word).unwrap();
            assert!(distance < 0.5);
            for other in ["help", "keywords", "it"] {
                assert!(path.distance(other).unwrap() > distance, "{word} {other}");
            }
        }
    }

    #[test]
    fn paths_and_keys_may_be_missing() {
        assert!(Path::new([].into_iter(), &keys((79.0, 77.5))).is_none());
        let none = Keys::default();
        let path = Path::new([(1.0, 1.0), (90.0, 1.0)].into_iter(), &none).unwrap();
        assert!(path.distance("so").is_none());
        // A path without a length
        let keys = keys((79.0, 77.5));
        assert!(
            Path::new([(40.0, 40.0)].into_iter(), &keys)
                .unwrap()
                .distance("a")
                .is_some()
        );
    }
}
