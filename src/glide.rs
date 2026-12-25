// SPDX-License-Identifier: GPL-3.0-only

//! Swipe typing for the tablet layout: a finger goes over the letters of a word without lifting.
//!
//! The words come from [`crate::words`]. This part tells such a path from taps and from a swipe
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
use std::time::{Duration, Instant};
use xkbcommon::xkb;

use crate::{
    App, Message,
    layouts::Purpose,
    tablet::{Msg, Press},
    words::{Keys, Match, Place, Words},
};

/// How far a finger goes until its path is that of a word. It may still turn out to be a tap.
const START: f32 = 38.0;
/// How far a finger goes until it is no long press any more
const MOVING: f32 = 16.0;
/// How far a finger may leave the first key and still tap it
const SLOP: f32 = 12.0;
/// A finger that went straight down and lifts at this speed, in pixels per second, throws the
/// keyboard away. At the end of a word it slows down.
const THROW_SPEED: f32 = 500.0;
/// The same for one that rests at the end for this long
const THROW_REST: Duration = Duration::from_millis(600);
/// Time over which the speed is measured
const SPEED_TIME: Duration = Duration::from_millis(40);
/// A finger that did not move for this long before it lifts has no speed
const STILL: Duration = Duration::from_millis(60);
/// When nothing arrived for this long, what comes next is late and tells no speed. Touches have no
/// time of their own.
const STALL: Duration = Duration::from_millis(35);
/// A finger that went this far within `UNDERWAY_TIME` does not rest, however slow it is
const UNDERWAY: f32 = 8.0;
const UNDERWAY_TIME: Duration = Duration::from_millis(150);
/// How long other words are offered
const OFFER: Duration = Duration::from_secs(10);
/// Largest number of other words that are offered
pub const OTHERS: usize = 4;
/// Paths that are farther from every word, in keys, type nothing
pub const FARTHEST: f32 = 0.9;
/// The same if the path may as well be a swipe down
const FARTHEST_DOWN: f32 = 0.5;
/// Number of characters that are remembered
const TAIL: usize = 32;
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
    /// Lower edge of the letters
    bottom: f32,
    /// Height of the surface when the finger came down, which its places refer to
    pub height: f32,
    /// The finger left the first key
    left: bool,
    /// How far it may go on the first key and still tap it, if that is limited
    limit: Option<f32>,
    /// It went down as fast as if to throw the keyboard away
    fell: bool,
    /// How far it went sideways and down
    extent: Size,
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
        let bottom = letters
            .iter()
            .map(|(_, rect)| rect.y + rect.height)
            .fold(0.0, f32::max);
        Self {
            points: vec![(point, now)],
            origin,
            keys,
            bottom,
            height,
            left: false,
            limit: None,
            fell: false,
            extent: Size::ZERO,
        }
    }

    /// For a key that does harm if a word begins on it: going over a third of the key is no tap
    pub fn limited(mut self) -> Self {
        self.limit = Some((self.origin.width / 3.0).max(START));
        self
    }

    /// The finger moved. `falling` tells whether it is as fast as to throw the keyboard away.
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
        match self.points.last_mut() {
            // A finger that rests must not fill the memory
            Some(last) if last.0 == point => {}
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

    /// Whether the finger went down at once and beyond the letters
    pub fn is_thrown(&self) -> bool {
        self.fell && self.is_straight_down() && self.end().y > self.bottom + SLOP
    }

    /// Speed downwards with which the finger lifts, if that can be told
    fn speed(&self, now: Instant) -> Option<f32> {
        let (end, last) = self.points[self.points.len() - 1];
        if now.saturating_duration_since(last) > STILL {
            return Some(0.0);
        }
        let since = self
            .points
            .iter()
            .rposition(|(_, at)| last.saturating_duration_since(*at) >= SPEED_TIME)
            .unwrap_or(0);
        let recent = &self.points[since..];
        if recent
            .windows(2)
            .any(|pair| pair[1].1.saturating_duration_since(pair[0].1) > STALL)
        {
            return None;
        }
        let (start, at) = recent[0];
        let time = last.saturating_duration_since(at).as_secs_f32();
        Some((end.y - start.y) / time.max(0.008))
    }

    /// What a finger did that lifts now
    fn result(&self, now: Instant) -> Traced {
        if !self.left {
            return Traced::Tap;
        }
        if !self.fell || !self.is_straight_down() {
            return Traced::Word;
        }
        let down = self.end().y - self.points[0].0.y;
        let (_, last) = self.points[self.points.len() - 1];
        if down < 0.4 * self.extent.height {
            Traced::Nothing
        } else if self.speed(now).is_some_and(|speed| speed >= THROW_SPEED)
            || now.saturating_duration_since(last) >= THROW_REST
        {
            Traced::Throw
        } else {
            Traced::WordOrThrow
        }
    }

    fn places(&self) -> Vec<Place> {
        self.points.iter().map(|(p, _)| (p.x, p.y)).collect()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Traced {
    /// The finger stayed on its key
    Tap,
    Word,
    /// It throws the keyboard away
    Throw,
    /// A word if there is one that fits
    WordOrThrow,
    /// It began to throw the keyboard away and went back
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
    fn is_sentence_start(&self) -> bool {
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
    /// Loaded when a finger first traces a word, and kept
    words: Option<Words>,
    context: Context,
    typed: Option<Typed>,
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

    fn forget(&mut self) {
        self.context = Context::default();
        self.typed = None;
    }

    pub fn has_row(&self) -> bool {
        self.row.is_some()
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
            && self.group_name().is_some_and(Words::has_language)
            && !self.xkb_state.as_ref().is_some_and(|state| {
                state.mod_name_is_active(xkb::MOD_NAME_CAPS, xkb::STATE_MODS_EFFECTIVE)
            })
    }

    /// Whether words make sense in the text field
    fn glide_field(&self) -> bool {
        self.config.tablet_layout
            && self.config.swipe_typing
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

    /// What the keyboard typed before the cursor. Typing a key forgets it.
    pub fn glide_context(&self) -> Context {
        self.glide.context.clone()
    }

    /// The keyboard typed something after what it had typed before
    pub fn set_glide_context(&mut self, context: Context) {
        if self.glide_field() {
            self.glide.context = context;
        }
    }

    /// The keyboard is hidden
    pub fn reset_glide(&mut self) {
        self.glide = Glide {
            // Reading the list again would hold up the next word
            words: self.glide.words.take(),
            last_row: self.glide.last_row,
            ..Glide::default()
        };
    }

    /// Another text field or window may have the focus
    pub fn glide_focus_moved(&mut self) -> Task<Message> {
        if self.glide.last_key.is_none_or(|last| last.elapsed() > ECHO) {
            self.glide.forget();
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
            return Task::none();
        }
        self.glide.forget();
        self.close_glide_row()
    }

    fn close_glide_row(&mut self) -> Task<Message> {
        if self.glide.row.take().is_some() {
            self.resize_tablet()
        } else {
            Task::none()
        }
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
        if self.glide.words.is_none() {
            self.glide.words = self.group_name().and_then(Words::load);
        }
    }

    /// A finger that traced a word lifts, or the next one comes down
    pub fn finish_glide(&mut self, press: &Press, trace: &Trace) -> Task<Message> {
        let now = Instant::now();
        let result = trace.result(now);
        let farthest = match result {
            Traced::Tap => return self.run_tablet_key(&press.key),
            Traced::Nothing => return Task::none(),
            Traced::Throw => return self.throw_tablet(),
            Traced::Word => FARTHEST,
            Traced::WordOrThrow => FARTHEST_DOWN,
        };
        let matches = match &self.glide.words {
            Some(words) => words.find(&trace.places(), &trace.keys, OTHERS + 4),
            None => Vec::new(),
        };
        log::debug!(
            "a path of {} points took {:?}",
            trace.points.len(),
            now.elapsed()
        );
        // Text that does not come from keys could overtake them
        let mut matches = matches
            .iter()
            .filter(|found| found.word.chars().all(|c| self.has_tablet_stroke(c)));
        let first = matches.next().filter(|first| first.distance <= farthest);
        let Some(Match { word, .. }) = first else {
            return match result {
                Traced::WordOrThrow => self.throw_tablet(),
                _ => Task::none(),
            };
        };

        let before = self.glide_context();
        let case = match self.tablet_shift_case() {
            Some(true) => Case::All,
            Some(false) => Case::First,
            None if before.is_sentence_start() => Case::First,
            None => Case::AsListed,
        };
        let mut others: Vec<String> = Vec::with_capacity(OTHERS);
        let word = case.apply(word);
        for other in matches.map(|found| case.apply(found.word)) {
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
        self.glide.context.after_word = !self.glide.context.tail.is_empty();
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

    /// A trace over keys of 80 by 80 pixels, with its result. The finger is at each point after
    /// that many milliseconds.
    fn trace(points: &[(f32, f32, u64)], lifts: u64) -> (Trace, Traced) {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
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
                trace.push(point, at(ms), falling);
            }
            last = *next;
        }
        let result = trace.result(at(lifts));
        (trace, result)
    }

    #[test]
    fn a_tap_a_word_and_a_throw_are_told_apart() {
        let result = |points: &[_], lifts| trace(points, lifts).1;
        // Within the first key and a little beyond
        let (tap, traced) = trace(&[(5.0, 40.0, 0), (75.0, 45.0, 90)], 95);
        assert_eq!(traced, Traced::Tap);
        assert!(tap.is_begun() && tap.is_moving());
        assert_eq!(
            result(&[(40.0, 40.0, 0), (90.0, 40.0, 60)], 70),
            Traced::Tap
        );
        // To another letter, also straight down if that takes time
        assert_eq!(
            result(&[(40.0, 40.0, 0), (300.0, 40.0, 200)], 210),
            Traced::Word
        );
        assert_eq!(
            result(&[(40.0, 40.0, 0), (40.0, 200.0, 1300)], 1310),
            Traced::Word
        );
        // A little faster it may be either
        assert_eq!(
            result(&[(40.0, 40.0, 0), (40.0, 200.0, 900)], 910),
            Traced::WordOrThrow
        );
        // Down and lifted at full speed, or far down
        assert_eq!(
            result(&[(40.0, 30.0, 0), (45.0, 150.0, 110)], 112),
            Traced::Throw
        );
        assert_eq!(
            result(&[(40.0, 30.0, 0), (45.0, 200.0, 110)], 1500),
            Traced::Throw
        );
        assert!(
            trace(&[(40.0, 30.0, 0), (45.0, 280.0, 250)], 260)
                .0
                .is_thrown()
        );
        // Down, but it slows down at the end
        let slows = [(40.0, 30.0, 0), (40.0, 180.0, 170), (40.0, 190.0, 230)];
        assert_eq!(result(&slows, 240), Traced::WordOrThrow);
        assert!(!trace(&slows, 240).0.is_thrown());
        // The end arrives late and all at once
        let (mut late, _) = trace(&[(40.0, 30.0, 0), (40.0, 100.0, 90)], 90);
        let after = late.points[0].1 + Duration::from_millis(140);
        for y in [120.0, 140.0, 160.0, 180.0] {
            late.push(Point::new(40.0, y), after, true);
        }
        assert_eq!(late.result(after), Traced::WordOrThrow);
        // Down and up again
        let back = [(40.0, 30.0, 0), (45.0, 190.0, 100), (45.0, 40.0, 250)];
        assert_eq!(result(&back, 260), Traced::Nothing);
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
            assert_eq!(trace.result(at(110)), Traced::Tap);
            assert!(trace.is_underway(at(110)));
            assert!(!trace.is_underway(at(300)));
            trace.push(Point::new(700.0 - limit - 2.0, 190.0), at(310), false);
            assert!(trace.is_begun());
            // Also when it comes back
            trace.push(Point::new(700.0, 190.0), at(400), false);
            assert_eq!(trace.result(at(410)), Traced::Word);
            // Off the edge
            let mut trace = begin(605.0);
            trace.push(Point::new(585.0, 190.0), at(50), false);
            assert_eq!(trace.result(at(60)), Traced::Tap);
            trace.push(Point::new(560.0, 190.0), at(80), false);
            assert_eq!(trace.result(at(90)), Traced::Word);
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
