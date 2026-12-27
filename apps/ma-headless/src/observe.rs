//! Windowless control has no native player input source.
use eq_client_core::{
    WorldUpdate,
    chat::{ChatLine, Source, Spoken, spoken},
    tongues::Heard,
    world::ClientWorld,
};
use serde_json::Value;

pub(crate) use eq_client_script::control::play::{empty_cursor, target};

/// Match the graphical session's channel and language metadata. String-table
/// lines need presentation data and are not literal player speech.
pub(crate) fn chat(event: eq_network::chat::ChatEvent) -> Option<WorldUpdate> {
    if event.string_id.is_some() {
        return None;
    }
    let channel = match spoken(event.speak_mode, event.language, event.sender.as_deref()) {
        Some(Spoken::String(_)) => return None,
        Some(Spoken::Channel(channel)) => channel,
        None => event.channel_name,
    };
    let tongue = event.channel.and_then(|channel| {
        let (language, skill) = event.language.zip(event.language_skill)?;
        Some(Heard {
            language,
            skill,
            channel,
            named: false,
        })
    });
    Some(WorldUpdate::Chat(ChatLine {
        channel,
        sender: event.sender,
        target: event.target,
        message: event.message.filter(|message| !message.text.is_empty())?,
        source: Source::Server,
        message_type: event.message_type,
        tongue,
    }))
}

pub(crate) fn snapshot(
    world: &ClientWorld,
    connection: u64,
    actors: &mut Vec<(u16, u64)>,
) -> Value {
    let mut value = eq_client_script::control::observe::snapshot(world, connection, actors);
    if !value.is_null() {
        value["player_input_revision"] = 0.into();
        value["player_active"] = false.into();
    }
    value
}
