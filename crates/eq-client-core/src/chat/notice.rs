//! A line the client's own logic says in the chat, before the installed
//! client's string table is asked for its words.

/// What to say in the System channel. The code that decides to say it has
/// no string table: whoever holds one turns this into the words.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Notice {
    /// This client's own words.
    Own(String),
    /// The installed client's string with what it names. Where the
    /// installation lacks the string, this client's words naming it.
    Line {
        /// The string's number.
        id: u32,
        /// What the string names.
        arguments: Vec<String>,
    },
    /// The installed client's string with what it names. Where the
    /// installation lacks the string, the fallback in this client's words,
    /// or nothing without one.
    LineOr {
        /// The string's number.
        id: u32,
        /// What the string names.
        arguments: Vec<String>,
        /// This client's words for it.
        fallback: Option<String>,
    },
    /// The installed client's string that takes no arguments, or the
    /// fallback in this client's words where the installation lacks it.
    TextOr {
        /// The string's number.
        id: u32,
        /// This client's words for it.
        fallback: String,
    },
}

impl From<&str> for Notice {
    fn from(text: &str) -> Self {
        Self::Own(text.to_owned())
    }
}

impl From<String> for Notice {
    fn from(text: String) -> Self {
        Self::Own(text)
    }
}
