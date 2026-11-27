//! Keyboard shortcuts. One table drives both input handling and the hints
//! shown in tooltips, so they cannot drift apart.

use egui::{Key, KeyboardShortcut, Modifiers};

use super::Action;

struct Shortcut {
    keys: KeyboardShortcut,
    action: Action,
    /// Yields to a focused text field, which has its own meaning for the
    /// keys (e.g. Ctrl+Z is the field's own undo).
    yields_to_text_input: bool,
}

const fn shortcut(modifiers: Modifiers, key: Key, action: Action) -> Shortcut {
    Shortcut { keys: KeyboardShortcut::new(modifiers, key), action, yields_to_text_input: false }
}

const fn editing_shortcut(modifiers: Modifiers, key: Key, action: Action) -> Shortcut {
    Shortcut { keys: KeyboardShortcut::new(modifiers, key), action, yields_to_text_input: true }
}

const COMMAND_SHIFT: Modifiers = Modifiers::COMMAND.plus(Modifiers::SHIFT);

/// More specific (extra modifier) entries come first: consuming Ctrl+S would
/// otherwise also swallow Ctrl+Shift+S.
const SHORTCUTS: &[Shortcut] = &[
    shortcut(COMMAND_SHIFT, Key::S, Action::SaveProjectAs),
    shortcut(Modifiers::COMMAND, Key::S, Action::SaveProject),
    shortcut(Modifiers::COMMAND, Key::O, Action::OpenImage),
    shortcut(Modifiers::COMMAND, Key::L, Action::LoadProject),
    shortcut(Modifiers::COMMAND, Key::E, Action::Export),
    shortcut(Modifiers::COMMAND, Key::T, Action::AddImageTab),
    editing_shortcut(COMMAND_SHIFT, Key::Z, Action::Redo),
    editing_shortcut(Modifiers::COMMAND, Key::Z, Action::Undo),
    editing_shortcut(Modifiers::COMMAND, Key::Y, Action::Redo),
];

/// Actions whose shortcut was pressed this frame (consumed from input).
pub fn pressed(ctx: &egui::Context) -> Vec<Action> {
    let text_input_focused = ctx.text_edit_focused();
    ctx.input_mut(|input| {
        SHORTCUTS
            .iter()
            .filter(|s| !(s.yields_to_text_input && text_input_focused))
            .filter(|s| input.consume_shortcut(&s.keys))
            .map(|s| s.action.clone())
            .collect()
    })
}

pub fn shortcut_for(action: &Action) -> Option<KeyboardShortcut> {
    SHORTCUTS.iter().find(|s| s.action == *action).map(|s| s.keys)
}
