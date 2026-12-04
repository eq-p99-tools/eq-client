//! Admission-bound script operations and continuing observations.
use super::{ExpectedWorld, parse::AbortGuard, scope};
use crate::online::OnlineState;
use std::time::{Duration, Instant};

/// A source exit is the only step permitted to move during this operation.
pub(super) struct Crossing {
    pub(super) source: ExpectedWorld,
    destination: String,
    player: String,
    connection: u64,
    pub(super) deadline: Duration,
    pub(super) waiting: bool,
    departed: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Stage {
    Source,
    Transfer,
    Destination(ExpectedWorld),
}

impl Crossing {
    pub(super) fn start(
        online: &OnlineState,
        destination: &str,
        deadline: Duration,
        waiting: bool,
    ) -> Result<Self, &'static str> {
        let player = online
            .world()
            .player()
            .ok_or("cross_zone needs an admitted player")?;
        let source = scope::current(online).ok_or("cross_zone needs an admitted player")?;
        if source.zone.eq_ignore_ascii_case(destination) {
            return Err("cross_zone needs a destination different from the source zone");
        }
        Ok(Self {
            source,
            destination: destination.to_owned(),
            player: player.name.clone(),
            connection: online.connection_revision,
            deadline,
            waiting,
            departed: false,
        })
    }

    pub(super) const fn release_source(&mut self) {
        self.waiting = true;
        self.departed = true;
    }

    /// A server's offered handoff or a newly entering destination is expected.
    pub(super) fn transferring(&self, online: &OnlineState) -> bool {
        online.world().pending_transfer().is_some()
            || self.departed
            || online
                .world()
                .session_id()
                .is_some_and(|id| id != self.source.admission_id)
    }

    pub(super) fn stage(&self, online: &OnlineState) -> Result<Stage, &'static str> {
        if online.connection_revision != self.connection || online.world().ended() {
            return Err("cross_zone lost its original connection");
        }
        if online.world().characters().is_some()
            || online.world().session_id().is_none()
            || online.world().is_dead()
            || online
                .world()
                .pending_transfer()
                .is_some_and(|offer| offer.to_bind)
            || online
                .world()
                .player()
                .is_some_and(|player| !player.name.eq_ignore_ascii_case(&self.player))
        {
            return Err("cross_zone lost its original character");
        }
        match scope::current(online) {
            None => Ok(Stage::Transfer),
            Some(world) if world == self.source && self.departed => {
                Err("cross_zone returned to the source admission")
            }
            Some(world) if world == self.source => Ok(Stage::Source),
            Some(world)
                if world.admission_id != self.source.admission_id
                    && world.zone.eq_ignore_ascii_case(&self.destination) =>
            {
                Ok(Stage::Destination(world))
            }
            Some(_) => Err("cross_zone arrived in an unexpected admission or zone"),
        }
    }
}

#[derive(Default)]
pub(super) struct Guards {
    hp: Option<u8>,
    rise: Option<(f32, f32, ExpectedWorld)>,
    connection: Option<u64>,
    popup: bool,
}

impl Guards {
    pub(super) fn arm(
        &mut self,
        guard: AbortGuard,
        online: &OnlineState,
        now: Instant,
    ) -> Result<(), &'static str> {
        let scope = scope::current(online).ok_or("abort_if needs an admitted player")?;
        let player = online
            .world()
            .player()
            .ok_or("abort_if needs an admitted player")?;
        match guard {
            AbortGuard::HpBelow(value) => {
                online
                    .world()
                    .observed_player_health()
                    .ok_or("abort_if needs the player's reported HP")?;
                self.hp = Some(value);
            }
            AbortGuard::HeightRise(value) => self.rise = Some((player.position.z, value, scope)),
            AbortGuard::Disconnect => self.connection = Some(online.connection_revision),
            AbortGuard::Popup => self.popup = true,
        }
        self.refusal(online, now, false).map_or(Ok(()), Err)
    }

    pub(super) fn arrived(&mut self, scope: &ExpectedWorld, height: f32) {
        if let Some((base, _, world)) = &mut self.rise {
            *base = height;
            world.clone_from(scope);
        }
    }

    pub(super) fn refusal(
        &self,
        online: &OnlineState,
        now: Instant,
        crossing: bool,
    ) -> Option<&'static str> {
        let world = online.world();
        if self.connection.is_some_and(|connection| {
            connection != online.connection_revision
                || world.ended()
                || (!world.connected() && !crossing && world.pending_transfer().is_none())
        }) {
            return Some("abort_if: disconnected");
        }
        if self.popup && world.popup(now).is_some() {
            return Some("abort_if: popup appeared");
        }
        let player = world.player()?;
        if let Some(limit) = self.hp
            && world.observed_player_health().is_some_and(|hp| hp < limit)
        {
            return Some("abort_if: HP below threshold");
        }
        if let Some((base, rise, expected)) = &self.rise
            && world.session_id() == Some(expected.admission_id)
            && player.position.z - base >= *rise
        {
            return Some("abort_if: height rose by the configured distance");
        }
        None
    }
}
