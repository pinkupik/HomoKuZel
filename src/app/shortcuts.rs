//! Keyboard shortcuts. One table drives both input handling and the hints
//! shown in tooltips, so they cannot drift apart.

use egui::{Key, KeyboardShortcut, Modifiers};

use super::Action;

const SHORTCUTS: &[(KeyboardShortcut, Action)] = &[
    // More specific (extra modifier) entries first: consuming Ctrl+S would
    // otherwise also swallow Ctrl+Shift+S.
    (KeyboardShortcut::new(Modifiers::COMMAND.plus(Modifiers::SHIFT), Key::S), Action::SaveProjectAs),
    (KeyboardShortcut::new(Modifiers::COMMAND, Key::S), Action::SaveProject),
    (KeyboardShortcut::new(Modifiers::COMMAND, Key::O), Action::OpenImage),
    (KeyboardShortcut::new(Modifiers::COMMAND, Key::L), Action::LoadProject),
    (KeyboardShortcut::new(Modifiers::COMMAND, Key::E), Action::Export),
    (KeyboardShortcut::new(Modifiers::COMMAND, Key::T), Action::AddImageTab),
];

/// Actions whose shortcut was pressed this frame (consumed from input).
pub fn pressed(ctx: &egui::Context) -> Vec<Action> {
    ctx.input_mut(|input| {
        SHORTCUTS.iter().filter(|(shortcut, _)| input.consume_shortcut(shortcut)).map(|&(_, action)| action).collect()
    })
}

pub fn shortcut_for(action: Action) -> Option<KeyboardShortcut> {
    SHORTCUTS.iter().find(|(_, a)| *a == action).map(|&(shortcut, _)| shortcut)
}
