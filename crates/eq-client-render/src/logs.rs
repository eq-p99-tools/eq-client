//! The chat, logged as the official client logs it, for parsers and timers
//! that read its logs: on unless the character's options or else the
//! installation's `eqclient.ini` turn it off, `/log` turns it on and off and
//! the character's options keep that, and each line goes to
//! `Logs\eqlog_<character>_<server>.txt` in the installation.
use crate::chat::commands::{Handled, Line};
use bevy::prelude::*;
use eq_client_core::logs;
use eq_client_state::{ask, asks::Asks};
use std::{
    io::Write as _,
    time::{Duration, Instant},
};

mod diagnostic;
mod jsonl;
pub(crate) use diagnostic::trace_lines;

/// The file the chat goes to, and how far it has gone.
#[derive(Resource)]
pub(crate) struct ChatLog {
    plain: Output,
    json: Option<jsonl::Log>,
}

impl FromWorld for ChatLog {
    fn from_world(world: &mut World) -> Self {
        world
            .get_resource_or_init::<crate::chat::ChatState>()
            .history
            .start_log();
        Self {
            plain: Output::default(),
            json: world
                .get_resource::<crate::ViewerSettings>()
                .and_then(|settings| settings.0.eq_directory.as_deref())
                .and_then(jsonl::Log::open),
        }
    }
}

impl ChatLog {
    /// Bind typed details to the exact visible line. Formatting, filters
    /// and whether a notice gets a line are still the chat owner's job.
    pub(super) fn remember(
        &mut self,
        history: &eq_client_core::chat::ChatHistory,
        notice: &eq_client_core::world::Notice,
        damage: &[eq_client_core::combat::Damage],
    ) {
        let id = history.revision();
        if let Some(log) = &mut self.json
            && let Some(line) = history.line(id)
        {
            log.remember(id, notice, line, damage);
        }
    }
}

/// Turns logging on or off for a `/log`, saying so as the official client
/// does, and writes each new chat line to the character's log.
pub(crate) fn write(
    real: crate::real_clock::RealClock,
    (settings, messages): (
        Res<crate::ViewerSettings>,
        Option<Res<crate::hud::messages::Messages>>,
    ),
    online: Res<crate::online::OnlineState>,
    (mut chat, mut asks): (ResMut<crate::chat::ChatState>, ResMut<Asks>),
    (mut log, mut options): (ResMut<ChatLog>, ResMut<crate::options::OptionsState>),
) {
    let mut writes = options.options.log;
    if asks.take::<Toggle>().is_some() {
        let on = !options.options.log;
        options.options.log = on;
        let (id, fallback) = if on {
            (logs::LOGGING_ON, logs::LOGGING_ON_TEXT)
        } else {
            (logs::LOGGING_OFF, logs::LOGGING_OFF_TEXT)
        };
        let words = messages.as_deref().map_or_else(
            || fallback.to_owned(),
            |messages| messages.text(id, fallback),
        );
        // The official client writes these lines itself, so the log takes
        // them even in this client's words, where the installation lacks
        // the string.
        chat.history
            .push(crate::chat::system_line(crate::chat::Said::official(words)));
        // The official client writes its *OFF* line before it stops, as it
        // writes its *ON* line as it starts.
        writes = true;
    }
    let at = real.now();
    if chat.history.log_pending() {
        let destination = if writes {
            settings.0.eq_directory.as_deref()
        } else {
            None
        };
        log.collect(
            &mut chat.history,
            destination,
            &online,
            messages.as_deref(),
            at,
        );
    }
    log.plain.retry(at);
    if let Some(json) = &mut log.json {
        json.retry(at);
    }
}

impl ChatLog {
    fn collect(
        &mut self,
        history: &mut eq_client_core::chat::ChatHistory,
        directory: Option<&std::path::Path>,
        online: &crate::online::OnlineState,
        messages: Option<&crate::hud::messages::Messages>,
        at: Instant,
    ) {
        let mut structured = self.json.as_mut().map(jsonl::Log::batch);
        // Lines before admission or while logging is off are passed over,
        // including their typed fields and any that have already scrolled out.
        let (Some(directory), Some(player), Some(server)) = (
            directory,
            online.world().player(),
            online.world().world_name(),
        ) else {
            history.drain_log(|_, _| {});
            return;
        };
        let now = jiff::Zoned::now();
        let context = jsonl::Context {
            world: online.world(),
            connection: online.connection_revision,
            server,
            player: &player.name,
            time: now.timestamp(),
        };
        let mut text = String::new();
        // A line in this client's own words is never the official client's,
        // so the log leaves it out (`logs::words`).
        history.drain_log(|id, line| {
            let placed = |heard| crate::languages::tongue_place(messages, heard);
            if let Some(words) = logs::words(line, &player.name, &placed) {
                text.push_str(&logs::line(now.datetime(), &read(words, messages)));
            }
            if let Some(batch) = &mut structured {
                batch.add(&context, id, line);
            }
        });
        let name = logs::file_name(&player.name, server);
        if let Some(batch) = structured {
            batch.append(directory, &name, at);
        }
        self.plain.append(directory, name.into(), &text, at);
    }
}

/// Retry unopened data only, always at the original path. Never keep a
/// handle between batches: Windows readers need the writer to close.
#[derive(Default)]
struct Output {
    pending: std::collections::BTreeMap<std::path::PathBuf, Pending>,
}

struct Pending {
    batches: std::collections::VecDeque<String>,
    bytes: usize,
    retry_at: Instant,
}

impl Pending {
    fn keep(&mut self, text: &str, path: &std::path::Path) {
        if text.len() > Output::RETRY_BYTES {
            warn!("Chat log batch too large to retry: {}", path.display());
            return;
        }
        let room = Output::RETRY_BYTES - text.len();
        if self.bytes > room {
            warn!(
                "Chat log retry buffer full, dropping oldest batches: {}",
                path.display()
            );
            while self.bytes > room {
                self.bytes -= self.batches.pop_front().expect("counted batch").len();
            }
        }
        self.batches.push_back(text.to_owned());
        self.bytes += text.len();
    }
}

impl Output {
    const RETRY_BYTES: usize = 64 * 1024;
    const INTERVAL: Duration = Duration::from_secs(1);

    fn append(
        &mut self,
        directory: &std::path::Path,
        name: std::path::PathBuf,
        text: &str,
        now: Instant,
    ) {
        if text.is_empty() {
            return;
        }
        let path = directory.join("Logs").join(name);
        let waiting = self.pending.remove(&path);
        if let Err(error) = Self::send(&path, waiting.as_ref(), text) {
            let retry_at = now + Self::INTERVAL;
            let mut held = waiting.unwrap_or_else(|| {
                warn!("Could not open the chat log {}: {error}", path.display());
                Pending {
                    batches: default(),
                    bytes: 0,
                    retry_at,
                }
            });
            held.keep(text, &path);
            if held.bytes > 0 {
                held.retry_at = retry_at;
                self.pending.insert(path, held);
            }
        }
    }

    fn retry(&mut self, now: Instant) {
        self.pending.retain(|path, waiting| {
            if now < waiting.retry_at {
                return true;
            }
            waiting.retry_at = now + Self::INTERVAL;
            Self::send(path, Some(waiting), "").is_err()
        });
    }

    // Only an open failure can return Err. A write failure may leave
    // a prefix in the file, so replaying it could duplicate records.
    fn send(path: &std::path::Path, waiting: Option<&Pending>, text: &str) -> std::io::Result<()> {
        std::fs::create_dir_all(path.parent().expect("log folder"))?;
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)?;
        let write = |file: &mut std::fs::File| {
            if let Some(held) = waiting {
                for batch in &held.batches {
                    file.write_all(batch.as_bytes())?;
                }
            }
            file.write_all(text.as_bytes())
        };
        if let Err(error) = write(&mut file) {
            warn!("Could not write the chat log {}: {error}", path.display());
        }
        Ok(())
    }
}

/// A log line's words: the installed client's string where the line has
/// one and the installation has the table, and this client's words
/// otherwise.
fn read(words: logs::Words, messages: Option<&crate::hud::messages::Messages>) -> String {
    match (words.string_id, messages) {
        (Some(id), Some(messages)) => messages.official(id, &words.arguments, &words.text),
        _ => words.text,
    }
}

/// A chat line as the chat window shows it: in the words its log writes,
/// without the time, with its item links moved to where its message lands
/// in those words. A line in this client's own words, which the log leaves
/// out, shows as it reads.
pub(crate) fn shown(
    line: &eq_client_core::chat::ChatLine,
    player: &str,
    messages: Option<&crate::hud::messages::Messages>,
) -> eq_client_core::chat::Message {
    // The words are read with a mark in the message's place, so its links
    // can follow it wherever the installed string puts it.
    const MARK: &str = "\u{1}";
    let mut marked = line.clone();
    MARK.clone_into(&mut marked.message.text);
    marked.message.item_links.clear();
    let mut message = line.message.clone();
    let placed = |heard| crate::languages::tongue_place(messages, heard);
    let Some(words) = logs::words(&marked, player, &placed) else {
        return message;
    };
    let words = read(words, messages);
    if let Some((before, after)) = words.split_once(MARK) {
        message.text = format!("{before}{}{after}", line.message.text);
        for link in &mut message.item_links {
            link.text_start += before.len();
            link.text_end += before.len();
        }
    } else {
        // A string that leaves the message out leaves its links out too.
        message.text = words;
        message.item_links.clear();
    }
    message
}

/// A `/log`, waiting to turn the chat log on or off.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Toggle;
ask!(Toggle, Replaces, Taken, AnyWorld);

/// `/log`.
pub(crate) fn command_line(line: &mut Line) -> Option<Handled> {
    line.text
        .eq_ignore_ascii_case("/log")
        .then(|| line.ask(Toggle))
}

/// Registers the chat log and the trace lines, after the buff windows and
/// before the outbox and the inventory's refusals in the frame's
/// presentation.
pub(crate) struct LogsPlugin;

impl Plugin for LogsPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(
            Update,
            (write, trace_lines)
                .chain()
                .after(crate::buffs::hover)
                .after(crate::buffs::skinned_details)
                .after(crate::buffs::short_window)
                .after(crate::buffs::cancel)
                .before(crate::chat::refusals::show)
                .before(crate::inventory::say_refusals)
                .in_set(crate::Stage::Present),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::online::{OnlineState, testing};

    #[test]
    fn speech_reads_by_the_installed_string() {
        let messages = crate::hud::messages::Messages::parse(
            "EQST0002
0 1
1410 %1 speaks%2: %3
",
        );
        let words = || logs::Words {
            string_id: Some(1410),
            arguments: vec!["Examplar".into(), String::new(), "Hail".into()],
            text: "Examplar (say): Hail".into(),
        };
        assert_eq!(read(words(), Some(&messages)), "Examplar speaks: Hail");
        assert_eq!(read(words(), None), "Examplar (say): Hail");
        // A string the table lacks falls back to this client's words.
        let missing = logs::Words {
            string_id: Some(1416),
            ..words()
        };
        assert_eq!(read(missing, Some(&messages)), "Examplar (say): Hail");
    }

    #[test]
    fn raid_speech_keeps_the_empty_tongues_place() {
        use eq_client_core::chat::{ChannelName, ChatLine, Message, Source};
        let messages = crate::hud::messages::Messages::parse(
            "EQST0002
0 2
5109 Mine, '%1'
5112 %1 raid, %2 '%3'
",
        );
        let line = |sender: &str| ChatLine {
            channel: ChannelName::Raid,
            message_type: None,
            tongue: None,
            sender: Some(sender.into()),
            target: None,
            message: Message {
                message: None,
                message_hex: None,
                text: "go".into(),
                item_links: Vec::new(),
            },
            source: Source::Server,
        };
        // Another's line leaves the tongue's place empty, so two spaces stay
        // before the quote, as the installed string has them.
        assert_eq!(
            shown(&line("Examplar"), "Tester", Some(&messages)).text,
            "Examplar raid,  'go'"
        );
        // The player's own line, which the session records as the others
        // hear it.
        assert_eq!(
            shown(&line("Tester"), "Tester", Some(&messages)).text,
            "Mine, 'go'"
        );
    }

    #[test]
    fn the_chat_shows_a_line_in_its_logs_words_with_its_links() {
        use eq_client_core::chat::{ChannelName, ChatLine, Message, Source};
        let messages = crate::hud::messages::Messages::parse(
            "EQST0002
0 1
1410 %1 speaks%2: %3
",
        );
        let dagger = eq_client_core::ItemLink {
            body: "synthetic".into(),
            text: "Rusty Dagger".into(),
            item_id: 7,
            start: 0,
            end: 0,
            text_start: 4,
            text_end: 16,
        };
        let line = |channel, sender: Option<&str>, source| ChatLine {
            channel,
            message_type: None,
            tongue: None,
            sender: sender.map(str::to_owned),
            target: None,
            message: Message {
                message: None,
                message_hex: None,
                text: "WTS Rusty Dagger".into(),
                item_links: vec![dagger.clone()],
            },
            source,
        };
        // The link's words, wherever the line's words put them.
        let linked = |message: &Message| {
            let [only] = &message.item_links[..] else {
                panic!("one link");
            };
            message.text[only.text_start..only.text_end].to_owned()
        };
        let say = line(ChannelName::Say, Some("Examplar"), Source::Server);
        let heard = shown(&say, "Other", Some(&messages));
        assert_eq!(heard.text, "Examplar speaks: WTS Rusty Dagger");
        assert_eq!(linked(&heard), "Rusty Dagger");
        // Without the table, the line is in this client's words.
        let fallback = shown(&say, "Other", None);
        assert_eq!(fallback.text, "Examplar (say): WTS Rusty Dagger");
        assert_eq!(linked(&fallback), "Rusty Dagger");
        // The game's lines and this client's own read as they are.
        for source in [Source::Server, Source::Client] {
            let system = shown(
                &line(ChannelName::System, None, source),
                "Other",
                Some(&messages),
            );
            assert_eq!(system.text, "WTS Rusty Dagger");
            assert_eq!(linked(&system), "Rusty Dagger");
        }
    }

    #[test]
    fn jsonl_is_opt_in_and_respects_channels_and_the_log_switch() {
        use eq_client_core::chat::{ChannelName, Source};
        let directory = scratch();
        let folder = directory.join("Logs");
        std::fs::create_dir(&folder).unwrap();
        let file = folder.join("eqlog_Examplar_ExampleWorld.jsonl");
        let mut app = logging_app(&directory);
        let push = |app: &mut App, channel, text: &str| {
            let mut line = crate::chat::system_line(crate::chat::Said::official(text));
            line.channel = channel;
            line.source = Source::Server;
            line.sender = Some("Tinker".into());
            app.world_mut()
                .resource_mut::<crate::chat::ChatState>()
                .history
                .push(line);
            app.update();
        };
        push(&mut app, ChannelName::Say, "Before");
        assert!(!file.exists());
        drop(app);
        let config = folder.join("eqlog.json");
        std::fs::write(&config, r#"{"enabled":true,"say":false}"#).unwrap();
        let mut app = logging_app(&directory);
        push(&mut app, ChannelName::Say, "Text only");
        push(&mut app, ChannelName::System, "Other");
        assert!(!file.exists());
        let words = "Hail, \"Éowyn\"\nsecond line";
        push(&mut app, ChannelName::Group, words);
        crate::chat::commands::testing::ask(&mut app, super::Toggle);
        app.update();
        push(&mut app, ChannelName::Group, "Off");
        crate::chat::commands::testing::ask(&mut app, super::Toggle);
        app.update();
        push(&mut app, ChannelName::Group, "Back");
        drop(app);
        let rows = json_lines(&file);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["text"], words);
        assert_eq!(rows[0]["channel_name"], "group");
        assert_eq!(rows[0]["sender"], "Tinker");
        assert_eq!(rows[0]["character"], "Examplar");
        assert_eq!(rows[0]["server"], "ExampleWorld");
        assert_eq!(rows[1]["text"], "Back");
        let text = std::fs::read_to_string(file.with_extension("txt")).unwrap();
        assert!(text.contains("Before") && text.contains("Text only"));
        assert!(!text.contains("Off"));
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn bad_json_settings_and_an_unwritable_json_log_leave_text_logging_alone() {
        let directory = scratch();
        let folder = directory.join("Logs");
        std::fs::create_dir(&folder).unwrap();
        let file = folder.join("eqlog_Examplar_ExampleWorld.jsonl");
        let config = folder.join("eqlog.json");
        let run = |settings, text| {
            std::fs::write(&config, settings).unwrap();
            let mut app = logging_app(&directory);
            app.world_mut()
                .resource_mut::<crate::chat::ChatState>()
                .history
                .push(crate::chat::system_line(crate::chat::Said::official(text)));
            app.update();
        };
        run(
            r#"{"enabled":true,"system":true,"typo":true}"#,
            "Bad config",
        );
        assert!(!file.exists());
        let settings = r#"{"enabled":true,"system":true}"#;
        std::fs::create_dir(&file).unwrap();
        run(settings, "Blocked file");
        std::fs::remove_dir(&file).unwrap();
        run(settings, "First");
        run(settings, "Second");
        let rows = json_lines(&file);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["schema"], 1);
        assert_eq!(rows[0]["text"], "First");
        assert_eq!(rows[1]["text"], "Second");
        let text = std::fs::read_to_string(file.with_extension("txt")).unwrap();
        for expected in ["Bad config", "Blocked file", "First", "Second"] {
            assert!(text.contains(expected), "{text}");
        }
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn jsonl_keeps_npc_speech_item_links_and_hits_without_parsing_the_display() {
        use bevy::mesh::skinning::SkinnedMeshInverseBindposes;
        use eq_client_core::{
            WorldEvent, WorldUpdate,
            chat::{ItemLink, NPC_SAY, RichText},
            combat::{Damage, DamageOutcome},
        };
        let directory = scratch();
        let folder = directory.join("Logs");
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(
            folder.join("eqlog.json"),
            r#"{"enabled":true,"npc":true,"combat":true,"system":true}"#,
        )
        .unwrap();
        let mut app = logging_app(&directory);
        let (send, recv) = std::sync::mpsc::channel();
        app.insert_resource(crate::online::Updates(std::sync::Mutex::new(Some(recv))))
            .insert_resource(crate::hud::messages::Messages::parse(
                "EQST0002\n0 3\n1032 [%2] / %1\n12162 Impact\n5555 Other\n",
            ))
            .init_resource::<Assets<Mesh>>()
            .init_resource::<Assets<SkinnedMeshInverseBindposes>>()
            .init_resource::<Assets<StandardMaterial>>()
            .add_systems(Update, crate::online::receive.before(write));
        let mut words = RichText::from("See Rusty Dagger");
        words.item_links.push(ItemLink {
            body: "synthetic".into(),
            text: "Rusty Dagger".into(),
            item_id: 7,
            start: 4,
            end: 27,
            text_start: 4,
            text_end: 16,
        });
        send.send(WorldUpdate::ServerMessage {
            string_id: NPC_SAY,
            arguments: vec!["Guard O'Neil".into(), words],
            message_type: None,
        })
        .unwrap();
        send.send(WorldUpdate::Game(WorldEvent::Damage(Damage {
            source_id: 7,
            target_id: 7,
            kind: 1,
            outcome: DamageOutcome::Hit(33),
            spell_id: None,
            push: None,
        })))
        .unwrap();
        // The loot switch is off. A hidden category must not leak through system.
        for kind in [286, 273] {
            send.send(WorldUpdate::ServerMessage {
                string_id: 5555,
                arguments: vec![],
                message_type: Some(kind),
            })
            .unwrap();
        }
        app.update();
        app.update();
        drop(app);
        let rows = json_lines(&folder.join("eqlog_Examplar_ExampleWorld.jsonl"));
        assert_eq!(rows.len(), 3, "{rows:?}");
        assert_eq!(rows[0]["sender"], "Guard O'Neil");
        assert_eq!(rows[0]["event"], "npc_say");
        assert_eq!(rows[0]["speech"]["text"], "See Rusty Dagger");
        assert_eq!(rows[0]["arguments"][1]["item_links"][0]["item_id"], 7);
        assert_eq!(rows[1]["category"], "combat");
        assert_eq!(rows[1]["outcome"], "hit");
        assert_eq!(rows[1]["amount"], 33);
        assert_eq!(rows[1]["target_id"], 7);
        assert_eq!(rows[2]["message_type"], 273);
        assert_eq!(rows[2]["string_id"], 5555);
        assert!(
            rows[0]["timestamp"]
                .as_str()
                .unwrap()
                .parse::<jiff::Timestamp>()
                .is_ok()
        );
        assert!(rows[0]["session_id"].is_string());
        std::fs::remove_dir_all(directory).unwrap();
    }

    fn json_lines(path: &std::path::Path) -> Vec<serde_json::Value> {
        std::fs::read_to_string(path)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    #[test]
    fn both_logs_follow_their_names_after_a_move_trim_or_deletion() {
        use std::fs;
        let directory = scratch();
        let folder = directory.join("Logs");
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("eqlog.json"), r#"{"enabled":true}"#).unwrap();
        let text = folder.join("eqlog_Examplar_ExampleWorld.txt");
        let json = text.with_extension("jsonl");
        let mut app = logging_app(&directory);
        let mut send = |words: &[&str]| {
            for &word in words {
                let mut line = crate::chat::system_line(crate::chat::Said::official(word));
                line.channel = eq_client_core::chat::ChannelName::Group;
                line.source = eq_client_core::chat::Source::Server;
                line.sender = Some("Tinker".into());
                app.world_mut()
                    .resource_mut::<crate::chat::ChatState>()
                    .history
                    .push(line);
            }
            app.update();
        };
        let check = |txt: &std::path::Path, rows: &std::path::Path, words: &[&str]| {
            let plain = fs::read_to_string(txt).unwrap();
            assert_eq!(plain.lines().count(), words.len());
            for (line, word) in plain.lines().zip(words) {
                assert!(line.ends_with(word), "{line}");
            }
            let lines = json_lines(rows);
            assert_eq!(lines.len(), words.len());
            for (line, word) in lines.iter().zip(words) {
                assert_eq!(line["text"], *word);
            }
        };
        send(&["First", "Second"]);
        let old_text = folder.join("old.txt");
        let old_json = folder.join("old.jsonl");
        fs::rename(&text, &old_text).unwrap();
        fs::rename(&json, &old_json).unwrap();
        send(&["Third"]);
        check(&old_text, &old_json, &["First", "Second"]);
        check(&text, &json, &["Third"]);
        fs::write(&text, "").unwrap();
        fs::write(&json, "").unwrap();
        send(&["Fourth", "Fifth"]);
        check(&text, &json, &["Fourth", "Fifth"]);
        fs::remove_file(&text).unwrap();
        fs::remove_file(&json).unwrap();
        send(&["Sixth"]);
        check(&text, &json, &["Sixth"]);
        drop(app);
        fs::remove_dir_all(directory).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn a_reader_can_take_exclusive_access_between_batches() {
        use std::os::windows::fs::OpenOptionsExt as _;
        let directory = scratch();
        let file = directory.join("Logs").join("events.txt");
        let mut output = Output::default();
        let mut send = |line| output.append(&directory, "events.txt".into(), line, Instant::now());
        send("first\r\n");
        let exclusive = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&file)
            .unwrap();
        send("second\r\n");
        drop(exclusive);
        send("third\r\n");
        assert_eq!(
            std::fs::read_to_string(file).unwrap(),
            "first\r\nsecond\r\nthird\r\n"
        );
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn a_failed_open_is_retried_in_order_only_for_the_same_file() {
        let directory = scratch();
        let folder = directory.join("Logs");
        let file = folder.join("a.txt");
        std::fs::create_dir_all(&file).unwrap();
        let mut output = Output::default();
        output.append(&directory, "a.txt".into(), "waiting\n", Instant::now());
        std::fs::remove_dir(&file).unwrap();
        output.append(&directory, "a.txt".into(), "next\n", Instant::now());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "waiting\nnext\n");
        let other = folder.join("b.txt");
        std::fs::create_dir(&other).unwrap();
        output.append(&directory, "b.txt".into(), "private\n", Instant::now());
        output.append(&directory, "a.txt".into(), "last\n", Instant::now());
        assert_eq!(
            std::fs::read_to_string(file).unwrap(),
            "waiting\nnext\nlast\n"
        );
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn a_full_retry_buffer_keeps_the_newest_whole_batches_and_never_splits_a_line() {
        let directory = scratch();
        let path = directory.join("Logs").join("chat.txt");
        let mut output = Output::default();
        let mut send =
            |text: &str| output.append(&directory, "chat.txt".into(), text, Instant::now());
        let limit = format!("{}\n", "a".repeat(Output::RETRY_BYTES - 1));
        std::fs::create_dir_all(&path).unwrap();
        send("old\n");
        send(&limit);
        send("");
        std::fs::remove_dir(&path).unwrap();
        send("new\n");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            format!("{limit}new\n")
        );

        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        send(&format!("x{limit}"));
        std::fs::remove_dir(&path).unwrap();
        send("back\n");
        assert_eq!(std::fs::read_to_string(path).unwrap(), "back\n");
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn a_receive_burst_keeps_every_log_record_and_its_fields_beyond_the_display_limit() {
        use bevy::mesh::skinning::SkinnedMeshInverseBindposes;
        use eq_client_core::{
            WorldUpdate,
            chat::{ChatTab, NPC_SAY},
        };
        let (directory, file, mut app) = both_logs();
        let (send, recv) = std::sync::mpsc::channel();
        app.insert_resource(crate::online::Updates(std::sync::Mutex::new(Some(recv))))
            .insert_resource(crate::hud::messages::Messages::parse(
                "EQST0002\n0 2\n1032 [%2] / %1\n5555 %1\n",
            ))
            .init_resource::<Assets<Mesh>>()
            .init_resource::<Assets<SkinnedMeshInverseBindposes>>()
            .init_resource::<Assets<StandardMaterial>>()
            .add_systems(Update, crate::online::receive.before(write));
        send.send(WorldUpdate::ServerMessage {
            string_id: NPC_SAY,
            arguments: vec!["Guard".into(), "First".into()],
            message_type: None,
        })
        .unwrap();
        for i in 1..=250 {
            send.send(WorldUpdate::ServerMessage {
                string_id: 5555,
                arguments: vec![format!("record-{i:03}").into()],
                message_type: (i == 2).then_some(286),
            })
            .unwrap();
        }
        app.update();
        let history = &app.world().resource::<crate::chat::ChatState>().history;
        assert_eq!(history.lines(ChatTab::System).len(), 200);
        assert_eq!(history.revision(), 251);
        app.update();
        let plain = std::fs::read_to_string(&file).unwrap();
        let rows = json_lines(&file.with_extension("jsonl"));
        assert_eq!((plain.lines().count(), rows.len()), (251, 250));
        assert!(plain.lines().next().unwrap().contains("First"));
        for (i, line) in plain.lines().enumerate().skip(1) {
            assert!(line.ends_with(&format!("record-{i:03}")), "{line}");
        }
        assert_eq!(rows[0]["event"], "npc_say");
        assert_eq!(rows[0]["speech"]["text"], "First");
        // Disabled loot must not fall back to system, even after eviction.
        for (i, row) in (1..=250).filter(|i| *i != 2).zip(&rows[1..]) {
            assert_eq!(row["message_id"], i + 1);
            assert_eq!(row["string_id"], 5555);
            assert_eq!(row["text"], format!("record-{i:03}"));
        }
        std::fs::remove_dir_all(directory).unwrap();
    }

    fn both_logs() -> (std::path::PathBuf, std::path::PathBuf, App) {
        let directory = scratch();
        let folder = directory.join("Logs");
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(
            folder.join("eqlog.json"),
            r#"{"enabled":true,"system":true,"npc":true}"#,
        )
        .unwrap();
        let file = folder.join("eqlog_Examplar_ExampleWorld.txt");
        let app = logging_app(&directory);
        (directory, file, app)
    }

    fn push(app: &mut App, words: &str) {
        app.world_mut()
            .resource_mut::<crate::chat::ChatState>()
            .history
            .push(crate::chat::system_line(crate::chat::Said::official(words)));
    }

    #[test]
    fn a_mixed_burst_keeps_arrival_order_and_omits_withdrawals_from_both_logs() {
        use eq_client_core::chat::{ChannelName, ChatTab};
        let (directory, file, mut app) = both_logs();
        push(&mut app, "prefix");
        app.update();
        let mut expected = vec!["prefix".to_owned()];
        for i in 0..324 {
            if i == 7 || i == 320 {
                push(&mut app, "withdrawn");
                let history = &mut app
                    .world_mut()
                    .resource_mut::<crate::chat::ChatState>()
                    .history;
                let id = history.revision();
                assert!(history.withdraw(id));
            }
            let words = format!("kept-{i:03}");
            push(&mut app, &words);
            expected.push(words);
            if i % 7 == 0 {
                let mut line = crate::chat::system_line(crate::chat::Said::official("other"));
                line.channel = ChannelName::Group;
                app.world_mut()
                    .resource_mut::<crate::chat::ChatState>()
                    .history
                    .push(line);
                expected.push("other".to_owned());
            }
        }
        app.update();
        app.update();
        let history = &app.world().resource::<crate::chat::ChatState>().history;
        assert_eq!(history.lines(ChatTab::System).len(), 200);
        assert_eq!(history.lines(ChatTab::Group).len(), 47);
        check_records(&file, &expected);
        std::fs::remove_dir_all(directory).unwrap();
    }

    fn check_records(file: &std::path::Path, expected: &[String]) {
        let text = std::fs::read_to_string(file).unwrap();
        let rows = json_lines(&file.with_extension("jsonl"));
        assert_eq!(
            (text.lines().count(), rows.len()),
            (expected.len(), expected.len())
        );
        for ((line, row), words) in text.lines().zip(rows).zip(expected) {
            assert!(line.ends_with(words), "{line}");
            assert_eq!(row["text"], *words);
        }
    }

    #[test]
    fn both_logs_retry_all_blocked_batches_in_order_even_during_silence() {
        use crate::real_clock::TestNow;
        use std::time::{Duration, Instant};
        let (directory, file, mut app) = both_logs();
        let json = file.with_extension("jsonl");
        let start = Instant::now();
        app.insert_resource(TestNow(start));
        for path in [&file, &json] {
            std::fs::create_dir(path).unwrap();
        }
        for word in ["first", "second", "third"] {
            push(&mut app, word);
            app.update();
        }
        std::fs::remove_dir(&file).unwrap();
        app.update();
        assert!(!file.exists());
        app.insert_resource(TestNow(start + Duration::from_secs(1)));
        app.update();
        assert!(file.is_file());
        std::fs::remove_dir(&json).unwrap();
        app.insert_resource(TestNow(start + Duration::from_secs(2)));
        app.update();
        app.update();
        check_records(&file, &["first".into(), "second".into(), "third".into()]);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn a_new_line_after_two_failed_opens_follows_both_batches_once() {
        let (directory, file, mut app) = both_logs();
        let json = file.with_extension("jsonl");
        for path in [&file, &json] {
            std::fs::create_dir(path).unwrap();
        }
        for word in ["one", "two"] {
            push(&mut app, word);
            app.update();
        }
        for path in [&file, &json] {
            std::fs::remove_dir(path).unwrap();
        }
        push(&mut app, "three");
        app.update();
        app.update();
        check_records(&file, &["one".into(), "two".into(), "three".into()]);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn overflow_evicts_whole_batches_only_and_a_different_file_retries_separately() {
        let directory = scratch();
        let folder = directory.join("Logs");
        let one = folder.join("one.txt");
        let two = folder.join("two.txt");
        for path in [&one, &two] {
            std::fs::create_dir_all(path).unwrap();
        }
        let mut output = Output::default();
        let now = Instant::now();
        let full = format!("{}\n", "x".repeat(Output::RETRY_BYTES - 5));
        for text in ["old\n", "one\n", &full] {
            output.append(&directory, "one.txt".into(), text, now);
        }
        output.append(
            &directory,
            "one.txt".into(),
            &"x".repeat(Output::RETRY_BYTES + 1),
            now,
        );
        output.append(&directory, "two.txt".into(), "other\n", now);
        for path in [&one, &two] {
            std::fs::remove_dir(path).unwrap();
        }
        output.append(&directory, "two.txt".into(), "new\n", now);
        output.retry(now + Duration::from_secs(1));
        assert_eq!(
            std::fs::read_to_string(&one).unwrap(),
            format!("one\n{full}")
        );
        assert_eq!(std::fs::read_to_string(two).unwrap(), "other\nnew\n");
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn a_burst_while_logging_is_off_never_returns_after_reenabling_it() {
        let (directory, file, mut app) = both_logs();
        crate::chat::commands::testing::ask(&mut app, super::Toggle);
        app.update();
        for _ in 0..250 {
            push(&mut app, "off");
        }
        app.update();
        crate::chat::commands::testing::ask(&mut app, super::Toggle);
        app.update();
        push(&mut app, "kept");
        app.update();
        check_records(
            &file,
            &[
                logs::LOGGING_OFF_TEXT.into(),
                logs::LOGGING_ON_TEXT.into(),
                "kept".into(),
            ],
        );
        std::fs::remove_dir_all(directory).unwrap();
    }

    fn scratch() -> std::path::PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};

        static NEXT: AtomicU64 = AtomicU64::new(0);
        let base = std::env::temp_dir();
        loop {
            let i = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = base.join(format!("eq-log-{}-{i}", std::process::id()));
            match std::fs::create_dir(&path) {
                Ok(()) => return path,
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => panic!("{error}"),
            }
        }
    }

    fn logging_app(directory: &std::path::Path) -> App {
        let mut app = crate::testing::app();
        app.world_mut().remove_resource::<ChatLog>();
        app.world_mut()
            .resource_mut::<crate::ViewerSettings>()
            .0
            .eq_directory = Some(directory.to_owned());
        let mut online = OnlineState::new(true);
        testing::news(
            &mut online,
            [eq_client_core::WorldEvent::WorldName {
                short_name: "ExampleWorld".into(),
            }],
        );
        let mut player = testing::player(7);
        player.name = "Examplar".into();
        testing::admit(&mut online, 1, player);
        app.insert_resource(online)
            .init_resource::<crate::chat::ChatState>()
            .init_resource::<eq_client_state::asks::Asks>()
            .init_resource::<ChatLog>()
            .add_systems(Update, write);
        app
    }

    #[test]
    fn the_chat_goes_to_the_characters_log_until_log_turns_it_off() {
        let directory = scratch();
        let mut app = logging_app(&directory);
        let say = |app: &mut App, said: crate::chat::Said| {
            app.world_mut()
                .resource_mut::<crate::chat::ChatState>()
                .history
                .push(crate::chat::system_line(said));
            app.update();
        };
        let official = crate::chat::Said::official;
        say(&mut app, official("Arrived in The Qeynos Hills."));
        // This client's own words are never the official client's, so the
        // log leaves them out.
        say(&mut app, "Nobody here by that name.".into());
        say(&mut app, official("\u{c9}p\u{e9}e \u{2026}"));
        crate::chat::commands::testing::ask(&mut app, super::Toggle);
        app.update();
        say(&mut app, official("Not logged."));
        let file = directory
            .join("Logs")
            .join("eqlog_Examplar_ExampleWorld.txt");
        let written = std::fs::read_to_string(&file).unwrap();
        let lines: Vec<&str> = written.lines().collect();
        assert_eq!(lines.len(), 3, "{written}");
        assert!(lines[0].starts_with('['));
        assert!(lines[0].ends_with("] Arrived in The Qeynos Hills."));
        // Non-ASCII text goes as the UTF-8 it came in.
        assert!(lines[1].ends_with("] \u{c9}p\u{e9}e \u{2026}"));
        // The official client writes its *OFF* line, then nothing more.
        assert!(lines[2].ends_with(logs::LOGGING_OFF_TEXT));
        // Its *ON* line starts the log again.
        crate::chat::commands::testing::ask(&mut app, super::Toggle);
        app.update();
        let written = std::fs::read_to_string(&file).unwrap();
        assert!(
            written
                .lines()
                .nth(3)
                .is_some_and(|line| line.ends_with(logs::LOGGING_ON_TEXT)),
            "{written}"
        );
        // Every line ends as the official client ends its lines.
        assert!(written.ends_with("\r\n"));
        assert_eq!(
            written.matches("\r\n").count(),
            written.matches('\n').count()
        );
        assert_eq!(written.matches('\n').count(), 4);
        crate::chat::commands::testing::ask(&mut app, super::Toggle);
        app.update();
        // And the character's options keep the choice.
        assert!(
            !app.world()
                .resource::<crate::options::OptionsState>()
                .options
                .log
        );
        // The chat says logging went off.
        let chat = app.world().resource::<crate::chat::ChatState>();
        assert!(
            chat.history
                .lines(eq_client_core::chat::ChatTab::All)
                .iter()
                .any(|(_, line)| line.message.text == logs::LOGGING_OFF_TEXT)
        );
        let _ = std::fs::remove_dir_all(&directory);
    }
}
