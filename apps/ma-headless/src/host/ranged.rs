//! `EQEmu` `zone/special_attacks.cpp` checks the melee timer for archery and
//! throwing. A worker receipt proves only that the packet went out.
use super::{ClientWorld, Duration, Host, Instant, Phase, WorldEvent, WorldUpdate};
use eq_client_core::{
    WorldPosition,
    combat::{
        CombatAnswer, CombatRequest, CombatRequestStatus,
        ranged::{RangedKind, RangedLoadout},
    },
    inventory::InventorySlot,
};

const WAIT: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Default)]
pub(crate) enum Shot {
    #[default]
    Ready,
    Waiting(Pending),
    Confirmed,
    Refused,
}

#[derive(Clone, Copy)]
pub(crate) struct Pending {
    until: Instant,
    kind: RangedKind,
    item: u32,
    count: u64,
    origin: WorldPosition,
    distance: f32,
}

// The server can spend a matching projectile from a spare stack.
fn count(world: &ClientWorld, item: u32) -> u64 {
    world
        .worker_inventory()
        .items()
        .values()
        .filter(|i| i.details.id == item)
        .map(|i| u64::from(i.stack_count.unwrap_or(1)))
        .sum()
}

fn gap(from: WorldPosition, to: WorldPosition) -> f32 {
    (from.x - to.x).hypot(from.y - to.y).hypot(from.z - to.z)
}

impl Shot {
    pub(super) fn queued(world: &ClientWorld, id: u16, now: Instant) -> Self {
        let Ok(loadout) = RangedLoadout::current(world.inventory()) else {
            return Self::Refused;
        };
        let kind = loadout.kind();
        let slot = InventorySlot(match kind {
            RangedKind::Throwing => 11,
            RangedKind::Archery => 21,
        });
        let (Some(item), Some(me), Some(target)) = (
            world.inventory().items().get(&slot),
            world.player(),
            world.spawn(id),
        ) else {
            return Self::Refused;
        };
        let item = item.details.id;
        Self::Waiting(Pending {
            until: now + WAIT,
            kind,
            item,
            count: count(world, item),
            origin: me.position,
            distance: gap(me.position, target.state.position),
        })
    }
}

impl Host {
    pub(crate) fn recovering_swing(&self, key: (u16, u64), now: Instant) -> bool {
        matches!(self.aiming_at(key, now), Some(Shot::Ready))
            && self.melee_ready.is_some_and(|until| now < until)
    }

    pub(crate) fn aiming_at(&self, (id, revision): (u16, u64), now: Instant) -> Option<Shot> {
        if self.camp_phase != Some(Phase::Aim(id, revision)) {
            return None;
        }
        Some(match self.shot {
            Shot::Waiting(p) if now >= p.until => Shot::Refused,
            shot => shot,
        })
    }

    pub(super) fn shot_answer(&mut self, update: &WorldUpdate, now: Instant) {
        if self.queue.group_managed
            && let WorldUpdate::Game(WorldEvent::Damage(hit)) = update
            && self.world.is_player(hit.source_id)
            && eq_client_agent::observed_melee(&self.world, hit)
        {
            // Same bare-hand estimate as the client's idle swing clock.
            self.melee_ready = Some(now + self.world.primary_swing_delay(35));
        }
        let (Shot::Waiting(p), Some(Phase::Aim(id, revision))) = (self.shot, self.camp_phase)
        else {
            return;
        };
        if now >= p.until || self.world.spawn(id).is_none_or(|s| s.revision != revision) {
            self.shot = Shot::Refused;
            return;
        }
        let WorldUpdate::Game(event) = update else {
            return;
        };
        let evidence = match event {
            WorldEvent::CombatAnswer(answer)
                if Some(answer.session_id) == self.world.session_id() =>
            {
                if let CombatAnswer::Request {
                    request:
                        CombatRequest::RangedAttack {
                            target_id: Some(target),
                            kind,
                        },
                    status,
                } = &answer.event
                    && *target == id
                    && *kind == p.kind
                    && *status != CombatRequestStatus::Sent
                {
                    self.shot = Shot::Refused;
                    eprintln!("slot {} ranged tag refused", self.slot);
                }
                false
            }
            WorldEvent::Inventory(_) => {
                let inventory = self.world.worker_inventory();
                inventory.received()
                    && !inventory.stale()
                    && inventory.unresolved_predictions() == 0
                    && count(&self.world, p.item) < p.count
            }
            WorldEvent::Damage(hit) => {
                self.world.is_player(hit.source_id)
                    && hit.target_id == id
                    && hit.spell_id.is_none()
                    && hit.kind == p.kind.skill()
            }
            // Use reported positions relative to the firing point. Moving
            // ourselves or extrapolating a runner cannot confirm a pull,
            // nor can a creature that wanders closer at its walk.
            WorldEvent::Position {
                spawn_id, position, ..
            } => {
                *spawn_id == id
                    && gap(p.origin, *position) + 2. <= p.distance
                    && eq_client_agent::running(&self.world, id)
            }
            _ => false,
        };
        if evidence {
            self.shot = Shot::Confirmed;
        }
    }
}
