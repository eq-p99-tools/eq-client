//! The server's answers to an assist as the world keeps them. [`Assist`]
//! owns the target to take and the count of answers.

/// What the world keeps of the server's answers to an assist.
#[derive(Default)]
pub(super) struct Assist {
    /// The target the server's answer names, until the player takes it.
    target: Option<u16>,
    /// How many answers named a target, wrapping, and the target the last
    /// one named.
    answer: (u32, Option<u16>),
}

impl Assist {
    /// The target the last answer named, once.
    pub(super) const fn take(&mut self) -> Option<u16> {
        self.target.take()
    }

    /// How many answers named a target, and the target the last one named.
    pub(super) const fn answer(&self) -> (u32, Option<u16>) {
        self.answer
    }

    /// The server answered an assist, with a target or with none.
    pub(super) const fn apply(&mut self, target: Option<u16>) {
        self.target = target;
        if target.is_some() {
            self.answer = (self.answer.0.wrapping_add(1), target);
        }
    }

    /// The character left the world: no target waits to be taken.
    pub(super) const fn withdraw(&mut self) {
        self.target = None;
    }
}
