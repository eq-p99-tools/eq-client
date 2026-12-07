//! Arguments inside the installed type-six spell description. Unknown local
//! formulas stay visibly unavailable; no server result is inferred.
use eq_client_assets::spells::{BaseDuration, Definition};

fn argument(mark: char, code: char, spell: &Definition, level: u16) -> Option<String> {
    let mechanics = spell.mechanics.as_ref()?;
    if mark == '%' {
        let ticks = match code.to_ascii_lowercase() {
            'z' => mechanics.duration_cap,
            'y' => match mechanics.base_duration(level)? {
                BaseDuration::Ticks(ticks) => ticks,
                BaseDuration::Permanent | BaseDuration::Aura => return None,
            },
            _ => return None,
        };
        return Some(super::clock(ticks));
    }
    let slot = match code.to_ascii_uppercase() {
        '1'..='9' => code.to_digit(10)?.checked_sub(1)?,
        letter @ 'A'..='C' => u32::from(letter) - u32::from('A') + 9,
        _ => return None,
    };
    let effect = mechanics.effects.get(usize::try_from(slot).ok()?)?;
    let value = if matches!(effect.id, 0 | 79 | 334) && !(effect.id == 0 && effect.formula == 123) {
        // The lower-bound loop compares the class's level and then stores
        // its one-based class index. The upper bound uses level seventy.
        let mut low = 70;
        if mark == '#' {
            for (index, required) in spell.class_levels.iter().enumerate() {
                if u16::from((*required)?) < low {
                    low = u16::try_from(index + 1).ok()?;
                }
            }
        }
        effect.base_magnitude(low)?
    } else if mark == '#' {
        i64::from(effect.base)
    } else {
        i64::from(effect.maximum)
    };
    Some(value.unsigned_abs().to_string())
}

pub(super) fn expand(source: &str, spell: &Definition, level: u16) -> String {
    let mut output = String::new();
    let mut chars = source.chars().peekable();
    while let Some(mark) = chars.next() {
        let Some(&code) = chars.peek() else {
            output.push(mark);
            break;
        };
        let token = match mark {
            '%' => matches!(code, 'y' | 'Y' | 'z' | 'Z'),
            '#' | '@' => matches!(code,'1'..='9'|'a'..='c'|'A'..='C'),
            _ => false,
        };
        if token {
            chars.next();
            output.push_str(&argument(mark, code, spell, level).unwrap_or_else(|| "—".to_owned()));
        } else {
            output.push(mark);
        }
    }
    output
}
