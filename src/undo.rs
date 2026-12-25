//! Undo for the edit panels: whole states are remembered, one per finished change.

/// Steps that can be taken back.
const MAX: usize = 100;

pub struct Undo<T> {
    past: Vec<T>,
    now: T,
}

impl<T: Clone + PartialEq> Undo<T> {
    pub fn new(now: T) -> Self {
        Self { past: Vec::new(), now }
    }

    /// Call with the current state in every frame. While `busy` (dragging, typing) nothing is noted,
    /// so that all of it becomes one step.
    pub fn note(&mut self, state: &T, busy: bool) {
        if busy || *state == self.now {
            return;
        }
        self.past.push(std::mem::replace(&mut self.now, state.clone()));
        if self.past.len() > MAX {
            self.past.remove(0);
        }
    }

    pub fn can_undo(&self) -> bool {
        !self.past.is_empty()
    }

    /// The state before the last change.
    pub fn undo(&mut self) -> Option<T> {
        self.now = self.past.pop()?;
        Some(self.now.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_whole_drag_is_one_step() {
        let mut u = Undo::new(0);
        assert!(!u.can_undo());
        for v in 1..=5 {
            u.note(&v, true);
        }
        u.note(&5, false);
        u.note(&5, false);
        u.note(&7, false);
        assert_eq!([u.undo(), u.undo(), u.undo()], [Some(5), Some(0), None]);
        u.note(&0, false);
        assert!(!u.can_undo(), "taking back is not a change of its own");
    }

    #[test]
    fn old_steps_are_dropped() {
        let mut u = Undo::new(0);
        (1..=MAX + 5).for_each(|v| u.note(&v, false));
        assert_eq!(std::iter::from_fn(|| u.undo()).last(), Some(5));
    }
}
