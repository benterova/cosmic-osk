// SPDX-License-Identifier: GPL-3.0-only

//! Finds the words that were meant by letters that were tapped.
//!
//! The words are a tree of letters, made by `res/words/make-dict.py`. It is part of the program
//! and stays in the file until a page of it is needed. The search follows the taps through the
//! tree. Every letter costs what the place of the finger makes it cost, and a letter that is
//! missing, extra, doubled or swapped with its neighbour costs a fixed amount. To this comes how
//! rare the word is, by itself or after the word before. The cheapest way is always followed
//! first, so the first words that are reached are the best ones.
//!
//! All costs are twelfths of a natural logarithm of a probability.

use std::cmp::Reverse;
use std::collections::BinaryHeap;

use crate::{
    encoder::read_ahead,
    words::{Keys, Place},
};

const ENGLISH: &[u8] = include_bytes!("../res/words/en.dict");

/// Letters are 1 to 26
pub const APOSTROPHE: usize = 27;
const LETTERS: usize = 28;
/// Longer ones are left alone
pub const LONGEST: usize = 24;

pub const NAT: f32 = 12.0;
/// How far fingers are off the middle of a key as a rule, in keys
const AIM: f32 = 0.42;
/// What another letter costs besides the distance, and at most
const OTHER: f32 = 0.6 * NAT;
const FARTHEST: f32 = 7.5 * NAT;
/// The same for a vowel instead of another one
const VOWEL: f32 = 5.0 * NAT;
const MISSING: f32 = 4.6 * NAT;
const MISSING_DOUBLE: f32 = 2.3 * NAT;
const MISSING_APOSTROPHE: f32 = 0.7 * NAT;
const EXTRA: f32 = 5.5 * NAT;
const EXTRA_DOUBLE: f32 = 3.0 * NAT;
/// For a letter next to the one before or after, both of which one finger may have hit
const EXTRA_NEAR: f32 = 3.9 * NAT;
const SWAPPED: f32 = 2.6 * NAT;
/// Any of these in the first letter
const FIRST: f32 = 1.2 * NAT;
/// For each letter that is not typed yet
const TO_COME: f32 = 0.5 * NAT;
/// How much the rarity of a word counts
const RARITY: f32 = 0.75;
/// States of the search that are looked at. This bounds the time it takes.
const STATES: usize = 2500;

/// A letter that was typed, and what it costs if another one was meant
#[derive(Clone, Debug, PartialEq)]
pub struct Tap {
    letter: u8,
    costs: [u8; LETTERS],
}

fn code(letter: char) -> Option<u8> {
    match letter.to_ascii_lowercase() {
        letter @ 'a'..='z' => Some(letter as u8 - b'a' + 1),
        '\'' | '’' => Some(APOSTROPHE as u8),
        _ => None,
    }
}

fn is_vowel(letter: usize) -> bool {
    // a e i o u
    matches!(letter, 1 | 5 | 9 | 15 | 21)
}

impl Tap {
    /// `place` is where the finger came down, if a finger typed it
    pub fn new(letter: char, place: Option<Place>, keys: &Keys) -> Option<Self> {
        let letter = code(letter)?;
        let own = usize::from(letter);
        let middle = |letter: usize| keys.place(letter.checked_sub(1)?);
        let place = place.map(|place| keys.scaled(place)).or(middle(own));
        let far = |letter: usize| {
            let (place, middle) = (place?, middle(letter)?);
            let squared = (place.0 - middle.0).powi(2) + (place.1 - middle.1).powi(2);
            Some(squared / (2.0 * AIM * AIM) * NAT)
        };
        let least = far(own).unwrap_or(0.0);
        let costs = std::array::from_fn(|letter| {
            let most = if is_vowel(letter) && is_vowel(own) {
                VOWEL
            } else {
                FARTHEST
            };
            if letter == own {
                0
            } else if letter == APOSTROPHE || own == APOSTROPHE {
                FARTHEST as u8
            } else {
                far(letter).map_or(most, |far| (far - least + OTHER).clamp(OTHER, most)) as u8
            }
        });
        Some(Self { letter, costs })
    }

    fn cost(&self, letter: u8) -> f32 {
        f32::from(self.costs[usize::from(letter)])
    }
}

/// A word that may have been meant
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Found {
    /// As it is listed
    pub word: &'static str,
    /// With how rare it is
    pub cost: f32,
    /// What the taps alone cost
    pub taps: f32,
    /// More letters have to come
    pub unfinished: bool,
}

#[derive(Clone, Copy, PartialEq)]
struct State {
    /// Lowest cost of a word that this may lead to
    bound: f32,
    cost: f32,
    node: u32,
    /// Taps that were used
    at: u8,
    unfinished: bool,
}

impl Eq for State {}

impl PartialOrd for State {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for State {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        // Of equal ones the one that has come farther
        (self.bound.total_cmp(&other.bound))
            .then(other.at.cmp(&self.at))
            .then(self.node.cmp(&other.node))
    }
}

/// The words of a language. Another one needs a file of its own, see `res/words/README.md`.
#[derive(Clone, Copy)]
pub struct Dictionary {
    data: &'static [u8],
    words: usize,
    /// Where each part begins
    nodes: usize,
    best: usize,
    ends: usize,
    costs: usize,
    flags: usize,
    text: usize,
    starts: usize,
    followers: usize,
    letters: usize,
}

const LAST: u32 = 32;
const ENDS: u32 = 64;
const NOT_OFFERED: u8 = 1;
const AS_LISTED: u8 = 2;

impl Dictionary {
    /// The words of the language that the name of an xkb layout tells
    pub fn has_language(layout: &str) -> bool {
        layout.starts_with("English")
    }

    pub fn load(layout: &str) -> Option<Self> {
        Self::has_language(layout).then(|| Self::parse(ENGLISH))
    }

    /// Read the dictionary from the disk before the first word needs it, which would hold it up
    pub fn warm(&self) {
        read_ahead(self.data);
    }

    fn parse(data: &'static [u8]) -> Self {
        assert_eq!(&data[..8], b"OSKDICT1");
        let number = |at: usize| u32::from_le_bytes(data[at..at + 4].try_into().unwrap()) as usize;
        let [nodes, words, followers] = [8, 12, 16].map(number);
        let mut at = 24;
        let mut part = |length: usize| {
            let start = at;
            at += length.next_multiple_of(4);
            start
        };
        Self {
            data,
            words,
            nodes: part(4 * nodes),
            best: part(nodes),
            ends: part(4 * words),
            costs: part(words),
            flags: part(words),
            text: part(4 * (words + 1)),
            starts: part(4 * (words + 2)),
            followers: part(4 * followers),
            letters: part(0),
        }
    }

    fn u32(&self, part: usize, index: usize) -> u32 {
        let at = part + 4 * index;
        u32::from_le_bytes(self.data[at..at + 4].try_into().unwrap())
    }

    /// The letters that may follow, with their nodes
    pub fn children(&self, node: u32) -> impl Iterator<Item = (u8, u32)> + '_ {
        let first = self.u32(self.nodes, node as usize) >> 7;
        let mut next = (first != 0).then_some(first);
        std::iter::from_fn(move || {
            let child = next?;
            let entry = self.u32(self.nodes, child as usize);
            next = (entry & LAST == 0).then_some(child + 1);
            Some(((entry & 31) as u8, child))
        })
    }

    pub fn child(&self, node: u32, letter: u8) -> Option<u32> {
        let (_, child) = self.children(node).find(|(other, _)| *other == letter)?;
        Some(child)
    }

    /// Number of words
    pub fn count(&self) -> usize {
        self.words
    }

    /// The letter of a node
    pub fn letter(&self, node: u32) -> u8 {
        (self.u32(self.nodes, node as usize) & 31) as u8
    }

    /// What the most frequent word below a node costs at least
    pub fn least(&self, node: u32) -> f32 {
        RARITY * f32::from(self.data[self.best + node as usize])
    }

    pub fn is_offered(&self, word: usize) -> bool {
        self.data[self.flags + word] & NOT_OFFERED == 0
    }

    /// The number of the word that ends at a node
    pub fn word_at(&self, node: u32) -> Option<usize> {
        if self.u32(self.nodes, node as usize) & ENDS == 0 {
            return None;
        }
        self.search(self.ends, 0..self.words, |entry| entry.cmp(&node))
    }

    fn search(
        &self,
        part: usize,
        range: std::ops::Range<usize>,
        order: impl Fn(u32) -> std::cmp::Ordering,
    ) -> Option<usize> {
        let (mut low, mut high) = (range.start, range.end);
        while low < high {
            let middle = (low + high) / 2;
            match order(self.u32(part, middle)) {
                std::cmp::Ordering::Less => low = middle + 1,
                std::cmp::Ordering::Greater => high = middle,
                std::cmp::Ordering::Equal => return Some(middle),
            }
        }
        None
    }

    pub fn number(&self, word: &str) -> Option<usize> {
        let mut node = 0;
        for letter in word.chars() {
            node = self.child(node, code(letter)?)?;
        }
        self.word_at(node)
    }

    pub fn text(&self, word: usize) -> &'static str {
        let [from, to] = [word, word + 1].map(|n| self.letters + self.u32(self.text, n) as usize);
        std::str::from_utf8(&self.data[from..to]).unwrap_or_default()
    }

    /// Whether this is a word, however it is written
    pub fn knows(&self, word: &str) -> bool {
        self.number(word).is_some()
    }

    /// How a word is written that always has a capital
    pub fn capital(&self, word: &str) -> Option<&'static str> {
        let number = self.number(word)?;
        (self.data[self.flags + number] & AS_LISTED != 0).then(|| self.text(number))
    }

    /// The words that may follow one, or begin a sentence, by number
    pub fn followers(&self, before: Option<&str>) -> std::ops::Range<usize> {
        let number = match before {
            None => return 0..0,
            Some("") => self.words,
            Some(word) => match self.number(word) {
                Some(number) => number,
                None => return 0..0,
            },
        };
        let [from, to] = [number, number + 1].map(|n| self.u32(self.starts, n) as usize);
        from..to
    }

    /// What it costs that a word follows another one of which that is not known, because the known
    /// ones are so likely
    pub fn surprise(&self, followers: &std::ops::Range<usize>) -> f32 {
        let known: f32 = (followers.clone())
            .map(|at| (-RARITY * (self.u32(self.followers, at) & 255) as f32 / NAT).exp())
            .sum();
        -NAT * (1.0 - known).max(0.25).ln()
    }

    /// What a word costs after one of which these are the followers, if it is one of them
    fn follower(&self, word: usize, followers: &std::ops::Range<usize>) -> Option<f32> {
        let at = self.search(self.followers, followers.clone(), |entry| {
            (entry >> 8).cmp(&(word as u32))
        })?;
        Some(RARITY * (self.u32(self.followers, at) & 255) as f32)
    }

    fn rarity(&self, word: usize, followers: &std::ops::Range<usize>) -> f32 {
        let own = RARITY * f32::from(self.data[self.costs + word]);
        match self.follower(word, followers) {
            Some(after) => after.min(own),
            // "nation's" is hardly ever meant by "nationz"
            None if self.text(word).ends_with("'s") => own + NAT,
            None => own,
        }
    }

    /// The same for words that were certainly written. `surprise` belongs to the followers.
    pub fn rarity_after(
        &self,
        word: usize,
        followers: &std::ops::Range<usize>,
        surprise: f32,
    ) -> f32 {
        (self.follower(word, followers))
            .unwrap_or_else(|| RARITY * f32::from(self.data[self.costs + word]) + surprise)
    }

    /// The words that most often follow one, or begin a sentence
    pub fn next(&self, before: &str, count: usize) -> Vec<&'static str> {
        let mut words: Vec<_> = self
            .followers(Some(before))
            .map(|at| self.u32(self.followers, at))
            .filter(|entry| self.data[self.flags + (entry >> 8) as usize] & NOT_OFFERED == 0)
            .map(|entry| (entry & 255, entry >> 8))
            .collect();
        if words.len() > count {
            words.select_nth_unstable(count);
            words.truncate(count);
        }
        words.sort_unstable();
        words
            .into_iter()
            .map(|(_, word)| self.text(word as usize))
            .collect()
    }

    /// The words that may have been meant, best first. `before` is the word before, empty at the
    /// start of a sentence.
    pub fn find(&self, taps: &[Tap], before: Option<&str>, count: usize) -> Vec<Found> {
        if taps.is_empty() || taps.len() > LONGEST {
            return Vec::new();
        }
        let followers = self.followers(before);
        // Beyond this nothing is a mere slip
        let most = NAT * (3.0 + 1.6 * taps.len() as f32).min(12.0);
        let mut found: Vec<Found> = Vec::new();
        let mut seen = Seen::new();
        let mut queue = BinaryHeap::with_capacity(4096);
        let push = |queue: &mut BinaryHeap<_>, cost: f32, node: u32, at: usize, unfinished| {
            if cost > most {
                return;
            }
            let bound = cost + RARITY * f32::from(self.data[self.best + node as usize]);
            queue.push(Reverse(State {
                bound,
                cost,
                node,
                at: at as u8,
                unfinished,
            }));
        };
        push(&mut queue, 0.0, 0, 0, false);
        for _ in 0..STATES {
            let Some(Reverse(state)) = queue.pop() else {
                break;
            };
            // The word before may make a word cheaper than it is by itself
            if found.len() >= count && state.bound > found[count - 1].cost + 2.0 * NAT {
                break;
            }
            if !seen
                .insert(state.node << 6 | u32::from(state.at) << 1 | u32::from(state.unfinished))
            {
                continue;
            }
            let State { cost, node, .. } = state;
            let at = usize::from(state.at);
            let first = if at == 0 { FIRST } else { 0.0 };
            let own = (self.u32(self.nodes, node as usize) & 31) as u8;
            let Some(tap) = taps.get(at) else {
                if let Some(word) = self.word_at(node)
                    && self.data[self.flags + word] & NOT_OFFERED == 0
                {
                    let cost = cost + self.rarity(word, &followers);
                    let text = self.text(word);
                    let place = found.partition_point(|other| other.cost <= cost);
                    if !found.iter().any(|other| other.word == text) {
                        found.insert(
                            place,
                            Found {
                                word: text,
                                cost,
                                taps: state.cost,
                                unfinished: state.unfinished,
                            },
                        );
                    }
                }
                for (letter, child) in self.children(node) {
                    if !state.unfinished {
                        let missing = if letter == own {
                            MISSING_DOUBLE
                        } else {
                            MISSING
                        };
                        let missing = if usize::from(letter) == APOSTROPHE {
                            MISSING_APOSTROPHE
                        } else {
                            missing
                        };
                        push(&mut queue, cost + missing, child, at, false);
                    }
                    push(&mut queue, cost + TO_COME, child, at, true);
                }
                continue;
            };
            for (letter, child) in self.children(node) {
                let other = tap.cost(letter);
                let other = if other > 0.0 { other + first } else { 0.0 };
                push(&mut queue, cost + other, child, at + 1, false);
                let missing = match letter {
                    _ if usize::from(letter) == APOSTROPHE => MISSING_APOSTROPHE,
                    _ if letter == own => MISSING_DOUBLE,
                    _ => MISSING + first,
                };
                push(&mut queue, cost + missing, child, at, false);
                if let Some(next) = taps.get(at + 1)
                    && next.letter == letter
                    && next.letter != tap.letter
                    && let Some(second) = self.child(child, tap.letter)
                {
                    push(&mut queue, cost + SWAPPED + first, second, at + 2, false);
                }
            }
            let around = [at.checked_sub(1), Some(at + 1)].map(|at| taps.get(at?));
            let nearest = (around.into_iter().flatten())
                .map(|other| tap.cost(other.letter))
                .fold(f32::INFINITY, f32::min);
            let extra = match nearest {
                0.0 => EXTRA_DOUBLE,
                cost if cost < 3.5 * NAT => EXTRA_NEAR,
                _ => EXTRA,
            };
            push(&mut queue, cost + extra + first, node, at + 1, false);
        }
        found.truncate(count);
        found
    }
}

/// States that were looked at, without memory that grows
struct Seen(Vec<u32>);

impl Seen {
    const SIZE: usize = 2 * STATES.next_power_of_two();

    fn new() -> Self {
        Self(vec![0; Self::SIZE])
    }

    /// Whether it is new. No state is 0: the start is only looked at once.
    fn insert(&mut self, state: u32) -> bool {
        let mut at = (state.wrapping_mul(0x9e37_79b1) >> 16) as usize % Self::SIZE;
        while self.0[at] != 0 {
            if self.0[at] == state {
                return false;
            }
            at = (at + 1) % Self::SIZE;
        }
        self.0[at] = state;
        true
    }
}

/// What a word costs that is not listed and was typed as it was meant, and more for each letter
const UNKNOWN: f32 = 11.3 * NAT;
const UNKNOWN_LETTER: f32 = 0.55 * NAT;
/// Less with a capital in the middle of a sentence, and at its start
const NAME: f32 = 5.0 * NAT;
const FIRST_NAME: f32 = 1.5 * NAT;

/// Common mistakes that look like another word, or are far from the right one
const MISSPELT: &[(&str, &str)] = &[
    ("alot", "a lot"),
    ("atleast", "at least"),
    ("aswell", "as well"),
    ("basicly", "basically"),
    ("favorit", "favorite"),
    ("happend", "happened"),
    ("helo", "hello"),
    ("infact", "in fact"),
    ("noone", "no one"),
    ("payed", "paid"),
    ("rember", "remember"),
    ("restaraunt", "restaurant"),
    ("restraunt", "restaurant"),
    ("sayd", "said"),
    ("theif", "thief"),
    ("tounge", "tongue"),
    ("wendsday", "Wednesday"),
];

impl Dictionary {
    /// What should stand instead of a word that was typed, if that is clearly better.
    /// `found` are the words for these taps.
    pub fn correct(
        &self,
        typed: &str,
        taps: &[Tap],
        before: Option<&str>,
        found: &[Found],
    ) -> Option<String> {
        let shape = Shape::of(typed);
        let small = typed.to_lowercase();
        if let Some((_, right)) = MISSPELT.iter().find(|(wrong, _)| *wrong == small) {
            return Some(shape.apply(right));
        }
        if let Some(capital) = self.capital(typed) {
            return (shape == Shape::Small).then(|| capital.to_string());
        }
        if self.knows(typed)
            || taps.len() != typed.chars().count()
            || shape == Shape::Mixed
            // An abbreviation
            || shape == Shape::Capitals && taps.len() < 5
        {
            return None;
        }
        let same = |three: &[Tap]| three.iter().all(|tap| tap.letter == three[0].letter);
        if let Some(at) = taps.windows(3).position(same) {
            // "messsage", but not "nooo"
            let twice: String = (typed.char_indices())
                .filter_map(|(index, c)| (index != at).then_some(c))
                .collect();
            return self.knows(&twice).then_some(twice);
        }
        let mut limit = UNKNOWN + UNKNOWN_LETTER * taps.len() as f32;
        if shape != Shape::Small {
            limit -= if before == Some("") { FIRST_NAME } else { NAME };
        }
        let first = found.iter().find(|found| !found.unfinished)?;
        // A variable or an abbreviation, rather than "a" or "I" with a letter too many
        let kept = first.word.chars().count() > 1;
        (kept && first.cost <= limit).then(|| shape.apply(first.word))
    }
}

/// How a word is written
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Shape {
    Small,
    /// The first letter is a capital
    First,
    Capitals,
    Mixed,
}

impl Shape {
    pub fn of(word: &str) -> Self {
        let mut letters = word.chars().filter(|c| c.is_alphabetic());
        let first = letters.next().is_some_and(char::is_uppercase);
        let count = letters.clone().count();
        match (first, letters.filter(|c| c.is_uppercase()).count()) {
            (false, 0) => Self::Small,
            (true, 0) => Self::First,
            (true, capitals) if capitals == count => Self::Capitals,
            _ => Self::Mixed,
        }
    }

    pub fn apply(self, word: &str) -> String {
        match self {
            Self::Small | Self::Mixed => word.to_string(),
            Self::Capitals => word.to_uppercase(),
            Self::First => {
                let mut chars = word.chars();
                (chars.next()).map_or_else(String::new, |first| {
                    first.to_uppercase().chain(chars).collect()
                })
            }
        }
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::words::tests::keys;

    /// The most frequent words of more than one letter
    pub fn frequent(count: usize) -> Vec<&'static str> {
        let words = Dictionary::load("English (US)").unwrap();
        let mut all: Vec<_> = (0..words.count())
            .filter(|word| words.is_offered(*word) && words.text(*word).len() > 1)
            .map(|word| (words.data[words.costs + word], words.text(word)))
            .collect();
        all.sort_unstable();
        all.into_iter().take(count).map(|(_, word)| word).collect()
    }

    fn correct(word: &str) -> Option<String> {
        let (words, keys) = (
            Dictionary::load("English (US)").unwrap(),
            keys((79.0, 77.5)),
        );
        let taps: Vec<Tap> = word
            .chars()
            .filter_map(|c| Tap::new(c, None, &keys))
            .collect();
        words.correct(word, &taps, None, &words.find(&taps, None, 4))
    }

    #[test]
    fn typos_are_corrected() {
        let (mut missed, mut wrong, mut all) = (Vec::new(), Vec::new(), 0);
        for line in include_str!("../res/words/test/typos.txt").lines() {
            let (typed, meant) = line.split_once('|').unwrap();
            all += 1;
            match correct(typed) {
                Some(word) if word == meant => {}
                None if typed == meant => {}
                None => missed.push(typed),
                Some(word) => wrong.push((typed, word)),
            }
        }
        println!("of {all} typos missed: {missed:?}, wrong: {wrong:?}");
        assert!(missed.len() <= all / 100 && wrong.len() <= all / 50);
    }

    /// Slang, swearing, names and technical words
    #[test]
    fn right_words_are_left_alone() {
        let text = include_str!("../res/words/test/keep.txt");
        let changed: Vec<_> = (text.split_whitespace())
            .filter_map(|word| Some((word, correct(word)?)))
            .collect();
        println!(
            "of {} words changed: {changed:?}",
            text.split_whitespace().count()
        );
        assert!(changed.len() <= 4);
        for word in [
            "fuck",
            "fucking",
            "shit",
            "bitch",
            "cunt",
            "asshole",
            "motherfucker",
        ] {
            assert_eq!(correct(word), None);
        }
    }

    #[test]
    fn a_word_takes_little_time() {
        let (words, keys) = (
            Dictionary::load("English (US)").unwrap(),
            keys((79.0, 77.5)),
        );
        let mut times: Vec<_> = (include_str!("../res/words/test/typos.txt").lines())
            .map(|line| {
                let word = line.split('|').next().unwrap();
                let taps: Vec<Tap> = word
                    .chars()
                    .filter_map(|c| Tap::new(c, None, &keys))
                    .collect();
                let start = std::time::Instant::now();
                std::hint::black_box(words.find(&taps, Some("the"), 4));
                start.elapsed()
            })
            .collect();
        times.sort_unstable();
        println!(
            "median {:?}, most {:?}",
            times[times.len() / 2],
            times[times.len() - 1]
        );
    }
}
