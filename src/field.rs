// SPDX-License-Identifier: GPL-3.0-only

//! What the text field in use tells about its text.
//!
//! The keyboard types with keys, so it does not know when a tap or the application moves the
//! cursor. It therefore is an input method as well, which only listens: applications that support
//! it tell the text around the cursor whenever that changes. Others only tell that something has
//! changed, which is of some use too. Every report is answered, because applications such as
//! Chromium hold further ones back until then.
//!
//! Only the end of the text before the cursor is kept, in memory, and not for passwords.

use cosmic::cctk::wayland_client::{
    Connection, Dispatch, Proxy, QueueHandle, WEnum, delegate_noop,
    globals::GlobalList,
    protocol::wl_seat::{self, WlSeat},
};
use std::{
    sync::{Mutex, MutexGuard},
    time::{Duration, Instant},
};
use wayland_protocols::wp::text_input::zv3::client::zwp_text_input_v3::{
    ContentHint, ContentPurpose,
};
use wayland_protocols_misc::zwp_input_method_v2::client::{
    zwp_input_method_manager_v2::ZwpInputMethodManagerV2,
    zwp_input_method_v2::{self, ZwpInputMethodV2},
};

use crate::{
    voice::{MAX_TEXT, is_sensitive, split_text},
    windows::Windows,
};

/// Number of characters before the cursor that are kept
pub const TAIL: usize = 64;
/// An application has shown a key after this time, also on a busy tablet
pub const LAG: Duration = Duration::from_millis(300);

/// The text around the cursor
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Text {
    /// Its end
    pub before: String,
    /// The cursor is in or right before a word, or something is selected
    pub inside: bool,
    /// It is all the text of the field
    pub whole: bool,
}

impl Text {
    fn new(text: &str, cursor: u32, anchor: u32) -> Option<Self> {
        let (before, after) = text.split_at_checked(cursor as usize)?;
        let from = before.char_indices().rev().nth(TAIL - 1);
        Some(Self {
            before: before[from.map_or(0, |(at, _)| at)..].to_string(),
            inside: cursor != anchor || after.starts_with(|c: char| c.is_alphanumeric()),
            whole: from.is_none_or(|(at, _)| at == 0) && after.trim_end().is_empty(),
        })
    }
}

/// The text field in use
#[derive(Clone, Debug, Default)]
pub struct Field {
    pub active: bool,
    /// Unknown if the application does not tell
    pub text: Option<Text>,
    /// Sentences begin with a capital there, and small letters are wanted there
    pub capitals: bool,
    pub small: bool,
    /// Something was reported soon after a key, and something without one
    pub answered: bool,
    pub moved: bool,
    typed: Option<Instant>,
}

impl Field {
    /// The application has reported something
    fn reported(&mut self) {
        if self.typed.is_some_and(|typed| typed.elapsed() < LAG) {
            self.answered = true;
        } else {
            self.moved = true;
        }
    }
}

struct Shared {
    field: Field,
    method: ZwpInputMethodV2,
    /// Number of reports, which an answer has to name
    reports: u32,
}

static SHARED: Mutex<Option<Shared>> = Mutex::new(None);

fn shared() -> MutexGuard<'static, Option<Shared>> {
    SHARED.lock().unwrap_or_else(|err| err.into_inner())
}

/// What is known now
pub fn look() -> Field {
    (shared().as_ref()).map_or_else(Field::default, |shared| shared.field.clone())
}

/// A key was pressed
pub fn typed() {
    if let Some(shared) = shared().as_mut() {
        shared.field.typed = Some(Instant::now());
    }
}

/// Forget what was reported until now
pub fn settled() {
    if let Some(shared) = shared().as_mut() {
        (shared.field.answered, shared.field.moved) = (false, false);
    }
}

/// Put text into the field, if the application takes it
pub fn commit(text: &str) -> bool {
    let connection = {
        let shared = shared();
        let Some(shared) = shared.as_ref().filter(|shared| shared.field.active) else {
            return false;
        };
        for part in split_text(text, MAX_TEXT) {
            shared.method.commit_string(part.to_string());
            shared.method.commit(shared.reports);
        }
        shared
            .method
            .backend()
            .upgrade()
            .map(Connection::from_backend)
    };
    // Keys go another way and must not overtake it
    connection.is_some_and(|connection| connection.roundtrip().is_ok())
}

/// What is reported until the next `done`
#[derive(Default)]
pub struct Pending {
    field: Field,
    secret: bool,
}

/// Listen on this connection
pub fn listen(globals: &GlobalList, queue: &QueueHandle<Windows>) {
    let manager = globals.bind::<ZwpInputMethodManagerV2, _, _>(queue, 1..=1, ());
    let seat = globals.bind::<WlSeat, _, _>(queue, 1..=1, ());
    let (Ok(manager), Ok(seat)) = (manager, seat) else {
        log::info!("the text of fields is not known here");
        return;
    };
    *shared() = Some(Shared {
        field: Field::default(),
        method: manager.get_input_method(&seat, queue, ()),
        reports: 0,
    });
}

/// The connection is gone
pub fn stop() {
    *shared() = None;
}

impl Dispatch<ZwpInputMethodV2, ()> for Windows {
    fn event(
        windows: &mut Self,
        method: &ZwpInputMethodV2,
        event: zwp_input_method_v2::Event,
        _data: &(),
        _conn: &Connection,
        _queue: &QueueHandle<Self>,
    ) {
        use zwp_input_method_v2::Event;

        let pending = &mut windows.pending;
        match event {
            Event::Activate => {
                *pending = Pending::default();
                pending.field.active = true;
            }
            Event::Deactivate => *pending = Pending::default(),
            Event::SurroundingText {
                text,
                cursor,
                anchor,
            } => pending.field.text = Text::new(&text, cursor, anchor),
            Event::ContentType { hint, purpose } => {
                let WEnum::Value(purpose) = purpose else {
                    return;
                };
                // The same numbers as in the other protocol
                let hint = match hint {
                    WEnum::Value(hint) => hint.bits(),
                    WEnum::Unknown(bits) => bits,
                };
                let hint = ContentHint::from_bits_truncate(hint);
                let purpose =
                    ContentPurpose::try_from(purpose as u32).unwrap_or(ContentPurpose::Normal);
                pending.secret = is_sensitive(hint, purpose);
                pending.field.capitals = hint.contains(ContentHint::AutoCapitalization);
                pending.field.small = hint.contains(ContentHint::Lowercase);
            }
            Event::Done => {
                if pending.secret {
                    pending.field.text = None;
                }
                if let Some(shared) = shared().as_mut() {
                    let old = std::mem::replace(&mut shared.field, pending.field.clone());
                    shared.field.typed = old.typed;
                    (shared.field.answered, shared.field.moved) = (old.answered, old.moved);
                    shared.field.reported();
                    shared.reports = shared.reports.wrapping_add(1);
                    method.commit(shared.reports);
                }
            }
            Event::Unavailable => {
                log::warn!("there is another input method, so words are not corrected");
                *shared() = None;
                method.destroy();
            }
            _ => {}
        }
    }
}

impl Dispatch<WlSeat, ()> for Windows {
    fn event(
        _: &mut Self,
        _: &WlSeat,
        _: wl_seat::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

delegate_noop!(Windows: ZwpInputMethodManagerV2);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_end_of_the_text_is_kept() {
        let text = |text: &str, cursor, anchor| Text::new(text, cursor, anchor);
        let is = |before: &str, inside, whole| {
            Some(Text {
                before: before.to_string(),
                inside,
                whole,
            })
        };
        assert_eq!(text("", 0, 0), is("", false, true));
        assert_eq!(text("one two", 3, 3), is("one", false, false));
        assert_eq!(text("one two", 4, 4), is("one ", true, false));
        assert_eq!(text("one two", 7, 4), is("one two", true, true));
        // Within a character or beyond the end
        assert_eq!(text("ö", 1, 1), None);
        assert_eq!(text("o", 2, 2), None);
        let long = "ä".repeat(100);
        assert_eq!(text(&long, 200, 200), is(&"ä".repeat(TAIL), false, false));
    }
}
