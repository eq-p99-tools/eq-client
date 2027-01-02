//! One bounded SDK command channel per session. The command stamp and local
//! posture checks belong to the current simulation sample, never an IPC row.
use super::motion::Motion;
use eq_client_core::{
    ClientCommand, Posture, PostureCommand,
    outbox::{self, Ready, Refusal, Sender},
    stamp::Stamp,
    world::ClientWorld,
};
use eq_network::client::Wake;
use std::{
    sync::mpsc::{SyncSender, TrySendError},
    time::Instant,
};

pub(super) const READY: Ready = Ready {
    spell_data: false,
    cursor_drop_pending: false,
};

pub(super) struct Queue {
    pub(super) decision: std::cell::Cell<Option<crate::run::timing::Dispatch>>,
    pub(super) group_managed: bool,
    tx: SyncSender<ClientCommand>,
    wake: Wake,
    stamp: Option<Stamp>,
    stand: bool,
    sit: bool,
    gem: Option<u32>,
    skills: Option<std::cell::RefCell<Vec<Skill>>>,
}

type Skill = (Instant, eq_client_agent::Ability, Option<u16>);
impl Queue {
    pub(super) fn record_skills(&mut self) {
        self.skills = Some(std::cell::RefCell::default());
    }
    pub(super) fn take_skills(&mut self) -> Vec<Skill> {
        self.skills
            .as_mut()
            .map(|s| std::mem::take(s.get_mut()))
            .unwrap_or_default()
    }

    /// Admit just this checked gem for the duration of the synchronous post.
    pub(super) fn post_gem(
        &mut self,
        world: &ClientWorld,
        gem: u8,
        spell: u32,
        target: u16,
    ) -> Option<u64> {
        self.gem = Some(spell);
        let request = (self as &dyn Sender).post_gem(world, gem, spell, target);
        self.gem = None;
        let request_id = request?;
        world
            .queued_cast_producer(
                world.session_id()?,
                eq_client_core::CastProducerKey::Gem { request_id },
            )
            .then_some(request_id)
    }

    pub(super) fn new(tx: SyncSender<ClientCommand>, wake: Wake) -> Self {
        Self {
            group_managed: false,
            decision: std::cell::Cell::default(),
            tx,
            wake,
            stamp: None,
            stand: false,
            sit: false,
            gem: None,
            skills: None,
        }
    }

    // Only the runner can post a planned invite after CommandContext has
    // checked its binding, stamp and outbox. Policies still use deliver.
    pub(super) fn invite(&self, command: ClientCommand) -> bool {
        matches!(&command, ClientCommand::Group(c)
            if matches!(c.command, eq_client_core::group::GroupCommand::Invite { .. }))
            && self.enqueue(command).is_ok()
    }

    fn enqueue(&self, command: ClientCommand) -> Result<(), Refusal> {
        let result = self.tx.try_send(command);
        if let Some(mut dispatch) = self.decision.get() {
            dispatch.attempt(result.is_ok(), Instant::now);
            self.decision.set(Some(dispatch));
        }
        result.map_err(|err| match err {
            TrySendError::Full(_) => Refusal::Busy,
            TrySendError::Disconnected(_) => Refusal::Ended,
        })?;
        self.wake.wake();
        Ok(())
    }

    pub(super) fn sample(&mut self, world: &ClientWorld, motion: &Motion, now: Instant) {
        self.stamp = world.session_id().map(|session_id| Stamp {
            session_id,
            created: now,
        });
        self.stand = motion.posture_allowed(world, Posture::Standing);
        self.sit = motion.posture_allowed(world, Posture::Sitting);
    }
}

impl Sender for Queue {
    fn peek(&self, world: &ClientWorld) -> Option<Stamp> {
        self.stamp
            .filter(|s| world.in_world() && world.session_id() == Some(s.session_id))
    }

    fn stamp_now(&self, world: &ClientWorld) -> Result<Stamp, Refusal> {
        self.peek(world).ok_or(Refusal::Away)
    }

    fn deliver(&self, world: &ClientWorld, command: ClientCommand) -> Result<(), Refusal> {
        self.check_command(world, &command)?;
        if let Some(rows) = &self.skills
            && let ClientCommand::Skill(cmd) = &command
            && let eq_client_core::abilities::SkillCommand::Use {
                ability, target, ..
            } = &cmd.command
        {
            let id = if ability.at_target() || *ability == eq_client_agent::Ability::BindWound {
                target.and_then(|t| t.spawn_id)
            } else {
                None
            };
            let row = (cmd.stamp.created, *ability, id);
            self.enqueue(command)?;
            rows.borrow_mut().push(row);
            return Ok(());
        }
        self.enqueue(command)
    }

    fn refused(&self, _refusal: Refusal) {
        // The controller reports its own rejection. No native chat window.
    }

    fn check_command(&self, world: &ClientWorld, command: &ClientCommand) -> Result<(), Refusal> {
        if self.group_managed && matches!(command, ClientCommand::Group(_)) {
            return Err(Refusal::Unavailable(eq_client_core::Capability::Grouping));
        }
        let stamp = self.stamp_now(world)?;
        if command.session_id() != Some(stamp.session_id) {
            return Err(Refusal::Away);
        }
        let spell_data = matches!(command, ClientCommand::Casting(request)
            if matches!(&request.command, eq_client_core::CastCommand::Spell { spell_id, .. }
                if self.gem == Some(*spell_id)));
        outbox::check(
            world,
            command,
            Ready {
                spell_data,
                ..READY
            },
        )?;
        if let ClientCommand::Posture(request) = command
            && let PostureCommand::Set { posture, spawn_id } = &request.command
            && (!world.is_player(*spawn_id) || !self.posture_allowed(world, *posture))
        {
            return Err(Refusal::Away);
        }
        Ok(())
    }

    fn posture_allowed(&self, _world: &ClientWorld, posture: Posture) -> bool {
        match posture {
            Posture::Standing => self.stand,
            Posture::Sitting => self.sit,
            Posture::Ducking => false,
        }
    }
}
