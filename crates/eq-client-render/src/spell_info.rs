//! Titanium's gem, spellbook and buff controls present spells through `ItemDisplayWindow`.
mod description;
mod gestures;
#[cfg(test)]
mod tests;

use crate::{hud::messages::Messages, purchases::Titles, spellbook::SpellNames};
use eq_client_assets::spells::{BaseDuration, Definition};
use eq_client_core::world::ClientWorld;

pub(super) use gestures::{Gesture, input};

/// Item inspection prints the effect's description inline (Titanium
/// 0x51f01b, 0x520dee and 0x520fe1) independently of an item's activation.
#[derive(bevy::ecs::system::SystemParam)]
pub(crate) struct ItemEffects<'w> {
    names: Option<bevy::prelude::Res<'w, SpellNames>>,
    titles: Option<bevy::prelude::Res<'w, Titles>>,
    strings: Option<bevy::prelude::Res<'w, Messages>>,
    online: Option<bevy::prelude::Res<'w, crate::online::OnlineState>>,
}

impl ItemEffects<'_> {
    pub(crate) fn property(&self, label: &str, value: i32) -> String {
        let raw = || format!("{label}: {value}");
        let Some(id) = u32::try_from(value).ok().filter(|id| *id != 0).filter(|_| {
            matches!(
                label,
                "Click spell" | "Proc spell" | "Worn spell" | "Focus spell" | "Scroll spell"
            )
        }) else {
            return raw();
        };
        let Some(names) = self.names.as_deref() else {
            return raw();
        };
        let head = format!("{label}: {}", names.label(id));
        let Some(text) = (|| {
            let spell = names.spell(id)?;
            let level = u16::from(self.online.as_deref()?.world().player()?.level);
            let text = effect_text(spell, self.titles.as_deref()?, level)?;
            let (sid, fallback) = if label == "Proc spell" {
                (5812, "Combat effect")
            } else {
                (8507, "Spell effect")
            };
            Some(line(self.strings.as_deref()?, sid, fallback, text))
        })() else {
            return head;
        };
        format!("{head}\n{text}")
    }
}

pub(super) struct DisplaySpell {
    pub(super) session: u64,
    pub(super) id: u32,
    pub(super) name: String,
    pub(super) text: String,
    pub(super) icon: Option<u32>,
    pub(super) transient: bool,
}

fn seconds(ms: u32) -> String {
    format!("{:.1}", f64::from(ms) / 1000.0)
}

fn clock(ticks: u32) -> String {
    let secs = u64::from(ticks) * 6;
    format!("{}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60)
}

pub(super) fn effect_text(spell: &Definition, titles: &Titles, level: u16) -> Option<String> {
    let source = titles.spell_description(spell.description_id?)?;
    Some(description::expand(source, spell, level))
}

fn line(strings: &Messages, id: u32, label: &str, value: String) -> String {
    let arguments = [value];
    strings
        .formatted(id, &arguments)
        .unwrap_or_else(|| format!("{label}: {}", arguments[0]))
}

fn pair(strings: &Messages, label: &str, value: String) -> String {
    let arguments = [label.to_owned(), value];
    strings
        .formatted(5855, &arguments)
        .unwrap_or_else(|| format!("{label}: {}", arguments[1]))
}

fn labels(spell: &Definition, level: u16, rows: &mut Vec<String>, strings: &Messages) {
    if let Some(timing) = spell.timing {
        rows.push(line(
            strings,
            9234,
            "Recast delay",
            seconds(timing.recast_ms),
        ));
    }
    if let Some(duration) = spell
        .mechanics
        .as_ref()
        .and_then(|m| m.base_duration(level))
    {
        match duration {
            BaseDuration::Permanent => rows.push(
                strings
                    .argument_free(3103)
                    .unwrap_or("Spell duration: permanent")
                    .to_owned(),
            ),
            BaseDuration::Aura => rows.push("Spell duration: aura".into()),
            BaseDuration::Ticks(ticks) => {
                rows.push(line(strings, 3102, "Spell duration", clock(ticks)));
            }
        }
    }
    if let Some(value) = spell.target_type {
        let label = match value {
            3 => "Group",
            4 => "Point-blank area",
            5 => "Single",
            6 => "Self",
            8 => "Targeted area",
            _ => "",
        };
        let translated = match value {
            3 => strings.argument_free(6817),
            6 => strings.argument_free(6816),
            _ => None,
        };
        let category = translated.unwrap_or(label);
        let words = if category.is_empty() {
            value.to_string()
        } else {
            category.to_owned()
        };
        rows.push(pair(
            strings,
            strings.argument_free(13103).unwrap_or("Target"),
            words,
        ));
    }
    if let Some(value) = spell.resist_type {
        let label = [
            "Unresistable",
            "Magic",
            "Fire",
            "Cold",
            "Poison",
            "Disease",
            "Chromatic",
            "Prismatic",
        ];
        let category = usize::try_from(value)
            .ok()
            .and_then(|i| label.get(i))
            .copied();
        let installed = match value {
            0 => Some(1216),
            1 => Some(8676),
            2 => Some(8677),
            3 => Some(8674),
            4 => Some(8678),
            5 => Some(8675),
            _ => None,
        };
        let words = installed
            .and_then(|id| strings.argument_free(id))
            .or(category)
            .map_or_else(|| value.to_string(), str::to_owned);
        rows.push(pair(strings, "Resist", words));
    }
}

fn display(
    world: &ClientWorld,
    id: u32,
    names: &SpellNames,
    strings: &Messages,
    titles: &Titles,
    transient: bool,
) -> Option<DisplaySpell> {
    let session = world.session_id()?;
    let player = world.player()?;
    let name = names.label(id);
    let heading = format!("{} {name}", strings.argument_free(3101).unwrap_or("Spell:"));
    let mut rows = vec![heading];
    let icon = names.icon(id);
    if let Some(spell) = names.spell(id) {
        let level = u16::from(player.level);
        if let Some(required) = player.class.and_then(|class| names.class_level(id, class)) {
            if required == u8::MAX {
                rows.push(
                    strings
                        .argument_free(3104)
                        .unwrap_or("Cannot use")
                        .to_owned(),
                );
            } else {
                rows.push(line(strings, 506, "Level", required.to_string()));
            }
        }
        if let Some(skill) = spell.skill {
            let skill_name = eq_client_core::skills::name_string(skill)
                .and_then(|sid| strings.argument_free(sid))
                .or_else(|| eq_client_core::skills::name(skill));
            rows.push(line(
                strings,
                3105,
                "Skill",
                skill_name.map_or_else(|| skill.to_string(), str::to_owned),
            ));
        }
        if let Some(mana) = spell.mana {
            rows.push(line(strings, 3006, "Mana cost", mana.to_string()));
        }
        if let Some(cast) = spell.cast_ms {
            rows.push(line(strings, 3107, "Cast time", seconds(cast)));
        }
        if let Some(text) = effect_text(spell, titles, level) {
            rows.push(line(strings, 8507, "Spell effect", text));
        }
        labels(spell, level, &mut rows, strings);
    } else {
        rows.push(names.details(id));
    }
    Some(DisplaySpell {
        session,
        id,
        name,
        text: rows.join("\n"),
        icon,
        transient,
    })
}
