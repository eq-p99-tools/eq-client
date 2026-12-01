//! `/location` (`/loc`) and `/time`, which the client answers itself, as the official
//! client does: where the player stands, in the installed string 13177, and
//! the time in Norrath and on Earth, in 6706 and 12389, or a zone's line in
//! place of the time where the installed client gives one. The Titanium
//! client answers `/time` in 6706 and 12389 (from the program); the Mac
//! client builds its Norrath line from a format of its own, which this
//! client doesn't copy, so 6706 stands in there. That `/loc` is worded so is
//! inferred from what 13177 says; this client's words stand in without the
//! strings. `/charinfo` says where the player is bound (checklist 6.524):
//! its handler (0x46f6ec) is unread, so its line is this client's (pending
//! R49-6m), and the bind is the profile's, so one that lands mid-session
//! shows from the next zone-in (inferred).
//!
//! `/guildstatus` is answered here too (checklist 6.575, read R49-6k): the
//! Titanium program answers it itself and sends nothing, of the player a
//! typed name finds or else the target, in strings 12256 to 12260 by rank,
//! and of a player in no guild in words of its own, for which this client's
//! own words stand. A string the installation lacks gives no line. The Mac
//! client's own answer wasn't read, so there it is refused for now.
//!
//! `/played` too (checklist 6.490b, read R49-8 a): the Titanium program
//! answers from three profile fields, in line 0xe24 the account's entitled
//! time in years (its days × 1/365, one decimal), in 0x32a8 when the
//! character was made, and in 0x32af its played time in days, hours and
//! minutes. It adds a minute each minute after the profile itself
//! (0x422526), and so does this client. The creation time is shown as the
//! program's `%#c` shows it in the C locale (inferred); the Mac client's
//! `/played` wasn't read, so there it is refused for now.
use super::chat::{ChatState, Said};
use super::hud::messages::Messages;
use bevy::prelude::*;
use eq_client_assets::ui::InstalledClient;
use eq_client_core::{whereabouts, world::ClientWorld};

/// Which the player asked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Asked {
    /// `/loc`: where the player stands.
    Location,
    /// `/time`: the time in Norrath and on Earth.
    Time,
    /// `/charinfo`: where the player is bound.
    CharInfo,
    /// `/guildstatus [name]`: a player's guild and rank in it, the named
    /// player's or else the target's.
    GuildStatus(Option<String>),
    /// `/played`: the account's entitled time and the character's age and
    /// played time.
    Played,
}

/// Whether `/guildstatus` is offered: read R49-6k says the official client
/// answers it itself, and in which strings (checklist 6.575).
const GUILD_STATUS_READ: bool = true;

impl Asked {
    /// What a typed line asks, if it is `/location` or `/time`, spelled out.
    pub(crate) fn typed(input: &str) -> Option<Self> {
        Self::typed_when(input, GUILD_STATUS_READ)
    }

    /// As [`Self::typed`], with `/guildstatus` taken only when offered.
    fn typed_when(input: &str, guild_status: bool) -> Option<Self> {
        let name = input.strip_prefix('/')?.trim();
        if name.eq_ignore_ascii_case("location") {
            Some(Self::Location)
        } else if name.eq_ignore_ascii_case("time") {
            Some(Self::Time)
        } else if name
            .split_whitespace()
            .next()
            .is_some_and(|command| command.eq_ignore_ascii_case("played"))
        {
            // The program reads no words after it.
            Some(Self::Played)
        } else if name
            .split_whitespace()
            .next()
            .is_some_and(|name| name.eq_ignore_ascii_case("charinfo"))
        {
            // No words are read (R49-6m, 0x46f6ec).
            Some(Self::CharInfo)
        } else {
            // The program takes the first word after the command as a name.
            let mut words = name.split_whitespace();
            let command = words.next()?;
            (guild_status && command.eq_ignore_ascii_case("guildstatus"))
                .then(|| Self::GuildStatus(words.next().map(str::to_owned)))
        }
    }
}

/// Whether the installed client's own answer to `/played` has been read
/// from its program, so it can be given as it gives it; one arm for each
/// generation, so a new one is decided here.
const fn read_played(installed: InstalledClient) -> bool {
    match installed {
        InstalledClient::Titanium => true,
        InstalledClient::EqMac | InstalledClient::Rof2 => false,
    }
}

/// Whether the installed client's own `/guildstatus` answer has been read:
/// Titanium's (R49-6k) and the Mac-era program's (read 6.575m, 0x4f4bb1).
const fn read_guild_status(installed: InstalledClient) -> bool {
    match installed {
        InstalledClient::Titanium | InstalledClient::EqMac => true,
        InstalledClient::Rof2 => false,
    }
}

/// The lines that answer what the player asked, the time as the installed
/// client tells it; a refusal before they are in the world.
fn answer(
    asked: Asked,
    world: &ClientWorld,
    earth: jiff::civil::DateTime,
    messages: &Messages,
    installed: InstalledClient,
    now: std::time::Instant,
) -> Result<Vec<Said>, String> {
    let player = world.player().ok_or("Enter the world first")?;
    let clock = installed.clock();
    Ok(match asked {
        Asked::CharInfo => vec![bound_in(world, messages)],
        Asked::GuildStatus(_) if !read_guild_status(installed) => {
            return Err("/guildstatus on this client waits for its program read".to_owned());
        }
        Asked::GuildStatus(named) => guild_status(world, named.as_deref(), messages)
            .into_iter()
            .collect(),
        Asked::Played if !read_played(installed) => {
            return Err("/played on the Mac client waits for its program read".to_owned());
        }
        Asked::Played => {
            let (time, at) = world.played().ok_or("Your played time is not known yet")?;
            played(
                time,
                now.saturating_duration_since(at),
                &jiff::tz::TimeZone::system(),
                messages,
            )
        }
        Asked::Location => {
            let numbers = whereabouts::location(player.position);
            let fallback = format!("You stand at {}.", numbers.join(", "));
            vec![messages.said_or(13177, &numbers, &fallback)]
        }
        Asked::Time => {
            if let Some(string) =
                eq_client_core::zones::number(world.zone()).and_then(|zone| clock.timeless(zone))
            {
                return Ok(vec![
                    messages.said_text(string, "The time can't be told here."),
                ]);
            }
            let norrath = world.game_time(now).map_or_else(
                || Said::own("The time in Norrath is not known yet."),
                |time| {
                    let shown = clock.shown_hour(time.hour);
                    let style = whereabouts::DateStyle {
                        ordinal_day: clock.ordinal_days,
                        weekday: clock.weekdays,
                    };
                    let time = whereabouts::norrath(time, shown, style);
                    let fallback = format!("In Norrath it is {time}.");
                    messages.said_or(6706, std::slice::from_ref(&time), &fallback)
                },
            );
            let earth = whereabouts::earth(earth);
            let fallback = format!("On Earth it is {earth}.");
            vec![
                norrath,
                messages.said_or(12389, std::slice::from_ref(&earth), &fallback),
            ]
        }
    })
}

/// Where the player is bound: on Titanium in the program's line 0x32a7,
/// elsewhere in this client's words. The zone is named by its long name,
/// its short name where the list has no long one, and its number where it
/// has neither.
fn bound_in(world: &ClientWorld, messages: &Messages) -> Said {
    let Some(zone) = world.bound_in() else {
        return Said::own("Your bind point is not known yet.");
    };
    let short = eq_client_core::zones::short_name(u32::from(zone));
    let name = short.map_or_else(
        || format!("an unknown zone ({zone})"),
        |short| {
            eq_client_core::zones::long_name(short)
                .unwrap_or(short)
                .to_owned()
        },
    );
    let fallback = format!("Your bind point is in {name}.");
    // The Titanium program's line names the primary bind's zone, colour
    // 0x111 (read R49-6m, 0x46f6ec). That it also follows a bind effect
    // landing, without a new profile, is a follow-up.
    if super::slash::reads_r49_6(world.generation()) {
        messages
            .said_or(BOUND_IN, std::slice::from_ref(&name), &fallback)
            .typed(0x111)
    } else {
        Said::own(fallback)
    }
}

/// `/charinfo`'s line, with the bind zone's name (read R49-6m).
const BOUND_IN: u32 = 0x32a7;

/// The program's guild status line (read R49-6k, 0x466970), in the
/// installed client's words: 12256 to 12258 by rank with the name and the
/// guild, 12259 with the name alone for any other rank, and 12260 for no
/// player. None where the installation lacks the string or the client
/// can't tell yet. A player in no guild gets this client's own words, as
/// the program's are its own and not in the strings.
///
/// The Mac-era program (read 6.575m, 0x52f36b) says the same string ids,
/// colour 0x111, except that 12259 (0x2fe3) takes the guild as well; who
/// it answers for is in [`ClientWorld::guild_status`].
fn guild_status(world: &ClientWorld, named: Option<&str>, messages: &Messages) -> Option<Said> {
    use eq_client_core::world::GuildStatus;
    let (id, arguments) = match world.guild_status(named)? {
        GuildStatus::NoPlayer => (12260, Vec::new()),
        GuildStatus::NoGuild { name } => {
            // Our words, so the name as players see it (an NPC's on Mac).
            let name = eq_client_core::entities::display_name(&name);
            return Some(Said::own(format!("{name} is not in a guild.")).typed(GUILD_STATUS_TYPE));
        }
        GuildStatus::Ranked { name, guild } => match world.generation() {
            eq_client_core::GameDialect::EqMac => (12259, vec![name, guild]),
            // RoF2's line is Titanium's, inferred (6.489).
            eq_client_core::GameDialect::Titanium | eq_client_core::GameDialect::Rof2 => {
                (12259, vec![name])
            }
        },
        GuildStatus::Member { name, guild } => (12256, vec![name, guild]),
        GuildStatus::Officer { name, guild } => (12257, vec![name, guild]),
        GuildStatus::Leader { name, guild } => (12258, vec![name, guild]),
    };
    messages
        .formatted(id, &arguments)
        .map(|line| Said::official(line).typed(GUILD_STATUS_TYPE))
}

/// The program's three `/played` lines (read R49-8 a), `elapsed` after
/// the profile that gave `time`, with the creation time in `zone`.
fn played(
    time: eq_client_core::played::PlayedTime,
    elapsed: std::time::Duration,
    zone: &jiff::tz::TimeZone,
    messages: &Messages,
) -> Vec<Said> {
    // The program's 1/365 ([0x6471c8]), shown "%.1f".
    let years = format!("{:.1}", f64::from(time.entitled_days) * 0.002_739_726_1);
    let made = jiff::Timestamp::from_second(i64::from(time.created)).map_or_else(
        |_| time.created.to_string(),
        |made| {
            made.to_zoned(zone.clone())
                .strftime("%A, %B %-d, %Y, %H:%M:%S")
                .to_string()
        },
    );
    // One played minute per minute since the profile, as the tick adds.
    let minutes = u64::from(time.played_minutes) + elapsed.as_secs() / 60;
    let (days, hours, minutes) = (minutes / 1440, minutes % 1440 / 60, minutes % 60);
    let spent = [days, hours, minutes].map(|part| part.to_string());
    vec![
        messages.said_or(
            0xe24,
            std::slice::from_ref(&years),
            &format!("This account has {years} years of entitled time."),
        ),
        messages.said_or(
            0x32a8,
            std::slice::from_ref(&made),
            &format!("This character was made {made}."),
        ),
        messages.said_or(
            0x32af,
            &spent,
            &format!(
                "You have played {} days, {} hours and {} minutes.",
                spent[0], spent[1], spent[2]
            ),
        ),
    ]
}

/// The message type the program gives every guild status line (0x111).
const GUILD_STATUS_TYPE: u32 = 0x111;

/// Answers a `/loc`, `/time`, `/charinfo`, `/guildstatus` or `/played` the
/// chat noted,
/// in the chat.
#[allow(clippy::needless_pass_by_value)] // Bevy system parameters are value wrappers.
pub(super) fn answers(
    mut chat: ResMut<ChatState>,
    online: Res<super::online::OnlineState>,
    messages: Option<Res<Messages>>,
    settings: Res<crate::ViewerSettings>,
    real: crate::real_clock::RealClock,
) {
    let Some(asked) = chat.asked.take() else {
        return;
    };
    let empty = Messages::default();
    let messages = messages.as_deref().unwrap_or(&empty);
    let now = jiff::Zoned::now().datetime();
    match answer(
        asked,
        online.world(),
        now,
        messages,
        settings.0.installed_client,
        real.now(),
    ) {
        Ok(lines) => {
            for line in lines {
                chat.history.push(super::chat::system_line(line));
            }
        }
        Err(refusal) => chat.history.push(super::chat::system_line(refusal)),
    }
}

/// Registers the answers to `/loc`, `/time`, `/charinfo`, `/guildstatus` and
/// `/played`.
pub(crate) struct WhereaboutsPlugin;

impl Plugin for WhereaboutsPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(Update, answers.in_set(crate::Slot::Answers));
    }
}

#[cfg(test)]
mod tests;
