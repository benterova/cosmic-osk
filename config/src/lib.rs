// SPDX-License-Identifier: GPL-3.0-only

use cosmic_config::{self, CosmicConfigEntry, cosmic_config_derive::CosmicConfigEntry};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum AppTheme {
    Dark,
    Light,
    System,
}

#[derive(Clone, CosmicConfigEntry, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Config {
    /// Always show OSK
    pub always_shown: bool,
    /// App theme, either system default, dark, or light
    pub app_theme: AppTheme,
    /// Show function row and system keys
    pub function_row: bool,
    /// Show the OSK on a gamepad shortcut
    pub gamepad_shortcut: bool,
    /// Show the OSK on IME activate
    pub ime_activation: bool,
    /// Show numpad
    pub numpad: bool,
    /// Use large keys arranged for touch typing on a tablet
    pub tablet_layout: bool,
    /// Show Esc, Tab, Ctrl, Alt and the arrow keys above the tablet layout
    pub terminal_row: bool,
    /// Offer a key for voice typing in the tablet layout, if `tablet-dictate` is installed
    pub voice_typing: bool,
    /// Type a word in the tablet layout by swiping over its letters
    pub swipe_typing: bool,
    /// Correct words that are typed in the tablet layout, and begin sentences with a capital
    pub autocorrect: bool,
    /// Offer words in a row above the keys of the tablet layout
    pub suggestions: bool,
    /// Height of the tablet layout in percent of the normal one, from 70 to 150
    pub keyboard_height: u32,
    /// Show only the rows above the letters, where the layout has some
    pub keys_only: bool,
    /// Layouts chosen by hand, by app id and, for special text fields, their kind
    pub layout_choices: BTreeMap<String, String>,
}

impl Config {
    pub const ID: &'static str = "com.system76.CosmicOSK";
    pub const VERSION: u64 = 1;

    pub fn handler() -> Result<cosmic_config::Config, cosmic_config::Error> {
        // Ues state as many settings may be machine specific
        cosmic_config::Config::new_state(Self::ID, Self::VERSION)
    }

    #[cfg(feature = "subscription")]
    pub fn subscription() -> iced_futures::Subscription<cosmic_config::Update<Self>> {
        struct ConfigSubscription;
        // Ues state as many settings may be machine specific
        cosmic_config::config_state_subscription::<_, Config>(
            std::any::TypeId::of::<ConfigSubscription>(),
            Self::ID.into(),
            Self::VERSION,
        )
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            app_theme: AppTheme::System,
            always_shown: false,
            function_row: false,
            gamepad_shortcut: false,
            ime_activation: false,
            numpad: false,
            tablet_layout: false,
            terminal_row: false,
            voice_typing: true,
            swipe_typing: true,
            autocorrect: true,
            suggestions: true,
            keyboard_height: 100,
            keys_only: false,
            layout_choices: BTreeMap::new(),
        }
    }
}
