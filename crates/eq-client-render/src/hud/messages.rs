//! The installed client's words for what servers refer to by number, and
//! the client's own words where the installation has none.
use crate::chat::Said;
use bevy::prelude::Resource;
use eq_client_assets::{db_strings::DbStrings, strings::StringTable};
use std::path::Path;

#[derive(Resource, Default)]
pub(crate) struct Messages(StringTable, DbStrings);

impl Messages {
    /// The installed `client`'s table; missing or incompatible local files
    /// leave numeric server reasons available.
    pub(crate) fn load(
        directory: Option<&Path>,
        client: eq_client_assets::ui::InstalledClient,
    ) -> Self {
        Self(
            directory
                .and_then(|directory| StringTable::read(directory, client).ok())
                .unwrap_or_default(),
            directory
                .and_then(|directory| DbStrings::read(directory, client).ok())
                .unwrap_or_default(),
        )
    }

    /// A table from the text of a string file.
    #[cfg(test)]
    pub(crate) fn parse(text: &str) -> Self {
        Self::parse_with_database(text, "")
    }

    #[cfg(test)]
    pub(crate) fn parse_with_database(text: &str, database: &str) -> Self {
        Self(StringTable::parse(text), DbStrings::parse(database))
    }

    /// A string that takes no arguments, in the installed client's words;
    /// None where the installation lacks it.
    pub(crate) fn argument_free(&self, id: u32) -> Option<&str> {
        self.0.argument_free(id)
    }

    /// Why a cast was interrupted, as the chat says it. Interrupt packets
    /// supply a reason ID but no format arguments; never invent them.
    pub(crate) fn interruption(&self, id: u32) -> Said {
        self.0.argument_free(id).map_or_else(
            || Said::own(format!("Casting interrupted (server reason {id})")),
            Said::official,
        )
    }

    /// A string with these arguments in it, in the installed client's words;
    /// None where the installation lacks it.
    pub(crate) fn formatted(&self, id: u32, arguments: &[String]) -> Option<String> {
        self.0
            .format_with_database(id, arguments, &self.1)
            .map(|formatted| formatted.text)
    }

    /// A string with the server's arguments in it. Missing strings stay
    /// identifiable instead of being silently dropped.
    pub(crate) fn format(&self, id: u32, arguments: &[String]) -> String {
        self.said(id, arguments).words.text
    }

    /// A string with what it names, as the chat says it: the installed
    /// client's words, or, where the installation lacks the string, this
    /// client's words naming it.
    pub(crate) fn said(&self, id: u32, arguments: &[String]) -> Said {
        self.formatted(id, arguments).map_or_else(
            || {
                Said::own(if arguments.is_empty() {
                    format!("Server message {id}")
                } else {
                    format!("Server message {id}: {}", arguments.join(", "))
                })
            },
            Said::official,
        )
    }

    /// Formats server arguments without discarding their original item links.
    pub(crate) fn linked(&self, id: u32, arguments: &[eq_client_core::chat::RichText]) -> Said {
        use eq_client_core::chat::{RichText, Source};
        let plain: Vec<_> = arguments
            .iter()
            .map(|argument| argument.text.clone())
            .collect();
        if let Some(formatted) = self.0.format_with_database(id, &plain, &self.1) {
            let mut words = RichText::from(formatted.text);
            for span in formatted.arguments {
                words.insert_links(&arguments[span.index], span.range.start);
            }
            Said {
                words,
                source: Source::Official,
                message_type: None,
            }
        } else {
            let mut words = RichText::from(format!("Server message {id}"));
            for (index, argument) in arguments.iter().enumerate() {
                words.text.push_str(if index == 0 { ": " } else { ", " });
                let offset = words.text.len();
                words.text.push_str(&argument.text);
                words.insert_links(argument, offset);
            }
            Said {
                words,
                source: Source::Client,
                message_type: None,
            }
        }
    }

    /// The installed client's words for a string with what it names, or
    /// the fallback, in this client's words, where the installation lacks it.
    pub(crate) fn said_or(&self, id: u32, arguments: &[String], fallback: &str) -> Said {
        self.formatted(id, arguments)
            .map_or_else(|| Said::own(fallback), Said::official)
    }

    /// An argument-free string as the chat says it, or the fallback in this
    /// client's words where the installation lacks it.
    pub(crate) fn said_text(&self, id: u32, fallback: &str) -> Said {
        self.0
            .argument_free(id)
            .map_or_else(|| Said::own(fallback), Said::official)
    }

    /// What a notice says, in the installed client's words where it has
    /// them; None for a notice that says nothing without them.
    pub(crate) fn notice(&self, notice: eq_client_core::chat::Notice) -> Option<Said> {
        use eq_client_core::chat::Notice;
        match notice {
            Notice::Own(text) => Some(Said::own(text)),
            Notice::Line { id, arguments } => Some(self.said(id, &arguments)),
            Notice::LineOr {
                id,
                arguments,
                fallback,
            } => self
                .formatted(id, &arguments)
                .map(Said::official)
                .or_else(|| fallback.map(Said::own)),
            Notice::TextOr { id, fallback } => Some(self.said_text(id, &fallback)),
        }
    }

    /// The official words for a string with what it names, or the fallback
    /// when the installation lacks the string.
    pub(crate) fn official(&self, id: u32, arguments: &[String], fallback: &str) -> String {
        self.formatted(id, arguments)
            .unwrap_or_else(|| fallback.to_owned())
    }

    /// Returns a local argument-free message, or the fallback when unavailable.
    pub(crate) fn text(&self, id: u32, fallback: &str) -> String {
        self.0
            .argument_free(id)
            .map_or_else(|| fallback.into(), str::to_owned)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires EQ_PROBE_INSTALL with Titanium string and database files"]
    fn installed_aa_purchase_templates_resolve_the_same_database_titles_as_rows() {
        use eq_client_assets::ui::InstalledClient;
        let directory = std::path::PathBuf::from(std::env::var_os("EQ_PROBE_INSTALL").unwrap());
        let database = DbStrings::read(&directory, InstalledClient::Titanium).unwrap();
        let table = StringTable::read(&directory, InstalledClient::Titanium).unwrap();
        let messages = Messages::load(Some(&directory), InstalledClient::Titanium);
        for (id, args) in [
            (410, vec!["12", "1", "point"]),
            (411, vec!["2", "2", "1", "point"]),
        ] {
            let mut raw = args.into_iter().map(str::to_owned).collect::<Vec<_>>();
            let title = database.aa_title(raw[0].parse().unwrap()).unwrap();
            let result =
                messages.linked(id, &raw.iter().cloned().map(Into::into).collect::<Vec<_>>());
            raw[0] = title.to_owned();
            assert_eq!(result, Said::official(table.format(id, &raw).unwrap()));
            assert!(result.words.text.contains(title));
        }
    }

    #[test]
    fn a_notice_says_what_the_table_calls_said() {
        use eq_client_core::chat::Notice;
        let table = Messages::parse("EQST0002\n0 2\n1 %1 fell\n2 plain\n");
        let name = vec!["Ada".to_owned()];
        for id in [1, 2, 9] {
            assert_eq!(
                table.notice(Notice::Line {
                    id,
                    arguments: name.clone()
                }),
                Some(table.said(id, &name))
            );
            assert_eq!(
                table.notice(Notice::LineOr {
                    id,
                    arguments: name.clone(),
                    fallback: Some("own".into())
                }),
                Some(table.said_or(id, &name, "own"))
            );
            assert_eq!(
                table.notice(Notice::LineOr {
                    id,
                    arguments: name.clone(),
                    fallback: None
                }),
                table.formatted(id, &name).map(Said::official)
            );
            assert_eq!(
                table.notice(Notice::TextOr {
                    id,
                    fallback: "own".into()
                }),
                Some(table.said_text(id, "own"))
            );
        }
        assert_eq!(table.notice("own".into()), Some(Said::own("own")));
    }

    fn linked_argument(label: &str, id: u32) -> eq_client_core::chat::RichText {
        eq_client_core::chat::Message {
            message: None,
            message_hex: None,
            text: format!("a {label}"),
            item_links: vec![eq_client_core::chat::ItemLink {
                body: format!("{id:040X}"),
                text: label.into(),
                start: 2,
                end: 44 + label.len(),
                text_start: 2,
                text_end: 2 + label.len(),
                item_id: id,
            }],
        }
        .into()
    }

    #[test]
    fn formatted_notices_retain_clickable_links_through_the_final_chat_line() {
        use eq_client_core::chat::Source;
        let table = Messages::parse("EQST0002\n0 2\n1 %2 / %1 / %2 / %T3\n2 %1\n");
        let arguments = vec![
            linked_argument("Épée", 7),
            linked_argument("盾", 9),
            "2".into(),
        ];
        let notice = eq_client_core::world::Notice::ServerString {
            id: 1,
            arguments,
            message_type: Some(10),
        };
        let mut lines = crate::notices::wording(&notice, Some(&table));
        assert_eq!(lines.len(), 1);
        let line = crate::chat::system_line(lines.remove(0).1);
        assert_eq!(line.source, Source::Official);
        assert_eq!(line.message.text, "a 盾 / a Épée / a 盾 / a Épée");
        assert_eq!(
            line.message
                .item_links
                .iter()
                .map(|link| link.item_id)
                .collect::<Vec<_>>(),
            [9, 7, 9, 7]
        );
        for link in &line.message.item_links {
            assert_eq!(
                &line.message.text[link.text_start..link.text_end],
                link.text
            );
            assert_eq!(link.body, format!("{:040X}", link.item_id));
        }
    }

    #[test]
    fn missing_table_and_invalid_spans_keep_readable_text_without_bad_clicks() {
        let valid = linked_argument("Épée", 7);
        let mut invalid = linked_argument("盾", 9);
        invalid.item_links[0].text_start = 3; // Inside a multibyte label.
        let notice = eq_client_core::world::Notice::ServerString {
            id: 99,
            arguments: vec![valid, invalid],
            message_type: None,
        };
        let mut lines = crate::notices::wording(&notice, None);
        let line = crate::chat::system_line(lines.remove(0).1);
        assert_eq!(line.message.text, "Server message 99: a Épée, a 盾");
        assert_eq!(line.message.item_links.len(), 1);
        let annotation = &line.message.item_links[0];
        assert_eq!(
            &line.message.text[annotation.text_start..annotation.text_end],
            "Épée"
        );
    }

    #[test]
    fn missing_strings_keep_numeric_reasons() {
        let table = Messages::parse("EQST0002\n0 2\n73 Synthetic failure\n74 %1 failed\n");
        assert_eq!(table.interruption(73), Said::official("Synthetic failure"));
        // A string that takes arguments is never filled in with made-up ones.
        for id in [74, 99] {
            assert_eq!(
                table.interruption(id),
                Said::own(format!("Casting interrupted (server reason {id})"))
            );
        }
        assert_eq!(
            Messages::load(None, eq_client_assets::ui::InstalledClient::Titanium).interruption(73),
            Said::own("Casting interrupted (server reason 73)")
        );
        assert_eq!(table.format(99, &[]), "Server message 99");
        assert_eq!(table.format(99, &["x".to_owned()]), "Server message 99: x");
        assert_eq!(table.format(74, &["It".to_owned()]), "It failed");
        // The chat knows the installed words from this client's.
        assert_eq!(table.said(73, &[]), Said::official("Synthetic failure"));
        assert_eq!(table.said(99, &[]), Said::own("Server message 99"));
        assert_eq!(table.said_or(99, &[], "Mine"), Said::own("Mine"));
        assert_eq!(table.said_text(74, "Mine"), Said::own("Mine"));
        assert_eq!(
            table.said_text(73, "Mine"),
            Said::official("Synthetic failure")
        );
    }
}
