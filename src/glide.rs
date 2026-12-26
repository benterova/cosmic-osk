// SPDX-License-Identifier: GPL-3.0-only

//! Swipe typing for the tablet layout: a finger goes over the letters of a word without lifting.
//!
//! The words come from [`crate::swipe`]. This part tells such a path from taps and from a swipe
//! down that throws the keyboard away, types the word with the space before it, and offers other
//! words in a row above the keys. The row makes the keyboard taller for a while, because there the
//! keys stay where they are and nothing of the application is covered.
//!
//! What was typed last is kept in memory as long as spaces and capitals depend on it, and only for
//! fields in which swipe typing is offered. It is neither logged nor stored.

use cosmic::{
    Element, Theme,
    app::Task,
    iced::{
        Border, Color, Length, Point, Rectangle, Size,
        advanced::{Layout, Widget, layout, mouse, renderer, widget::Tree},
    },
};
use std::{
    thread::JoinHandle,
    time::{Duration, Instant},
};
use xkbcommon::xkb;

use crate::{
    App, Message,
    kernel::Hurry,
    layouts::Purpose,
    sentence::Sentence,
    spell::Dictionary,
    swipe::{self, Match},
    tablet::{Msg, Press},
    words::{Keys, Place},
    writing::last_word,
};

/// How far a finger goes until its path is that of a word. It may still turn out to be a tap.
const START: f32 = 38.0;
/// How far a finger goes until it is no long press any more
const MOVING: f32 = 16.0;
/// How far a finger may leave the first key and still tap it
const SLOP: f32 = 12.0;
/// How far below the letters a quick word may end, in keys, as "in" and "I'm" often do
const OVERSHOOT: f32 = 0.5;
/// A finger that went this far within `UNDERWAY_TIME` does not rest, however slow it is
const UNDERWAY: f32 = 8.0;
const UNDERWAY_TIME: Duration = Duration::from_millis(150);
/// How long other words are offered
const OFFER: Duration = Duration::from_secs(10);
/// Largest number of other words that are offered
pub const OTHERS: usize = 4;
/// Paths that are farther from every word, in keys, type nothing
const FARTHEST: f32 = 1.2;
/// The same if the path may as well be a swipe down that was too short
const FARTHEST_DOWN: f32 = 0.75;
/// Number of characters that are remembered. Those that an application tells have to end with them.
const TAIL: usize = 32;
const _: () = assert!(TAIL < crate::field::TAIL);
/// A text field that is reported this soon after typing is still the same one
const ECHO: Duration = Duration::from_millis(500);
/// Layouts for which words make no sense, whether chosen by hand or for the text field
const WORDLESS: &[&str] = &[
    "terminal", "url", "email", "password", "pin", "number", "phone",
];
/// Words with a full stop that do not end a sentence
const ABBREVIATED: &[&str] = &["mr", "mrs", "dr", "vs", "etc", "st"];

/// The path of a finger that came down on a letter
#[derive(Debug)]
pub struct Trace {
    points: Vec<(Point, Instant)>,
    /// The first key
    origin: Rectangle,
    keys: Keys,
    /// The keys with letters, if it came down on another key
    ahead: Vec<Rectangle>,
    /// Below this a finger does not look for a letter
    bottom: f32,
    /// Height of the surface when the finger came down, which its places refer to
    pub height: f32,
    /// The finger left the first key
    left: bool,
    /// How far it may go on the first key and still tap it, if that is limited
    limit: Option<f32>,
    /// It went straight down so fast that it may not look for a letter
    fell: bool,
    /// How far it went sideways and down
    extent: Size,
    /// It has begun, so that a word is wanted soon
    pub hurry: Option<Hurry>,
}

impl Trace {
    pub fn new(
        point: Point,
        now: Instant,
        origin: Rectangle,
        letters: &[(char, Rectangle)],
        height: f32,
    ) -> Self {
        let keys = Keys::new(
            letters.iter().map(|(letter, rect)| {
                let center = rect.center();
                (*letter, (center.x, center.y))
            }),
            (origin.width, origin.height),
        );
        let mut ahead: Vec<_> = letters.iter().map(|(_, rect)| *rect).collect();
        if ahead.contains(&origin) {
            ahead.clear();
        }
        let bottom = letters
            .iter()
            .map(|(_, rect)| rect.y + rect.height)
            .fold(0.0, f32::max)
            + OVERSHOOT * origin.height;
        Self {
            points: vec![(point, now)],
            origin,
            keys,
            ahead,
            bottom,
            height,
            left: false,
            limit: None,
            fell: false,
            extent: Size::ZERO,
            hurry: None,
        }
    }

    /// For a key that does harm if a word begins on it: going over a third of the key is no tap
    pub fn limited(mut self) -> Self {
        self.limit = Some((self.origin.width / 3.0).max(START));
        self
    }

    /// The finger moved. `falling` tells whether it goes down so fast that it may be no word.
    pub fn push(&mut self, point: Point, now: Instant, falling: bool) {
        let start = self.points[0].0;
        self.extent.width = self.extent.width.max((point.x - start.x).abs());
        self.extent.height = self.extent.height.max(point.y - start.y);
        let outside = crate::tablet::distance(&self.origin, point) > SLOP;
        self.left |= match self.limit {
            None => outside,
            // A tap at the edge of the key that wanders off is still one
            Some(limit) => {
                let moved = (point - start).x.hypot((point - start).y);
                moved >= limit || outside && moved >= START
            }
        };
        self.fell |= falling && self.is_straight_down();
        let resting = matches!(&self.points[..], [.., a, b] if a.0 == b.0);
        match self.points.last_mut() {
            // A finger that rests must not fill the memory
            Some(last) if last.0 == point && resting => last.1 = now,
            _ => self.points.push((point, now)),
        }
    }

    fn end(&self) -> Point {
        self.points[self.points.len() - 1].0
    }

    fn moved(&self) -> f32 {
        let moved = self.end() - self.points[0].0;
        moved.x.hypot(moved.y)
    }

    pub fn is_begun(&self) -> bool {
        if self.limit.is_some() {
            self.left
        } else {
            self.moved() >= START
        }
    }

    /// Whether the finger still moves, so that it may be a slow start of a word
    pub fn is_underway(&self, now: Instant) -> bool {
        let before = self
            .points
            .iter()
            .rev()
            .find(|(_, at)| now.saturating_duration_since(*at) >= UNDERWAY_TIME)
            .unwrap_or(&self.points[0]);
        let moved = self.end() - before.0;
        moved.x.hypot(moved.y) >= UNDERWAY
    }

    /// Whether the finger is on its way and does not rest on its key
    pub fn is_moving(&self) -> bool {
        self.moved() >= MOVING
    }

    fn is_straight_down(&self) -> bool {
        self.extent.height > 1.5 * self.extent.width
    }

    /// What a finger did that lifts now
    fn result(&self) -> Traced {
        if !self.left {
            return Traced::Tap;
        }
        if !self.fell || !self.is_straight_down() {
            return Traced::Word;
        }
        let down = self.end().y - self.points[0].0.y;
        if down < 0.4 * self.extent.height || self.end().y > self.bottom {
            Traced::Nothing
        } else {
            Traced::MaybeWord
        }
    }

    /// Where the finger was, and after how many milliseconds. The way from another key to the first
    /// letter is no part of the word.
    fn path(&self) -> Vec<(Place, f32)> {
        let on_letter = |(point, _): &(Point, _)| self.ahead.iter().any(|key| key.contains(*point));
        let first = self.points.iter().position(on_letter).unwrap_or(0);
        let start = self.points[first].1;
        (self.points[first..].iter())
            .map(|(p, at)| {
                let after = at.saturating_duration_since(start);
                ((p.x, p.y), after.as_secs_f32() * 1000.0)
            })
            .collect()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Traced {
    /// The finger stayed on its key
    Tap,
    Word,
    /// A word if there is one that fits well
    MaybeWord,
    /// It began to throw the keyboard away, but went back or not far enough
    Nothing,
}

/// The text before the cursor, as far as the keyboard typed it itself
#[derive(Clone, Default)]
pub struct Context {
    tail: String,
    /// A word that was swiped comes right before the cursor
    after_word: bool,
}

impl Context {
    pub fn new(text: &str) -> Self {
        let mut context = Self::default();
        text.chars().for_each(|c| context.push(c));
        context
    }

    pub fn tail(&self) -> &str {
        &self.tail
    }

    /// A word is complete that comes right before the cursor
    pub fn end_word(&mut self) {
        self.after_word = !self.tail.is_empty();
    }

    pub fn push(&mut self, c: char) {
        self.after_word = false;
        if c.is_control() {
            // Enter may as well have sent the text
            self.tail.clear();
            return;
        }
        self.tail.push(c);
        let count = self.tail.chars().count();
        if count > TAIL {
            self.tail = self.tail.chars().skip(count - TAIL).collect();
        }
    }

    /// The last character was deleted
    pub fn pop(&mut self) {
        self.after_word = false;
        self.tail.pop();
    }

    /// Whether a word needs a space before it
    fn wants_space(&self) -> bool {
        self.tail
            .chars()
            .next_back()
            .is_some_and(|c| c.is_alphanumeric() || ",.;:!?)]}%…".contains(c))
    }

    /// Whether the last sentence is known to have ended
    pub fn is_sentence_start(&self) -> bool {
        let text = self.tail.trim_end();
        let Some(rest) = text.strip_suffix(['.', '!', '?']) else {
            return false;
        };
        if !text.ends_with('.') {
            return true;
        }
        let word = rest.rsplit(char::is_whitespace).next().unwrap_or_default();
        // Not after "e.g.", initials, numbers and dots
        word.chars().filter(|c| c.is_alphabetic()).count() > 1
            && !word.contains('.')
            && !ABBREVIATED.contains(&word.to_lowercase().as_str())
    }
}

/// How a word is written
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Case {
    AsListed,
    First,
    All,
}

impl Case {
    fn apply(self, word: &str) -> String {
        match self {
            Self::AsListed => word.to_string(),
            Self::All => word.to_uppercase(),
            Self::First => {
                let mut chars = word.chars();
                chars
                    .next()
                    .map(|first| first.to_uppercase().chain(chars).collect())
                    .unwrap_or_default()
            }
        }
    }
}

/// The last word, as long as it can be exchanged or taken back
struct Typed {
    word: String,
    others: Vec<String>,
    /// A space was typed before it
    space: bool,
    /// The text before both
    before: Context,
}

#[derive(Default)]
pub struct Glide {
    context: Context,
    typed: Option<Typed>,
    /// The text before a word that is being traced, and what may follow it
    sentence: Option<(String, JoinHandle<Sentence>)>,
    /// The last time that a key was pressed
    last_key: Option<Instant>,
    /// Number of the last word while the row with other words is there
    row: Option<u64>,
    last_row: u64,
    /// The field has changed while a finger was down, so the row goes later
    row_leaves: bool,
}

impl Glide {
    /// Something was typed, or the cursor moved
    pub fn typed(&mut self) {
        self.context = Context::default();
        self.typed = None;
        self.last_key = Some(Instant::now());
    }

    fn is_quiet(&self, time: Duration) -> bool {
        self.last_key.is_none_or(|last| last.elapsed() > time)
    }

    fn forget(&mut self) {
        self.context = Context::default();
        self.typed = None;
    }

    pub fn has_row(&self) -> bool {
        self.row.is_some()
    }

    /// Whether other words can take the place of the last one
    pub fn has_others(&self) -> bool {
        self.typed.is_some()
    }

    /// Other words for the last one, padded with empty ones
    pub fn others(&self) -> Vec<String> {
        let mut others = self
            .typed
            .as_ref()
            .map(|typed| typed.others.clone())
            .unwrap_or_default();
        others.resize(OTHERS, String::new());
        others
    }
}

impl App {
    /// Whether a finger can trace words now
    pub fn glide_offered(&self) -> bool {
        // There is no focused window on the lock screen, and none before the login
        self.glide_field()
            && self.group_name().is_some_and(Dictionary::has_language)
            && !self.xkb_state.as_ref().is_some_and(|state| {
                state.mod_name_is_active(xkb::MOD_NAME_CAPS, xkb::STATE_MODS_EFFECTIVE)
            })
    }

    /// Whether words make sense in the text field and can be swiped
    fn glide_field(&self) -> bool {
        self.config.swipe_typing && self.word_field()
    }

    /// Whether words make sense in the text field
    pub fn word_field(&self) -> bool {
        self.config.tablet_layout
            && self.voice.is_harmless()
            && !matches!(self.layer, crate::Layer::Overlay)
            && matches!(
                self.tablet_purpose(),
                Purpose::Normal | Purpose::Alpha | Purpose::Name
            )
            && self
                .tablet_layout_ids()
                .iter()
                .all(|id| !WORDLESS.contains(&id.as_str()))
    }

    /// Whether no key was pressed for some time
    pub fn quiet_for(&self, time: Duration) -> bool {
        self.glide.is_quiet(time)
    }

    /// What the keyboard typed before the cursor. Typing a key forgets it.
    pub fn glide_context(&self) -> Context {
        self.glide.context.clone()
    }

    /// The keyboard typed something after what it had typed before
    pub fn set_glide_context(&mut self, context: Context) {
        if self.word_field() {
            self.writing.typed(&context);
            self.glide.context = context;
        }
    }

    /// The application has removed what was before this
    pub fn glide_restarted(&mut self, context: Context) {
        self.glide.typed = None;
        self.glide.context = context;
    }

    /// The cursor is elsewhere
    pub fn forget_glided(&mut self) {
        self.glide.forget();
    }

    /// The keyboard is hidden
    pub fn reset_glide(&mut self) {
        // The networks need no memory until the next word
        crate::kernel::leave(crate::encoder::weights());
        crate::kernel::leave(crate::sentence::weights());
        self.reset_writing();
        self.glide = Glide {
            last_row: self.glide.last_row,
            ..Glide::default()
        };
    }

    /// Another text field or window may have the focus
    pub fn glide_focus_moved(&mut self) -> Task<Message> {
        if self.quiet_for(ECHO) {
            self.glide.forget();
            self.reset_writing();
            if let Some(id) = self.glide.row
                && self.tablet_touched()
            {
                // The keys must not move under a finger. If it traces a word, the row is needed.
                self.glide.row_leaves = true;
                return Task::batch([self.refresh_glide(), row_over(id)]);
            }
            return self.close_glide_row();
        }
        self.refresh_glide()
    }

    /// Remove the row of other words where words make no sense
    pub fn refresh_glide(&mut self) -> Task<Message> {
        if self.glide_field() {
            return self.resize_tablet();
        }
        self.glide.typed = None;
        if !self.word_field() {
            self.glide.forget();
            self.reset_writing();
        }
        self.close_glide_row()
    }

    fn close_glide_row(&mut self) -> Task<Message> {
        self.glide.row = None;
        self.resize_tablet()
    }

    fn open_glide_row(&mut self) -> Task<Message> {
        self.glide.last_row += 1;
        let id = self.glide.last_row;
        self.glide.row = Some(id);
        self.glide.row_leaves = false;
        Task::batch([self.resize_tablet(), row_over(id)])
    }

    pub fn glide_row_over(&mut self, id: u64) -> Task<Message> {
        if self.glide.row != Some(id) {
            return Task::none();
        }
        if self.tablet_touched() {
            // A finger may be on one of the words, and the keys must not move under it
            return row_over(id);
        }
        if self.glide.row_leaves {
            return self.close_glide_row();
        }
        // The row stays, empty, until the field changes. Removing it would resize the app in
        // front now and again with the next word.
        self.glide.typed = None;
        Task::none()
    }

    /// Get the words before the finger lifts
    pub fn load_words(&mut self) {
        if let Some(dictionary) = self.load_dictionary() {
            dictionary.warm();
            crate::encoder::warm();
            let (text, _) = self.glide_line();
            let before = text.clone();
            let sentence = std::thread::spawn(move || Sentence::new(&dictionary, &before));
            self.glide.sentence = Some((text, sentence));
        }
    }

    /// The line before the cursor without spaces at its end, and whether it is certain
    fn glide_line(&self) -> (String, bool) {
        let certain = self.certain_text();
        let text = (certain.as_deref()).unwrap_or(self.glide.context.tail());
        let line = text.rsplit('\n').next().unwrap_or_default().trim_end();
        (line.to_string(), certain.is_some())
    }

    /// A finger that traced a word lifts, or the next one comes down
    pub fn finish_glide(&mut self, press: &Press, trace: &Trace) -> Task<Message> {
        let now = Instant::now();
        let farthest = match trace.result() {
            Traced::Tap => return self.tap_tablet_key(press),
            Traced::Nothing => return Task::none(),
            Traced::Word => FARTHEST,
            Traced::MaybeWord => FARTHEST_DOWN,
        };
        self.follow_cursor();
        let Some(dictionary) = self.load_dictionary() else {
            return Task::none();
        };
        let (line, certain) = self.glide_line();
        let sentence = (self.glide.sentence.take())
            .filter(|(text, _)| *text == line)
            .and_then(|(_, sentence)| sentence.join().ok())
            .unwrap_or_else(|| Sentence::new(&dictionary, &line));
        // With the space that will come before the word
        let spaced = format!("{line} ");
        let last = if line.is_empty() {
            certain.then_some("")
        } else {
            last_word(&spaced).and_then(|(.., last)| last)
        };
        let mut matches = swipe::find(
            &dictionary,
            self.writing.learned().all(),
            &trace.path(),
            &trace.keys,
            (&sentence, last),
            OTHERS + 4,
        );
        log::debug!(
            "a path of {} points took {:?}",
            trace.points.len(),
            now.elapsed()
        );
        // Text that does not come from keys could overtake them
        matches.retain(|found| found.word.chars().all(|c| self.has_tablet_stroke(c)));
        let mut matches = matches.iter();
        let first = matches.next().filter(|first| first.distance <= farthest);
        let Some(Match { word, .. }) = first else {
            return Task::none();
        };

        // A word that was tapped ends here, as with a space
        if self.glide.context.wants_space() {
            self.correct_word();
        }
        let before = self.glide_context();
        let case = match self.tablet_shift_case() {
            Some(true) => Case::All,
            Some(false) => Case::First,
            None if before.is_sentence_start() => Case::First,
            None => Case::AsListed,
        };
        let mut others: Vec<String> = Vec::with_capacity(OTHERS);
        let word = case.apply(word);
        for other in matches.map(|found| case.apply(&found.word)) {
            if others.len() < OTHERS && other != word && !others.contains(&other) {
                others.push(other);
            }
        }
        let space = before.wants_space();
        if space {
            self.type_tablet_char(' ');
        }
        self.type_glided(&word);
        self.use_tablet_shift();
        self.glide.typed = Some(Typed {
            word,
            others,
            space,
            before,
        });
        self.open_glide_row()
    }

    /// Type a word with keys
    fn type_glided(&mut self, word: &str) {
        for c in word.chars() {
            self.type_tablet_char(c);
        }
        self.glide.context.end_word();
    }

    /// Whether a letter that is tapped now belongs to the next word
    pub fn wants_space_after_glide(&self) -> bool {
        self.glide.context.after_word
    }

    /// Exchange the last word
    pub fn choose_glided(&mut self, word: &str) -> Task<Message> {
        let Some(mut typed) = self.glide.typed.take() else {
            return Task::none();
        };
        let Some(place) = typed.others.iter_mut().find(|other| *other == word) else {
            self.glide.typed = Some(typed);
            return Task::none();
        };
        std::mem::swap(place, &mut typed.word);
        // The old word is in its place now
        for _ in place.chars() {
            self.repeat_tablet_key("BKSP");
        }
        let mut context = typed.before.clone();
        if typed.space {
            context.push(' ');
        }
        self.set_glide_context(context);
        self.type_glided(&typed.word);
        self.glide.typed = Some(typed);
        self.open_glide_row()
    }

    /// Backspace right after a word takes it back. Returns how many characters that are and what
    /// is before them.
    pub fn take_glided(&mut self) -> Option<(usize, Context)> {
        let typed = self.glide.typed.take()?;
        let count = typed.word.chars().count() + usize::from(typed.space);
        Some((count, typed.before))
    }
}

fn row_over(id: u64) -> Task<Message> {
    Task::future(async move {
        tokio::time::sleep(OFFER).await;
        cosmic::action::app(Message::Tablet(Msg::OtherWordsOver(id)))
    })
}

/// Draws the last part of a finger's path
pub struct Trail {
    points: Vec<Point>,
}

impl Trail {
    /// Length that is drawn
    const LENGTH: f32 = 600.0;
    const STEP: f32 = 4.0;
    const WIDTH: f32 = 9.0;

    /// `shift` is how much further down the keys are than when the finger came down
    pub fn new(trace: &Trace, shift: f32) -> Self {
        let mut points = Vec::new();
        let mut left = Self::LENGTH;
        // From the finger backwards
        for pair in trace.points.windows(2).rev() {
            let (to, from) = (pair[1].0, pair[0].0);
            let way = from - to;
            let length = way.x.hypot(way.y);
            let steps = (length / Self::STEP).ceil().max(1.0);
            for step in 0..steps as usize {
                points
                    .push(to + way * (step as f32 / steps) + cosmic::iced::Vector::new(0.0, shift));
            }
            left -= length;
            if left <= 0.0 {
                break;
            }
        }
        Self { points }
    }
}

impl<Message> Widget<Message, Theme, cosmic::Renderer> for Trail {
    fn size(&self) -> Size<Length> {
        Size::new(Length::Fill, Length::Fill)
    }

    fn layout(
        &mut self,
        _tree: &mut Tree,
        _renderer: &cosmic::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        layout::atomic(limits, Length::Fill, Length::Fill)
    }

    fn draw(
        &self,
        _tree: &Tree,
        renderer: &mut cosmic::Renderer,
        theme: &Theme,
        _style: &renderer::Style,
        layout: Layout<'_>,
        _cursor: mouse::Cursor,
        _viewport: &Rectangle,
    ) {
        use renderer::Renderer;

        let bounds = layout.bounds();
        let color = Color::from(theme.cosmic().accent.base);
        let count = self.points.len().max(1) as f32;
        // The newest points come last, on top of the others
        for (index, point) in self.points.iter().enumerate().rev() {
            let rest = 1.0 - index as f32 / count;
            let width = Self::WIDTH * (0.4 + 0.6 * rest);
            renderer.fill_quad(
                renderer::Quad {
                    bounds: Rectangle {
                        x: bounds.x + point.x - width / 2.0,
                        y: bounds.y + point.y - width / 2.0,
                        width,
                        height: width,
                    },
                    border: Border {
                        radius: (width / 2.0).into(),
                        ..Border::default()
                    },
                    ..renderer::Quad::default()
                },
                Color {
                    a: 0.15 + 0.6 * rest,
                    ..color
                },
            );
        }
    }
}

impl<'a, Message: 'a> From<Trail> for Element<'a, Message> {
    fn from(trail: Trail) -> Self {
        Self::new(trail)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a finger did over keys of 80 by 80 pixels that is at each point after that many
    /// milliseconds
    fn result(points: &[(f32, f32, u64)]) -> Traced {
        let start = Instant::now();
        let rows = ["qwertyuiop", "asdfghjkl", "zxcvbnm"];
        let mut letters = Vec::new();
        for (row, line) in rows.iter().enumerate() {
            for (column, letter) in line.chars().enumerate() {
                let corner = Point::new(column as f32 * 80.0, row as f32 * 80.0);
                letters.push((letter, Rectangle::new(corner, Size::new(80.0, 80.0))));
            }
        }
        let first = Point::new(points[0].0, points[0].1);
        let origin = letters
            .iter()
            .map(|(_, rect)| *rect)
            .find(|rect| rect.contains(first))
            .unwrap();
        let mut trace = Trace::new(first, start, origin, &letters, 330.0);
        let mut last = points[0];
        for next in &points[1..] {
            for step in 1..=10 {
                let part = step as f32 / 10.0;
                let point = Point::new(
                    last.0 + part * (next.0 - last.0),
                    last.1 + part * (next.1 - last.1),
                );
                let ms = last.2 + (next.2 - last.2) * step / 10;
                let moved = point - first;
                let falling = moved.y >= 44.0 && moved.y > 1.5 * moved.x.abs() && ms <= 300;
                trace.push(point, start + Duration::from_millis(ms), falling);
            }
            last = *next;
        }
        trace.result()
    }

    #[test]
    fn a_tap_and_a_word_are_told_apart() {
        // Within the first key and a little beyond
        assert_eq!(result(&[(5.0, 40.0, 0), (75.0, 45.0, 90)]), Traced::Tap);
        assert_eq!(result(&[(40.0, 40.0, 0), (90.0, 40.0, 60)]), Traced::Tap);
        // To another letter, also straight down if that takes time
        assert_eq!(result(&[(40.0, 40.0, 0), (300.0, 40.0, 200)]), Traced::Word);
        assert_eq!(
            result(&[(40.0, 40.0, 0), (40.0, 200.0, 1300)]),
            Traced::Word
        );
        // Faster it may be a swipe down that was too short
        assert_eq!(
            result(&[(40.0, 30.0, 0), (45.0, 150.0, 110)]),
            Traced::MaybeWord
        );
        // Such a swipe that leaves the letters or goes back
        assert_eq!(
            result(&[(40.0, 30.0, 0), (45.0, 300.0, 250)]),
            Traced::Nothing
        );
        let back = [(40.0, 30.0, 0), (45.0, 190.0, 100), (45.0, 40.0, 250)];
        assert_eq!(result(&back), Traced::Nothing);
    }

    #[test]
    fn little_is_a_tap_on_a_limited_key() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        // Backspace in both orientations
        for (width, limit) in [(184.0, 61.0), (113.0, 38.0)] {
            let key = Rectangle::new(Point::new(600.0, 160.0), Size::new(width, 70.0));
            let begin = |x| Trace::new(Point::new(x, 190.0), start, key, &[], 330.0).limited();
            let mut trace = begin(700.0);
            trace.push(Point::new(700.0 - limit + 2.0, 190.0), at(100), false);
            assert!(!trace.is_begun());
            assert_eq!(trace.result(), Traced::Tap);
            assert!(trace.is_underway(at(110)));
            assert!(!trace.is_underway(at(300)));
            trace.push(Point::new(700.0 - limit - 2.0, 190.0), at(310), false);
            assert!(trace.is_begun());
            // Also when it comes back
            trace.push(Point::new(700.0, 190.0), at(400), false);
            assert_eq!(trace.result(), Traced::Word);
            // Off the edge
            let mut trace = begin(605.0);
            trace.push(Point::new(585.0, 190.0), at(50), false);
            assert_eq!(trace.result(), Traced::Tap);
            trace.push(Point::new(560.0, 190.0), at(80), false);
            assert_eq!(trace.result(), Traced::Word);
        }
    }

    fn context(text: &str) -> Context {
        let mut context = Context::default();
        text.chars().for_each(|c| context.push(c));
        context
    }

    #[test]
    fn spaces_and_capitals_need_known_text() {
        assert!(!context("").wants_space());
        for text in ["word", "3", "word,", "end.", "(so)"] {
            assert!(context(text).wants_space(), "{text}");
        }
        for text in ["word ", "(", "\"", "https:/", "me@", "word\n"] {
            assert!(!context(text).wants_space(), "{text}");
        }
        for text in ["It ends.", "It ends. ", "Really?", "Oh!  "] {
            assert!(context(text).is_sentence_start(), "{text}");
        }
        for text in [
            "", "word", "word,", "e.g.", "Mr.", "3.", "J.", "...", "end.\n",
        ] {
            assert!(!context(text).is_sentence_start(), "{text}");
        }
        let mut deleted = context("word.x");
        deleted.pop();
        assert!(deleted.is_sentence_start());
    }

    #[test]
    fn little_is_remembered() {
        let long = context(&"grüße ".repeat(50));
        assert_eq!(long.tail.chars().count(), TAIL);
        assert!(long.tail.ends_with("grüße "));
    }

    #[test]
    fn case_applies_to_words() {
        assert_eq!(Case::First.apply("it's"), "It's");
        assert_eq!(Case::All.apply("it's"), "IT'S");
        assert_eq!(Case::AsListed.apply("I'm"), "I'm");
        assert_eq!(Case::First.apply("iPhone"), "IPhone");
    }
}
