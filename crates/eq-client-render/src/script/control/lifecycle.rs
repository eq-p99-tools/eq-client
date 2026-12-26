//! Direct control exposes list identities and transition evidence only.
use crate::{login::Screen, online::OnlineState};
use eq_client_core::{
    camp::{CampOutcome, CampTo},
    deletion::Scope,
};
use serde_json::{Value, json};

#[derive(Clone, PartialEq, Eq)]
pub(super) struct List {
    scope: Scope,
    choices: Vec<(u8, String)>,
}

impl List {
    pub(super) fn current(online: &OnlineState) -> Option<Self> {
        let world = online.world();
        let selection = online.selection.as_ref()?;
        let list = world.characters()?;
        if !online.enabled
            || world.ended()
            || world.session_id().is_some()
            || world.player().is_some()
            || selection.scope() != list.scope()
            || selection.held
            || selection.entering()
            || online.deletion.blocked()
            || list.characters.len() > 16
            || list.characters.len() != selection.entries.len()
        {
            return None;
        }
        let mut choices: Vec<(u8, String)> = Vec::new();
        for entry in &list.characters {
            if entry.name.is_empty()
                || entry.name.len() > 63
                || entry.name.chars().any(char::is_control)
                || selection.entry(entry.slot)?.name != entry.name
                || choices.iter().any(|(slot, name)| {
                    *slot == entry.slot || name.eq_ignore_ascii_case(&entry.name)
                })
            {
                return None;
            }
            choices.push((entry.slot, entry.name.clone()));
        }
        Some(Self {
            scope: list.scope(),
            choices,
        })
    }

    pub(super) fn resolve(&self, id: u64, slot: u8) -> Option<String> {
        if self.scope.selection_id != id {
            return None;
        }
        self.choices
            .iter()
            .find(|(s, _)| *s == slot)
            .map(|(_, name)| name.clone())
    }

    fn json(&self) -> Value {
        let choices = self
            .choices
            .iter()
            .map(|(slot, name)| json!({"slot":slot,"name":name}))
            .collect::<Vec<_>>();
        json!({"id":self.scope.selection_id,"choices":choices})
    }
}

pub(super) fn snapshot(online: &OnlineState, screen: Option<Screen>, list: Option<&List>) -> Value {
    let world = online.world();
    let phase = if world.ended() {
        "disconnected"
    } else if world.camp().is_some() {
        "camping"
    } else if online.in_world() && online.script_world().is_some() {
        "world"
    } else if list.is_some() {
        "characters"
    } else if online
        .selection
        .as_ref()
        .is_some_and(crate::character_select::Selection::entering)
    {
        "entering"
    } else {
        match screen {
            Some(Screen::Login) => "login",
            Some(Screen::Servers) => "servers",
            _ => "unavailable",
        }
    };
    let camp = world.camp_completion().map(|completion| {
        json!({
            "admission_id":completion.admission_id,
            "destination":match completion.destination {
                CampTo::CharacterSelect=>"character_select",
                CampTo::Desktop=>"desktop",
            },
            "evidence":match completion.outcome {
                CampOutcome::LogoutReply=>"logout_reply",
                CampOutcome::LocalDeadline=>"local_deadline_without_reply",
                CampOutcome::ServerClosedWithoutReply=>"server_closed_without_reply",
            },
        })
    });
    json!({"version":1,"host":"graphical","phase":phase,"connection_revision":online.connection_revision,
        "capabilities":eq_client_script::control::protocol::DIRECT_ACTIONS,"selection":list.map(List::json),"camp":camp})
}
