//! Convert SDK chat to the same world updates consumed by the graphical host.
use eq_client_core::{
    WorldUpdate,
    chat::{ChatLine, Source, Spoken, spoken},
    tongues::Heard,
};

/// Match the graphical session's channel and language metadata. String-table
/// lines need presentation data and are not literal player speech.
pub(crate) fn chat(event: eq_network::chat::ChatEvent) -> Option<WorldUpdate> {
    if let Some(string_id) = event.string_id {
        return Some(WorldUpdate::ServerMessage {
            string_id,
            arguments: event
                .arguments
                .unwrap_or_default()
                .into_iter()
                .map(Into::into)
                .collect(),
            message_type: event.message_type,
        });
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
