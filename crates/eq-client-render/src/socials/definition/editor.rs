use super::{Catalog, Definition, HOT_BUTTON_TEXT, MAX_LINE_BYTES, MAX_LINES};
use crate::socials::editor::Fields;

impl Catalog {
    pub(in crate::socials) fn fields(&self, slot: u8) -> Option<(u32, Fields)> {
        let (id, name, color) = self.at(slot)?;
        let lines = &self.entries[&id].lines;
        Some((
            id,
            Fields {
                name: name.to_owned(),
                color,
                lines: std::array::from_fn(|index| lines.get(index).cloned().unwrap_or_default()),
            },
        ))
    }

    /// A rename edits that slot's existing binding ID. Emptying its name
    /// deletes it and retires its ID; a later occupant receives a fresh ID.
    pub(in crate::socials) fn edit(
        &mut self,
        slot: u8,
        fields: Fields,
    ) -> Result<Option<u32>, String> {
        let previous = self.at(slot).map(|(id, ..)| id);
        if fields.name.is_empty() {
            if let Some(id) = previous {
                self.entries.remove(&id);
            }
            return Ok(previous);
        }
        let id = if let Some(id) = previous {
            id
        } else {
            self.serial = self
                .serial
                .checked_add(1)
                .ok_or("Social ID space is exhausted")?;
            self.serial
        };
        let imported = self.entries.get(&id).is_some_and(|entry| entry.imported);
        self.entries.insert(
            id,
            Definition {
                slot: Some(slot),
                name: fields.name,
                lines: Vec::from(fields.lines),
                imported,
                edited: true,
                color: Some(fields.color),
            },
        );
        Ok(Some(id))
    }
}

pub(super) fn read(value: &str) -> Result<Definition, String> {
    let (slot, color, name, lines): (u8, Option<u8>, String, [String; MAX_LINES]) =
        serde_json::from_str(value).map_err(|_| "Invalid edited social")?;
    // A character may open an existing longer slash-created/imported field
    // and save it without touching its text.
    if slot >= 120
        || name.is_empty()
        || name.len() > HOT_BUTTON_TEXT
        || name.chars().any(char::is_control)
        || lines
            .iter()
            .any(|line| line.len() > MAX_LINE_BYTES || line.chars().any(char::is_control))
    {
        return Err("Invalid edited social fields".into());
    }
    Ok(Definition {
        slot: Some(slot),
        name,
        lines: Vec::from(lines),
        color,
        imported: false,
        edited: true,
    })
}
