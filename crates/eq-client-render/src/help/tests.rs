use super::*;

mod petitions;

fn runs(markup: &str) -> Vec<(String, [u8; 3], Option<String>)> {
    parse(markup)
        .into_iter()
        .map(|run| (run.text, run.color, run.link))
        .collect()
}

#[test]
fn a_page_reads_its_colours_links_and_breaks_and_shows_placeholders_as_text() {
    let page = "<HTML><HEAD><TITLE>Help</TITLE></HEAD><BODY LINK=#14AO14>\r\n\
        <c \"#66CCFF\">Commands</c><br>\r\n\
        Type   /who <name> to\r\nlook.<br>\
        <a href=\"file:///help/chat.html\">Chat</a> and \
        <a WndNotify=\"1000,help.html\">Contents</a><c #ffff00>!</c></BODY>";
    assert_eq!(
        runs(page),
        [
            (" ".into(), INK, None),
            ("Commands".into(), [0x66, 0xcc, 0xff], None),
            ("\nType /who <name> to look.\n".into(), INK, None),
            ("Chat".into(), INK, Some("chat.html".into())),
            (" and ".into(), INK, None),
            ("Contents".into(), INK, Some("help.html".into())),
            ("!".into(), [0xff, 0xff, 0], None),
        ]
    );
    assert_eq!(color_of("\"#DCF000\""), Some([0xdc, 0xf0, 0]));
    assert_eq!(color_of("\"#14AO14\""), None);
    assert_eq!(
        target("href=\"file:///help/a.html\""),
        Some("a.html".into())
    );
    assert_eq!(target("name=\"x\""), None);
}

#[test]
fn malformed_colours_keep_the_enclosing_ink_and_its_closing_tag() {
    for bad in [
        "#11223344",
        "#112233\"",
        "\"#112233",
        "\"#112233junk\"",
        "#11223",
        "#+12345",
        "#11223é",
        "red",
    ] {
        let page = format!("<c #aB12ef>A<c {bad}>B</c>C</c>D");
        assert_eq!(
            runs(&page),
            [
                ("ABC".into(), [0xab, 0x12, 0xef], None),
                ("D".into(), INK, None)
            ],
            "{bad}"
        );
    }
}

#[test]
fn links_load_pages_and_back_steps_through_them() {
    let root = std::env::temp_dir().join(format!("eq-help-{}", std::process::id()));
    let folder = root.join("help");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("help.html"), "Contents").unwrap();
    std::fs::write(folder.join("Chat.HTML"), "Chatting").unwrap();
    let text = |help: &Help| -> String { help.runs.iter().map(|run| run.text.as_str()).collect() };
    let mut help = Help::default();
    help.go("help.html", Some(&root));
    assert_eq!(text(&help), "Contents");
    // A file's name matches whatever its case.
    help.go("chat.html", Some(&root));
    assert_eq!(text(&help), "Chatting");
    // A page the folder lacks changes nothing.
    help.go("items.html", Some(&root));
    assert_eq!(text(&help), "Chatting");
    help.go("help.html", Some(&root));
    help.back(Some(&root));
    assert_eq!(text(&help), "Chatting");
    help.back(Some(&root));
    assert_eq!(text(&help), "Contents");
    // With nothing before it, Back stays.
    help.back(Some(&root));
    assert_eq!(text(&help), "Contents");
    // Loading the page shown pushes it again, as the program does; the
    // history keeps the latest pages.
    for _ in 0..KEPT + 5 {
        help.go("help.html", Some(&root));
    }
    assert_eq!(help.history.len(), KEPT);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn the_skins_quick_help_buttons_are_known() {
    assert_eq!(Control::of("HPBackButton"), Some(Control::Back));
    assert_eq!(Control::of("HPContents"), Some(Control::Contents));
    assert_eq!(Control::of("HPTipsButton"), Some(Control::Tips));
    assert_eq!(Control::of("HPTitle"), None);
}

#[test]
fn named_entities_read_as_their_characters_and_nbsp_keeps_its_spaces() {
    let page = "<br>&nbsp;&nbsp;Say &lt;words&gt; &amp; more &copy; AT&T";
    assert_eq!(
        runs(page),
        [("\n  Say <words> & more &copy; AT&T".into(), INK, None)]
    );
}
