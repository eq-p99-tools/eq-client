//! The client fields an expression can read, and the reader a host gives.

use super::{Kind, Value};

/// The spell gems a player has, on every client the project supports.
const GEMS: u8 = 8;
/// The others a group holds besides the player.
const GROUP_PLACES: u8 = 5;
/// The most effects a script can name by place, more than any effects
/// window shows.
const BUFF_PLACES: u8 = 50;

/// What reads the fields for a running program: the host that shows the
/// player the same values.
pub trait Observe {
    /// The field as the player sees it now.
    fn read(&self, field: Field) -> Value;
}

/// A client field an expression can read, by the name a script writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    /// `melee.state`: what the melee controller is doing.
    MeleeState,
    /// `melee.reason`: why it is in that state.
    MeleeReason,
    /// `melee.target_id`: the spawn it is working on.
    MeleeTarget,
    /// `melee.admission_id`: the admission its target belongs to.
    MeleeAdmission,
    /// `melee.motion_proposed`: whether it proposed movement this frame.
    MeleeProposed,
    /// `melee.facing_owner`: what owns the player's facing.
    MeleeFacing,
    /// `client.ready`: whether the player is in the world.
    Ready,
    /// `zone.name`: the zone's short name.
    Zone,
    /// `player.level`.
    Level,
    /// `player.reported_hp`: hit points as the server reported them.
    ReportedHp,
    /// `player.reported_hp_max`: the reported maximum.
    ReportedHpMax,
    /// `player.mana`.
    Mana,
    /// `player.endurance`.
    Endurance,
    /// `target.selected`: whether a target is selected.
    TargetSelected,
    /// `target.name`.
    TargetName,
    // The player as the HUD, the cast bar, `/loc`, the experience bar and
    // the inventory's purse show them (6.592).
    /// `player.hp_percent`.
    HpPercent,
    /// `player.posture`: standing, sitting and the rest.
    Posture,
    /// `player.casting`: whether the cast bar runs.
    Casting,
    /// `player.stunned`.
    Stunned,
    /// `player.loc_x`, to the nearest whole number.
    LocX,
    /// `player.loc_y`, to the nearest whole number.
    LocY,
    /// `player.loc_z`, to the nearest whole number.
    LocZ,
    /// `player.exp_percent`: the experience bar's fill.
    ExpPercent,
    /// `player.platinum` to `player.copper`: a coin in the purse.
    Coin(Coin),
    // The target as its window and a consider show it.
    /// `target.hp_percent`.
    TargetHpPercent,
    /// `target.con`: the color a consider gave.
    TargetCon,
    /// `target.kind`: player, npc or corpse.
    TargetKind,
    // The pet as the pet window shows it.
    /// `pet.present`.
    PetPresent,
    /// `pet.name`.
    PetName,
    /// `pet.hp_percent`.
    PetHpPercent,
    // A spell gem as the gem bar shows it, counted from 0 (6.592, O1b).
    /// `gem1.spell` to `gem8.spell`: the spell's name.
    GemSpell(u8),
    /// `gem1.ready` to `gem8.ready`: whether the gem is lit.
    GemReady(u8),
    // The time in Norrath as `/time` tells it.
    /// `time.hour` to `time.year`.
    Time(TimePart),
    // The group window, its others counted from 0 (6.593, O2).
    /// `group.present`: whether the player is in a group.
    GroupPresent,
    /// `group.count`: how many others it holds.
    GroupCount,
    /// `group.member1.name` to `group.member5.name`.
    GroupName(u8),
    /// `group.member1.hp_percent` to `group.member5.hp_percent`.
    GroupHpPercent(u8),
    // The effects window, its icons counted from 0 in the order it draws them.
    /// `buffs.count`: how many icons the effects window draws.
    BuffCount,
    /// `buff1.spell` to `buff50.spell`: an icon's spell name.
    BuffSpell(u8),
    // The last tell the chat window shows. Never logged or reported (O-b).
    /// `chat.last_tell`: the words of the last tell received.
    LastTell,
    /// `chat.last_tell_from`: who sent it.
    LastTellFrom,
    // A Filters page row as the Options window shows it (6.494, K3).
    /// `filter.ooc` and the rest: a Filters page row's mode.
    Filter(eq_client_core::filters::FilterCategory),
}

/// One part of the time `/time` tells.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimePart {
    /// `time.hour`, from 0 to 23.
    Hour,
    /// `time.minute`.
    Minute,
    /// `time.day`.
    Day,
    /// `time.month`.
    Month,
    /// `time.year`.
    Year,
}

/// A coin in the purse, as the inventory window shows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Coin {
    /// `player.platinum`.
    Platinum,
    /// `player.gold`.
    Gold,
    /// `player.silver`.
    Silver,
    /// `player.copper`.
    Copper,
}

impl Field {
    /// The field a script names, if the name is one.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "melee.state" => Some(Self::MeleeState),
            "melee.reason" => Some(Self::MeleeReason),
            "melee.target_id" => Some(Self::MeleeTarget),
            "melee.admission_id" => Some(Self::MeleeAdmission),
            "melee.motion_proposed" => Some(Self::MeleeProposed),
            "melee.facing_owner" => Some(Self::MeleeFacing),
            "client.ready" => Some(Self::Ready),
            "zone.name" => Some(Self::Zone),
            "player.level" => Some(Self::Level),
            "player.reported_hp" => Some(Self::ReportedHp),
            "player.reported_hp_max" => Some(Self::ReportedHpMax),
            "player.mana" => Some(Self::Mana),
            "player.endurance" => Some(Self::Endurance),
            "target.selected" => Some(Self::TargetSelected),
            "target.name" => Some(Self::TargetName),
            "player.hp_percent" => Some(Self::HpPercent),
            "player.posture" => Some(Self::Posture),
            "player.casting" => Some(Self::Casting),
            "player.stunned" => Some(Self::Stunned),
            "player.loc_x" => Some(Self::LocX),
            "player.loc_y" => Some(Self::LocY),
            "player.loc_z" => Some(Self::LocZ),
            "player.exp_percent" => Some(Self::ExpPercent),
            "player.platinum" => Some(Self::Coin(Coin::Platinum)),
            "player.gold" => Some(Self::Coin(Coin::Gold)),
            "player.silver" => Some(Self::Coin(Coin::Silver)),
            "player.copper" => Some(Self::Coin(Coin::Copper)),
            "target.hp_percent" => Some(Self::TargetHpPercent),
            "target.con" => Some(Self::TargetCon),
            "target.kind" => Some(Self::TargetKind),
            "pet.present" => Some(Self::PetPresent),
            "pet.name" => Some(Self::PetName),
            "pet.hp_percent" => Some(Self::PetHpPercent),
            "time.hour" => Some(Self::Time(TimePart::Hour)),
            "time.minute" => Some(Self::Time(TimePart::Minute)),
            "time.day" => Some(Self::Time(TimePart::Day)),
            "time.month" => Some(Self::Time(TimePart::Month)),
            "time.year" => Some(Self::Time(TimePart::Year)),
            "group.present" => Some(Self::GroupPresent),
            "group.count" => Some(Self::GroupCount),
            "buffs.count" => Some(Self::BuffCount),
            "chat.last_tell" => Some(Self::LastTell),
            "chat.last_tell_from" => Some(Self::LastTellFrom),
            _ => Self::filter(name)
                .or_else(|| Self::gem(name))
                .or_else(|| Self::member(name))
                .or_else(|| Self::buff(name)),
        }
    }

    /// `group.member1.name` to `group.member5.hp_percent`, the group
    /// window's others from the top.
    fn member(name: &str) -> Option<Self> {
        let (place, part) = name.strip_prefix("group.member")?.split_once('.')?;
        let place = numbered(place, GROUP_PLACES)?;
        match part {
            "name" => Some(Self::GroupName(place)),
            "hp_percent" => Some(Self::GroupHpPercent(place)),
            _ => None,
        }
    }

    /// `buff1.spell` to `buff50.spell`, the effects window's icons in the
    /// order it draws them.
    fn buff(name: &str) -> Option<Self> {
        let place = name.strip_prefix("buff")?.strip_suffix(".spell")?;
        numbered(place, BUFF_PLACES).map(Self::BuffSpell)
    }

    /// Whether the field reads words someone sent the player. Its value
    /// stays on the player's own screen: no log, report, Runbook export or
    /// gap record carries it.
    #[cfg(test)]
    pub(super) const fn private(self) -> bool {
        matches!(self, Self::LastTell | Self::LastTellFrom)
    }

    /// `gem1.spell` to `gem8.ready`, numbered as the gem bar's keys are.
    fn gem(name: &str) -> Option<Self> {
        let (gem, part) = name.strip_prefix("gem")?.split_once('.')?;
        if gem.len() != 1 {
            return None;
        }
        let gem = gem
            .parse::<u8>()
            .ok()
            .filter(|gem| (1..=GEMS).contains(gem))?
            - 1;
        match part {
            "spell" => Some(Self::GemSpell(gem)),
            "ready" => Some(Self::GemReady(gem)),
            _ => None,
        }
    }

    pub(super) const fn kind(self) -> Kind {
        match self {
            Self::Ready
            | Self::MeleeProposed
            | Self::TargetSelected
            | Self::Casting
            | Self::Stunned
            | Self::PetPresent
            | Self::GemReady(_)
            | Self::GroupPresent => Kind::Bool,
            Self::MeleeState
            | Self::MeleeReason
            | Self::MeleeFacing
            | Self::MeleeAdmission
            | Self::Zone
            | Self::TargetName
            | Self::Posture
            | Self::TargetCon
            | Self::TargetKind
            | Self::PetName
            | Self::GemSpell(_)
            | Self::GroupName(_)
            | Self::BuffSpell(_)
            | Self::LastTell
            | Self::LastTellFrom
            | Self::Filter(_) => Kind::Text,
            Self::MeleeTarget
            | Self::Level
            | Self::ReportedHp
            | Self::ReportedHpMax
            | Self::Mana
            | Self::Endurance
            | Self::HpPercent
            | Self::LocX
            | Self::LocY
            | Self::LocZ
            | Self::ExpPercent
            | Self::Coin(_)
            | Self::TargetHpPercent
            | Self::PetHpPercent
            | Self::Time(_)
            | Self::GroupCount
            | Self::GroupHpPercent(_)
            | Self::BuffCount => Kind::Int,
        }
    }

    /// `filter.ooc` and the rest: a Filters page row by its kind's stable
    /// name. A kind with no row on the page is no field.
    fn filter(name: &str) -> Option<Self> {
        let category =
            eq_client_core::filters::FilterCategory::from_key(name.strip_prefix("filter.")?)?;
        eq_client_core::chat_filters::has_row(category).then_some(Self::Filter(category))
    }
}

/// A place number as a field names it, from 1 to `places`; counted from 0.
fn numbered(place: &str, places: u8) -> Option<u8> {
    if place.starts_with('0') || place.len() > 2 {
        return None;
    }
    place
        .parse::<u8>()
        .ok()
        .filter(|place| (1..=places).contains(place))
        .map(|place| place - 1)
}

#[cfg(test)]
mod tests {
    use super::{Field, Kind};

    #[test]
    fn only_what_a_window_or_typed_command_shows_is_a_field() {
        // No distance, weight, target level or heading (O-a); places are
        // numbered from 1 with no leading zero and end where the windows do.
        for name in [
            "target.distance",
            "player.weight",
            "target.level",
            "player.heading",
            "gem0.spell",
            "gem9.ready",
            "gem10.spell",
            "gem1.name",
            "gem.ready",
            "group.member0.name",
            "group.member6.name",
            "group.member01.name",
            "group.member1.level",
            "buff0.spell",
            "buff51.spell",
            "buff1.ticks",
            "buffs.spell",
            // Swarm pets' deaths have no row on the Filters page.
            "filter.swarm_pet_death",
            "filter.loud",
        ] {
            assert_eq!(Field::parse(name), None, "{name}");
        }
        assert_eq!(Field::parse("gem8.ready"), Some(Field::GemReady(7)));
        assert_eq!(
            Field::parse("group.member5.name"),
            Some(Field::GroupName(4))
        );
        assert_eq!(Field::parse("buff50.spell"), Some(Field::BuffSpell(49)));
    }

    #[test]
    fn a_field_has_the_kind_its_window_shows() {
        for (name, kind) in [
            ("melee.admission_id", Kind::Text),
            ("filter.ooc", Kind::Text),
            ("melee.target_id", Kind::Int),
            ("player.platinum", Kind::Int),
            ("gem1.ready", Kind::Bool),
        ] {
            assert_eq!(Field::parse(name).map(Field::kind), Some(kind), "{name}");
        }
    }

    #[test]
    fn only_the_tell_fields_are_private() {
        assert!(Field::LastTell.private() && Field::LastTellFrom.private());
        assert!(!Field::GroupName(0).private());
    }
}
