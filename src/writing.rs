// SPDX-License-Identifier: GPL-3.0-only

//! Corrects words that are typed on the tablet layout, and offers words above the keys.
//!
//! [`crate::spell`] finds the words. This part decides when to change what was typed: only where
//! words make sense, and only as long as the text before the cursor is certain. It is if the
//! application tells it and it is what the keyboard has typed. For an application that only tells
//! that something has changed, all changes have to follow keys, and a space has to come before the
//! word. In any other case nothing is changed or offered.
//!
//! What is typed is neither logged nor stored, except for learned words, see [`crate::learned`].

use std::{collections::VecDeque, time::Instant};

use crate::{
    App,
    field::{self, Text},
    glide::Context,
    layouts::Purpose,
    learned::Learned,
    spell::{Dictionary, Found, Shape, Tap},
    words::Place,
};

/// Number of words that are offered
pub const OFFERS: usize = 3;
/// Changes of the text that the application may not have shown yet
const HISTORY: usize = 24;
/// Applications for which spelling is wrong most of the time
const CODE: &[&str] = &[
    "com.system76.CosmicEdit",
    "code",
    "code-oss",
    "codium",
    "vscodium",
    "dev.zed.Zed",
    "org.gnome.Builder",
    "org.kde.kate",
];
/// A word may follow these without a space
const OPENING: &[char] = &[
    '(', '[', '{', '"', '\'', '“', '‘', '„', '«', '-', '–', '—', '…', '*',
];

/// A word that is offered
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Offer {
    pub word: String,
    /// It is what was typed
    pub typed: bool,
    /// It takes the place of what was typed with the next space
    pub next: bool,
}

/// The last correction
struct Fixed {
    typed: String,
    word: String,
    /// What ended the word
    end: char,
    /// The text after all this
    text: String,
}

#[derive(Default)]
pub struct Writing {
    dictionary: Option<Dictionary>,
    learned: Option<Learned>,
    /// The letters of the word before the cursor, and where the fingers were
    letters: Vec<(char, Option<Place>)>,
    /// The place of the finger for the next letter
    place: Option<Place>,
    offers: Vec<Offer>,
    fixed: Option<Fixed>,
    /// Something was typed since the words were looked up
    changed: bool,
    /// The ends of the text that the keyboard has typed lately
    history: VecDeque<(Instant, String)>,
}

/// What is before the last word of a text, that word, and the word before it, which is empty at the
/// start of a sentence. Nothing if the word is part of something else, such as an address, an
/// option or a name with numbers.
pub fn last_word(text: &str) -> Option<(&str, &str, Option<&str>)> {
    let start = |text: &str| text.trim_end_matches(is_in_word).len();
    let quoted = &text[start(text)..];
    let word = quoted.trim_start_matches(['\'', '’']);
    let before = &text[..text.len() - word.len()];
    let token = before
        .rsplit(char::is_whitespace)
        .next()
        .unwrap_or_default();
    let is_opened = token.is_empty() || token.ends_with(OPENING);
    if !is_opened
        || token.starts_with('-')
        || !token.chars().all(|c| is_in_word(c) || OPENING.contains(&c))
    {
        return None;
    }
    if before.is_empty() || Context::new(before).is_sentence_start() {
        return Some((before, word, Some("")));
    }
    let last = before.strip_suffix(' ').map(|text| &text[start(text)..]);
    Some((before, word, last.filter(|last| !last.is_empty())))
}

fn is_in_word(c: char) -> bool {
    c.is_alphabetic() || c == '\'' || c == '’'
}

/// Whether a character ends a word, so that it is corrected
fn ends_word(c: char) -> bool {
    matches!(
        c,
        ' ' | '.' | ',' | '!' | '?' | ';' | ':' | ')' | '"' | '”' | '…'
    )
}

impl Writing {
    pub fn learned(&mut self) -> &mut Learned {
        self.learned.get_or_insert_with(Learned::load)
    }

    pub fn offers(&self) -> &[Offer] {
        &self.offers
    }

    /// Keys were pressed
    pub fn pressed(&mut self) {
        self.changed = true;
        field::typed();
    }

    /// Where the finger was that types the next letter
    pub fn aim(&mut self, place: Option<Place>) {
        self.place = place;
    }

    /// Remember a letter with the place of the finger
    pub fn letter_typed(&mut self, letter: char) {
        let place = self.place.take();
        if letter.is_alphabetic() || letter == '\'' {
            self.letters.push((letter, place));
        } else {
            self.letters.clear();
        }
    }

    pub fn letter_deleted(&mut self) {
        self.letters.pop();
    }

    /// The keyboard has typed something, and this is before the cursor now as far as it knows
    pub fn typed(&mut self, context: &Context) {
        self.history
            .push_front((Instant::now(), context.tail().to_string()));
        self.history.truncate(HISTORY);
    }

    /// The text that the application has not shown yet belongs to `before`, which it has told.
    /// Returns the whole text before the cursor, or nothing if they do not fit.
    fn follow(&self, before: &str) -> Option<String> {
        let mut late = None;
        for (typed, tail) in &self.history {
            if tail.is_empty() == before.is_empty()
                && let Some(start) = before.strip_suffix(tail.as_str())
            {
                // It should have shown this by now
                if late.is_some_and(|late: Instant| late.elapsed() > field::LAG) {
                    return None;
                }
                return Some(start.to_string() + &self.history[0].1);
            }
            late = Some(*typed);
        }
        None
    }

    /// Applications such as a chat empty their field without telling. Then the whole text is only
    /// the end of what was typed. Forget what came before that. Returns whether this was so.
    fn restart(&mut self, text: &Text) -> bool {
        let Some((_, tail)) = self.history.front() else {
            return false;
        };
        let before = text.before.as_str();
        if !text.whole || before.is_empty() || self.fits(before) {
            return false;
        }
        let Some(gone) = tail.strip_suffix(before).map(str::to_string) else {
            return false;
        };
        let since = (self.history.iter())
            .take_while(|(_, tail)| tail.len() > gone.len() && tail.starts_with(&gone))
            .count();
        self.history.truncate(since);
        for (_, tail) in &mut self.history {
            tail.drain(..gone.len());
        }
        let extra = self.letters.len().saturating_sub(before.chars().count());
        self.letters.drain(..extra);
        true
    }

    /// Whether the keyboard may have typed the end of this text, now or before
    fn fits(&self, before: &str) -> bool {
        (self.history.iter()).any(|(_, tail)| {
            tail.is_empty() == before.is_empty() && before.ends_with(tail.as_str())
        })
    }

    fn forget(&mut self) {
        self.history.clear();
        self.letters.clear();
        self.offers.clear();
        self.fixed = None;
        self.place = None;
    }
}

impl App {
    /// Whether words make sense in the text field and may be changed there
    pub fn writing_field(&self) -> bool {
        self.word_field()
            && matches!(self.tablet_purpose(), Purpose::Normal | Purpose::Alpha)
            && self.tablet_app().is_none_or(|app| !CODE.contains(&app))
            && (self.group_name()).is_some_and(|layout| Dictionary::has_language(layout))
    }

    /// Whether the row with words belongs above the keys
    pub fn writing_row(&self) -> bool {
        self.config.suggestions && self.writing_field()
    }

    /// The text before the cursor, if it is certain
    pub fn certain_text(&self) -> Option<String> {
        let field = field::look();
        if !field.active {
            return None;
        }
        if let Some(text) = &field.text {
            return self.writing.follow(&text.before).filter(|_| !text.inside);
        }
        let context = self.glide_context();
        let tail = context.tail();
        let known = tail.trim_end_matches(|c: char| !c.is_whitespace());
        (field.answered && !field.moved && !known.is_empty()).then(|| tail.to_string())
    }

    /// Before a key: the cursor may be elsewhere since the last one
    pub fn follow_cursor(&mut self) {
        if !self.word_field() {
            return;
        }
        let field = field::look();
        let before = match &field.text {
            Some(text) if field.active => {
                if self.writing.restart(text) {
                    self.glide_restarted(Context::new(&text.before));
                    return;
                }
                let late = |(typed, _): &(Instant, String)| typed.elapsed() <= field::LAG;
                if self.writing.follow(&text.before).is_some()
                    || self.writing.history.front().is_some_and(late)
                {
                    return;
                }
                text.before.as_str()
            }
            _ if field.moved => "",
            _ => return,
        };
        self.writing.forget();
        self.forget_glided();
        field::settled();
        let context = Context::new(before);
        self.set_glide_context(context);
    }

    pub fn reset_writing(&mut self) {
        self.writing.forget();
    }

    /// The keyboard opens, so words may follow
    pub fn prepare_writing(&mut self) {
        if (self.config.autocorrect || self.config.suggestions)
            && self.writing_field()
            && let Some(dictionary) = self.load_dictionary()
        {
            dictionary.warm();
            self.writing.learned();
        }
    }

    pub fn load_dictionary(&mut self) -> Option<Dictionary> {
        if self.writing.dictionary.is_none() {
            self.writing.dictionary = self.group_name().and_then(Dictionary::load);
        }
        self.writing.dictionary
    }

    /// Whether all of the word was just tapped, letter by letter
    fn is_tapped(&self, word: &str) -> bool {
        let letters = self.writing.letters.iter().map(|(letter, _)| *letter);
        !word.is_empty() && letters.eq(word.chars())
    }

    /// How the letters of a word were tapped, as far as that is known
    fn taps(&self, word: &str) -> Vec<Tap> {
        let known = self.is_tapped(word);
        let place = |at: usize| self.writing.letters.get(at).filter(|_| known)?.1;
        let keys = self.tablet_letter_keys();
        (word.chars().enumerate())
            .filter_map(|(at, letter)| Tap::new(letter, place(at), &keys))
            .collect()
    }

    /// Whether the user has typed this word before and meant it
    fn is_own(&mut self, word: &str) -> bool {
        self.writing.learned().knows(word)
    }

    /// Exchange the word before the cursor. `before` is the text before it.
    fn exchange(&mut self, before: &str, typed: &str, word: &str) {
        let same = (typed.chars().zip(word.chars()))
            .take_while(|(a, b)| a == b)
            .count();
        let mut context = Context::new(before);
        word.chars().take(same).for_each(|c| context.push(c));
        for _ in typed.chars().skip(same) {
            self.repeat_tablet_key("BKSP");
        }
        self.set_glide_context(context);
        for c in word.chars().skip(same) {
            self.type_tablet_char(c);
        }
    }

    /// A character follows that ends a word: correct it first. Returns what to remember about it.
    pub fn correct_word(&mut self) -> Option<(String, String)> {
        if !self.config.autocorrect || self.tablet_modified() || !self.writing_field() {
            return None;
        }
        let dictionary = self.load_dictionary()?;
        let text = self.certain_text()?;
        let (before, typed, last) = last_word(&text)?;
        if !self.is_tapped(typed) || self.is_own(typed) {
            return None;
        }
        let taps = self.taps(typed);
        let found = dictionary.find(&taps, last, 4);
        let word = (dictionary.correct(typed, &taps, last, &found))
            .filter(|word| word.chars().all(|c| self.has_tablet_stroke(c)));
        let Some(word) = word else {
            if !dictionary.knows(typed) && typed.chars().count() > 1 {
                self.writing.learned().count(typed);
            }
            return None;
        };
        self.exchange(before, typed, &word);
        Some((typed.to_string(), word))
    }

    /// Type a character that is no part of a word, after correcting the word before it
    pub fn end_word(&mut self, end: char, type_it: impl FnOnce(&mut Self)) {
        let fixed = ends_word(end).then(|| self.correct_word()).flatten();
        self.writing.letters.clear();
        type_it(self);
        self.writing.fixed = fixed.map(|(typed, word)| Fixed {
            typed,
            word,
            end,
            text: self.glide_context().tail().to_string(),
        });
    }

    /// Backspace right after a correction brings back what was typed. The user wants that word, so
    /// it is not corrected again. Returns whether that was done.
    pub fn take_back_correction(&mut self) -> bool {
        let Some(fixed) = self.writing.fixed.take() else {
            return false;
        };
        let Some(text) = self
            .certain_text()
            .filter(|text| text.ends_with(&fixed.text))
        else {
            return false;
        };
        let end = format!("{}{}", fixed.word, fixed.end);
        let Some(before) = text.strip_suffix(&end) else {
            return false;
        };
        self.exchange(before, &end, &format!("{}{}", fixed.typed, fixed.end));
        self.writing.learned().learn(&fixed.typed);
        self.writing.letters.clear();
        true
    }

    /// Put a word that is offered in the place of what was typed
    pub fn choose_offer(&mut self, word: &str) {
        let offer = (self.writing.offers.iter())
            .find(|offer| offer.word == word)
            .cloned();
        let (Some(offer), Some(text)) = (offer, self.certain_text()) else {
            return;
        };
        let Some((before, typed, _)) = last_word(&text) else {
            return;
        };
        if offer.typed {
            let corrected = self.writing.offers.iter().any(|offer| offer.next);
            if corrected
                || self
                    .load_dictionary()
                    .is_some_and(|words| !words.knows(typed))
            {
                self.writing.learned().learn(typed);
            }
        } else {
            self.writing.learned().forget(typed);
            self.exchange(before, typed, &offer.word);
        }
        self.use_tablet_shift();
        // The next letter brings the space
        let mut context = Context::new(before);
        offer.word.chars().for_each(|c| context.push(c));
        context.end_word();
        self.set_glide_context(context);
        self.writing.letters.clear();
        self.writing.offers.clear();
        self.writing.changed = false;
    }

    /// A key was pressed: look for words that may be meant, and for the beginning of a sentence
    pub fn update_offers(&mut self) {
        if !std::mem::take(&mut self.writing.changed) {
            return;
        }
        self.writing.offers.clear();
        if !self.writing_field() {
            return;
        }
        let start = Instant::now();
        let Some(text) = self.certain_text() else {
            return;
        };
        let ended = text.ends_with([' ', '\n']) || text.is_empty() && field::look().capitals;
        if self.config.autocorrect && ended && !field::look().small {
            let context = Context::new(&text);
            if context.is_sentence_start() || text.is_empty() {
                self.latch_tablet_shift();
            }
        }
        if !self.config.suggestions {
            return;
        }
        let (Some(dictionary), Some((_, typed, last))) = (self.load_dictionary(), last_word(&text))
        else {
            return;
        };
        let shape = Shape::of(typed);
        let mut offers: Vec<Offer> = Vec::with_capacity(OFFERS);
        let mut offer = |word: String, typed: bool, next: bool| {
            if offers.len() < OFFERS && !offers.iter().any(|offer| offer.word == word) {
                offers.push(Offer { word, typed, next });
            }
        };
        if typed.is_empty() {
            if let Some(last) = last {
                let shape = if last.is_empty() {
                    Shape::First
                } else {
                    Shape::Small
                };
                for word in dictionary.next(last, OFFERS) {
                    offer(shape.apply(word), false, false);
                }
            }
        } else {
            let taps = self.taps(typed);
            let found = dictionary.find(&taps, last, OFFERS + 1);
            let own = self.is_own(typed);
            offer(typed.to_string(), true, false);
            if self.config.autocorrect
                && !own
                && self.is_tapped(typed)
                && let Some(word) = dictionary.correct(typed, &taps, last, &found)
            {
                offer(word, false, true);
            }
            let learned: Vec<String> = (self.writing.learned().beginning(typed))
                .filter(|word| word.len() > typed.len())
                .take(1)
                .map(|word| shape.apply(word))
                .collect();
            learned
                .into_iter()
                .for_each(|word| offer(word, false, false));
            for Found { word, .. } in found {
                offer(shape.apply(word), false, false);
            }
        }
        self.writing.offers = offers;
        log::debug!("words took {:?}", start.elapsed());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_are_told_from_other_things() {
        assert_eq!(
            last_word("I like teh"),
            Some(("I like ", "teh", Some("like")))
        );
        assert_eq!(last_word("teh"), Some(("", "teh", Some(""))));
        assert_eq!(last_word("It is. teh"), Some(("It is. ", "teh", Some(""))));
        assert_eq!(last_word("so, teh"), Some(("so, ", "teh", None)));
        assert_eq!(last_word("don't"), Some(("", "don't", Some(""))));
        assert_eq!(last_word("(teh"), Some(("(", "teh", None)));
        assert_eq!(last_word("'teh"), Some(("'", "teh", None)));
        assert_eq!(last_word("well-knwon"), Some(("well-", "knwon", None)));
        assert_eq!(last_word("one "), Some(("one ", "", Some("one"))));
        for other in [
            "example.com",
            "me@exmaple",
            "/usr/bni",
            "snake_caes",
            "x86",
            "file.tx",
            "~/doc",
            "a+b",
            "h4llo",
            "#teh",
            "@teh",
            "--hepl=no",
            "$HOEM",
            "--hepl",
        ] {
            assert_eq!(last_word(other), None, "{other}");
        }
    }

    #[test]
    fn a_field_may_be_emptied_silently() {
        let typed = |text: &str| {
            let mut writing = Writing::default();
            let mut context = Context::default();
            for c in text.chars() {
                context.push(c);
                writing.letter_typed(c);
                writing.typed(&context);
            }
            writing
        };
        let text = |before: &str, whole| Text {
            before: before.to_string(),
            inside: false,
            whole,
        };
        let mut writing = typed("sentteh");
        assert!(writing.restart(&text("teh", true)));
        assert_eq!(writing.follow("teh").as_deref(), Some("teh"));
        assert_eq!(writing.follow("t").as_deref(), Some("teh"));
        assert_eq!(writing.letters.len(), 3);
        // There is more text, so the cursor may have moved
        assert!(!typed("sentteh").restart(&text("teh", false)));
        // It is late, or something else
        assert!(!typed("so so").restart(&text("so", true)));
        assert!(!typed("so").restart(&text("no", true)));
    }

    #[test]
    fn text_is_certain_only_as_it_was_typed() {
        let mut writing = Writing::default();
        let mut context = Context::default();
        for c in " teh".chars() {
            context.push(c);
            writing.typed(&context);
        }
        let follow = |before: &str| writing.follow(before);
        assert_eq!(follow("so teh").as_deref(), Some("so teh"));
        // The application is a little late
        assert_eq!(follow("so t").as_deref(), Some("so teh"));
        // The cursor is elsewhere
        assert_eq!(follow("so"), None);
        assert_eq!(follow(""), None);
        let long_ago = Instant::now() - 2 * field::LAG;
        writing
            .history
            .iter_mut()
            .for_each(|(typed, _)| *typed = long_ago);
        assert_eq!(writing.follow("so te"), None);
        assert_eq!(writing.follow("so teh").as_deref(), Some("so teh"));
    }
}
