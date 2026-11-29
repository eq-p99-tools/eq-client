//! What a movement frame decides before it reads a direction: whether the
//! frame runs at all, and what the autorun latch is after this frame's
//! presses. Each decision takes plain facts and returns a verdict, so the
//! renderer's input system gathers the facts and applies the result, and the
//! rules are tested here without a renderer.
use crate::world::ClientWorld;

/// Whether a movement frame runs, decided before any key is read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Entry {
    /// HP control skips the whole movement and report pass, even swimming,
    /// turning and passive reports.
    Unconscious,
    /// There is no world to move in: the client is offline or disconnected,
    /// the player is dead, or an arrival aboard holds them until the session
    /// places them.
    Withdrawn,
    /// A pad's floor step owns the frame, ahead of the ordinary input and
    /// cadence gates.
    Pad,
    /// The frame goes on to its ordinary gates.
    Open,
}

/// What [`entry`] decides from.
#[allow(
    clippy::struct_excessive_bools,
    reason = "each is one independent fact of the frame"
)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EntryFacts {
    /// The world says the player is unconscious.
    pub unconscious: bool,
    /// The client plays online at all.
    pub online: bool,
    /// The session is connected.
    pub connected: bool,
    /// The player is dead.
    pub dead: bool,
    /// An arrival aboard holds the player until the session places them.
    pub arrival_held: bool,
    /// A pad arrival is in progress.
    pub on_pad: bool,
}

impl EntryFacts {
    /// The world's facts, with whether the client plays online and whether a
    /// pad arrival is in progress.
    #[must_use]
    pub fn of(world: &ClientWorld, online: bool, on_pad: bool) -> Self {
        Self {
            unconscious: world.is_unconscious(),
            online,
            connected: world.connected(),
            dead: world.is_dead(),
            arrival_held: world.arrival_held(),
            on_pad,
        }
    }
}

/// Decides whether a movement frame runs. Unconsciousness comes first: it
/// holds even where the world would otherwise be withdrawn, so the received
/// calibration is kept for the ordinary wake. A withdrawn world comes before
/// a pad, whose step needs the session.
#[must_use]
pub const fn entry(facts: EntryFacts) -> Entry {
    if facts.unconscious {
        Entry::Unconscious
    } else if !facts.online || !facts.connected || facts.dead || facts.arrival_held {
        Entry::Withdrawn
    } else if facts.on_pad {
        Entry::Pad
    } else {
        Entry::Open
    }
}

/// What [`autorun`] decides from.
#[allow(
    clippy::struct_excessive_bools,
    reason = "each is one independent fact of the frame"
)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AutorunFacts {
    /// The movement keys are the player's this frame.
    pub focused: bool,
    /// The autorun key was pressed this frame.
    pub toggled: bool,
    /// Forward or back was pressed this frame.
    pub stepped: bool,
    /// The player's posture changed since the last frame, theirs or the
    /// server's, or a known posture became unknown.
    pub posture_changed: bool,
    /// The posture lets autorun stay latched: standing or unknown, lying
    /// where the program holds a lying player still, or ducking where the
    /// program moves a ducking player.
    pub may_latch: bool,
}

/// The autorun latch after this frame's presses. The key toggles it while
/// the movement keys are the player's; forward, back or any change of
/// posture clears it; and it never stays set in a posture that cannot keep
/// it, so autorun pressed while sitting is dropped the same frame.
#[must_use]
pub const fn autorun(latched: bool, facts: AutorunFacts) -> bool {
    let latched = if facts.focused && facts.toggled {
        !latched
    } else if facts.stepped || facts.posture_changed {
        false
    } else {
        latched
    };
    latched && facts.may_latch
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLAYING: EntryFacts = EntryFacts {
        unconscious: false,
        online: true,
        connected: true,
        dead: false,
        arrival_held: false,
        on_pad: false,
    };

    const QUIET: AutorunFacts = AutorunFacts {
        focused: true,
        toggled: false,
        stepped: false,
        posture_changed: false,
        may_latch: true,
    };

    #[test]
    fn a_connected_living_player_off_a_pad_moves() {
        assert_eq!(entry(PLAYING), Entry::Open);
    }

    #[test]
    fn unconsciousness_comes_before_every_other_gate() {
        for facts in [
            EntryFacts {
                unconscious: true,
                ..PLAYING
            },
            EntryFacts {
                unconscious: true,
                online: false,
                connected: false,
                dead: true,
                arrival_held: true,
                on_pad: true,
            },
        ] {
            assert_eq!(entry(facts), Entry::Unconscious);
        }
    }

    #[test]
    fn each_missing_world_fact_withdraws_movement_even_on_a_pad() {
        for facts in [
            EntryFacts {
                online: false,
                ..PLAYING
            },
            EntryFacts {
                connected: false,
                ..PLAYING
            },
            EntryFacts {
                dead: true,
                ..PLAYING
            },
            EntryFacts {
                arrival_held: true,
                ..PLAYING
            },
        ] {
            assert_eq!(entry(facts), Entry::Withdrawn);
            assert_eq!(
                entry(EntryFacts {
                    on_pad: true,
                    ..facts
                }),
                Entry::Withdrawn
            );
        }
    }

    #[test]
    fn a_pad_owns_the_frame_of_a_playing_character() {
        assert_eq!(
            entry(EntryFacts {
                on_pad: true,
                ..PLAYING
            }),
            Entry::Pad
        );
    }

    #[test]
    fn the_key_toggles_the_latch_only_while_the_keys_are_the_players() {
        let pressed = AutorunFacts {
            toggled: true,
            ..QUIET
        };
        assert!(autorun(false, pressed));
        assert!(!autorun(true, pressed));
        let unfocused = AutorunFacts {
            focused: false,
            ..pressed
        };
        assert!(!autorun(false, unfocused));
        assert!(autorun(true, unfocused));
    }

    #[test]
    fn forward_back_or_a_posture_change_clears_the_latch() {
        for facts in [
            AutorunFacts {
                stepped: true,
                ..QUIET
            },
            AutorunFacts {
                posture_changed: true,
                ..QUIET
            },
        ] {
            assert!(!autorun(true, facts));
        }
        assert!(autorun(true, QUIET));
        assert!(!autorun(false, QUIET));
    }

    #[test]
    fn the_key_wins_over_a_step_or_a_posture_change_in_its_frame() {
        let facts = AutorunFacts {
            toggled: true,
            stepped: true,
            posture_changed: true,
            ..QUIET
        };
        assert!(autorun(false, facts));
        assert!(!autorun(true, facts));
    }

    #[test]
    fn a_posture_that_cannot_keep_the_latch_drops_it_the_same_frame() {
        let sitting = AutorunFacts {
            may_latch: false,
            ..QUIET
        };
        assert!(!autorun(true, sitting));
        assert!(!autorun(
            false,
            AutorunFacts {
                toggled: true,
                ..sitting
            }
        ));
    }
}
