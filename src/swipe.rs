// SPDX-License-Identifier: GPL-3.0-only

//! Finds the word that a finger wrote over the letters without lifting.
//!
//! [`crate::encoder`] tells which letters the finger may have meant at each step. This follows
//! them through the tree of words of [`crate::spell`]: at each step a letter follows, or none, or
//! the finger is still on the last one. The ways that are most likely so far go on. At the end the
//! frequency of the words counts as well, alone and after the word before.

use crate::{
    encoder::{self, Emissions, LETTERS},
    sentence::Sentence,
    spell::{APOSTROPHE, Dictionary, NAT},
    words::{Keys, Path, Place},
};

// How the parts of the search count, chosen with recorded fingers

/// Ways that go on after each step
const WAYS: usize = 100;
/// Of the frequency of the words that a way may lead to, while it is followed
const HOPE: f32 = 0.5;
/// Advantage of each letter that was reached, while a way is followed
const REACHED: f32 = 1.7;
/// Advantage of each letter of a word
const LETTER: f32 = 2.5;
/// Of how likely a word is after those before it
const SENTENCE: f32 = 0.8;
/// How unlikely a word is that the user has taught
const LEARNED: f32 = 8.0;
/// Last place at which the other form of the first word is offered, as "well" for "we'll"
const OTHER_FORM: usize = 2;
/// A letter that is less likely at every step is not in the word
const LEAST: f32 = 1e-5;

/// A word that may be meant. A lower cost is better.
#[derive(Clone, Debug, PartialEq)]
pub struct Match {
    pub word: String,
    pub cost: f32,
    /// Mean distance between the letters and the path, in keys
    pub distance: f32,
}

#[derive(Clone, Copy)]
struct Way {
    node: u32,
    /// The last letter from 1, without apostrophes
    last: u8,
    letters: u8,
    /// How likely it is that the last step was no letter, and that it was the last letter
    pause: f32,
    held: f32,
}

/// The ways after one step, by their node
struct Ways {
    ways: Vec<Way>,
    /// Places in `ways` from 1
    slots: Vec<u16>,
}

impl Ways {
    const SLOTS: usize = 1 << 13;

    fn new() -> Self {
        Self {
            ways: Vec::with_capacity(4096),
            slots: vec![0; Self::SLOTS],
        }
    }

    fn slot(&self, node: u32) -> usize {
        let mut slot = (node.wrapping_mul(0x9e37_79b1) >> 19) as usize;
        while let Some(place) = self.slots[slot].checked_sub(1) {
            if self.ways[usize::from(place)].node == node {
                break;
            }
            slot = (slot + 1) % Self::SLOTS;
        }
        slot
    }

    fn add(&mut self, way: Way) {
        let slot = self.slot(way.node);
        match self.slots[slot].checked_sub(1) {
            Some(place) => {
                let old = &mut self.ways[usize::from(place)];
                old.pause += way.pause;
                old.held += way.held;
            }
            None if self.ways.len() < Self::SLOTS * 3 / 4 => {
                self.ways.push(way);
                self.slots[slot] = self.ways.len() as u16;
            }
            None => {}
        }
    }

    fn clear(&mut self) {
        self.ways.clear();
        self.slots.fill(0);
    }
}

/// The words that a finger may have written, best first. `path` has the milliseconds since its
/// start. `sentence` tells what may follow the text before it, and `last` is the word before it, empty
/// at the start of a sentence. `learned` are words that the user has taught.
pub fn find<'a>(
    words: &Dictionary,
    learned: impl Iterator<Item = &'a str>,
    path: &[(Place, f32)],
    keys: &Keys,
    (sentence, last): (&Sentence, Option<&str>),
    count: usize,
) -> Vec<Match> {
    let places = path.iter().map(|(place, _)| *place);
    let (Some(emissions), Some(places)) = (read(path, keys), Path::new(places, keys)) else {
        return Vec::new();
    };
    let mut found = rank(words, follow(words, &emissions), sentence, last);
    let taught = learned
        .filter(|word| (words.number(word)).is_none_or(|word| !words.is_offered(word)))
        .filter_map(|word| Some((word, spell(&emissions, word)? + SENTENCE * LEARNED)));
    found.extend(taught);
    found.sort_by(|a, b| a.1.total_cmp(&b.1));
    // The same letters with or without an apostrophe are always offered
    let letters = |word: &str| word.to_lowercase().replace('\'', "");
    if let Some((first, rest)) = found.split_first()
        && let Some(at) = (rest.iter()).position(|(word, _)| letters(word) == letters(first.0))
        && at >= OTHER_FORM
    {
        let other = found.remove(at + 1);
        found.insert(OTHER_FORM, other);
    }
    (found.into_iter())
        .filter_map(|(word, cost)| {
            Some(Match {
                word: word.to_string(),
                cost,
                distance: places.distance(word)?,
            })
        })
        .take(count)
        .collect()
}

fn read(path: &[(Place, f32)], keys: &Keys) -> Option<Box<Emissions>> {
    let ((left, top), (width, height)) = keys.area()?;
    let mut path = encoder::even(path)?;
    for (x, y) in &mut path {
        (*x, *y) = ((*x - left) / width, (*y - top) / height);
    }
    Some(encoder::read(&path, &keys.shares()))
}

/// The words that the letters may be, with the cost of each
fn follow(words: &Dictionary, emissions: &Emissions) -> Vec<(usize, f32)> {
    let mut now = vec![Way {
        node: 0,
        last: 0,
        letters: 0,
        pause: 1.0,
        held: 0.0,
    }];
    let mut next = Ways::new();
    // The numbers are kept near 1. This is the logarithm of what was taken out.
    let mut scale = 0.0;
    let mut order: Vec<(f32, usize)> = Vec::new();
    for step in emissions {
        next.clear();
        for way in &now {
            let all = way.pause + way.held;
            let held = match way.last {
                0 => 0.0,
                last => way.held * step[usize::from(last) - 1],
            };
            next.add(Way {
                pause: all * step[LETTERS],
                held,
                ..*way
            });
            let mut go = |letter: u8, node: u32| {
                // The same letter again needs a pause before it
                let from = if letter == way.last { way.pause } else { all };
                let held = from * step[usize::from(letter) - 1];
                if held > 1e-12 {
                    next.add(Way {
                        node,
                        last: letter,
                        letters: way.letters + 1,
                        pause: 0.0,
                        held,
                    });
                }
            };
            for (letter, node) in words.children(way.node) {
                if usize::from(letter) == APOSTROPHE {
                    // The finger does not go there
                    words
                        .children(node)
                        .for_each(|(letter, node)| go(letter, node));
                } else {
                    go(letter, node);
                }
            }
        }
        order.clear();
        order.extend(next.ways.iter().enumerate().map(|(at, way)| {
            let hope = HOPE * words.least(way.node) / NAT;
            let value = (way.pause + way.held).ln() - hope + REACHED * f32::from(way.letters);
            (value, at)
        }));
        if order.len() > WAYS {
            order.select_nth_unstable_by(WAYS, |a, b| b.0.total_cmp(&a.0));
            order.truncate(WAYS);
        }
        let ways = order.iter().map(|(_, at)| next.ways[*at]);
        now.clear();
        now.extend(ways);
        let most = now
            .iter()
            .map(|way| way.pause + way.held)
            .fold(0.0, f32::max);
        if most <= 0.0 {
            return Vec::new();
        }
        scale += most.ln();
        for way in &mut now {
            way.pause /= most;
            way.held /= most;
        }
    }

    (now.iter())
        .filter_map(|way| {
            let word = words.word_at(way.node)?;
            let cost = -(way.pause + way.held).ln() - scale - LETTER * f32::from(way.letters);
            words.is_offered(word).then_some((word, cost))
        })
        .collect()
}

/// The same for a single word, which need not be in the dictionary
fn spell(emissions: &Emissions, word: &str) -> Option<f32> {
    let letters: Vec<usize> = (word.bytes())
        .filter(|letter| *letter != b'\'')
        .map(|letter| {
            let letter = letter.to_ascii_lowercase();
            letter
                .is_ascii_lowercase()
                .then(|| usize::from(letter - b'a'))
        })
        .collect::<Option<_>>()?;
    let seen = |letter: &usize| emissions.iter().any(|step| step[*letter] > LEAST);
    if letters.is_empty() || !letters.iter().all(seen) {
        return None;
    }
    // As in `Way`, after each number of letters
    let mut ways = vec![(0.0_f32, 0.0_f32); letters.len() + 1];
    ways[0].0 = 1.0;
    for step in emissions {
        for at in (0..ways.len()).rev() {
            let (pause, held) = ways[at];
            let held = match at.checked_sub(1) {
                None => 0.0,
                Some(before) => {
                    let letter = letters[before];
                    let again = before > 0 && letters[before - 1] == letter;
                    let from = ways[before].0 + if again { 0.0 } else { ways[before].1 };
                    (held + from) * step[letter]
                }
            };
            ways[at] = ((pause + ways[at].1) * step[LETTERS], held);
        }
    }
    let (pause, held) = ways[letters.len()];
    (pause + held > 0.0).then(|| -(pause + held).ln() - LETTER * letters.len() as f32)
}

/// Add how likely the words are after a text
fn rank(
    words: &Dictionary,
    mut found: Vec<(usize, f32)>,
    sentence: &Sentence,
    last: Option<&str>,
) -> Vec<(&'static str, f32)> {
    let followers = words.followers(last);
    let surprise = words.surprise(&followers);
    let likely: Vec<_> = (found.iter())
        .map(|(word, _)| {
            let pair = words.rarity_after(*word, &followers, surprise) / NAT;
            (sentence.token(*word), pair)
        })
        .collect();
    for ((_, cost), (token, pair)) in found.iter_mut().zip(&likely) {
        *cost += match token {
            Some(token) => {
                // Words that differ only in an apostrophe share what the network gives for them
                let alike = likely.iter().filter(|(other, _)| *other == Some(*token));
                let all: f32 = alike.map(|(_, pair)| (-pair).exp()).sum();
                SENTENCE * sentence.cost(*token) + pair + all.ln()
            }
            // The network knows the more frequent words
            None => SENTENCE * (pair + 1.0),
        };
    }
    (found.into_iter())
        .map(|(word, cost)| (words.text(word), cost))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        spell::tests::frequent,
        words::tests::{FINGERS, Random, finger_path, keys},
    };

    const SIZES: [(f32, f32); 2] = [(127.0, 77.5), (79.0, 77.5)];

    fn dictionary() -> Dictionary {
        Dictionary::load("English (US)").unwrap()
    }

    /// The path of an artificial finger with its times
    fn timed(path: Vec<Place>) -> Vec<(Place, f32)> {
        let at = |(n, place)| (place, n as f32 * 1000.0 / 60.0);
        path.into_iter().enumerate().map(at).collect()
    }

    fn plain(word: &str) -> String {
        word.to_lowercase().replace('\'', "")
    }

    /// Shares of words that come first and among the first five, for real fingers. Words and texts
    /// have no apostrophes there.
    #[test]
    fn recorded_words_are_found() {
        let mut data = &include_bytes!("../res/words/test/swipes.bin")[..];
        let mut take = |count: usize| {
            let (part, rest) = data.split_at(count);
            data = rest;
            part
        };
        let words = dictionary();
        let keys = keys(SIZES[1]);
        let (mut all, mut first, mut five) = (0, 0, 0);
        loop {
            let &[word, text, points, _] = take(4) else {
                unreachable!()
            };
            if word == 0 {
                break;
            }
            let word = std::str::from_utf8(take(word.into())).unwrap();
            let text = std::str::from_utf8(take(text.into())).unwrap();
            let path: Vec<_> = (take(usize::from(points) * 6).chunks_exact(6))
                .map(|point| {
                    let at = |n| f32::from(u16::from_le_bytes([point[n], point[n + 1]]));
                    let (x, y) = (at(0) / 30_000.0 - 0.5, at(2) / 30_000.0 - 0.5);
                    ((x * 790.0, y * 232.5), at(4))
                })
                .collect();
            let last = text.rsplit(' ').next();
            let found = find(
                &words,
                [].into_iter(),
                &path,
                &keys,
                (&Sentence::new(&words, text), last),
                5,
            );
            let place = (found.iter()).position(|found| plain(&found.word) == plain(word));
            all += 1;
            first += usize::from(place == Some(0));
            five += usize::from(place.is_some());
        }
        println!("of {all} words {first} first, {five} among five");
        assert!(first * 100 >= all * 92 && five * 100 >= all * 97);
    }

    /// Run with `--nocapture` for the numbers
    #[test]
    fn artificial_fingers_find_common_words() {
        let words = dictionary();
        let start = Sentence::new(&words, "");
        for size in SIZES {
            let keys = keys(size);
            for (hand, finger) in FINGERS {
                let mut random = Random(0x5eed_0002);
                let list: Vec<_> = frequent(2400).into_iter().step_by(6).collect();
                let mut found = [0; 2];
                for word in &list {
                    let path = timed(finger_path(word, &keys, finger, &mut random));
                    let matches = find(&words, [].into_iter(), &path, &keys, (&start, None), 5);
                    let place =
                        (matches.iter()).position(|found| plain(&found.word) == plain(word));
                    found[0] += usize::from(place == Some(0));
                    found[1] += usize::from(place.is_some());
                }
                println!("{size:?} {hand:<8} {found:?} of {}", list.len());
                if hand != "sloppy" {
                    assert!(found[1] * 100 >= list.len() * 90, "{size:?} {hand}");
                }
            }
        }
    }

    #[test]
    fn apostrophes_depend_on_the_words_before() {
        let words = dictionary();
        for size in SIZES {
            let keys = keys(size);
            let write = |letters: &str, text: &str| {
                let path = finger_path(letters, &keys, FINGERS[1].1, &mut Random(11));
                let last = text.rsplit(' ').next();
                find(
                    &words,
                    [].into_iter(),
                    &timed(path),
                    &keys,
                    (&Sentence::new(&words, text), last),
                    5,
                )
            };
            for (letters, text, expected, other) in [
                ("im", "", "I'm", None),
                ("im", "I think", "I'm", None),
                ("ill", "", "I'll", Some("ill")),
                ("ill", "he was very", "ill", Some("I'll")),
                ("dont", "I", "don't", None),
                ("cant", "you", "can't", None),
                ("ive", "", "I've", None),
                ("youre", "I think", "you're", None),
                ("thats", "", "that's", None),
                ("its", "I think", "it's", Some("its")),
                ("its", "because of", "its", Some("it's")),
                ("well", "as", "well", Some("we'll")),
                ("were", "they", "were", Some("we're")),
                ("were", "I think", "we're", Some("were")),
                ("id", "I thought", "I'd", None),
            ] {
                let found = write(letters, text);
                let found: Vec<&str> = found.iter().map(|found| found.word.as_str()).collect();
                println!("{text} {letters}: {found:?}");
                assert_eq!(found[0], expected, "{text} {letters}: {found:?}");
                assert!(
                    other.is_none_or(|other| found[1..4].contains(&other)),
                    "{found:?}"
                );
            }
        }
    }

    #[test]
    fn learned_words_are_found() {
        let words = dictionary();
        let keys = keys(SIZES[1]);
        let path = timed(finger_path("zapfast", &keys, FINGERS[1].1, &mut Random(5)));
        let start = Sentence::new(&words, "");
        let learned = ["yeehaw", "Zapfast", "the", "na\u{ef}ve"];
        let found = find(&words, learned.into_iter(), &path, &keys, (&start, None), 5);
        assert_eq!(found[0].word, "Zapfast");
        let path = timed(finger_path("the", &keys, FINGERS[1].1, &mut Random(5)));
        let found = find(&words, learned.into_iter(), &path, &keys, (&start, None), 5);
        assert_eq!(found[0].word, "the");
        assert!(found.iter().skip(1).all(|found| found.word != "the"));
    }

    #[test]
    fn some_paths_are_no_words() {
        let words = dictionary();
        let start = Sentence::new(&words, "");
        let find = |path: &[(Place, f32)], keys: &Keys| {
            find(&words, [].into_iter(), path, keys, (&start, None), 5)
        };
        let keys = keys(SIZES[1]);
        assert!(find(&[], &keys).is_empty());
        assert!(find(&[((1.0, 1.0), 0.0), ((90.0, 1.0), 90.0)], &Keys::default()).is_empty());
        // Without a length
        find(&[((40.0, 40.0), 0.0), ((40.0, 40.0), 80.0)], &keys);
        // Beside all letters
        let far = find(&[((9e3, 9e3), 0.0), ((9e3, 8e3), 200.0)], &keys);
        assert!(far.iter().all(|found| found.distance > 5.0));
    }
}
