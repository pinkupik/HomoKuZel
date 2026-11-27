//! Snapshot-based undo/redo.
//!
//! Instead of every edit site recording its own undo step, the owner calls
//! [`History::observe`] once per frame with the current state. A change
//! becomes one undo step when the edit *gesture* ends (pointer released, text
//! field unfocused), so a whole marker drag or a typed number is undone at
//! once, and no kind of edit can be forgotten.

use std::collections::VecDeque;

/// Oldest steps are dropped beyond this many.
const MAX_UNDO_STEPS: usize = 200;

#[derive(Debug, Clone)]
pub struct History<T> {
    /// Oldest first, so the oldest step can be dropped cheaply.
    undo: VecDeque<T>,
    redo: Vec<T>,
    /// The state at the end of the last completed gesture.
    committed: T,
}

impl<T: Clone + PartialEq> History<T> {
    pub fn new(initial: T) -> Self {
        Self { undo: VecDeque::new(), redo: Vec::new(), committed: initial }
    }

    /// Records `current` as a new step if it changed and no edit is in progress.
    pub fn observe(&mut self, current: &T, editing: bool) {
        if editing || *current == self.committed {
            return;
        }
        let previous = std::mem::replace(&mut self.committed, current.clone());
        self.undo.push_back(previous);
        if self.undo.len() > MAX_UNDO_STEPS {
            self.undo.pop_front();
        }
        self.redo.clear();
    }

    /// The state to restore, or `None` if there is nothing to undo. Changes
    /// not yet committed (e.g. mid-gesture) are committed first, so undo
    /// reverts exactly what the user sees.
    pub fn undo(&mut self, current: &T) -> Option<T> {
        self.observe(current, false);
        let previous = self.undo.pop_back()?;
        self.redo.push(std::mem::replace(&mut self.committed, previous.clone()));
        Some(previous)
    }

    pub fn redo(&mut self, current: &T) -> Option<T> {
        self.observe(current, false);
        let next = self.redo.pop()?;
        self.undo.push_back(std::mem::replace(&mut self.committed, next.clone()));
        Some(next)
    }

    /// Forgets all steps; `state` becomes the baseline.
    pub fn reset(&mut self, state: T) {
        *self = Self::new(state);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_gesture_is_one_step() {
        let mut history = History::new(0);
        history.observe(&1, true);
        history.observe(&2, true);
        history.observe(&3, false);
        assert_eq!(history.undo(&3), Some(0), "the whole gesture is undone at once");
        assert_eq!(history.undo(&0), None);
    }

    #[test]
    fn undo_redo_roundtrip_and_new_edit_clears_redo() {
        let mut history = History::new("a");
        history.observe(&"b", false);
        history.observe(&"c", false);
        assert_eq!(history.undo(&"c"), Some("b"));
        assert_eq!(history.redo(&"b"), Some("c"));
        assert_eq!(history.undo(&"c"), Some("b"));
        history.observe(&"d", false);
        assert_eq!(history.redo(&"d"), None, "a new edit discards the redo branch");
        assert_eq!(history.undo(&"d"), Some("b"));
    }

    #[test]
    fn undo_commits_an_unfinished_edit_first() {
        let mut history = History::new(1);
        // Changed but still "editing": undo must revert to 1, and redo restore 2.
        assert_eq!(history.undo(&2), Some(1));
        assert_eq!(history.redo(&1), Some(2));
    }

    #[test]
    fn history_is_bounded() {
        let mut history = History::new(0);
        for i in 1..=(MAX_UNDO_STEPS + 10) {
            history.observe(&i, false);
        }
        let mut steps = 0;
        let mut current = MAX_UNDO_STEPS + 10;
        while let Some(previous) = history.undo(&current) {
            current = previous;
            steps += 1;
        }
        assert_eq!(steps, MAX_UNDO_STEPS);
    }
}
