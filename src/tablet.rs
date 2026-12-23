// SPDX-License-Identifier: GPL-3.0-only

//! Keyboard layout for tablets: large letter keys that follow the active xkb layout, two pages of
//! symbols, and an optional compact row with the keys a terminal needs.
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
        Alignment, Background, Border, Length, Point, Rectangle, Size, Subscription, event,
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
    collections::HashMap,
    time::{Duration, Instant},
};
use xkbcommon::xkb;

use crate::{
    App, Message, fl,
    layout::{KeyCode, KeyKind},
    voice,
};

/// Smallest height of a key, including the gap to the next one
const MIN_KEY_HEIGHT: f32 = 52.0;
/// Smallest width of a character offered by a long press
const MIN_OPTION_WIDTH: f32 = 46.0;
/// Space around the keys
const PADDING: f32 = 5.0;
/// Space between a key and the area that belongs to it
const GAP: f32 = 3.0;
/// How far a finger may leave a key before the touch moves to the next key
const SLOP: f32 = 12.0;
/// The same for the voice key, where a finger rests for long and leaving it cancels
const VOICE_SLOP: f32 = 24.0;
const LONG_PRESS: Duration = Duration::from_millis(350);
const DOUBLE_TAP: Duration = Duration::from_millis(400);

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

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum Shift {
    #[default]
    Off,
    /// Applies to the next key
    Once,
    Locked,
}

#[derive(Clone, Debug, PartialEq)]
enum Cap {
    /// Types a character
    Char {
        base: char,
        shifted: char,
    },
    /// Presses the key with this xkb name on release
    Tap(&'static str),
    /// Holds the key with this xkb name, so that it repeats like on a physical keyboard
    Hold(&'static str),
    Shift,
    Ctrl,
    Alt,
    Page(Page),
    NextLayout,
    TerminalRow,
    /// Records while it is held
    Voice,
    Hide,
}

#[derive(Clone, Debug, PartialEq)]
struct Key {
    cap: Cap,
    width: f32,
    /// Offered on a long press and shown in the corner of the key
    hint: Option<char>,
}

impl Key {
    fn new(cap: Cap, width: f32) -> Self {
        Self {
            cap,
            width,
            hint: None,
        }
    }

    fn char(base: char) -> Self {
        let shifted = base;
        Self::new(Cap::Char { base, shifted }, 1.0)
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
    Output(WlOutput, Option<Size>),
}

/// A finger that is down on a key
#[derive(Debug)]
struct Press {
    finger: Option<Finger>,
    key: Key,
    rect: Rectangle,
    since: Instant,
    /// Keys held down while the finger is down
    held: Vec<KeyCode>,
}

/// Characters offered by a long press
#[derive(Debug)]
struct Popup {
    key: Cap,
    /// The finger that opened it and is still down
    finger: Option<Option<Finger>>,
    options: Vec<char>,
    rect: Rectangle,
    selected: Option<usize>,
}

impl Popup {
    fn option_at(&self, point: Point) -> Option<usize> {
        // The finger covers what it points at, so it may stay a bit below
        let area = Rectangle {
            height: self.rect.height + 2.0 * SLOP,
            ..self.rect
        };
        area.contains(point).then(|| {
            let index = (point.x - self.rect.x) / self.rect.width * self.options.len() as f32;
            (index as usize).min(self.options.len() - 1)
        })
    }
}

#[derive(Default)]
pub struct Tablet {
    groups: Vec<Group>,
    page: Page,
    shift: Shift,
    shift_tapped: Option<Instant>,
    /// A character was typed while a finger held shift
    shift_used: bool,
    ctrl: bool,
    alt: bool,
    presses: Vec<Press>,
    popup: Option<Popup>,
    pointer: Point,
    outputs: HashMap<WlOutput, Size>,
    voice_key: bool,
}

/// Height of the keyboard on a display
fn board_height(display: Size, rows: usize, terminal_row: bool) -> f32 {
    let share = if display.width > display.height {
        0.4
    } else {
        0.25
    };
    let extra = if terminal_row { MIN_KEY_HEIGHT } else { 0.0 };
    let min = rows as f32 * MIN_KEY_HEIGHT + 2.0 * PADDING;
    (display.height * share).max(min).round() + extra
}

/// Places rows of keys. Every key gets the area up to its neighbours; rows are centered.
fn place(rows: Vec<(Vec<Key>, f32)>, width: f32) -> Vec<Vec<(Key, Rectangle)>> {
    let row_units = |row: &[Key]| row.iter().map(|key| key.width).sum::<f32>();
    let units = rows
        .iter()
        .map(|(row, _)| row_units(row))
        .fold(1.0, f32::max);
    let unit = (width - 2.0 * PADDING) / units;
    let mut y = PADDING;
    rows.into_iter()
        .map(|(row, height)| {
            let mut x = PADDING + (units - row_units(&row)) / 2.0 * unit;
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

fn distance(rect: &Rectangle, point: Point) -> f32 {
    let dx = (rect.x - point.x).max(point.x - rect.x - rect.width);
    let dy = (rect.y - point.y).max(point.y - rect.y - rect.height);
    dx.max(0.0).hypot(dy.max(0.0))
}

impl Tablet {
    pub fn set_keymap(&mut self, keymap: &xkb::Keymap) {
        self.groups = (0..keymap.num_layouts())
            .map(|group| Group::new(keymap, group))
            .collect();
    }

    /// Forget everything that belongs to the visible keyboard
    fn reset(&mut self) {
        self.page = Page::Letters;
        self.shift = Shift::Off;
        self.shift_tapped = None;
        self.ctrl = false;
        self.alt = false;
        self.presses.clear();
        self.popup = None;
    }

    /// Keys of the current page, from top to bottom, without the terminal row
    fn rows(&self, group: u32) -> Vec<Vec<Key>> {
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
            _ => left.push(Key::new(Cap::TerminalRow, 1.0)),
        }
        if self.voice_key {
            left.push(Key::new(Cap::Voice, 1.0));
        }
        let right = [
            Key::char('.'),
            Key::new(Cap::Tap("RTRN"), 1.5),
            Key::new(Cap::Hide, 1.0),
        ];
        let used: f32 = left.iter().chain(&right).map(|key| key.width).sum();
        left.push(Key::new(Cap::Tap("SPCE"), units - used));
        left.extend(right);
        rows.push(left);
        rows
    }
}

impl App {
    /// Follow a changed configuration or display. Returns whether the surface height changed.
    pub fn update_tablet_height(&mut self) -> bool {
        let rows = self.tablet.rows(self.group).len();
        // The surface spans the width of its display
        let outputs = &self.tablet.outputs;
        let display = outputs
            .values()
            .find(|size| size.width == self.size.width)
            .or_else(|| outputs.values().next())
            .copied()
            .unwrap_or(Size::new(1280.0, 800.0));
        let height = board_height(display, rows, self.config.terminal_row);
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

    fn tablet_board(&self) -> Vec<Vec<(Key, Rectangle)>> {
        let rows = self.tablet.rows(self.group);
        // The surface may still have its old height after a resize was requested
        let mut height = self.size.height - 2.0 * PADDING;
        let mut placed = Vec::with_capacity(rows.len() + 1);
        if self.config.terminal_row {
            height -= MIN_KEY_HEIGHT;
            let row = [
                Cap::Tap("ESC"),
                Cap::Tap("TAB"),
                Cap::Ctrl,
                Cap::Alt,
                Cap::Hold("LEFT"),
                Cap::Hold("DOWN"),
                Cap::Hold("UP"),
                Cap::Hold("RGHT"),
            ];
            let units = rows
                .iter()
                .map(|row| row.iter().map(|key| key.width).sum())
                .fold(1.0, f32::max);
            let width = units / row.len() as f32;
            placed.push((
                row.into_iter().map(|cap| Key::new(cap, width)).collect(),
                MIN_KEY_HEIGHT,
            ));
        }
        let height = height / rows.len() as f32;
        placed.extend(rows.into_iter().map(|row| (row, height)));
        place(placed, self.size.width)
    }

    fn tablet_key_at(&self, point: Point) -> Option<(Key, Rectangle)> {
        self.tablet_board()
            .into_iter()
            .flatten()
            .min_by(|(_, a), (_, b)| distance(a, point).total_cmp(&distance(b, point)))
    }

    /// Whether letters come out in upper case, including a caps lock on a physical keyboard
    fn tablet_upper(&self) -> bool {
        let caps = self.xkb_state.as_ref().is_some_and(|state| {
            state.mod_name_is_active(xkb::MOD_NAME_CAPS, xkb::STATE_MODS_EFFECTIVE)
        });
        (self.tablet.shift != Shift::Off) != caps
    }

    fn tablet_char(&self, key: &Key) -> Option<char> {
        match key.cap {
            Cap::Char { shifted, .. } if self.tablet_upper() => Some(shifted),
            Cap::Char { base, .. } => Some(base),
            _ => None,
        }
    }

    fn tablet_options(&self, key: &Key) -> Vec<char> {
        let Cap::Char { base, .. } = key.cap else {
            return Vec::new();
        };
        let upper_case = self.tablet_upper() && base.is_alphabetic();
        key.hint
            .into_iter()
            .chain(
                alternates(base)
                    .chars()
                    .map(|c| if upper_case { upper(c) } else { c }),
            )
            .collect()
    }

    /// Press or release keys, each in a frame of its own so that their order is kept
    fn tablet_keys(&mut self, keycodes: impl Iterator<Item = KeyCode>, pressed: bool) {
        if pressed {
            self.voice.typed();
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

    /// Ctrl and Alt apply to one key, like a single tap on shift
    fn take_tablet_mods(&mut self) -> Vec<KeyCode> {
        let ctrl = std::mem::take(&mut self.tablet.ctrl).then_some("LCTL");
        let alt = std::mem::take(&mut self.tablet.alt).then_some("LALT");
        ctrl.into_iter()
            .chain(alt)
            .filter_map(|name| self.keycode(name))
            .collect()
    }

    fn use_tablet_shift(&mut self) {
        if self
            .tablet
            .presses
            .iter()
            .any(|press| press.key.cap == Cap::Shift)
        {
            self.tablet.shift_used = true;
        } else if self.tablet.shift == Shift::Once {
            self.tablet.shift = Shift::Off;
        }
    }

    fn type_tablet_char(&mut self, c: char) {
        let mut keys = self.take_tablet_mods();
        let stroke = self
            .tablet
            .groups
            .get(self.group as usize)
            .and_then(|group| group.strokes.get(&c))
            .cloned();
        if let Some(stroke) = stroke {
            for keycode in stroke.mods.into_iter().chain([stroke.keycode]) {
                if !keys.contains(&keycode) {
                    keys.push(keycode);
                }
            }
            self.tablet_keys(keys.iter().copied(), true);
            self.tablet_keys(keys.into_iter().rev(), false);
        } else if !self.type_text(c.encode_utf8(&mut [0; 4])) {
            log::warn!("no way to type {c:?}");
        }
    }

    /// Press a named key with the modifiers that are active. Returns the keys to release.
    fn press_tablet_key(&mut self, name: &str) -> Vec<KeyCode> {
        let mut keys = self.take_tablet_mods();
        if self.tablet.shift != Shift::Off && self.tablet.page == Page::Letters {
            keys.extend(self.keycode("LFSH"));
        }
        keys.extend(self.keycode(name));
        self.tablet_keys(keys.iter().copied(), true);
        self.use_tablet_shift();
        keys.reverse();
        keys
    }

    /// What a key does when the finger lifts
    fn finish_tablet_press(&mut self, press: Press) -> Task<Message> {
        self.tablet_keys(press.held.into_iter(), false);
        match press.key.cap {
            Cap::Char { .. } => {
                if let Some(c) = self.tablet_char(&press.key) {
                    self.type_tablet_char(c);
                    self.use_tablet_shift();
                }
            }
            Cap::Tap(name) => {
                let keys = self.press_tablet_key(name);
                self.tablet_keys(keys.into_iter(), false);
            }
            Cap::Shift => {
                if std::mem::take(&mut self.tablet.shift_used) && self.tablet.shift == Shift::Once {
                    self.tablet.shift = Shift::Off;
                }
            }
            Cap::Page(page) => {
                self.tablet.page = page;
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
            Cap::Voice => return self.release_voice(press.finger, press.since),
            Cap::Hide => return self.hide(true),
            Cap::Hold(_) | Cap::Ctrl | Cap::Alt => {}
        }
        Task::none()
    }

    fn open_tablet_popup(&mut self, index: usize) {
        let press = &self.tablet.presses[index];
        let mut options = self.tablet_options(&press.key);
        if options.is_empty() {
            return;
        }
        let rect = press.rect;
        let left = rect.x - PADDING;
        let right = self.size.width - PADDING - rect.x - rect.width;
        // There is no room above the first row, so open beside the finger there
        let above = rect.y >= rect.height;
        let available = if above {
            self.size.width - 2.0 * PADDING
        } else {
            left.max(right)
        };
        options.truncate((available / MIN_OPTION_WIDTH) as usize);
        let option_width = (available / options.len() as f32).clamp(MIN_OPTION_WIDTH, 72.0);
        let width = option_width * options.len() as f32;
        let height = rect.height;
        let (x, y) = if above {
            (rect.center_x() - option_width / 2.0, rect.y - height)
        } else if right >= left {
            (rect.x + rect.width, rect.y)
        } else {
            // The first option stays next to the finger
            options.reverse();
            (rect.x - width, rect.y)
        };
        let popup = Popup {
            key: press.key.cap.clone(),
            finger: Some(press.finger),
            options,
            rect: Rectangle {
                x: x.min(self.size.width - PADDING - width).max(PADDING),
                y,
                width,
                height,
            },
            selected: None,
        };
        self.tablet.presses.remove(index);
        self.tablet.popup = Some(popup);
    }

    fn choose_tablet_option(&mut self, index: usize) {
        if let Some(popup) = self.tablet.popup.take()
            && let Some(c) = popup.options.get(index)
        {
            self.type_tablet_char(*c);
            self.use_tablet_shift();
        }
    }

    fn tablet_touch(&mut self, touch: Touch) -> Task<Message> {
        match touch {
            Touch::Down(finger, point) => {
                let point = point.unwrap_or(self.tablet.pointer);
                // The end of the last touch can get lost when the compositor cancels it
                let mut tasks = Vec::new();
                if self.held_voice_key() == Some(finger) {
                    tasks.push(self.abort_voice(finger));
                    self.release_voice_key();
                }
                // While a finger is on the keyboard, others beside it are reported here as well
                if point.y < 0.0 {
                    return Task::batch(tasks);
                }
                if let Some(popup) = &self.tablet.popup {
                    let option = popup.option_at(point);
                    if let Some(option) = option {
                        self.choose_tablet_option(option);
                        return Task::batch(tasks);
                    }
                    self.tablet.popup = None;
                }

                // The next finger comes down before the last one lifts: keep the order
                while let Some(index) = self
                    .tablet
                    .presses
                    .iter()
                    .position(|press| matches!(press.key.cap, Cap::Char { .. } | Cap::Tap(_)))
                {
                    let press = self.tablet.presses.remove(index);
                    tasks.push(self.finish_tablet_press(press));
                }

                let Some((key, rect)) = self.tablet_key_at(point) else {
                    return Task::batch(tasks);
                };
                log::debug!("touch at {point:?} on {:?} for {:?}", self.size, key.cap);
                let since = Instant::now();
                let mut held = Vec::new();
                match key.cap {
                    Cap::Hold(name) => held = self.press_tablet_key(name),
                    Cap::Shift => {
                        let double = self
                            .tablet
                            .shift_tapped
                            .is_some_and(|tapped| since - tapped < DOUBLE_TAP);
                        self.tablet.shift = match self.tablet.shift {
                            Shift::Off => Shift::Once,
                            Shift::Once if double => Shift::Locked,
                            _ => Shift::Off,
                        };
                        self.tablet.shift_tapped = Some(since);
                        self.tablet.shift_used = false;
                    }
                    Cap::Ctrl => self.tablet.ctrl = !self.tablet.ctrl,
                    Cap::Alt => self.tablet.alt = !self.tablet.alt,
                    Cap::Voice => tasks.push(self.press_voice(finger)),
                    _ => {}
                }
                self.tablet.presses.push(Press {
                    finger,
                    key,
                    rect,
                    since,
                    held,
                });
                return Task::batch(tasks);
            }
            Touch::Move(finger, point) => {
                if finger.is_none() {
                    self.tablet.pointer = point;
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
                // A character key gives the touch to the key that the finger slides to
                let Some(index) = self.tablet.presses.iter().position(|press| {
                    press.finger == finger
                        && matches!(press.key.cap, Cap::Char { .. })
                        && distance(&press.rect, point) > SLOP
                }) else {
                    return Task::none();
                };
                if let Some((key, rect)) = self.tablet_key_at(point)
                    && matches!(key.cap, Cap::Char { .. })
                {
                    let press = &mut self.tablet.presses[index];
                    press.key = key;
                    press.rect = rect;
                    press.since = Instant::now();
                }
            }
            Touch::Up(finger) => {
                if let Some(popup) = &mut self.tablet.popup
                    && popup.finger == Some(finger)
                {
                    // Without a choice it stays open for a tap
                    popup.finger = None;
                    if let Some(option) = popup.selected {
                        self.choose_tablet_option(option);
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
        match msg {
            Msg::Touch(touch) => return self.tablet_touch(touch),
            Msg::LongPress(since) => {
                if let Some(index) = self
                    .tablet
                    .presses
                    .iter()
                    .position(|press| press.since == since)
                {
                    self.open_tablet_popup(index);
                }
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
            .find(|press| !self.tablet_options(&press.key).is_empty())
            .map(|press| press.since);
        Subscription::batch([
            event::listen_with(|event, _, _| {
                let touch = match event {
                    event::Event::Touch(event) => match event {
                        touch::Event::FingerPressed { id, position } => {
                            Touch::Down(Some(id), Some(position))
                        }
                        touch::Event::FingerMoved { id, position } => {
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
        let mut grid = widget::column::with_capacity(6);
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
        let Some(popup) = &self.tablet.popup else {
            return board.into();
        };

        let mut options = widget::row::with_capacity(popup.options.len());
        for (index, option) in popup.options.iter().enumerate() {
            let look = if popup.selected == Some(index) {
                Look::Accent
            } else {
                Look::Popup
            };
            options = options.push(
                widget::container(widget::text(option.to_string()).size(24))
                    .center(Length::Fill)
                    .class(look.class()),
            );
        }
        let popup_view = widget::container(
            widget::container(options)
                .width(Length::Fixed(popup.rect.width))
                .height(Length::Fixed(popup.rect.height))
                .class(Look::Popup.class()),
        )
        .padding([popup.rect.y, 0.0, 0.0, popup.rect.x]);
        stack![board, popup_view].into()
    }

    fn tablet_key_view(&self, key: &Key) -> Element<'_, Message> {
        let pressed = self
            .tablet
            .presses
            .iter()
            .any(|press| press.key.cap == key.cap)
            || self
                .tablet
                .popup
                .as_ref()
                .is_some_and(|popup| popup.key == key.cap);
        let tablet = &self.tablet;
        let look = match key.cap {
            Cap::Voice => match self.voice.look() {
                voice::Look::Listening => Look::Accent,
                voice::Look::Starting | voice::Look::Transcribing => Look::Selected,
                // Starts when the last recording has ended
                voice::Look::Idle if pressed => Look::Selected,
                voice::Look::Idle | voice::Look::Failed => Look::Special,
            },
            _ if pressed => Look::Accent,
            Cap::Shift if tablet.shift == Shift::Locked => Look::Accent,
            Cap::Shift if tablet.shift == Shift::Once => Look::Selected,
            Cap::Ctrl if tablet.ctrl => Look::Selected,
            Cap::Alt if tablet.alt => Look::Selected,
            Cap::TerminalRow if self.config.terminal_row => Look::Selected,
            Cap::Char { .. } | Cap::Tap("SPCE") => Look::Key,
            _ => Look::Special,
        };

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
        let voice_label = match key.cap {
            Cap::Tap("SPCE") => self.voice.label(),
            _ => None,
        };
        let content = match key.cap {
            _ if voice_label.is_some() => label(voice_label.unwrap_or_default()),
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
            Cap::Tap("ESC") => label("Esc"),
            Cap::Tap("TAB") => label("Tab"),
            Cap::Ctrl => label("Ctrl"),
            Cap::Alt => label("Alt"),
            Cap::Tap(_) => icon(include_bytes!("../res/keycap-return.svg"), 24),
            Cap::Hold("LEFT") => icon(include_bytes!("../res/pan-start-symbolic.svg"), 20),
            Cap::Hold("DOWN") => icon(include_bytes!("../res/pan-down-symbolic.svg"), 20),
            Cap::Hold("UP") => icon(include_bytes!("../res/pan-up-symbolic.svg"), 20),
            Cap::Hold("RGHT") => icon(include_bytes!("../res/pan-end-symbolic.svg"), 20),
            Cap::Hold(_) => icon(include_bytes!("../res/edit-clear-symbolic.svg"), 24),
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
                voice::Look::Transcribing => {
                    icon(include_bytes!("../res/voice-transcribing.svg"), 24)
                }
                voice::Look::Failed => icon(include_bytes!("../res/voice-failed.svg"), 24),
            },
            Cap::Hide => icon(include_bytes!("../res/keyboard-hide.svg"), 24),
        };

        let content = widget::container(content)
            .center(Length::Fill)
            .class(look.class());
        match key.hint {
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
    fn class(self) -> theme::Container<'static> {
        use cosmic_theme::palette::WithAlpha;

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
        assert_eq!(board_height(Size::new(1280.0, 800.0), 4, false), 320.0);
        assert_eq!(board_height(Size::new(800.0, 1280.0), 4, false), 320.0);
        assert_eq!(board_height(Size::new(1280.0, 800.0), 4, true), 372.0);
        // Keys stay large enough on a small display
        assert_eq!(board_height(Size::new(800.0, 480.0), 4, false), 218.0);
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
                let rows = tablet.rows(0).into_iter().map(|row| (row, 78.0)).collect();
                for row in place(rows, width) {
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
}
