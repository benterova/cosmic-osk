// SPDX-License-Identifier: GPL-3.0-only

//! Keyboard layout for tablets: large letter keys that follow the active xkb layout, two pages of
//! symbols, and rows of further keys above them. What is typed into decides on the layout, see
//! [`crate::layouts`].
//!
//! The view only draws. Touches are matched to keys here, by finger, so that overlapping taps
//! while typing fast are kept apart and touches between two keys go to the nearest one.
//! Characters are typed when the finger lifts, which leaves room for long presses and lets the
//! compositor take over a touch that turns out to be an edge swipe.

use cosmic::{
    Element,
    app::Task,
    cctk::wayland_client::protocol::wl_output::WlOutput,
    cosmic_theme,
    iced::{
        Alignment, Background, Border, Length, Point, Rectangle, Size, Subscription, Vector, event,
        event::{PlatformSpecific, wayland},
        futures::{self, SinkExt},
        mouse,
        platform_specific::shell::wayland::commands::layer_surface,
        stream,
        touch::{self, Finger},
        widget::{container as container_style, stack},
        window,
    },
    theme, widget,
};
use reis::ei::keyboard::KeyState;
use std::{
    collections::{BTreeMap, HashMap},
    env,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use xkbcommon::xkb;

use crate::{
    App, Message, fl,
    glide::{self, Context, Trace, Trail},
    kernel::Hurry,
    layout::{KeyCode, KeyKind},
    layouts::{self, Chord, ChordKey, Layout, Layouts, Modifier, Purpose},
    voice,
    windows::{self, Window},
    words::Keys,
    writing,
};

/// Smallest height of a key, including the gap to the next one
const MIN_KEY_HEIGHT: f32 = 52.0;
/// Smallest width of a character offered by a long press
const MIN_OPTION_WIDTH: f32 = 46.0;
/// The same for options with a longer label
const MIN_LABEL_WIDTH: f32 = 104.0;
/// Share of the width that the voice key has at the left end of a row, as wide as a letter
const VOICE_SHARE: f32 = 0.1;
/// Space around the keys
const PADDING: f32 = 5.0;
/// Space between a key and the area that belongs to it
const GAP: f32 = 3.0;
/// A finger that moves less than this rests
const STILL: f32 = 2.0;
/// How far a finger may leave a key before the touch moves to the next key
const SLOP: f32 = 12.0;
/// The same for the voice key, where a finger rests for long and leaving it cancels
const VOICE_SLOP: f32 = 24.0;
const LONG_PRESS: Duration = Duration::from_millis(350);
const DOUBLE_TAP: Duration = Duration::from_millis(400);
/// Between two presses of a key that the keyboard itself repeats
const REPEAT: Duration = Duration::from_millis(50);
/// The same for Backspace, and when it begins, like the repetition of a real key
const REPEAT_DELETE: Duration = Duration::from_millis(40);
const DELETE_DELAY: Duration = Duration::from_millis(600);
/// How far a finger moves on an arrow key for each step of the cursor
const CURSOR_STEP: Size = Size::new(16.0, 26.0);
/// The same on the space bar, where changing the line is not what the finger is there for
const SPACE_STEP: Size = Size::new(16.0, 40.0);
/// How far a finger has to slide sideways on the space bar until it moves the cursor
const SPACE_SLOP: f32 = 20.0;
/// A finger that leaves the space bar sooner was typing, however far it slid
const SPACE_REST: Duration = Duration::from_millis(80);
/// How far a finger moves on a row of extra keys to change its page or to fold the letters away
const SWIPE: f32 = 44.0;
/// A finger that goes straight down by `SWIPE` within this time may not look for a letter
const FALL: Duration = Duration::from_millis(300);
/// How far a finger that comes down on a key has to go to throw the keyboard away, in rows. It also
/// has to arrive this close to the lower edge, in rows, where no word leads.
const THROW_ROWS: f32 = 1.8;
const THROW_END: f32 = 0.4;
/// The time it has for that
const THROW: Duration = Duration::from_millis(450);
/// The keyboard follows such a finger this many rows behind
const THROW_LAG: f32 = 1.0;
/// Right after typing a finger is still typing, however it moves
const THROW_QUIET: Duration = Duration::from_millis(500);
/// The keyboard went at least this far when a fast finger lets go of it
const THROW_LEAST: f32 = 40.0;
/// Speed in pixels per second at which a lifted finger takes the keyboard with it
const THROW_SPEED: f32 = 250.0;
/// Speed in pixels per second at which the keyboard slides out or back
const SLIDE_SPEED: f32 = 2400.0;
/// A new window tells the purpose of its text field at about the same time as it gets the focus
const FOCUS_GRACE: Duration = Duration::from_millis(300);
/// Sizes that can be set, in percent
const HEIGHTS: std::ops::RangeInclusive<u32> = 70..=150;

/// Characters offered on a long press. All of them can be typed on any xkb layout, because
/// characters that the layout does not have are sent as text.
const ALTERNATES: &[(char, &str)] = &[
    ('a', "áàâäãåāąæ"),
    ('c', "çćč"),
    ('d', "ďđð"),
    ('e', "éèêëēęě€"),
    ('g', "ğģ"),
    ('i', "íìîïīįı"),
    ('k', "ķ"),
    ('l', "łľĺļ"),
    ('n', "ñńňņ"),
    ('o', "óòôöõøōőœ"),
    ('r', "řŕ"),
    ('s', "ßśšşș"),
    ('t', "ťțþ"),
    ('u', "úùûüūůűų"),
    ('y', "ýÿ"),
    ('z', "žźż"),
    ('г', "ґ"),
    ('е', "ёє"),
    ('и', "ії"),
    ('у', "ў"),
    ('ь', "ъ"),
    ('α', "ά"),
    ('ε', "έ"),
    ('η', "ή"),
    ('ι', "ίϊΐ"),
    ('ο', "ό"),
    ('υ', "ύϋΰ"),
    ('ω', "ώ"),
    (',', ";:'\"-"),
    ('.', "?!:…/@"),
    ('-', "–—"),
    ('$', "€£¥¢"),
    ('"', "„“”«»"),
    ('\'', "‚‘’"),
    ('?', "¿"),
    ('!', "¡"),
];

const SYMBOLS: [&str; 3] = ["1234567890", "@#$_&-+()/", "*\"':;!?"];
const MORE_SYMBOLS: [&str; 3] = ["~`|\\^%={}°", "€£¥¢§•×÷«»", "<>[]–…©"];

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Page {
    #[default]
    Letters,
    Symbols,
    MoreSymbols,
}

/// State of a modifier that applies to the next key or stays on
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum LatchState {
    #[default]
    Off,
    /// Applies to the next key
    Once,
    Locked,
}

#[derive(Clone, Copy, Debug, Default)]
struct Latch {
    state: LatchState,
    tapped: Option<Instant>,
    /// Something was typed while a finger held it
    used: bool,
}

impl Latch {
    fn press(&mut self, now: Instant) {
        let double = self.tapped.is_some_and(|tapped| now - tapped < DOUBLE_TAP);
        self.state = match self.state {
            LatchState::Off => LatchState::Once,
            LatchState::Once if double => LatchState::Locked,
            _ => LatchState::Off,
        };
        self.tapped = Some(now);
        self.used = false;
    }

    fn release(&mut self) {
        if std::mem::take(&mut self.used) && self.state == LatchState::Once {
            self.state = LatchState::Off;
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Cap {
    /// Types a character
    Char {
        base: char,
        shifted: char,
    },
    /// Presses the key with this xkb name on release
    Tap(&'static str),
    /// Holds the key with this xkb name, so that it repeats like on a physical keyboard
    Hold(&'static str),
    /// Presses keys with modifiers, one after another
    Chord(Vec<Chord>),
    Text(String),
    Shift,
    /// Any modifier but shift
    Mod(Modifier),
    Page(Page),
    NextLayout,
    TerminalRow,
    /// Shows the next page of a row
    StripPage,
    /// Offers the layouts to choose from
    Layouts,
    /// Changes the layout until another text field is used
    Layout(String),
    /// Changes the layout for this application, or lets the rules decide again
    Choose(Option<String>),
    /// Shows only the rows above the letters, or everything again
    KeysOnly,
    /// Changes the height by a percentage
    Resize(i32),
    /// Records while it is held, or from one tap to the next
    Voice,
    /// The row above the keys while somebody dictates: discard, the last words, and done
    VoiceCancel,
    VoiceText,
    VoiceDone,
    /// Takes the place of the last word. Without a word the key is not there.
    Word(String),
    /// Turns something on or off
    Switch(Switch),
    Hide,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Switch {
    Autocorrect,
    Suggestions,
}

impl Cap {
    fn modifier(&self) -> Option<Modifier> {
        match self {
            Self::Shift => Some(Modifier::Shift),
            Self::Mod(modifier) => Some(*modifier),
            _ => None,
        }
    }

    /// Whether it is offered when choosing a layout
    fn is_choice(&self) -> bool {
        matches!(
            self,
            Self::Choose(_) | Self::KeysOnly | Self::Resize(_) | Self::Switch(_)
        )
    }

    fn is_arrow(&self) -> bool {
        matches!(self, Self::Hold("LEFT" | "RGHT" | "UP" | "DOWN"))
    }

    fn is_space(&self) -> bool {
        matches!(self, Self::Tap("SPCE"))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Key {
    pub cap: Cap,
    pub width: f32,
    /// Offered on a long press and shown in the corner of the key
    hint: Option<char>,
    /// Shown instead of what the key does
    pub label: Option<String>,
    /// Offered on a long press instead of the usual characters
    pub hold: Option<Vec<Key>>,
}

impl Key {
    pub fn new(cap: Cap, width: f32) -> Self {
        Self {
            cap,
            width,
            hint: None,
            label: None,
            hold: None,
        }
    }

    fn char(base: char) -> Self {
        let shifted = base;
        Self::new(Cap::Char { base, shifted }, 1.0)
    }

    fn labelled(cap: Cap, label: String) -> Self {
        Self {
            label: Some(label),
            ..Self::new(cap, 1.0)
        }
    }

    /// Name in layout files, in lower case
    pub fn name(&self) -> String {
        match &self.cap {
            Cap::Char { base, .. } => base.to_lowercase().to_string(),
            Cap::Tap(key) | Cap::Hold(key) => layouts::key_name(key).to_lowercase(),
            Cap::Chord(_) => self.label.clone().unwrap_or_default().to_lowercase(),
            Cap::Text(text) => text.to_lowercase(),
            Cap::Shift => "shift".into(),
            Cap::Mod(modifier) => modifier.label().to_lowercase(),
            Cap::Page(Page::Letters) => "letters".into(),
            Cap::Page(Page::Symbols) => "symbols".into(),
            Cap::Page(Page::MoreSymbols) => "moresymbols".into(),
            Cap::NextLayout => "language".into(),
            Cap::Layouts => "layouts".into(),
            Cap::KeysOnly => "keysonly".into(),
            Cap::Voice => "talk".into(),
            Cap::Hide => "hide".into(),
            Cap::TerminalRow
            | Cap::StripPage
            | Cap::Layout(_)
            | Cap::Choose(_)
            | Cap::Word(_)
            | Cap::Switch(_)
            | Cap::VoiceCancel
            | Cap::VoiceText
            | Cap::VoiceDone
            | Cap::Resize(_) => String::new(),
        }
    }
}

/// The key and modifiers that type a character
#[derive(Clone, Debug, PartialEq)]
struct Stroke {
    keycode: KeyCode,
    mods: Vec<KeyCode>,
}

/// What one xkb layout offers
#[derive(Default)]
struct Group {
    name: String,
    letters: Vec<Vec<Key>>,
    strokes: HashMap<char, Stroke>,
}

impl Group {
    fn new(keymap: &xkb::Keymap, group: xkb::LayoutIndex) -> Self {
        let shift = keymap.key_by_name("LFSH");
        let level3 = ["RALT", "LVL3"].into_iter().find_map(|name| {
            let keycode = keymap.key_by_name(name)?;
            (keymap.key_get_syms_by_level(keycode, group, 0) == [xkb::Keysym::ISO_Level3_Shift])
                .then_some(keycode)
        });
        // Modifiers of the four usual levels, with a state in which they are held
        let levels: Vec<(Vec<xkb::Keycode>, xkb::State)> = [
            Some(Vec::new()),
            shift.map(|shift| vec![shift]),
            level3.map(|level3| vec![level3]),
            shift.zip(level3).map(|(shift, level3)| vec![shift, level3]),
        ]
        .into_iter()
        .flatten()
        .map(|mods| {
            let mut held = xkb::State::new(keymap);
            for keycode in &mods {
                held.update_key(*keycode, xkb::KeyDirection::Down);
            }
            let mask = held.serialize_mods(xkb::STATE_MODS_DEPRESSED);
            let mut state = xkb::State::new(keymap);
            state.update_mask(mask, 0, 0, 0, 0, group);
            (mods, state)
        })
        .collect();

        let char_at = |state: &xkb::State, keycode: xkb::Keycode| {
            let sym = state.key_get_one_sym(keycode);
            sym.key_char()
                .filter(|c| !c.is_control() && !xkb::keysym_get_name(sym).starts_with("KP_"))
        };

        let mut strokes = HashMap::new();
        for (mods, state) in &levels {
            for raw in u32::from(keymap.min_keycode())..=u32::from(keymap.max_keycode()) {
                let keycode = xkb::Keycode::new(raw);
                if let Some(c) = char_at(state, keycode) {
                    strokes.entry(c).or_insert_with(|| Stroke {
                        keycode: KeyCode(keycode),
                        mods: mods.iter().copied().map(KeyCode).collect(),
                    });
                }
            }
        }

        let letter = |name: &str| {
            let keycode = keymap.key_by_name(name)?;
            let base = char_at(&levels[0].1, keycode).filter(|c| c.is_alphabetic())?;
            let shifted = levels
                .get(1)
                .and_then(|(_, state)| char_at(state, keycode))
                .filter(|c| c.is_alphabetic())
                .unwrap_or(base);
            Some(Key::new(Cap::Char { base, shifted }, 1.0))
        };
        let row = |prefix: &str, range: std::ops::RangeInclusive<u32>| -> Vec<Key> {
            range
                .filter_map(|i| letter(&format!("{prefix}{i:02}")))
                .collect()
        };
        let mut letters = vec![row("AD", 1..=12), row("AC", 1..=11), row("AB", 1..=10)];

        // Letters on the number row and at the edges of the keyboard, unless a long press on
        // another key offers them
        let offered = |key: &Key| {
            letters.iter().flatten().any(|other| {
                matches!((&other.cap, &key.cap),
                    (Cap::Char { base, .. }, Cap::Char { base: c, .. })
                        if base == c || alternates(*base).contains(*c))
            })
        };
        let missing =
            |keys: Vec<Key>| -> Vec<Key> { keys.into_iter().filter(|key| !offered(key)).collect() };
        let mut top = missing(
            letter("TLDE")
                .into_iter()
                .chain(row("AE", 1..=12))
                .collect(),
        );
        let home = missing(letter("BKSL").into_iter().collect());
        let bottom = missing(letter("LSGT").into_iter().collect());
        letters[1].extend(home);
        letters[2].splice(0..0, bottom);
        if top.len() > 2 {
            letters.insert(0, top);
        } else {
            letters[0].append(&mut top);
            for (key, digit) in letters[0].iter_mut().zip("1234567890".chars()) {
                key.hint = Some(digit);
            }
        }

        Self {
            name: keymap.layout_get_name(group).to_string(),
            letters,
            strokes,
        }
    }
}

fn alternates(base: char) -> &'static str {
    ALTERNATES
        .iter()
        .find_map(|(c, alternates)| (*c == base).then_some(*alternates))
        .unwrap_or_default()
}

/// Upper case of a character, if that is a single character
fn upper(c: char) -> char {
    let mut upper = c.to_uppercase();
    match (upper.next(), upper.next()) {
        (Some(upper), None) => upper,
        _ => c,
    }
}

/// Name of the key with a latin letter on a US keyboard
fn latin_key(c: char) -> Option<String> {
    [("AD", "qwertyuiop"), ("AC", "asdfghjkl"), ("AB", "zxcvbnm")]
        .into_iter()
        .find_map(|(row, letters)| Some(format!("{row}{:02}", letters.find(c)? + 1)))
}

#[derive(Clone, Copy, Debug)]
pub enum Touch {
    Down(Option<Finger>, Option<Point>),
    Move(Option<Finger>, Point),
    Up(Option<Finger>),
    Cancel(Option<Finger>),
}

#[derive(Clone, Debug)]
pub enum Msg {
    Touch(Touch),
    LongPress(Instant),
    /// The next press of a key that the keyboard repeats
    Repeat(Instant),
    /// The next frame of the keyboard that slides out or back
    Slide(Instant),
    /// Other words for the one with this number were offered long enough
    OtherWordsOver(u64),
    Output(WlOutput, Option<Size>),
    /// The windows that have the focus
    Windows(Vec<Window>),
    /// The files of the layouts changed
    Layouts(Box<Layouts>),
}

/// What a finger does on a key that is not pressed at once
#[derive(Clone, Copy, Debug, PartialEq)]
enum Gesture {
    None,
    /// The key repeats
    Repeat,
    /// The finger moves the cursor and was here at its last step
    Cursor(Point),
    /// The finger goes over the letters of a word
    Glide,
}

/// A finger that is down on a key
#[derive(Debug)]
pub struct Press {
    finger: Option<Finger>,
    pub key: Key,
    rect: Rectangle,
    since: Instant,
    /// When the finger came down, also if it went on to another key
    began: Instant,
    start: Point,
    /// Index of the row above the letters that the key is in
    strip: Option<usize>,
    gesture: Gesture,
    /// The modifier under the finger as it was before
    undo: Option<Latch>,
    /// Keys held down while the finger is down
    held: Vec<KeyCode>,
    /// Where the finger went, if it can swipe a word
    trace: Option<Trace>,
    /// It is the only finger and came down some time after the last key
    may_throw: bool,
    /// How far it went sideways
    aside: f32,
}

impl Press {
    /// Whether the finger can still turn out to swipe. The key is pressed when it lifts, or
    /// repeated by the keyboard after a while.
    fn is_deferred(&self) -> bool {
        self.key.cap.is_arrow() || self.strip.is_some() && matches!(self.key.cap, Cap::Hold(_))
    }

    /// Whether this is Backspace and a word may begin on it. It deletes when the finger lifts, or
    /// rests on it for a while, so that a swipe never deletes anything.
    fn deletes_later(&self) -> bool {
        self.key.cap == Cap::Hold("BKSP") && self.trace.is_some()
    }

    /// Whether a finger that went as far as `moved` begins to move the cursor
    fn begins_cursor(&self, moved: Vector, now: Instant) -> bool {
        if self.key.cap.is_space() {
            moved.x.abs() > SPACE_SLOP
                && moved.x.abs() > moved.y.abs()
                && now.saturating_duration_since(self.began) >= SPACE_REST
        } else {
            moved.x.hypot(moved.y) > SLOP
        }
    }

    /// Where the finger took hold of the keyboard if it throws it away, at `point` now. `height` is
    /// that of the surface. A finger on the words above the keys only has to go down by `SWIPE`.
    fn throws(&self, point: Point, now: Instant, height: f32) -> Option<f32> {
        let down = point.y - self.start.y;
        if !self.may_throw
            || self.strip.is_some()
            || !matches!(self.gesture, Gesture::None | Gesture::Glide)
            || !self.held.is_empty()
            || self.key.cap == Cap::Voice
            || self.key.cap.is_arrow()
        {
            return None;
        }
        if matches!(
            self.key.cap,
            Cap::Word(_) | Cap::VoiceCancel | Cap::VoiceText | Cap::VoiceDone
        ) {
            return (down >= SWIPE && down > 1.5 * self.aside).then_some(point.y);
        }
        let row = self.rect.height;
        (down >= THROW_ROWS * row
            && down > 2.0 * self.aside
            && point.y >= height - PADDING - THROW_END * row
            && now.saturating_duration_since(self.began) <= THROW)
            .then_some(self.start.y + THROW_LAG * row)
    }

    /// Whether a finger went down to `point` so fast that it may not look for a letter
    fn is_falling(&self, point: Point, now: Instant) -> bool {
        let moved = point - self.start;
        moved.y >= SWIPE
            && moved.y > 1.5 * moved.x.abs()
            && now.saturating_duration_since(self.began) <= FALL
    }

    /// Whether the key types something when the finger lifts
    fn types_on_release(&self) -> bool {
        match self.key.cap {
            // A finger that moved the cursor on the space bar types no space
            Cap::Char { .. } | Cap::Tap(_) | Cap::Chord(_) | Cap::Text(_) | Cap::Word(_) => {
                matches!(self.gesture, Gesture::None | Gesture::Glide)
            }
            Cap::Hold(_) if self.deletes_later() => {
                matches!(self.gesture, Gesture::None | Gesture::Glide)
            }
            Cap::Hold(_) => self.is_deferred() && self.gesture == Gesture::None,
            _ => false,
        }
    }
}

/// The keyboard on its way down
#[derive(Clone, Copy, Debug, PartialEq)]
enum Drag {
    /// It follows a finger
    Finger {
        finger: Option<Finger>,
        /// Where the finger took it
        from: f32,
        offset: f32,
        speed: f32,
        last: Instant,
    },
    /// It slides out of the display, or back when `out` is false
    Slide {
        offset: f32,
        out: bool,
        last: Option<Instant>,
    },
}

impl Drag {
    fn offset(&self) -> f32 {
        match self {
            Drag::Finger { offset, .. } | Drag::Slide { offset, .. } => *offset,
        }
    }

    fn follow(&mut self, y: f32, now: Instant) {
        if let Drag::Finger {
            from,
            offset,
            speed,
            last,
            ..
        } = self
        {
            let next = (y - *from).max(0.0);
            let time = now.saturating_duration_since(*last).as_secs_f32();
            // Several moves can arrive at once: the last one counts, the speed is averaged
            if time >= 0.004 {
                *speed = 0.5 * *speed + 0.5 * (next - *offset) / time;
                *last = now;
            }
            *offset = next;
        }
    }

    /// The finger lifts
    fn release(&self, height: f32, now: Instant) -> Self {
        let out = match self {
            Drag::Finger {
                offset,
                speed,
                last,
                ..
            } => {
                let resting = now.saturating_duration_since(*last) > Duration::from_millis(80);
                let speed = if resting { 0.0 } else { *speed };
                speed > THROW_SPEED && *offset >= THROW_LEAST
                    || speed > -THROW_SPEED && *offset > height * 0.25
            }
            Drag::Slide { out, .. } => *out,
        };
        Drag::Slide {
            offset: self.offset(),
            out,
            last: None,
        }
    }

    /// Move on by one frame. Returns whether it arrived.
    fn slide(&mut self, height: f32, now: Instant) -> bool {
        let Drag::Slide { offset, out, last } = self else {
            return false;
        };
        let time = last.map_or(0.0, |last| {
            now.saturating_duration_since(last).as_secs_f32()
        });
        *last = Some(now);
        let step = SLIDE_SPEED * time.min(0.05);
        *offset = if *out { *offset + step } else { *offset - step }.clamp(0.0, height);
        *offset == if *out { height } else { 0.0 }
    }
}

/// Keys offered by a long press
#[derive(Debug)]
struct Popup {
    key: Cap,
    /// The key that opened it
    origin: Rectangle,
    /// The finger that opened it and is still down
    finger: Option<Option<Finger>>,
    options: Vec<Key>,
    columns: usize,
    rect: Rectangle,
    selected: Option<usize>,
}

impl Popup {
    fn rows(&self) -> usize {
        self.options.len().div_ceil(self.columns)
    }

    fn option_at(&self, point: Point) -> Option<usize> {
        // The finger covers what it points at, so it may stay a bit below
        let area = Rectangle {
            height: self.rect.height + 2.0 * SLOP,
            ..self.rect
        };
        if !area.contains(point) {
            // A single option does not have to be pointed at
            return (self.options.len() == 1 && distance(&self.origin, point) <= SLOP).then_some(0);
        }
        let column = (point.x - self.rect.x) / self.rect.width * self.columns as f32;
        let row = (point.y - self.rect.y) / self.rect.height * self.rows() as f32;
        let row = (row as usize).min(self.rows() - 1);
        let index = row * self.columns + (column as usize).min(self.columns - 1);
        (index < self.options.len()).then_some(index)
    }
}

#[derive(Default)]
pub struct Tablet {
    groups: Vec<Group>,
    page: Page,
    /// By modifier
    latches: [Latch; Modifier::ALL.len()],
    layouts: Layouts,
    /// The layout in use
    layout: Arc<Layout>,
    /// Pages of its rows above the letters
    strip_pages: Vec<usize>,
    /// The application that is typed into
    app: Option<String>,
    /// Identifiers of the windows that have the focus
    windows: Vec<String>,
    purpose: Purpose,
    purpose_since: Option<Instant>,
    /// A layout that a key asked for, until another text field is used
    visiting: Option<String>,
    presses: Vec<Press>,
    /// The keyboard has pressed shift itself, for the start of a sentence
    auto_shift: bool,
    /// All that are down, also if they do not press a key
    fingers: Vec<Option<Finger>>,
    popup: Option<Popup>,
    drag: Option<Drag>,
    pointer: Point,
    outputs: HashMap<WlOutput, Size>,
    voice_key: bool,
    /// The display is wider than high, so that the voice key belongs under the left thumb
    wide: bool,
}

/// Puts the voice key at the left end of a row. It has the same place whatever else is in the row.
fn lead_with_voice(row: &mut Vec<Key>) {
    let others: f32 = row.iter().map(|key| key.width).sum();
    let width = others * VOICE_SHARE / (1.0 - VOICE_SHARE);
    row.insert(0, Key::new(Cap::Voice, width));
}

/// Height of the keyboard on a display. The normal height is meant for rows of letters, `strips`
/// come on top of it. `limit` is the largest share of the display and `percent` the user's choice.
fn board_height(
    display: Size,
    rows: usize,
    strips: usize,
    limit: Option<f32>,
    percent: u32,
) -> f32 {
    let share = if display.width > display.height {
        0.4
    } else {
        0.25
    };
    let strips_height = strips as f32 * MIN_KEY_HEIGHT;
    if rows == 0 {
        return strips_height + 2.0 * PADDING;
    }
    let min = rows as f32 * MIN_KEY_HEIGHT + 2.0 * PADDING;
    let limit = limit.map_or(f32::MAX, |limit| display.height * limit - strips_height);
    let height = (display.height * share).min(limit) * percent as f32 / 100.0;
    // Something of the application has to stay visible
    let max = display.height * 0.7 - strips_height;
    height.min(max).max(min).round() + strips_height
}

/// Places rows of keys in an area. Every key gets the area up to its neighbours; rows are centered.
fn place(rows: Vec<Vec<Key>>, area: Rectangle) -> Vec<Vec<(Key, Rectangle)>> {
    let row_units = |row: &[Key]| row.iter().map(|key| key.width).sum::<f32>();
    let units = rows.iter().map(|row| row_units(row)).fold(1.0, f32::max);
    let unit = area.width / units;
    let height = area.height / rows.len().max(1) as f32;
    let mut y = area.y;
    rows.into_iter()
        .map(|row| {
            let mut x = area.x + (units - row_units(&row)) / 2.0 * unit;
            let row = row
                .into_iter()
                .map(|key| {
                    let rect = Rectangle {
                        x,
                        y,
                        width: key.width * unit,
                        height,
                    };
                    x += rect.width;
                    (key, rect)
                })
                .collect();
            y += height;
            row
        })
        .collect()
}

/// Whether a finger is somewhere else than when this was last true. Every message draws the keyboard
/// again, and the panel reports a resting finger many times a second.
fn has_moved(finger: Finger, point: Point, down: bool) -> bool {
    static LAST: Mutex<Vec<(Finger, Point)>> = Mutex::new(Vec::new());
    let mut last = LAST.lock().unwrap_or_else(|err| err.into_inner());
    if down {
        last.retain(|(of, _)| *of != finger);
        last.push((finger, point));
        return true;
    }
    let Some((_, old)) = last.iter_mut().find(|(of, _)| *of == finger) else {
        return true;
    };
    let moved = (point - *old).x.hypot((point - *old).y) >= STILL;
    if moved {
        *old = point;
    }
    moved
}

pub fn distance(rect: &Rectangle, point: Point) -> f32 {
    let dx = (rect.x - point.x).max(point.x - rect.x - rect.width);
    let dy = (rect.y - point.y).max(point.y - rect.y - rect.height);
    dx.max(0.0).hypot(dy.max(0.0))
}

impl Tablet {
    pub fn load() -> Self {
        Self {
            layouts: Layouts::load(),
            ..Self::default()
        }
    }

    pub fn set_keymap(&mut self, keymap: &xkb::Keymap) {
        self.groups = (0..keymap.num_layouts())
            .map(|group| Group::new(keymap, group))
            .collect();
    }

    /// Forget everything that belongs to the visible keyboard
    fn reset(&mut self) {
        self.page = Page::Letters;
        self.latches = Default::default();
        self.strip_pages.clear();
        self.visiting = None;
        self.presses.clear();
        self.fingers.clear();
        self.popup = None;
        self.drag = None;
    }

    fn latch(&self, modifier: Modifier) -> LatchState {
        self.latches[modifier as usize].state
    }

    fn shift(&self) -> LatchState {
        self.latch(Modifier::Shift)
    }

    /// Something was typed with a modifier: it is over, unless it is locked or a finger holds it
    fn use_latch(&mut self, modifier: Modifier) {
        self.auto_shift = false;
        let held = self
            .presses
            .iter()
            .any(|press| press.key.cap.modifier() == Some(modifier));
        let latch = &mut self.latches[modifier as usize];
        if held {
            latch.used = true;
        } else if latch.state == LatchState::Once {
            latch.state = LatchState::Off;
        }
    }

    /// Name under which a layout chosen by hand is remembered. Special fields of an application
    /// are kept apart from the others.
    fn choice_key(&self) -> Option<String> {
        let app = self.app.as_ref()?;
        Some(match self.purpose {
            Purpose::Normal | Purpose::Alpha | Purpose::Name | Purpose::Terminal => app.clone(),
            purpose => format!("{app} {purpose:?}"),
        })
    }

    fn wanted_layout(&self, choices: &BTreeMap<String, String>) -> Arc<Layout> {
        let chosen = || choices.get(&self.choice_key()?);
        self.visiting
            .as_ref()
            .or_else(chosen)
            .and_then(|id| self.layouts.get(id))
            .or_else(|| {
                let id = self.layouts.choose(self.app.as_deref(), self.purpose);
                self.layouts.get(id)
            })
            .unwrap_or_default()
    }

    /// Whether the voice key is above the first letter instead of beside the space bar. A layout
    /// that removes the key or places all keys itself is left alone.
    fn voice_leads(&self) -> bool {
        let mut key = vec![Key::new(Cap::Voice, 1.0)];
        self.layout.replace(&mut key);
        self.voice_key
            && self.wide
            && self.layout.rows.is_none()
            && key.iter().any(|key| key.cap == Cap::Voice)
    }

    /// Rows above the letters, on their current pages
    fn strips(&self, terminal_row: bool, keys_only: bool) -> Vec<Vec<Key>> {
        let extra = (self.layout.strips.is_empty() && terminal_row)
            .then(|| self.layouts.get(layouts::TERMINAL_ROW))
            .flatten();
        let layout = extra.as_ref().unwrap_or(&self.layout);
        let mut strips: Vec<Vec<Key>> = layout
            .strips
            .iter()
            .enumerate()
            .map(|(index, pages)| {
                let page = self.strip_pages.get(index).copied().unwrap_or(0) % pages.len();
                let mut row = pages[page].clone();
                if pages.len() > 1 {
                    let label = format!("{}/{}", page + 1, pages.len());
                    row.push(Key::labelled(Cap::StripPage, label));
                }
                row
            })
            .collect();
        let leads = self.voice_leads();
        if let Some(last) = strips.last_mut() {
            if keys_only {
                if self.voice_key && !leads {
                    last.push(Key::new(Cap::Voice, 1.0));
                }
                last.push(Key::new(Cap::KeysOnly, 1.0));
            }
            if leads {
                lead_with_voice(last);
            }
        }
        strips
    }

    fn turn_strip(&mut self, index: usize, forward: bool) {
        let pages = self.layout.strips.get(index).map_or(1, Vec::len);
        if self.strip_pages.len() <= index {
            self.strip_pages.resize(index + 1, 0);
        }
        let step = if forward { 1 } else { pages - 1 };
        self.strip_pages[index] = (self.strip_pages[index] + step) % pages;
    }

    /// Keys of the current page, from top to bottom, without the rows above the letters
    fn rows(&self, group: u32) -> Vec<Vec<Key>> {
        if self.page == Page::Letters
            && let Some(rows) = &self.layout.rows
        {
            let mut rows = rows.clone();
            for row in &mut rows {
                row.retain(|key| match key.cap {
                    Cap::Voice => self.voice_key,
                    Cap::Layouts => self.app.is_some(),
                    _ => true,
                });
            }
            return rows;
        }
        let group = self.groups.get(group as usize);
        let symbol_rows = |rows: [&str; 3]| -> Vec<Vec<Key>> {
            rows.iter()
                .map(|row| row.chars().map(Key::char).collect())
                .collect()
        };
        let mut rows = match self.page {
            Page::Letters => group.map(|g| g.letters.clone()).unwrap_or_default(),
            Page::Symbols => symbol_rows(SYMBOLS),
            Page::MoreSymbols => symbol_rows(MORE_SYMBOLS),
        };
        if self.page == Page::Letters {
            for (index, keys) in &self.layout.append {
                if let Some(row) = rows.get_mut(*index) {
                    row.extend(keys.iter().cloned());
                }
            }
        }

        // Shift and backspace fill up the last row
        let units = rows.iter().map(Vec::len).max().unwrap_or(0).max(10) as f32;
        if let Some(last) = rows.last_mut() {
            let side = ((units - last.len() as f32) / 2.0).max(1.25);
            let first = match self.page {
                Page::Letters => Cap::Shift,
                Page::Symbols => Cap::Page(Page::MoreSymbols),
                Page::MoreSymbols => Cap::Page(Page::Symbols),
            };
            last.insert(0, Key::new(first, side));
            last.push(Key::new(Cap::Hold("BKSP"), side));
        }
        if self.page == Page::Letters {
            for row in &mut rows {
                self.layout.replace(row);
            }
        }

        let units = rows
            .iter()
            .map(|row| row.iter().map(|key| key.width).sum())
            .fold(units, f32::max);
        let mut left = vec![
            Key::new(
                Cap::Page(match self.page {
                    Page::Letters => Page::Symbols,
                    _ => Page::Letters,
                }),
                1.5,
            ),
            Key::char(','),
        ];
        match self.page {
            Page::Letters if self.groups.len() > 1 => {
                left.push(Key::new(Cap::NextLayout, 1.0));
            }
            Page::Letters => {}
            _ if self.layout.strips.is_empty() => left.push(Key::new(Cap::TerminalRow, 1.0)),
            _ => {}
        }
        if self.voice_key {
            left.push(Key::new(Cap::Voice, 1.0));
        }
        if self.app.is_some() {
            left.push(Key::new(Cap::Layouts, 0.75));
        }
        let mut right = vec![
            Key::char('.'),
            Key::new(Cap::Tap("RTRN"), 1.5),
            Key::new(Cap::Hide, 1.0),
        ];
        self.layout.replace(&mut left);
        self.layout.replace(&mut right);
        if self.voice_leads() {
            left.retain(|key| key.cap != Cap::Voice);
        }
        let used: f32 = left.iter().chain(&right).map(|key| key.width).sum();
        left.push(Key::new(Cap::Tap("SPCE"), (units - used).max(1.0)));
        left.extend(right);
        rows.push(left);
        rows
    }
}

impl App {
    /// Follow a changed configuration or display. Returns whether the surface height changed.
    pub fn update_tablet_height(&mut self) -> bool {
        // The surface spans the width of its display
        let outputs = &self.tablet.outputs;
        let display = outputs
            .values()
            .find(|size| size.width == self.size.width)
            .or_else(|| outputs.values().next())
            .copied()
            .unwrap_or(Size::new(1280.0, 800.0));
        // It decides which rows there are
        self.tablet.wide = display.width > display.height;
        // The row with words is as high as a row above the letters
        let strips = self.tablet_strips().len() + usize::from(self.tablet_has_words());
        let rows = if self.tablet_keys_only() {
            0
        } else {
            self.tablet.rows(self.group).len()
        };
        let limit = self.tablet.layout.max_height;
        let percent = self.tablet_percent();
        let height = board_height(display, rows, strips, limit, percent);
        let changed = self.surface_rect.height != height;
        self.surface_rect.width = 0.0;
        self.surface_rect.height = height;
        changed
    }

    /// Resize the visible surface in place, so that the keyboard does not flicker
    pub fn resize_tablet(&mut self) -> Task<Message> {
        if !self.update_tablet_height() {
            return Task::none();
        }
        let Some(id) = self.surface_id else {
            return Task::none();
        };
        let height = self.surface_rect.height;
        Task::batch([
            layer_surface::set_size(id, None, Some(height as u32)),
            layer_surface::set_exclusive_zone(id, height as i32),
        ])
    }

    /// Release everything when the keyboard is hidden
    pub fn reset_tablet(&mut self) {
        self.tablet.reset();
    }

    pub fn offer_voice_key(&mut self, offered: bool) {
        self.tablet.voice_key = offered;
        if !offered {
            self.release_voice_key();
        }
    }

    /// Forget the finger on the voice key
    pub fn release_voice_key(&mut self) {
        self.tablet
            .presses
            .retain(|press| press.key.cap != Cap::Voice);
    }

    /// The finger that is down on the key for voice typing
    pub fn held_voice_key(&self) -> Option<Option<Finger>> {
        self.tablet
            .presses
            .iter()
            .find(|press| press.key.cap == Cap::Voice)
            .map(|press| press.finger)
    }

    /// Whether the letters are folded away
    fn tablet_keys_only(&self) -> bool {
        self.config.keys_only && (self.config.terminal_row || !self.tablet.layout.strips.is_empty())
    }

    fn tablet_strips(&self) -> Vec<Vec<Key>> {
        self.tablet
            .strips(self.config.terminal_row, self.tablet_keys_only())
    }

    /// Height that the user chose, in percent of the normal one
    fn tablet_percent(&self) -> u32 {
        self.config
            .keyboard_height
            .clamp(*HEIGHTS.start(), *HEIGHTS.end())
    }

    /// Whether the voice key is in the row with words, which is there for it even without words. A
    /// row of keys above the letters takes the voice key instead.
    fn voice_leads_words(&self) -> bool {
        self.tablet.voice_leads() && self.tablet_strips().is_empty()
    }

    /// Whether there is a row with words above the keys
    fn tablet_has_words(&self) -> bool {
        self.voice.needs_row()
            || self.voice_leads_words()
            || self.glide.has_row()
            || self.writing_row() && !self.tablet_keys_only()
    }

    /// Whether the row with words is shown. The surface has to grow for it first.
    fn tablet_shows_words(&self) -> bool {
        self.tablet_has_words() && self.size.height >= self.surface_rect.height
    }

    /// The row above the keys: words, or what is being dictated
    fn tablet_words(&self) -> Vec<Key> {
        let mut row = self.tablet_word_keys();
        if self.voice_leads_words() {
            lead_with_voice(&mut row);
        }
        row
    }

    fn tablet_word_keys(&self) -> Vec<Key> {
        if self.voice.row().is_some() && self.tablet.voice_leads() {
            // A thumb that misses the voice key may not discard anything
            return vec![
                Key::new(Cap::VoiceText, 7.0),
                Key::new(Cap::VoiceCancel, 1.0),
                Key::new(Cap::VoiceDone, 1.5),
            ];
        }
        if self.voice.row().is_some() {
            return vec![
                Key::new(Cap::VoiceCancel, 1.0),
                Key::new(Cap::VoiceText, 7.0),
                Key::new(Cap::VoiceDone, 1.5),
            ];
        }
        let row = self.writing_row();
        if self.glide.has_others() || !row {
            let words = self.glide.others().into_iter();
            let count = if row { writing::OFFERS } else { glide::OTHERS };
            return words
                .map(|word| Key::new(Cap::Word(word), 1.0))
                .take(count)
                .collect();
        }
        let mut keys: Vec<Key> = (self.writing.offers().iter())
            .map(|offer| {
                let cap = Cap::Word(offer.word.clone());
                if offer.typed {
                    Key::labelled(cap, format!("“{}”", offer.word))
                } else {
                    Key::new(cap, 1.0)
                }
            })
            .collect();
        keys.resize(writing::OFFERS, Key::new(Cap::Word(String::new()), 1.0));
        keys
    }

    /// Whether a word takes the place of what was typed with the next space
    fn is_tablet_correction(&self, word: &str) -> bool {
        !self.glide.has_others()
            && (self.writing.offers().iter()).any(|offer| offer.next && offer.word == word)
    }

    /// Height above the keys that is not used until the surface has shrunk
    fn tablet_excess(&self) -> f32 {
        (self.size.height - self.surface_rect.height).max(0.0)
    }

    /// Rows of keys with their places. The one with other words comes first, then the rows above
    /// the letters.
    fn tablet_board(&self) -> Vec<Vec<(Key, Rectangle)>> {
        let excess = self.tablet_excess();
        let mut area = Rectangle {
            x: PADDING,
            y: PADDING + excess,
            width: self.size.width - 2.0 * PADDING,
            // The surface may still have its old height after a resize was requested
            height: self.size.height - 2.0 * PADDING - excess,
        };
        let mut placed = Vec::with_capacity(6);
        if self.tablet_shows_words() {
            let row = self.tablet_words();
            let place_for_it = Rectangle {
                height: MIN_KEY_HEIGHT,
                ..area
            };
            placed.extend(place(vec![row], place_for_it));
            area.y += MIN_KEY_HEIGHT;
            area.height -= MIN_KEY_HEIGHT;
        }
        for strip in self.tablet_strips() {
            let place_for_it = Rectangle {
                height: MIN_KEY_HEIGHT,
                ..area
            };
            placed.extend(place(vec![strip], place_for_it));
            area.y += MIN_KEY_HEIGHT;
            area.height -= MIN_KEY_HEIGHT;
        }
        if self.tablet_keys_only() {
            return placed;
        }
        if self.tablet.page == Page::Letters
            && let Some(width) = self.tablet.layout.max_width
            && width < area.width
        {
            area.x += (area.width - width) / 2.0;
            area.width = width;
        }
        placed.extend(place(self.tablet.rows(self.group), area));
        placed
    }

    /// The key nearest to a point and, if it is above the letters, the index of its row
    fn tablet_key_at(&self, point: Point) -> Option<(Key, Rectangle, Option<usize>)> {
        let strips = self.tablet_strips().len();
        let words = usize::from(self.tablet_shows_words());
        self.tablet_board()
            .into_iter()
            .enumerate()
            .flat_map(|(index, row)| {
                let strip = index.checked_sub(words).filter(|index| *index < strips);
                row.into_iter().map(move |(key, rect)| (key, rect, strip))
            })
            .min_by(|(_, a, _), (_, b, _)| distance(a, point).total_cmp(&distance(b, point)))
    }

    /// Use the layout for what is typed into now
    pub fn refresh_tablet_layout(&mut self) -> Task<Message> {
        let layout = self.tablet.wanted_layout(&self.config.layout_choices);
        if layout == self.tablet.layout {
            return Task::none();
        }
        log::debug!(
            "layout {:?} for {:?}, {:?}",
            layout.id,
            self.tablet.app,
            self.tablet.purpose
        );
        // The keys under the fingers are gone
        let voice = self.held_voice_key().map(|finger| self.abort_voice(finger));
        let held: Vec<KeyCode> = std::mem::take(&mut self.tablet.presses)
            .into_iter()
            .flat_map(|press| press.held)
            .collect();
        self.tablet_keys(held.into_iter(), false);
        self.tablet.popup = None;
        if layout.id != self.tablet.layout.id {
            self.tablet.page = Page::Letters;
            self.tablet.latches = Default::default();
            self.tablet.strip_pages.clear();
        }
        self.tablet.layout = layout;
        let resize = if self.config.tablet_layout {
            self.resize_tablet()
        } else {
            Task::none()
        };
        Task::batch(voice.into_iter().chain([resize]))
    }

    /// A text field got the focus
    pub fn tablet_field_changed(&mut self, purpose: Purpose) -> Task<Message> {
        self.tablet.purpose = purpose;
        self.tablet.purpose_since = Some(Instant::now());
        self.tablet.visiting = None;
        let layout = self.refresh_tablet_layout();
        Task::batch([layout, self.glide_focus_moved()])
    }

    fn tablet_windows_changed(&mut self, windows: &[Window]) -> Task<Message> {
        let ids: Vec<String> = windows.iter().map(|window| window.id.clone()).collect();
        let last = std::mem::replace(&mut self.tablet.windows, ids);
        self.tablet.app = windows
            .first()
            .map(|window| window.app_id.clone())
            .filter(|app| !app.is_empty());
        let moved = last != self.tablet.windows;
        if moved {
            self.tablet.visiting = None;
        }
        // Nothing tells that the text field of the last window lost the focus. Without a last
        // window the purpose is that of the new one, which can be late when the keyboard starts.
        if !last.is_empty()
            && last != self.tablet.windows
            && self
                .tablet
                .purpose_since
                .is_none_or(|since| since.elapsed() > FOCUS_GRACE)
        {
            self.tablet.purpose = Purpose::Normal;
        }
        let layout = self.refresh_tablet_layout();
        if moved {
            return Task::batch([layout, self.glide_focus_moved()]);
        }
        layout
    }

    /// The layouts, the size and other things that can be changed at any time
    fn tablet_choices(&self) -> Vec<Key> {
        let tablet = &self.tablet;
        let mut options = vec![Key::labelled(Cap::Choose(None), fl!("layout-automatic"))];
        options.extend(tablet.layouts.listed().map(|layout| {
            let label = match (&layout.name, layout.id.as_str()) {
                (Some(name), _) => name.clone(),
                (None, layouts::NORMAL) => fl!("layout-normal"),
                (None, "terminal") => fl!("layout-terminal"),
                (None, "number") => fl!("layout-number"),
                (None, id) => id.to_string(),
            };
            Key::labelled(Cap::Choose(Some(layout.id.clone())), label)
        }));
        if !self.tablet_strips().is_empty() {
            options.push(Key::labelled(Cap::KeysOnly, fl!("layout-keys-only")));
        }
        options.push(Key::labelled(Cap::Resize(-10), fl!("keyboard-shorter")));
        options.push(Key::labelled(Cap::Resize(10), fl!("keyboard-taller")));
        options
    }

    /// What can be turned on and off, offered with the layouts
    fn tablet_switches(&self) -> Vec<Key> {
        vec![
            Key::labelled(Cap::Switch(Switch::Autocorrect), fl!("autocorrect")),
            Key::labelled(Cap::Switch(Switch::Suggestions), fl!("suggestions")),
        ]
    }

    fn turn_tablet_switch(&mut self, switch: Switch) -> Task<Message> {
        let (autocorrect, suggestions) = (!self.config.autocorrect, !self.config.suggestions);
        let saved = match (&self.config_handler, switch) {
            (Some(handler), Switch::Autocorrect) => {
                self.config.set_autocorrect(handler, autocorrect).is_ok()
            }
            (Some(handler), Switch::Suggestions) => {
                self.config.set_suggestions(handler, suggestions).is_ok()
            }
            (None, _) => false,
        };
        if !saved {
            log::warn!("failed to save a switch");
            match switch {
                Switch::Autocorrect => self.config.autocorrect = autocorrect,
                Switch::Suggestions => self.config.suggestions = suggestions,
            }
        }
        self.reset_writing();
        self.resize_tablet()
    }

    fn choose_tablet_layout(&mut self, id: Option<String>) -> Task<Message> {
        self.tablet.visiting = None;
        if let Some(key) = self.tablet.choice_key() {
            let mut choices = self.config.layout_choices.clone();
            match id {
                Some(id) => choices.insert(key, id),
                None => choices.remove(&key),
            };
            let saved = match &self.config_handler {
                Some(handler) => self
                    .config
                    .set_layout_choices(handler, choices.clone())
                    .is_ok(),
                None => false,
            };
            if !saved {
                log::warn!("failed to save the chosen layout");
                self.config.layout_choices = choices;
            }
        }
        self.refresh_tablet_layout()
    }

    fn set_tablet_keys_only(&mut self, keys_only: bool) -> Task<Message> {
        let saved = match &self.config_handler {
            Some(handler) => self.config.set_keys_only(handler, keys_only).is_ok(),
            None => false,
        };
        if !saved {
            log::warn!("failed to save that only the extra keys are shown");
            self.config.keys_only = keys_only;
        }
        self.tablet.page = Page::Letters;
        self.resize_tablet()
    }

    fn change_tablet_height(&mut self, step: i32) -> Task<Message> {
        let percent = self
            .tablet_percent()
            .saturating_add_signed(step)
            .clamp(*HEIGHTS.start(), *HEIGHTS.end());
        let saved = match &self.config_handler {
            Some(handler) => self.config.set_keyboard_height(handler, percent).is_ok(),
            None => false,
        };
        if !saved {
            log::warn!("failed to save the height");
            self.config.keyboard_height = percent;
        }
        self.resize_tablet()
    }

    pub fn tablet_purpose(&self) -> Purpose {
        self.tablet.purpose
    }

    /// The application that is typed into
    pub fn tablet_app(&self) -> Option<&str> {
        self.tablet.app.as_deref()
    }

    /// Whether a modifier other than shift applies to the next key
    pub fn tablet_modified(&self) -> bool {
        [Modifier::Ctrl, Modifier::Alt, Modifier::Super]
            .into_iter()
            .any(|modifier| self.tablet.latch(modifier) != LatchState::Off)
    }

    /// The next letter is a capital, unless something else comes first
    pub fn latch_tablet_shift(&mut self) {
        let latch = &mut self.tablet.latches[Modifier::Shift as usize];
        if latch.state == LatchState::Off {
            *latch = Latch {
                state: LatchState::Once,
                ..Latch::default()
            };
            self.tablet.auto_shift = true;
        }
    }

    /// The keyboard has pressed shift, but no letter follows
    fn release_auto_shift(&mut self) {
        if std::mem::take(&mut self.tablet.auto_shift) {
            self.tablet.latches[Modifier::Shift as usize] = Latch::default();
        }
    }

    /// The layout in use, and the one for the text field if another was chosen by hand
    pub fn tablet_layout_ids(&self) -> [String; 2] {
        let layouts = &self.tablet.layouts;
        let chosen = layouts.choose(self.tablet.app.as_deref(), self.tablet.purpose);
        [self.tablet.layout.id.clone(), chosen.to_string()]
    }

    /// Name of the active xkb layout
    pub fn group_name(&self) -> Option<&str> {
        let group = self.tablet.groups.get(self.group as usize)?;
        Some(&group.name)
    }

    /// Whether shift applies to the next letter, or to all of them
    pub fn tablet_shift_case(&self) -> Option<bool> {
        match self.tablet.shift() {
            LatchState::Off => None,
            LatchState::Once => Some(false),
            LatchState::Locked => Some(true),
        }
    }

    pub fn tablet_touched(&self) -> bool {
        !self.tablet.presses.is_empty()
    }

    /// The path of a finger that came down on a letter, or next to it on a key that can wait until
    /// the finger lifts, if words can be swiped now. A word that begins a little too low or too far
    /// to the right must not press Enter or delete anything.
    fn begin_trace(&self, key: &Key, origin: Rectangle, point: Point) -> Option<Trace> {
        let modified = self.tablet_modified();
        // A finger may hold shift meanwhile
        let alone = (self.tablet.presses.iter()).all(|press| press.key.cap == Cap::Shift);
        let delete = key.cap == Cap::Hold("BKSP");
        if !(delete || matches!(key.cap, Cap::Char { .. } | Cap::Tap("RTRN")))
            || self.tablet.page != Page::Letters
            || modified
            || !alone
            || !self.glide_offered()
        {
            return None;
        }
        let height = self.size.height;
        let trace = Trace::new(
            point,
            Instant::now(),
            origin,
            &self.tablet_letters(),
            height,
        );
        Some(if delete { trace.limited() } else { trace })
    }

    /// The keys with letters
    fn tablet_letters(&self) -> Vec<(char, Rectangle)> {
        (self.tablet_board().into_iter().flatten())
            .filter_map(|(key, rect)| match key.cap {
                Cap::Char { base, .. } if base.is_alphabetic() => Some((base, rect)),
                _ => None,
            })
            .collect()
    }

    pub fn tablet_letter_keys(&self) -> Keys {
        let letters = self.tablet_letters();
        let size = letters.first().map_or(Size::UNIT, |(_, rect)| rect.size());
        let middle =
            |(letter, rect): (char, Rectangle)| (letter, (rect.center_x(), rect.center_y()));
        Keys::new(letters.into_iter().map(middle), (size.width, size.height))
    }

    /// Whether letters come out in upper case, including a caps lock on a physical keyboard
    fn tablet_upper(&self) -> bool {
        let caps = self.xkb_state.as_ref().is_some_and(|state| {
            state.mod_name_is_active(xkb::MOD_NAME_CAPS, xkb::STATE_MODS_EFFECTIVE)
        });
        (self.tablet.shift() != LatchState::Off) != caps
    }

    fn tablet_char(&self, key: &Key) -> Option<char> {
        match key.cap {
            Cap::Char { shifted, .. } if self.tablet_upper() => Some(shifted),
            Cap::Char { base, .. } => Some(base),
            _ => None,
        }
    }

    /// Keys offered by a long press
    fn tablet_options(&self, key: &Key) -> Vec<Key> {
        if key.cap == Cap::Layouts {
            return self.tablet_choices();
        }
        let upper_case = self.tablet_upper();
        if let Some(options) = &key.hold {
            let mut options = options.clone();
            for option in &mut options {
                if let Cap::Char { base, shifted } = &mut option.cap {
                    let c = if upper_case { *shifted } else { *base };
                    (*base, *shifted) = (c, c);
                }
            }
            return options;
        }
        let Cap::Char { base, .. } = key.cap else {
            return Vec::new();
        };
        let upper_case = upper_case && base.is_alphabetic();
        key.hint
            .into_iter()
            .chain(
                alternates(base)
                    .chars()
                    .map(|c| if upper_case { upper(c) } else { c }),
            )
            .map(Key::char)
            .collect()
    }

    /// Press or release keys, each in a frame of its own so that their order is kept
    fn tablet_keys(&mut self, keycodes: impl Iterator<Item = KeyCode>, pressed: bool) {
        if pressed {
            self.voice.typed();
            self.glide.typed();
            self.writing.pressed();
        }
        let (Some((device, keyboard)), Some(conn)) = (&self.ei_keyboard, &self.ei_conn) else {
            return;
        };
        for keycode in keycodes {
            if pressed {
                self.pressed.insert(keycode, KeyKind::Normal);
            } else if self.pressed.remove(&keycode).is_none() {
                continue;
            }
            keyboard.key(
                keycode.evdev(),
                if pressed {
                    KeyState::Press
                } else {
                    KeyState::Released
                },
            );
            device.frame(conn.serial(), 1);
        }
        if let Err(err) = conn.flush() {
            log::warn!("failed to send keys: {err}");
        }
    }

    fn keycode(&self, name: &str) -> Option<KeyCode> {
        self.xkb_keymap.as_ref()?.key_by_name(name).map(KeyCode)
    }

    /// Keys of the active modifiers except shift, which is part of the characters
    fn take_tablet_mods(&mut self) -> Vec<KeyCode> {
        let mut keys = Vec::new();
        for modifier in [Modifier::Ctrl, Modifier::Alt, Modifier::Super] {
            if self.tablet.latch(modifier) != LatchState::Off {
                keys.extend(self.keycode(modifier.xkb_name()));
                self.tablet.use_latch(modifier);
            }
        }
        keys
    }

    pub fn use_tablet_shift(&mut self) {
        self.tablet.use_latch(Modifier::Shift);
    }

    /// Modifiers for a key without a character
    fn take_all_tablet_mods(&mut self) -> Vec<KeyCode> {
        self.release_auto_shift();
        let mut keys = self.take_tablet_mods();
        if self.tablet.shift() != LatchState::Off && self.tablet.page == Page::Letters {
            keys.extend(self.keycode("LFSH"));
        }
        self.use_tablet_shift();
        keys
    }

    fn tablet_stroke(&self, c: char) -> Option<Stroke> {
        let group = self.tablet.groups.get(self.group as usize)?;
        group.strokes.get(&c).cloned()
    }

    pub fn has_tablet_stroke(&self, c: char) -> bool {
        let group = self.tablet.groups.get(self.group as usize);
        group.is_some_and(|group| group.strokes.contains_key(&c))
    }

    fn press_tablet_chord(&mut self, chord: &Chord) {
        let mut keys = self.take_all_tablet_mods();
        keys.extend(
            chord
                .mods
                .iter()
                .filter_map(|modifier| self.keycode(modifier.xkb_name())),
        );
        let stroke = match chord.key {
            ChordKey::Named(name) => self.keycode(name).map(|keycode| Stroke {
                keycode,
                mods: Vec::new(),
            }),
            // Applications look at the place of the key if the layout has no latin letters
            ChordKey::Char(c) => self.tablet_stroke(c).or_else(|| {
                Some(Stroke {
                    keycode: self.keycode(&latin_key(c)?)?,
                    mods: Vec::new(),
                })
            }),
        };
        let Some(stroke) = stroke else {
            log::warn!("no way to press the keys of a chord");
            return;
        };
        keys.extend(stroke.mods.into_iter().chain([stroke.keycode]));
        let mut seen = std::collections::HashSet::new();
        keys.retain(|keycode| seen.insert(*keycode));
        self.tablet_keys(keys.iter().copied(), true);
        self.tablet_keys(keys.into_iter().rev(), false);
    }

    /// Type a snippet. Applications may take text before keys that were sent earlier, so a line is
    /// typed with keys only if there is one for each of its characters.
    fn type_tablet_text(&mut self, text: &str) {
        for part in text.split_inclusive(['\n', '\t']) {
            let line = part.trim_end_matches(['\n', '\t']);
            if line.chars().all(|c| self.tablet_stroke(c).is_some()) {
                for c in line.chars() {
                    self.type_tablet_char(c);
                }
            } else if !self.type_text(line) {
                log::warn!("no way to type a text");
            }
            let name = match &part[line.len()..] {
                "\n" => "RTRN",
                "\t" => "TAB",
                _ => continue,
            };
            let keycode = self.keycode(name);
            self.tablet_keys(keycode.into_iter(), true);
            self.tablet_keys(keycode.into_iter(), false);
        }
    }

    pub fn type_tablet_char(&mut self, c: char) {
        let mut context = self.glide_context();
        let mut keys = self.take_tablet_mods();
        let plain = keys.is_empty();
        if let Some(stroke) = self.tablet_stroke(c) {
            for keycode in stroke.mods.into_iter().chain([stroke.keycode]) {
                if !keys.contains(&keycode) {
                    keys.push(keycode);
                }
            }
            self.tablet_keys(keys.iter().copied(), true);
            self.tablet_keys(keys.into_iter().rev(), false);
        } else if !self.type_text(c.encode_utf8(&mut [0; 4])) {
            log::warn!("no way to type a character");
        }
        if plain {
            context.push(c);
            self.set_glide_context(context);
        }
    }

    /// Press a named key with the modifiers that are active. Returns the keys to release.
    fn press_tablet_key(&mut self, name: &str) -> Vec<KeyCode> {
        let mut keys = self.take_all_tablet_mods();
        keys.extend(self.keycode(name));
        self.tablet_keys(keys.iter().copied(), true);
        keys.reverse();
        keys
    }

    /// Backspace takes back a whole word that was just swiped. Returns the keys to release.
    fn press_tablet_backspace(&mut self) -> Vec<KeyCode> {
        self.release_auto_shift();
        self.follow_cursor();
        let mut context = self.glide_context();
        let modified = Modifier::ALL
            .into_iter()
            .any(|modifier| self.tablet.latch(modifier) != LatchState::Off);
        if modified {
            return self.press_tablet_key("BKSP");
        }
        if self.take_back_correction() {
            return Vec::new();
        }
        if let Some((count, before)) = self.take_glided() {
            // The last one stays pressed, so that holding the key goes on with the text before
            for _ in 1..count {
                self.repeat_tablet_key("BKSP");
            }
            context = before;
        } else {
            context.pop();
        }
        self.writing.letter_deleted();
        let keys = self.press_tablet_key("BKSP");
        self.set_glide_context(context);
        keys
    }

    /// What a key does when the finger lifts
    fn finish_tablet_press(&mut self, mut press: Press) -> Task<Message> {
        let pending = press.types_on_release();
        self.tablet_keys(std::mem::take(&mut press.held).into_iter(), false);
        if press.gesture == Gesture::Glide
            && let Some(trace) = press.trace.take()
        {
            return self.finish_glide(&press, &trace);
        }
        // The application may have repeated it, so what is before the cursor is not known
        if press.key.cap == Cap::Hold("BKSP") && !pending && press.began.elapsed() > LONG_PRESS {
            self.set_glide_context(Context::default());
        }
        if let Some(modifier) = press.key.cap.modifier() {
            self.tablet.latches[modifier as usize].release();
            return Task::none();
        }
        match press.key.cap {
            Cap::Hold(_) | Cap::Tap(_) if !pending => Task::none(),
            Cap::Voice => self.release_voice(press.finger, press.since),
            Cap::Layouts => {
                self.open_tablet_popup(&press.key, press.rect, None);
                Task::none()
            }
            Cap::StripPage => {
                if let Some(strip) = press.strip {
                    self.tablet.turn_strip(strip, true);
                }
                Task::none()
            }
            _ => self.tap_tablet_key(&press),
        }
    }

    /// Do what a key stands for that a finger has tapped
    pub fn tap_tablet_key(&mut self, press: &Press) -> Task<Message> {
        // The finger may have moved on to another key
        let place = press.rect.contains(press.start).then_some(press.start);
        self.writing.aim(place.map(|place| (place.x, place.y)));
        self.run_tablet_key(&press.key)
    }

    /// Do what a key stands for
    fn run_tablet_key(&mut self, key: &Key) -> Task<Message> {
        match &key.cap {
            Cap::Char { .. } => {
                if let Some(c) = self.tablet_char(key) {
                    self.follow_cursor();
                    // The next word after one that is complete
                    if c.is_alphanumeric()
                        && !self.tablet_modified()
                        && self.wants_space_after_glide()
                    {
                        self.type_tablet_char(' ');
                    }
                    if c.is_alphanumeric() || c == '\'' {
                        self.writing.letter_typed(c);
                        self.type_tablet_char(c);
                    } else {
                        self.end_word(c, |app| app.type_tablet_char(c));
                    }
                    self.use_tablet_shift();
                }
            }
            Cap::Tap("SPCE") => {
                self.follow_cursor();
                self.release_auto_shift();
                self.end_word(' ', |app| {
                    let mut context = app.glide_context();
                    let keys = app.press_tablet_key("SPCE");
                    // Without modifiers it is a single key
                    if keys.len() == 1 {
                        context.push(' ');
                        app.set_glide_context(context);
                    }
                    app.tablet_keys(keys.into_iter(), false);
                });
            }
            Cap::Hold("BKSP") => {
                let keys = self.press_tablet_backspace();
                self.tablet_keys(keys.into_iter(), false);
            }
            Cap::Tap(name) | Cap::Hold(name) => {
                let keys = self.press_tablet_key(name);
                self.tablet_keys(keys.into_iter(), false);
            }
            Cap::Chord(chords) => {
                for chord in chords {
                    self.press_tablet_chord(chord);
                }
            }
            Cap::Text(text) => self.type_tablet_text(text),
            Cap::Layout(id) => {
                self.tablet.visiting = Some(id.clone());
                return self.refresh_tablet_layout();
            }
            Cap::Choose(id) => return self.choose_tablet_layout(id.clone()),
            Cap::KeysOnly => return self.set_tablet_keys_only(!self.config.keys_only),
            Cap::Resize(step) => return self.change_tablet_height(*step),
            Cap::Shift | Cap::Mod(_) => {
                self.tablet.auto_shift = false;
                if let Some(modifier) = key.cap.modifier() {
                    self.tablet.latches[modifier as usize].press(Instant::now());
                }
            }
            Cap::Page(page) => {
                self.tablet.page = *page;
                return self.resize_tablet();
            }
            Cap::TerminalRow => {
                let terminal_row = !self.config.terminal_row;
                let saved = match &self.config_handler {
                    Some(handler) => self.config.set_terminal_row(handler, terminal_row).is_ok(),
                    None => false,
                };
                if !saved {
                    log::warn!("failed to save the state of the terminal row");
                    self.config.terminal_row = terminal_row;
                }
                return self.resize_tablet();
            }
            Cap::NextLayout => {
                if let Some(conn) = self.dbus.clone() {
                    return Task::future(async move {
                        // Only the settings daemon knows the order of the layouts. The new layout
                        // comes back as a change of the xkb group.
                        if let Err(err) = conn
                            .call_method(
                                Some("com.system76.CosmicSettingsDaemon"),
                                "/com/system76/CosmicSettingsDaemon",
                                Some("com.system76.CosmicSettingsDaemon"),
                                "InputSourceSwitch",
                                &(),
                            )
                            .await
                        {
                            log::warn!("failed to switch the keyboard layout: {err}");
                        }
                        cosmic::action::app(Message::None)
                    });
                }
            }
            Cap::Word(word) if self.glide.has_others() => return self.choose_glided(word),
            Cap::Word(word) => self.choose_offer(word),
            Cap::Switch(switch) => return self.turn_tablet_switch(*switch),
            Cap::Hide => return self.hide(true),
            Cap::VoiceCancel => return self.cancel_voice(),
            Cap::VoiceDone => return self.finish_voice(),
            // They need the finger that is on them
            Cap::Voice | Cap::VoiceText | Cap::Layouts | Cap::StripPage => {}
        }
        Task::none()
    }

    /// Offer the options of a key. The finger that is still down on it can slide to one.
    fn open_tablet_popup(&mut self, key: &Key, rect: Rectangle, finger: Option<Option<Finger>>) {
        let mut options = self.tablet_options(key);
        if options.is_empty() {
            return;
        }
        let left = rect.x - PADDING;
        let right = self.size.width - PADDING - rect.x - rect.width;
        // There is no room above the first row, so open beside the finger there
        let above = rect.y >= rect.height;
        let available = if above {
            self.size.width - 2.0 * PADDING
        } else {
            left.max(right)
        };
        let long = |key: &Key| match &key.label {
            Some(label) => label.chars().count() > 4,
            None => matches!(key.cap, Cap::Text(_)),
        };
        let (min_width, max_width) = if options.iter().any(long) {
            (MIN_LABEL_WIDTH, 140.0)
        } else {
            (MIN_OPTION_WIDTH, 72.0)
        };
        let columns = ((available / min_width) as usize).clamp(1, options.len());
        let max_rows = if above {
            (rect.y / rect.height) as usize
        } else {
            1
        };
        options.truncate(columns * max_rows);
        let columns = columns.min(options.len());
        if key.cap == Cap::Layouts && options.len().div_ceil(columns) < max_rows && columns > 1 {
            let mut switches = self.tablet_switches();
            switches.resize(columns, Key::new(Cap::Word(String::new()), 1.0));
            options.splice(..0, switches);
        }
        let rows = options.len().div_ceil(columns);
        let option_width = (available / columns as f32).clamp(min_width, max_width);
        let width = option_width * columns as f32;
        let height = rect.height * rows as f32;
        let (x, y) = if above {
            (rect.center_x() - option_width / 2.0, rect.y - height)
        } else if right >= left {
            (rect.x + rect.width, rect.y)
        } else {
            // The first option stays next to the finger
            options.reverse();
            (rect.x - width, rect.y)
        };
        let selected = (options.len() == 1 && finger.is_some()).then_some(0);
        self.tablet.popup = Some(Popup {
            key: key.cap.clone(),
            origin: rect,
            finger,
            options,
            columns,
            rect: Rectangle {
                x: x.min(self.size.width - PADDING - width).max(PADDING),
                y,
                width,
                height,
            },
            selected,
        });
    }

    fn choose_tablet_option(&mut self, index: usize) -> Task<Message> {
        if let Some(popup) = self.tablet.popup.take()
            && let Some(key) = popup.options.get(index)
        {
            return self.run_tablet_key(key);
        }
        Task::none()
    }

    /// Press an arrow or another repeating key once more, with the modifiers that are held
    pub fn repeat_tablet_key(&mut self, name: &str) {
        let keycode = self.keycode(name);
        self.tablet_keys(keycode.into_iter(), true);
        self.tablet_keys(keycode.into_iter(), false);
    }

    /// A finger moves on a key that waits for it. Returns whether that was a gesture.
    fn tablet_gesture(&mut self, index: usize, point: Point) -> Option<Task<Message>> {
        let press = &self.tablet.presses[index];
        let moved = point - press.start;
        let space = press.key.cap.is_space();
        if press.key.cap.is_arrow() || space {
            let distance = if space { SPACE_STEP } else { CURSOR_STEP };
            let mut last = match press.gesture {
                Gesture::Cursor(last) => last,
                Gesture::Repeat | Gesture::Glide => return Some(Task::none()),
                Gesture::None if !press.begins_cursor(moved, Instant::now()) => {
                    return Some(Task::none());
                }
                Gesture::None => {
                    let start = press.start;
                    let held = self.take_all_tablet_mods();
                    self.tablet_keys(held.iter().copied(), true);
                    self.tablet.presses[index].held = held.into_iter().rev().collect();
                    start
                }
            };
            loop {
                let step = point - last;
                if step.x.abs() >= step.y.abs() && step.x.abs() >= distance.width {
                    self.repeat_tablet_key(if step.x < 0.0 { "LEFT" } else { "RGHT" });
                    last = Point::new(last.x + distance.width.copysign(step.x), point.y);
                } else if step.y.abs() > step.x.abs() && step.y.abs() >= distance.height {
                    self.repeat_tablet_key(if step.y < 0.0 { "UP" } else { "DOWN" });
                    last = Point::new(point.x, last.y + distance.height.copysign(step.y));
                } else {
                    break;
                }
            }
            self.tablet.presses[index].gesture = Gesture::Cursor(last);
            return Some(Task::none());
        }

        let strip = press.strip?;
        if press.key.cap == Cap::Voice || press.gesture != Gesture::None {
            return None;
        }
        let sideways = moved.x.abs() > moved.y.abs();
        if moved.x.abs().max(moved.y.abs()) < SWIPE {
            return None;
        }
        let press = self.tablet.presses.remove(index);
        if let Some((modifier, latch)) = press.key.cap.modifier().zip(press.undo) {
            self.tablet.latches[modifier as usize] = latch;
        }
        Some(if sideways {
            self.tablet.turn_strip(strip, moved.x < 0.0);
            Task::none()
        } else if self.config.keys_only != (moved.y > 0.0) {
            self.set_tablet_keys_only(moved.y > 0.0)
        } else {
            Task::none()
        })
    }

    /// A finger that came down on a letter moves. Returns whether it is not a tap any more.
    fn tablet_trace(&mut self, index: usize, point: Point) -> bool {
        let now = Instant::now();
        let press = &mut self.tablet.presses[index];
        let falling = press.is_falling(point, now);
        let Some(trace) = &mut press.trace else {
            return false;
        };
        trace.push(point, now, falling);
        if press.gesture == Gesture::None && trace.is_begun() {
            press.gesture = Gesture::Glide;
            trace.hurry = Some(Hurry::new());
            self.load_words();
        }
        self.tablet.presses[index].gesture == Gesture::Glide
    }

    /// The keyboard goes down with a finger that took hold of it at `from`
    fn drag_tablet(&mut self, index: usize, from: f32, point: Point, now: Instant) {
        let press = self.tablet.presses.remove(index);
        if let Some((modifier, latch)) = press.key.cap.modifier().zip(press.undo) {
            self.tablet.latches[modifier as usize] = latch;
        }
        self.tablet.popup = None;
        let time = now.saturating_duration_since(press.began).as_secs_f32();
        self.tablet.drag = Some(Drag::Finger {
            finger: press.finger,
            from,
            offset: (point.y - from).max(0.0),
            speed: (point.y - press.start.y) / time.max(0.01),
            last: now,
        });
    }

    /// A finger moves. Returns whether it takes the keyboard with it.
    fn tablet_throw(&mut self, finger: Option<Finger>, point: Point, now: Instant) -> bool {
        let height = self.size.height;
        let Some(index) = (self.tablet.presses.iter()).position(|press| press.finger == finger)
        else {
            return false;
        };
        let press = &mut self.tablet.presses[index];
        press.aside = press.aside.max((point.x - press.start.x).abs());
        let from = press.throws(point, now, height);
        if let Some(from) = from {
            self.drag_tablet(index, from, point, now);
        }
        from.is_some()
    }

    fn tablet_touch(&mut self, touch: Touch) -> Task<Message> {
        match touch {
            Touch::Down(finger, point) => {
                let point = point.unwrap_or(self.tablet.pointer);
                self.tablet.fingers.retain(|other| *other != finger);
                self.tablet.fingers.push(finger);
                let alone = self.tablet.fingers.len() == 1;
                if !alone {
                    // Two fingers type
                    for press in &mut self.tablet.presses {
                        press.may_throw = false;
                    }
                }
                let quiet = self.quiet_for(THROW_QUIET);
                // The end of the last touch can get lost when the compositor cancels it
                let mut tasks = Vec::new();
                if self.held_voice_key() == Some(finger) {
                    tasks.push(self.abort_voice(finger));
                    self.release_voice_key();
                }
                match self.tablet.drag {
                    Some(Drag::Slide { out: false, .. }) => self.tablet.drag = None,
                    // The end of the last touch got lost
                    Some(Drag::Finger { finger: old, .. }) if old == finger => {
                        self.tablet.drag = None;
                    }
                    Some(_) => return Task::batch(tasks),
                    None => (),
                }
                // While a finger is on the keyboard, others beside it are reported here as well
                if point.y < 0.0 {
                    return Task::batch(tasks);
                }
                if let Some(popup) = &self.tablet.popup {
                    let option = popup.option_at(point);
                    let again = popup.key == Cap::Layouts
                        && popup.finger.is_none()
                        && distance(&popup.origin, point) == 0.0;
                    if let Some(option) = option {
                        tasks.push(self.choose_tablet_option(option));
                        return Task::batch(tasks);
                    }
                    self.tablet.popup = None;
                    if again {
                        return Task::batch(tasks);
                    }
                }

                // The next finger comes down before the last one lifts: keep the order
                while let Some(index) = self.tablet.presses.iter().position(Press::types_on_release)
                {
                    let press = self.tablet.presses.remove(index);
                    tasks.push(self.finish_tablet_press(press));
                }

                let Some((key, rect, strip)) = self.tablet_key_at(point) else {
                    return Task::batch(tasks);
                };
                // Neither the place nor the key, which would tell what is typed
                log::debug!("touch at a key");
                let since = Instant::now();
                let mut press = Press {
                    finger,
                    key,
                    rect,
                    since,
                    began: since,
                    start: point,
                    strip,
                    gesture: Gesture::None,
                    undo: None,
                    held: Vec::new(),
                    trace: None,
                    may_throw: alone && quiet,
                    aside: 0.0,
                };
                press.trace = match strip {
                    None => self.begin_trace(&press.key, rect, point),
                    Some(_) => None,
                };
                match &press.key.cap {
                    Cap::Hold(_) if press.deletes_later() => {}
                    Cap::Hold("BKSP") if !press.is_deferred() => {
                        press.held = self.press_tablet_backspace();
                    }
                    Cap::Hold(name) if !press.is_deferred() => {
                        press.held = self.press_tablet_key(name);
                    }
                    Cap::Voice => tasks.push(self.press_voice(finger)),
                    cap => {
                        if let Some(modifier) = cap.modifier() {
                            self.tablet.auto_shift = false;
                            let latch = &mut self.tablet.latches[modifier as usize];
                            press.undo = Some(*latch);
                            latch.press(since);
                        }
                    }
                }
                self.tablet.presses.push(press);
                return Task::batch(tasks);
            }
            Touch::Move(finger, point) => {
                if finger.is_none() {
                    self.tablet.pointer = point;
                }
                let now = Instant::now();
                if let Some(drag) = &mut self.tablet.drag {
                    if matches!(drag, Drag::Finger { finger: of, .. } if *of == finger) {
                        drag.follow(point.y, now);
                    }
                    return Task::none();
                }
                if self.tablet_throw(finger, point, now) {
                    return Task::none();
                }
                if let Some(index) = self
                    .tablet
                    .presses
                    .iter()
                    .position(|press| press.finger == finger && press.trace.is_some())
                    && self.tablet_trace(index, point)
                {
                    return Task::none();
                }
                if let Some(popup) = &mut self.tablet.popup
                    && popup.finger == Some(finger)
                {
                    popup.selected = popup.option_at(point);
                    return Task::none();
                }
                if let Some(index) = self.tablet.presses.iter().position(|press| {
                    press.finger == finger
                        && press.key.cap == Cap::Voice
                        && distance(&press.rect, point) > VOICE_SLOP
                }) {
                    self.tablet.presses.remove(index);
                    return self.abort_voice(finger);
                }
                if let Some(index) = self
                    .tablet
                    .presses
                    .iter()
                    .position(|press| press.finger == finger)
                    && let Some(task) = self.tablet_gesture(index, point)
                {
                    return task;
                }
                // A character key gives the touch to the key that the finger slides to
                let Some(index) = self.tablet.presses.iter().position(|press| {
                    press.finger == finger
                        && press.strip.is_none()
                        && matches!(press.key.cap, Cap::Char { .. })
                        && distance(&press.rect, point) > SLOP
                }) else {
                    return Task::none();
                };
                if let Some((key, rect, None)) = self.tablet_key_at(point)
                    && matches!(key.cap, Cap::Char { .. })
                {
                    let press = &mut self.tablet.presses[index];
                    press.key = key;
                    press.rect = rect;
                    press.since = Instant::now();
                }
            }
            Touch::Up(finger) => {
                self.tablet.fingers.retain(|other| *other != finger);
                if let Some(drag) = &mut self.tablet.drag
                    && matches!(drag, Drag::Finger { finger: of, .. } if *of == finger)
                {
                    *drag = drag.release(self.surface_rect.height, Instant::now());
                    return Task::none();
                }
                if let Some(popup) = &mut self.tablet.popup
                    && popup.finger == Some(finger)
                {
                    // Without a choice it stays open for a tap
                    popup.finger = None;
                    if let Some(option) = popup.selected {
                        return self.choose_tablet_option(option);
                    }
                }
                if let Some(index) = self
                    .tablet
                    .presses
                    .iter()
                    .position(|press| press.finger == finger)
                {
                    let press = self.tablet.presses.remove(index);
                    return self.finish_tablet_press(press);
                }
            }
            Touch::Cancel(finger) => {
                self.tablet.fingers.retain(|other| *other != finger);
                if let Some(drag) = &mut self.tablet.drag
                    && matches!(drag, Drag::Finger { finger: of, .. } if *of == finger)
                {
                    *drag = Drag::Slide {
                        offset: drag.offset(),
                        out: false,
                        last: None,
                    };
                }
                self.tablet
                    .popup
                    .take_if(|popup| popup.finger == Some(finger));
                if let Some(index) = self
                    .tablet
                    .presses
                    .iter()
                    .position(|press| press.finger == finger)
                {
                    let press = self.tablet.presses.remove(index);
                    self.tablet_keys(press.held.into_iter(), false);
                    if press.key.cap == Cap::Voice {
                        return self.abort_voice(finger);
                    }
                }
            }
        }
        Task::none()
    }

    pub fn update_tablet(&mut self, msg: Msg) -> Task<Message> {
        let task = self.handle_tablet(msg);
        self.update_offers();
        task
    }

    fn handle_tablet(&mut self, msg: Msg) -> Task<Message> {
        match msg {
            Msg::Touch(touch) => return self.tablet_touch(touch),
            Msg::LongPress(since) => {
                if let Some(index) = self
                    .tablet
                    .presses
                    .iter()
                    .position(|press| press.since == since)
                {
                    let press = &mut self.tablet.presses[index];
                    if press.deletes_later() && press.gesture == Gesture::None {
                        let now = Instant::now();
                        if press.trace.as_ref().is_some_and(|t| t.is_underway(now)) {
                            // It may still become a word. Look again later.
                            press.since = now;
                            return Task::none();
                        }
                        press.trace = None;
                        press.gesture = Gesture::Repeat;
                        let keys = self.press_tablet_backspace();
                        self.tablet_keys(keys.into_iter(), false);
                    } else if let (true, Cap::Hold(name)) = (press.is_deferred(), &press.key.cap) {
                        let name = *name;
                        if press.gesture == Gesture::None {
                            let held = self.take_all_tablet_mods();
                            self.tablet_keys(held.iter().copied(), true);
                            let press = &mut self.tablet.presses[index];
                            press.held = held.into_iter().rev().collect();
                            press.gesture = Gesture::Repeat;
                            self.repeat_tablet_key(name);
                        }
                    } else if press.gesture == Gesture::None
                        // A slow start of a word is no long press
                        && !press.trace.as_ref().is_some_and(Trace::is_moving)
                    {
                        let press = self.tablet.presses.remove(index);
                        self.open_tablet_popup(&press.key, press.rect, Some(press.finger));
                    }
                }
            }
            Msg::Repeat(since) => {
                if let Some(press) = self
                    .tablet
                    .presses
                    .iter()
                    .find(|press| press.since == since && press.gesture == Gesture::Repeat)
                    && let Cap::Hold(name) = press.key.cap
                {
                    self.repeat_tablet_key(name);
                }
            }
            Msg::Slide(now) => {
                let height = self.surface_rect.height;
                if let Some(drag) = &mut self.tablet.drag
                    && drag.slide(height, now)
                {
                    if matches!(drag, Drag::Slide { out: true, .. }) {
                        return self.hide(true);
                    }
                    self.tablet.drag = None;
                }
            }
            Msg::OtherWordsOver(id) => return self.glide_row_over(id),
            Msg::Windows(windows) => {
                let task = self.tablet_windows_changed(&windows);
                let ids = windows.into_iter().map(|window| window.id).collect();
                let voice = self.update_voice(voice::Msg::Windows(ids));
                // Without a window, as on the lock screen, words are not offered
                return Task::batch([task, voice, self.refresh_glide()]);
            }
            Msg::Layouts(layouts) => {
                self.tablet.layouts = *layouts;
                return self.refresh_tablet_layout();
            }
            Msg::Output(output, size) => {
                match size {
                    Some(size) => self.tablet.outputs.insert(output, size),
                    None => self.tablet.outputs.remove(&output),
                };
                if self.config.tablet_layout {
                    return self.resize_tablet();
                }
            }
        }
        Task::none()
    }

    /// Touches and mouse buttons on the keyboard, and the long press timer
    pub fn tablet_subscription(&self) -> Subscription<Message> {
        let long_press = self
            .tablet
            .presses
            .iter()
            .find(|press| {
                press.gesture == Gesture::None
                    && (press.is_deferred()
                        || press.deletes_later()
                        || !self.tablet_options(&press.key).is_empty())
            })
            .map(|press| press.since);
        let repeat = self
            .tablet
            .presses
            .iter()
            .find(|press| press.gesture == Gesture::Repeat)
            .map(|press| {
                let delete = press.key.cap == Cap::Hold("BKSP") && press.strip.is_none();
                (press.since, delete)
            });
        Subscription::batch([
            event::listen_with(|event, _, _| {
                let touch = match event {
                    event::Event::Touch(event) => match event {
                        touch::Event::FingerPressed { id, position } => {
                            has_moved(id, position, true);
                            Touch::Down(Some(id), Some(position))
                        }
                        touch::Event::FingerMoved { id, position } => {
                            if !has_moved(id, position, false) {
                                return None;
                            }
                            Touch::Move(Some(id), position)
                        }
                        touch::Event::FingerLifted { id, .. } => Touch::Up(Some(id)),
                        touch::Event::FingerLost { id, .. } => Touch::Cancel(Some(id)),
                    },
                    event::Event::Mouse(event) => match event {
                        mouse::Event::CursorMoved { position } => Touch::Move(None, position),
                        mouse::Event::ButtonPressed(mouse::Button::Left) => Touch::Down(None, None),
                        mouse::Event::ButtonReleased(mouse::Button::Left) => Touch::Up(None),
                        _ => return None,
                    },
                    event::Event::Window(
                        window::Event::Opened { size, .. } | window::Event::Resized(size),
                    ) => return Some(Message::Size(size)),
                    _ => return None,
                };
                Some(Message::Tablet(Msg::Touch(touch)))
            }),
            match long_press {
                Some(since) => Subscription::run_with(since, |&since| {
                    stream::channel(
                        1,
                        move |mut output: futures::channel::mpsc::Sender<Message>| async move {
                            tokio::time::sleep_until((since + LONG_PRESS).into()).await;
                            _ = output.send(Message::Tablet(Msg::LongPress(since))).await;
                        },
                    )
                }),
                None => Subscription::none(),
            },
            match repeat {
                Some(repeat) => Subscription::run_with(repeat, |&(since, delete)| {
                    stream::channel(
                        1,
                        move |mut output: futures::channel::mpsc::Sender<Message>| async move {
                            let message = || Message::Tablet(Msg::Repeat(since));
                            if delete {
                                tokio::time::sleep_until((since + DELETE_DELAY).into()).await;
                            }
                            loop {
                                let pause = if delete { REPEAT_DELETE } else { REPEAT };
                                tokio::time::sleep(pause).await;
                                if output.send(message()).await.is_err() {
                                    return;
                                }
                            }
                        },
                    )
                }),
                None => Subscription::none(),
            },
            match self.tablet.drag {
                Some(Drag::Slide { .. }) => {
                    window::frames().map(|(_, now)| Message::Tablet(Msg::Slide(now)))
                }
                _ => Subscription::none(),
            },
        ])
    }

    /// Follows what is typed into and the files of the layouts, also while the keyboard is
    /// hidden, so that it appears with the right layout
    pub fn tablet_context_subscription(&self) -> Subscription<Message> {
        // The greeter has no windows and no files of its own
        if !self.config.tablet_layout
            || matches!(self.layer, crate::Layer::Overlay)
            || env::var_os("XDG_SESSION_CLASS").is_some_and(|class| class == "greeter")
        {
            return Subscription::none();
        }
        Subscription::batch([
            Subscription::run_with(
                self.config.autocorrect || self.config.suggestions,
                |fields| windows::activated(*fields),
            )
            .map(|windows| Message::Tablet(Msg::Windows(windows))),
            Subscription::run(layouts::changes)
                .map(|layouts| Message::Tablet(Msg::Layouts(Box::new(layouts)))),
        ])
    }

    /// Sizes of the displays, in logical pixels
    pub fn output_subscription() -> Subscription<Message> {
        event::listen_with(|event, _, _| {
            let event::Event::PlatformSpecific(PlatformSpecific::Wayland(wayland::Event::Output(
                event,
                output,
            ))) = event
            else {
                return None;
            };
            let size = match event {
                wayland::OutputEvent::Created(Some(info))
                | wayland::OutputEvent::InfoUpdate(info) => {
                    let (width, height) = info.logical_size?;
                    Some(Size::new(width as f32, height as f32))
                }
                wayland::OutputEvent::Created(None) => return None,
                wayland::OutputEvent::Removed => None,
            };
            Some(Message::Tablet(Msg::Output(output, size)))
        })
    }

    pub fn tablet_view(&self) -> Element<'_, Message> {
        let mut grid = widget::column::with_capacity(7);
        let excess = self.tablet_excess();
        // The spacer and the row of other words always have their places. A widget that moves to
        // another place in the tree loses its state, and every label would be shaped again. A
        // height of zero would leave the spacer out.
        grid = grid.push(widget::space().height(if excess > 0.0 {
            Length::Fixed(excess)
        } else {
            Length::Shrink
        }));
        if !self.tablet_shows_words() {
            grid = grid.push(widget::space());
        }
        for row in self.tablet_board() {
            let mut r = widget::row::with_capacity(row.len() + 1);
            if let Some((_, first)) = row.first() {
                r = r.push(widget::space().width(Length::Fixed(first.x)));
            }
            for (key, rect) in row {
                r = r.push(
                    widget::container(self.tablet_key_view(&key))
                        .padding(GAP)
                        .width(Length::Fixed(rect.width))
                        .height(Length::Fixed(rect.height)),
                );
            }
            grid = grid.push(r);
        }

        let board = widget::container(grid)
            .padding([PADDING, 0.0, PADDING, 0.0])
            .width(Length::Fill)
            .height(Length::Fill)
            .class(theme::Container::Background);
        // The tree has the same shape whether a finger drags the keyboard, traces a word, has
        // options open or does none of these, so that the keys keep their state
        let offset = self.tablet.drag.as_ref().map_or(0.0, Drag::offset);
        // Moves the board without changing its size. The surface cuts off the rest.
        let board = cosmic::iced::widget::pin(board).overflow(true).y(offset);
        stack![board, self.tablet_overlay()].into()
    }

    /// What lies over the keys
    fn tablet_overlay(&self) -> Element<'_, Message> {
        if self.tablet.drag.is_some() {
            return widget::space().into();
        }
        if let Some(trace) = self
            .tablet
            .presses
            .iter()
            .filter(|press| press.gesture == Gesture::Glide)
            .find_map(|press| press.trace.as_ref())
        {
            let shift = self.size.height - trace.height;
            return Element::new(Trail::new(trace, shift));
        }
        let Some(popup) = &self.tablet.popup else {
            return widget::space().into();
        };

        let mut options = widget::column::with_capacity(popup.rows());
        for (row_index, keys) in popup.options.chunks(popup.columns).enumerate() {
            let mut row = widget::row::with_capacity(popup.columns);
            for (index, option) in keys.iter().enumerate() {
                let look = if popup.selected == Some(row_index * popup.columns + index) {
                    Look::Accent
                } else if self.is_active_choice(&option.cap) {
                    Look::Selected
                } else {
                    Look::Popup
                };
                row = row.push(
                    widget::container(self.tablet_key_content(option))
                        .center(Length::Fill)
                        .class(look.class(false)),
                );
            }
            // Keep the columns if the last row is shorter
            if keys.len() < popup.columns {
                let missing = (popup.columns - keys.len()) as u16;
                row = row.push(widget::space().width(Length::FillPortion(missing)));
            }
            options = options.push(row.height(Length::Fill));
        }
        widget::container(
            widget::container(options)
                .width(Length::Fixed(popup.rect.width))
                .height(Length::Fixed(popup.rect.height))
                .class(Look::Popup.class(false)),
        )
        .padding([popup.rect.y, 0.0, 0.0, popup.rect.x])
        .into()
    }

    /// Whether a finger moves the cursor on the space bar. The other keys fade meanwhile.
    fn tablet_space_moves(&self) -> bool {
        self.tablet
            .presses
            .iter()
            .any(|press| press.key.cap.is_space() && matches!(press.gesture, Gesture::Cursor(_)))
    }

    fn tablet_key_view(&self, key: &Key) -> Element<'_, Message> {
        if matches!(&key.cap, Cap::Word(word) if word.is_empty()) {
            return widget::space().into();
        }
        let pressed = self
            .tablet
            .presses
            .iter()
            .any(|press| press.key.cap == key.cap && press.gesture != Gesture::Glide)
            || self
                .tablet
                .popup
                .as_ref()
                .is_some_and(|popup| popup.key == key.cap);
        let tablet = &self.tablet;
        let look = match key.cap {
            Cap::Voice => match self.voice.look() {
                voice::Look::Listening | voice::Look::Locked => Look::Accent,
                voice::Look::Starting | voice::Look::Transcribing => Look::Selected,
                // Starts when the last recording has ended
                voice::Look::Idle if pressed => Look::Selected,
                voice::Look::Idle | voice::Look::Failed => Look::Special,
            },
            // It does nothing, and the time is on it
            Cap::VoiceText => Look::Selected,
            _ if pressed => Look::Accent,
            Cap::VoiceDone => Look::Accent,
            Cap::Shift | Cap::Mod(_) => match key.cap.modifier().map(|m| tablet.latch(m)) {
                Some(LatchState::Locked) => Look::Accent,
                Some(LatchState::Once) => Look::Selected,
                _ => Look::Special,
            },
            Cap::TerminalRow if self.config.terminal_row => Look::Selected,
            Cap::Word(ref word) if self.is_tablet_correction(word) => Look::Selected,
            Cap::Char { .. } | Cap::Tap("SPCE") => Look::Key,
            _ => Look::Special,
        };

        let faded = !key.cap.is_space() && self.tablet_space_moves();
        let content = self.tablet_key_content(key);
        let content = widget::container(content)
            .center(Length::Fill)
            .class(look.class(faded));
        let locked =
            matches!(key.cap, Cap::Mod(modifier) if tablet.latch(modifier) == LatchState::Locked);
        match key.hint.or(locked.then_some('•')).filter(|_| !faded) {
            Some(hint) => stack![
                content,
                widget::container(widget::text(hint.to_string()).size(13))
                    .width(Length::Fill)
                    .align_x(Alignment::End)
                    .padding([4, 8])
            ]
            .into(),
            None => content.into(),
        }
    }

    /// Whether an option is what is used now
    fn is_active_choice(&self, cap: &Cap) -> bool {
        let chosen = || {
            let key = self.tablet.choice_key()?;
            self.config.layout_choices.get(&key)
        };
        match cap {
            Cap::Choose(id) => chosen() == id.as_ref(),
            Cap::KeysOnly => self.config.keys_only,
            Cap::Switch(Switch::Autocorrect) => self.config.autocorrect,
            Cap::Switch(Switch::Suggestions) => self.config.suggestions,
            _ => false,
        }
    }

    fn tablet_key_content(&self, key: &Key) -> Element<'_, Message> {
        fn icon(svg: &'static [u8], size: u16) -> Element<'static, Message> {
            widget::icon(widget::icon::from_svg_bytes(svg).symbolic(true))
                .size(size)
                .into()
        }
        fn label<'a>(text: impl Into<std::borrow::Cow<'a, str>> + 'a) -> Element<'a, Message> {
            widget::text(text)
                .size(17)
                .wrapping(cosmic::iced::core::text::Wrapping::None)
                .into()
        }
        let tablet = &self.tablet;
        let voice_label = match key.cap {
            // The row above the keys says it better
            Cap::Tap("SPCE") if self.voice.row().is_some() && self.tablet_shows_words() => None,
            Cap::Tap("SPCE") => self.voice.label(),
            _ => None,
        };
        match key.cap {
            Cap::Tap("SPCE") if self.tablet_space_moves() => widget::row::with_capacity(2)
                .push(icon(include_bytes!("../res/pan-start-symbolic.svg"), 20))
                .push(icon(include_bytes!("../res/pan-end-symbolic.svg"), 20))
                .spacing(24)
                .into(),
            _ if voice_label.is_some() => label(voice_label.unwrap_or_default()),
            _ if let Some(text) = &key.label => {
                // Long ones have to fit into a key of 48 pixels
                let size = match text.chars().count() {
                    ..=4 => 17,
                    5 => 15,
                    _ => 13,
                };
                widget::text(text.clone())
                    .size(if key.cap.is_choice() || matches!(key.cap, Cap::Word(_)) {
                        17
                    } else {
                        size
                    })
                    .wrapping(cosmic::iced::core::text::Wrapping::None)
                    .into()
            }
            Cap::Char { .. } => {
                let c = self.tablet_char(key).unwrap_or_default();
                widget::text(c.to_string()).size(26).into()
            }
            Cap::Tap("SPCE") if tablet.groups.len() > 1 => label(
                tablet
                    .groups
                    .get(self.group as usize)
                    .map_or("", |group| group.name.as_str()),
            ),
            Cap::Tap("SPCE") => label(""),
            Cap::Mod(modifier) => label(modifier.label()),
            Cap::Tap("RTRN") => icon(include_bytes!("../res/keycap-return.svg"), 24),
            Cap::Hold("LEFT") => icon(include_bytes!("../res/pan-start-symbolic.svg"), 20),
            Cap::Hold("DOWN") => icon(include_bytes!("../res/pan-down-symbolic.svg"), 20),
            Cap::Hold("UP") => icon(include_bytes!("../res/pan-up-symbolic.svg"), 20),
            Cap::Hold("RGHT") => icon(include_bytes!("../res/pan-end-symbolic.svg"), 20),
            Cap::Hold("BKSP") => icon(include_bytes!("../res/edit-clear-symbolic.svg"), 24),
            Cap::Tap(name) | Cap::Hold(name) => label(match layouts::key_name(name) {
                "PageUp" => "PgUp",
                "PageDown" => "PgDn",
                "Insert" => "Ins",
                "Delete" => "Del",
                name => name,
            }),
            Cap::Text(ref text) => label(text.trim().to_string()),
            Cap::Layout(ref id) => label(id.clone()),
            Cap::Layouts => icon(include_bytes!("../res/keyboard-layouts.svg"), 24),
            Cap::KeysOnly => icon(include_bytes!("../res/keyboard-letters.svg"), 24),
            Cap::Resize(step) => label(if step < 0 { "−" } else { "+" }),
            Cap::Word(ref word) => label(word.clone()),
            Cap::Chord(_) | Cap::Choose(_) | Cap::StripPage | Cap::Switch(_) => label(""),

            Cap::Shift => icon(include_bytes!("../res/keycap-shift.svg"), 24),
            Cap::Page(Page::Letters) => label(fl!("letters-page")),
            Cap::Page(Page::Symbols) => label(fl!("symbols-page")),
            Cap::Page(Page::MoreSymbols) => label("=\\<"),
            Cap::NextLayout => icon(include_bytes!("../res/keyboard-next-layout.svg"), 24),
            Cap::TerminalRow => label("Ctrl…"),
            Cap::Voice => match self.voice.look() {
                voice::Look::Idle | voice::Look::Starting => {
                    icon(include_bytes!("../res/voice-idle.svg"), 24)
                }
                voice::Look::Listening => icon(include_bytes!("../res/voice-listening.svg"), 24),
                voice::Look::Locked => icon(include_bytes!("../res/voice-stop.svg"), 24),
                voice::Look::Transcribing => {
                    icon(include_bytes!("../res/voice-transcribing.svg"), 24)
                }
                voice::Look::Failed => icon(include_bytes!("../res/voice-failed.svg"), 24),
            },
            Cap::VoiceCancel => icon(include_bytes!("../res/voice-cancel.svg"), 20),
            Cap::VoiceDone => match self.voice.row() {
                Some(voice::Row::Kept(_)) => label(fl!("voice-insert")),
                _ => label(fl!("voice-done")),
            },
            Cap::VoiceText => {
                // About what fits. The rest is cut off.
                let fits = (self.size.width * 0.7 / 9.0) as usize;
                let (time, text) = match self.voice.row() {
                    Some(voice::Row::Dictating(time, "")) => {
                        let text = match self.voice.look() {
                            voice::Look::Starting => String::new(),
                            voice::Look::Transcribing => fl!("voice-transcribing"),
                            _ => fl!("voice-listening"),
                        };
                        (time, text)
                    }
                    Some(voice::Row::Dictating(time, text)) => {
                        (time, voice::end_of(text, fits.saturating_sub(12)))
                    }
                    Some(voice::Row::Kept(text)) => {
                        (None, voice::end_of(text, fits.saturating_sub(4)))
                    }
                    None => (None, String::new()),
                };
                let listens = matches!(
                    self.voice.look(),
                    voice::Look::Listening | voice::Look::Locked
                );
                let mut row = widget::row::with_capacity(3)
                    .spacing(12)
                    .align_y(Alignment::Center);
                if listens {
                    row = row.push(icon(include_bytes!("../res/voice-listening.svg"), 24));
                }
                if let Some(time) = time {
                    row = row.push(label(voice::clock(time)));
                }
                row.push(label(text)).into()
            }
            Cap::Hide => icon(include_bytes!("../res/keyboard-hide.svg"), 24),
        }
    }
}

#[derive(Clone, Copy)]
enum Look {
    Key,
    Special,
    Selected,
    Accent,
    Popup,
}

impl Look {
    /// The label of a faded key is hardly there
    fn class(self, faded: bool) -> theme::Container<'static> {
        use cosmic_theme::palette::{Mix, WithAlpha};

        theme::Container::custom(move |theme| {
            let cosmic = theme.cosmic();
            let component = &cosmic.background(false).component;
            let (background, text): (cosmic_theme::palette::Srgba, _) = match self {
                Look::Key => (component.base, component.on),
                Look::Special => (component.base.with_alpha(0.5), component.on),
                Look::Selected => (component.pressed, cosmic.accent_text_color()),
                Look::Accent => (cosmic.accent.base, cosmic.accent.on),
                Look::Popup => (component.pressed, component.on),
            };
            // Icons ignore transparency
            let text = if faded {
                component.base.mix(text, 0.2)
            } else {
                text
            };
            container_style::Style {
                icon_color: Some(text.into()),
                text_color: Some(text.into()),
                background: Some(Background::Color(background.into())),
                border: Border {
                    radius: cosmic.radius_s().into(),
                    ..Default::default()
                },
                ..Default::default()
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn group(layout: &str, variant: &str) -> Group {
        let ctx = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let keymap = xkb::Keymap::new_from_names(
            &ctx,
            "evdev",
            "pc105",
            layout,
            variant,
            None,
            xkb::KEYMAP_COMPILE_NO_FLAGS,
        )
        .expect("xkeyboard-config is needed for this test");
        Group::new(&keymap, 0)
    }

    fn letters(group: &Group) -> Vec<String> {
        group
            .letters
            .iter()
            .map(|row| {
                row.iter()
                    .map(|key| match key.cap {
                        Cap::Char { base, .. } => base,
                        _ => unreachable!(),
                    })
                    .collect()
            })
            .collect()
    }

    #[test]
    fn letters_follow_the_layout() {
        assert_eq!(
            letters(&group("us", "")),
            ["qwertyuiop", "asdfghjkl", "zxcvbnm"]
        );
        assert_eq!(
            letters(&group("de", "")),
            ["qwertzuiopü", "asdfghjklöä", "yxcvbnm"]
        );
        assert_eq!(
            letters(&group("us", "dvorak")),
            ["pyfgcrl", "aoeuidhtns", "qjkxbmwvz"]
        );
        // Accented letters of the number row are on long presses
        assert_eq!(letters(&group("cz", "")).len(), 3);
        // ё is on a long press of е
        assert_eq!(
            letters(&group("ru", "")),
            ["йцукенгшщзхъ", "фывапролджэ", "ячсмитьбю"]
        );
    }

    #[test]
    fn strokes_use_the_fewest_modifiers() {
        let us = group("us", "");
        assert!(us.strokes[&'a'].mods.is_empty());
        assert_eq!(us.strokes[&'A'].mods.len(), 1);
        assert_eq!(us.strokes[&'A'].keycode, us.strokes[&'a'].keycode);
        assert!(!us.strokes.contains_key(&'é'));
        let de = group("de", "");
        assert_eq!(de.strokes[&'@'].keycode, de.strokes[&'q'].keycode);
        assert_eq!(de.strokes[&'@'].mods.len(), 1);
    }

    #[test]
    fn height_follows_the_display() {
        let landscape = Size::new(1280.0, 800.0);
        assert_eq!(board_height(landscape, 4, 0, None, 100), 320.0);
        assert_eq!(
            board_height(Size::new(800.0, 1280.0), 4, 0, None, 100),
            320.0
        );
        assert_eq!(board_height(landscape, 4, 1, None, 100), 372.0);
        // Keys stay large enough on a small display
        assert_eq!(
            board_height(Size::new(800.0, 480.0), 4, 0, None, 100),
            218.0
        );
        // A terminal keeps half of the display, unless the user wants larger keys
        assert_eq!(board_height(landscape, 4, 1, Some(0.44), 100), 352.0);
        assert_eq!(board_height(landscape, 4, 1, Some(0.44), 120), 412.0);
        assert_eq!(board_height(landscape, 4, 1, Some(0.44), 70), 270.0);
        // Without the letters
        assert_eq!(board_height(landscape, 0, 1, None, 100), 62.0);
    }

    #[test]
    fn keys_are_large_and_leave_no_gap() {
        for (layout, width) in [("us", 1280.0), ("us", 800.0), ("de", 800.0), ("ru", 800.0)] {
            let mut tablet = Tablet {
                groups: vec![group(layout, "")],
                ..Default::default()
            };
            for (page, voice_key) in [Page::Letters, Page::Symbols, Page::MoreSymbols]
                .into_iter()
                .flat_map(|page| [(page, false), (page, true)])
            {
                tablet.page = page;
                tablet.voice_key = voice_key;
                tablet.wide = width > 800.0;
                let area = Rectangle::new(
                    Point::new(PADDING, PADDING),
                    Size::new(width - 2.0 * PADDING, 312.0),
                );
                for row in place(tablet.rows(0), area) {
                    for (key, rect) in &row {
                        assert!(rect.width >= 48.0, "{layout} {key:?} {rect:?}");
                    }
                    for pair in row.windows(2) {
                        assert!((pair[0].1.x + pair[0].1.width - pair[1].1.x).abs() < 0.01);
                    }
                    let (_, last) = row.last().unwrap();
                    assert!(last.x + last.width <= width);
                }
            }
        }
    }

    /// Place of the voice key among rows on a display of this width
    fn voice_place(rows: Vec<Vec<Key>>, width: f32) -> Vec<Rectangle> {
        let area = Rectangle::new(Point::new(PADDING, 0.0), Size::new(width - 10.0, 52.0));
        rows.into_iter()
            .flat_map(|row| place(vec![row], area))
            .flatten()
            .filter_map(|(key, rect)| (key.cap == Cap::Voice).then_some(rect))
            .collect()
    }

    #[test]
    fn the_voice_key_is_above_the_first_letter_on_a_wide_display() {
        let layouts = Layouts::default();
        for (id, strip, offered) in [
            (layouts::NORMAL, false, true),
            (layouts::NORMAL, true, true),
            ("terminal", false, true),
            ("url", false, false),
            ("email", false, false),
        ] {
            let mut tablet = Tablet {
                layouts: Layouts::default(),
                groups: vec![group("us", "")],
                layout: layouts.get(id).unwrap(),
                voice_key: true,
                wide: true,
                ..Default::default()
            };
            assert_eq!(tablet.voice_leads(), offered, "{id}");
            let first = place(
                tablet.rows(0),
                Rectangle::new(Point::new(PADDING, 52.0), Size::new(1270.0, 312.0)),
            )[0][0]
                .clone();
            assert_eq!(first.0.name(), "q");
            for page in [Page::Letters, Page::Symbols, Page::MoreSymbols] {
                tablet.page = page;
                // Not beside the space bar, which takes the room
                assert!(voice_place(tablet.rows(0), 1280.0).is_empty(), "{id}");
                let units = |row: &Vec<Key>| row.iter().map(|key| key.width).sum::<f32>();
                let rows = tablet.rows(0);
                assert_eq!(units(&rows[3]), units(&rows[0]).max(10.0), "{id}");
            }
            tablet.page = Page::Letters;
            for keys_only in [false, true] {
                let strips = tablet.strips(strip, keys_only);
                let has_strips = !strips.is_empty();
                let voice = voice_place(strips, 1280.0);
                assert_eq!(voice.len(), usize::from(offered && has_strips), "{id}");
                for rect in voice {
                    assert!((rect.x - first.1.x).abs() < 0.01, "{id} {rect:?}");
                    assert!((rect.width - first.1.width).abs() < 0.01, "{id} {rect:?}");
                }
            }

            // Upright it is beside the space bar, and with the rows alone at their end
            tablet.wide = false;
            assert!(!tablet.voice_leads());
            let rows = tablet.rows(0);
            let index = rows[3].iter().position(|key| key.cap == Cap::Voice);
            assert_eq!(index, offered.then_some(2), "{id}");
            assert!(voice_place(tablet.strips(strip, false), 800.0).is_empty());
            for row in tablet.strips(strip, true) {
                assert_eq!(row[row.len() - 2].cap, Cap::Voice, "{id}");
            }

            // Without voice typing nothing changes with the display
            tablet.voice_key = false;
            let upright = tablet.rows(0);
            tablet.wide = true;
            assert_eq!(tablet.rows(0), upright);
            assert!(voice_place(tablet.strips(strip, true), 1280.0).is_empty());
        }
    }

    #[test]
    fn the_voice_key_keeps_its_place_whatever_is_beside_it() {
        let word = || Key::new(Cap::Word(String::new()), 1.0);
        let dictating = vec![
            Key::new(Cap::VoiceText, 7.0),
            Key::new(Cap::VoiceCancel, 1.0),
            Key::new(Cap::VoiceDone, 1.5),
        ];
        for mut row in [
            vec![word(); writing::OFFERS],
            vec![word(); glide::OTHERS],
            dictating,
        ] {
            lead_with_voice(&mut row);
            assert_eq!(row[0].cap, Cap::Voice);
            let rect = voice_place(vec![row], 1280.0)[0];
            assert!((rect.x - PADDING).abs() < 0.01 && (rect.width - 127.0).abs() < 0.01);
            assert!(rect.width - 2.0 * GAP >= 48.0);
        }
    }

    #[test]
    fn shipped_layouts_have_large_keys() {
        let layouts = Layouts::default();
        for id in [
            "terminal", "url", "email", "password", "number", "phone", "pin",
        ] {
            let mut tablet = Tablet {
                groups: vec![group("us", ""), group("de", "")],
                layout: layouts.get(id).unwrap(),
                app: Some("app".into()),
                voice_key: true,
                ..Default::default()
            };
            for page in 0..5 {
                tablet.strip_pages = vec![page];
                let strips = tablet.strips(false, false);
                for keys_only in [false, true] {
                    for strip in tablet.strips(false, keys_only) {
                        let unit = 790.0 / strip.len() as f32;
                        assert!(unit >= 48.0, "{id} {unit}");
                    }
                }
                let labels = strips.iter().flatten().filter_map(|key| key.label.as_ref());
                assert!(labels.clone().all(|label| label.chars().count() <= 7));
            }
            let width = tablet.layout.max_width.unwrap_or(790.0);
            let area = Rectangle::new(Point::ORIGIN, Size::new(width, 300.0));
            for (key, rect) in place(tablet.rows(0), area).into_iter().flatten() {
                assert!(rect.width >= 48.0, "{id} {key:?} {rect:?}");
            }
        }
    }

    #[test]
    fn a_choice_is_remembered_by_app_and_kind_of_field() {
        let mut tablet = Tablet {
            app: Some("browser".into()),
            ..Default::default()
        };
        let choices = BTreeMap::from([
            ("browser".to_string(), "terminal".to_string()),
            ("other".to_string(), "gone".to_string()),
        ]);
        assert_eq!(tablet.wanted_layout(&choices).id, "terminal");
        tablet.purpose = Purpose::Url;
        assert_eq!(tablet.wanted_layout(&choices).id, "url");
        tablet.visiting = Some("number".into());
        assert_eq!(tablet.wanted_layout(&choices).id, "number");
        tablet.visiting = None;
        tablet.purpose = Purpose::Normal;
        tablet.app = Some("other".into());
        assert_eq!(tablet.wanted_layout(&choices).id, layouts::NORMAL);
    }

    #[test]
    fn a_throw_hides_and_a_change_of_mind_does_not() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let drag = || Drag::Finger {
            finger: None,
            from: 100.0,
            offset: 0.0,
            speed: 0.0,
            last: start,
        };
        let out =
            |drag: Drag, ms| matches!(drag.release(300.0, at(ms)), Drag::Slide { out: true, .. });
        // A flick
        let mut flick = drag();
        flick.follow(120.0, at(16));
        assert!(!out(flick, 20));
        flick.follow(145.0, at(32));
        assert!(out(flick, 36));
        // The same way, but the finger rests before it lifts
        assert!(!out(flick, 400));
        // Far down
        let mut far = drag();
        far.follow(200.0, at(500));
        assert!(out(far, 900));
        // Far down and quickly up again
        far.follow(180.0, at(516));
        far.follow(150.0, at(532));
        assert!(!out(far, 536));
        // It arrives and never leaves its way
        let mut slide = flick.release(300.0, at(36));
        assert!(!slide.slide(300.0, at(36)));
        assert!((1..40).any(|frame| slide.slide(300.0, at(36 + frame * 16))));
        assert_eq!(slide.offset(), 300.0);
    }

    #[test]
    fn the_space_bar_waits_for_a_real_slide() {
        let began = Instant::now();
        let press = |cap| Press {
            finger: None,
            key: Key::new(cap, 1.0),
            rect: Rectangle::default(),
            since: began,
            began,
            start: Point::ORIGIN,
            strip: None,
            gesture: Gesture::None,
            undo: None,
            held: Vec::new(),
            trace: None,
            may_throw: true,
            aside: 0.0,
        };
        let space = press(Cap::Tap("SPCE"));
        let (soon, later) = (began + SPACE_REST / 2, began + SPACE_REST);
        assert!(space.begins_cursor(Vector::new(-24.0, 4.0), later));
        // A tap that rolls over the key, a wandering finger and one that goes down
        assert!(!space.begins_cursor(Vector::new(40.0, 4.0), soon));
        assert!(!space.begins_cursor(Vector::new(15.0, 0.0), later));
        assert!(!space.begins_cursor(Vector::new(30.0, 40.0), later));
        assert!(press(Cap::Hold("LEFT")).begins_cursor(Vector::new(-15.0, 0.0), soon));
        assert!(space.types_on_release());
        let mut moving = space;
        moving.gesture = Gesture::Cursor(Point::ORIGIN);
        assert!(!moving.types_on_release());
    }

    #[test]
    fn a_modifier_applies_once_or_is_locked() {
        let mut latch = Latch::default();
        let now = Instant::now();
        latch.press(now);
        latch.release();
        assert_eq!(latch.state, LatchState::Once);
        latch.press(now + DOUBLE_TAP * 2);
        assert_eq!(latch.state, LatchState::Off);
        latch.press(now + DOUBLE_TAP * 4);
        latch.press(now + DOUBLE_TAP * 4 + DOUBLE_TAP / 2);
        assert_eq!(latch.state, LatchState::Locked);
        // Used while it was held
        let mut latch = Latch::default();
        latch.press(now);
        latch.used = true;
        latch.release();
        assert_eq!(latch.state, LatchState::Off);
    }

    /// The upright tablet: 800 by 320 pixels with keys of 79 by 77.5
    const BOARD: Size = Size::new(800.0, 320.0);

    /// Where a finger is after that many milliseconds
    type Way = Vec<(Point, u64)>;

    /// The key that a finger comes down on, with letters and the space bar
    fn key_under(point: Point) -> (Cap, Rectangle) {
        let row = (((point.y - PADDING) / 77.5).max(0.0) as usize).min(3);
        let y = PADDING + row as f32 * 77.5;
        if row == 3 {
            let rect = Rectangle::new(Point::new(200.0, y), Size::new(320.0, 77.5));
            return (Cap::Tap("SPCE"), rect);
        }
        let left = PADDING + [0.0, 39.5, 118.5][row];
        let letters = ["qwertyuiop", "asdfghjkl", "zxcvbnm"][row];
        let column = (((point.x - left) / 79.0).max(0.0) as usize).min(letters.len() - 1);
        let base = letters.chars().nth(column).unwrap();
        let corner = Point::new(left + column as f32 * 79.0, y);
        let rect = Rectangle::new(corner, Size::new(79.0, 77.5));
        (
            Cap::Char {
                base,
                shifted: base,
            },
            rect,
        )
    }

    /// A finger that goes from a place along straight ways, each with its duration, 90 times a
    /// second
    fn stroke(from: Point, ways: &[(f32, f32, f32)]) -> Way {
        let mut points = vec![(from, 0)];
        let (mut at, mut began) = (from, 0.0);
        for (dx, dy, ms) in ways {
            let frames = (ms / 11.1).ceil().max(1.0) as usize;
            for frame in 1..=frames {
                let part = frame as f32 / frames as f32;
                let point = Point::new(at.x + part * dx, at.y + part * dy);
                points.push((point, (began + part * ms) as u64));
            }
            (at, began) = (Point::new(at.x + dx, at.y + dy), began + ms);
        }
        points
    }

    /// Whether a finger that goes this way as the only one throws the keyboard away. `words` tells
    /// whether words can be swiped.
    fn closes(stroke: &[(Point, u64)], words: bool) -> bool {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let (first, last) = (stroke[0].0, stroke[stroke.len() - 1].1);
        let (cap, rect) = key_under(first);
        let mut press = Press {
            finger: None,
            key: Key::new(cap, 1.0),
            rect,
            since: start,
            began: start,
            start: first,
            strip: None,
            gesture: Gesture::None,
            undo: None,
            held: Vec::new(),
            trace: None,
            may_throw: true,
            aside: 0.0,
        };
        let mut drag: Option<Drag> = None;
        for (point, ms) in &stroke[1..] {
            let now = at(*ms);
            if let Some(drag) = &mut drag {
                drag.follow(point.y, now);
                continue;
            }
            let moved = *point - first;
            press.aside = press.aside.max(moved.x.abs());
            if let Some(from) = press.throws(*point, now, BOARD.height) {
                drag = Some(Drag::Finger {
                    finger: None,
                    from,
                    offset: (point.y - from).max(0.0),
                    speed: moved.y / (*ms as f32 / 1000.0).max(0.01),
                    last: now,
                });
            } else if press.key.cap.is_space() && press.begins_cursor(moved, now) {
                press.gesture = Gesture::Cursor(*point);
            } else if words && moved.x.hypot(moved.y) > 38.0 {
                press.gesture = Gesture::Glide;
            }
        }
        drag.is_some_and(|drag| {
            let released = drag.release(BOARD.height, at(last + 5));
            matches!(released, Drag::Slide { out: true, .. })
        })
    }

    /// How many of these movements throw the keyboard away. Run with `--nocapture` for the numbers.
    #[test]
    fn typing_does_not_throw() {
        use crate::{
            spell::tests::frequent,
            words::tests::{FINGERS, Random, finger_path, keys},
        };
        let mut random = Random(0x7a_11);
        let place = |random: &mut Random, rows: std::ops::Range<f32>| {
            let row = rows.start + random.uniform() * (rows.end - rows.start);
            Point::new(210.0 + 300.0 * random.uniform(), PADDING + 77.5 * row)
        };
        let count = |name: &str, strokes: Vec<Way>, words: bool| {
            let thrown = strokes
                .iter()
                .filter(|stroke| closes(stroke, words))
                .count();
            println!("{name:<42} {words:<5} {thrown:5} of {}", strokes.len());
            thrown as f32 / strokes.len() as f32
        };
        // Taps whose finger slides on while it lifts, by 8 pixels as a rule and up to 90
        let taps: Vec<Way> = (0..20_000)
            .map(|_| {
                let far = if random.uniform() < 0.05 {
                    30.0 + 60.0 * random.uniform()
                } else {
                    8.0 * random.normal().abs()
                };
                let aside = far * 0.35 * random.normal();
                let ms = 50.0 + 110.0 * random.uniform();
                stroke(place(&mut random, 0.0..4.0), &[(aside, far, ms)])
            })
            .collect();
        let mut worst = 0.0_f32;
        for words in [true, false] {
            worst = worst.max(count("sloppy taps", taps.clone(), words));
        }
        // Words, at the usual speed and faster
        let board = keys((79.0, 77.5));
        for (hurry, name) in [
            (1.0, "words"),
            (2.0, "quick words"),
            (3.0, "very quick words"),
        ] {
            let words = frequent(6000);
            let strokes = words.iter().map(|word| {
                let path = finger_path(word, &board, FINGERS[3].1, &mut random);
                let at = |(index, (x, y)): (usize, (f32, f32))| {
                    let point = Point::new(x + PADDING, y + PADDING);
                    (point, (index as f32 * 16.7 / hurry) as u64)
                };
                path.into_iter().enumerate().map(at).collect::<Way>()
            });
            let strokes = strokes.filter(|stroke| stroke.len() > 1).collect();
            worst = worst.max(count(name, strokes, true));
        }
        // The cursor on the space bar, with a finger that sinks
        let slides: Vec<Way> = (0..5000)
            .map(|_| {
                let far = (30.0 + 150.0 * random.uniform()).copysign(random.normal());
                let sinks = 0.25 * far.abs() * random.normal();
                let ms = 60.0 + 300.0 * random.uniform();
                stroke(place(&mut random, 3.0..3.6), &[(far, sinks, ms)])
            })
            .collect();
        worst = worst.max(count("space bar slides", slides, true));
        // Meant to throw it away: from one of the two upper rows off the lower edge
        let swipes: Vec<Way> = (0..5000)
            .map(|_| {
                let from = place(&mut random, 0.1..1.7);
                let far = BOARD.height - 12.0 * random.uniform() - from.y;
                let ms = 90.0 + 310.0 * random.uniform();
                stroke(from, &[(far * 0.15 * random.normal(), far, ms)])
            })
            .collect();
        let meant = count("swipes off the lower edge", swipes.clone(), true).min(count(
            "swipes off the lower edge",
            swipes,
            false,
        ));
        assert!(worst < 0.0002, "{worst}");
        assert!(meant > 0.95, "{meant}");
    }

    #[test]
    fn a_throw_needs_a_single_finger_that_did_not_just_type() {
        let start = Instant::now();
        let (cap, rect) = key_under(Point::new(300.0, 40.0));
        let mut press = Press {
            finger: None,
            key: Key::new(cap, 1.0),
            rect,
            since: start,
            began: start,
            start: Point::new(300.0, 40.0),
            strip: None,
            gesture: Gesture::None,
            undo: None,
            held: Vec::new(),
            trace: None,
            may_throw: true,
            aside: 20.0,
        };
        let soon = start + Duration::from_millis(200);
        let end = Point::new(310.0, 300.0);
        // The keyboard is one row behind the finger
        assert_eq!(press.throws(end, soon, 320.0), Some(117.5));
        // Not down to the last row, too slow, or aside
        assert_eq!(press.throws(Point::new(310.0, 250.0), soon, 320.0), None);
        assert_eq!(press.throws(end, start + THROW * 2, 320.0), None);
        press.aside = 140.0;
        assert_eq!(press.throws(end, soon, 320.0), None);
        press.aside = 0.0;
        press.may_throw = false;
        assert_eq!(press.throws(end, soon, 320.0), None);
        // From the words it takes little, at any speed
        press.may_throw = true;
        press.key = Key::new(Cap::Word(String::new()), 1.0);
        press.start.y = 6.0;
        let late = start + Duration::from_secs(2);
        assert_eq!(
            press.throws(Point::new(300.0, 52.0), late, 320.0),
            Some(52.0)
        );
        assert_eq!(press.throws(Point::new(300.0, 40.0), late, 320.0), None);
    }
}
