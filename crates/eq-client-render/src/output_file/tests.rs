use super::*;
use std::collections::BTreeMap;

struct ExportFolder(PathBuf);

impl ExportFolder {
    fn new(tag: &str) -> Self {
        let parent = std::env::temp_dir();
        for n in 0_u64.. {
            let dir = parent.join(format!("eq-dump-{tag}-{}-{n}", std::process::id()));
            match std::fs::create_dir(&dir) {
                Ok(()) => return Self(dir),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => (),
                Err(e) => panic!("{e}"),
            }
        }
        unreachable!()
    }

    fn export(&self, name: &str) {
        write(
            &mut ChatState::default(),
            Some(&self.0.join("game")),
            Some(name),
            "unused",
            "dump\n",
            None,
        );
    }
}

impl Drop for ExportFolder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn reports_stay_in_the_game_folder_or_an_existing_subfolder() {
    let root = ExportFolder::new("paths");
    let game = root.0.join("game");
    std::fs::create_dir_all(game.join("reports")).unwrap();
    for name in ["mine.txt", "reports/list.txt", "reports/../again.txt"] {
        root.export(name);
        assert_eq!(
            std::fs::read(game.join(name)).unwrap(),
            text_mode("dump\n").as_bytes()
        );
    }
    let mut chat = ChatState::default();
    write(
        &mut chat,
        Some(&game),
        Some(r"reports\guild.txt"),
        "unused",
        "guild",
        Some(Said::own("written")),
    );
    assert_eq!(chat.history.line(1).unwrap().message.text, "written");
    assert_eq!(
        std::fs::read_to_string(game.join("reports/guild.txt")).unwrap(),
        "guild"
    );
    let outside = root.0.join("outside.txt");
    root.export("../outside.txt");
    assert!(!outside.exists());
    root.export(outside.to_str().unwrap());
    assert!(!outside.exists());
}

#[test]
fn replacing_a_report_leaves_other_names_for_the_old_file_untouched() {
    let root = ExportFolder::new("alias");
    let game = root.0.join("game");
    std::fs::create_dir(&game).unwrap();
    let outside = root.0.join("old.txt");
    std::fs::write(&outside, "old").unwrap();
    let report = game.join("report.txt");
    std::fs::hard_link(&outside, &report).unwrap();
    root.export("report.txt");
    assert_eq!(std::fs::read_to_string(outside).unwrap(), "old");
    assert_eq!(
        std::fs::read(report).unwrap(),
        text_mode("dump\n").as_bytes()
    );
}

#[cfg(unix)]
#[test]
fn a_link_cannot_redirect_a_report_outside_the_game_folder() {
    let root = ExportFolder::new("links");
    let game = root.0.join("game");
    std::fs::create_dir(&game).unwrap();
    let outside = root.0.join("outside.txt");
    std::os::unix::fs::symlink(&root.0, game.join("reports")).unwrap();
    std::os::unix::fs::symlink(&outside, game.join("link.txt")).unwrap();
    root.export("reports/outside.txt");
    assert!(!outside.exists());
    root.export("link.txt");
    assert!(!outside.exists());
}

fn words(_: u32, words: &str) -> String {
    words.to_owned()
}

fn item(name: &str, id: u32, count: u32, bag_slots: Option<u8>) -> Held {
    Held {
        name: name.into(),
        id,
        count,
        bag_slots,
    }
}

#[test]
fn the_words_go_by_the_programs_order_and_a_path_rides_along() {
    assert_eq!(Asked::typed("/outputfile"), Some(Asked::Usage));
    assert_eq!(
        Asked::typed("/outputfile Inventory"),
        Some(Asked::Write(Dump::Inventory, None))
    );
    assert_eq!(
        Asked::typed("/outputfile spellbook C:\\dumps\\book.txt"),
        Some(Asked::Write(
            Dump::Spellbook,
            Some("C:\\dumps\\book.txt".into())
        ))
    );
    assert_eq!(
        Asked::typed("/outputfile guildbank"),
        Some(Asked::Write(Dump::GuildBank, None))
    );
    // An unknown word does nothing, a part of one too.
    assert_eq!(Asked::typed("/outputfile inv"), Some(Asked::Nothing));
    assert_eq!(Asked::typed("/outputfile spells"), Some(Asked::Nothing));
    assert_eq!(Asked::typed("/output inventory"), None);
    assert_eq!(Asked::typed("/who"), None);
}

#[test]
fn the_files_end_their_lines_as_the_programs_text_mode_does() {
    assert_eq!(text_mode("a\tb\n1\tc\n"), "a\tb\r\n1\tc\r\n");
}

#[test]
fn a_relative_or_default_name_lands_in_the_game_folder() {
    let folder = Path::new("eq");
    assert_eq!(
        destination(folder, None, "Name-Inventory.txt").unwrap(),
        folder.join("Name-Inventory.txt")
    );
    assert_eq!(
        destination(folder, Some("mine.txt"), "Name-Inventory.txt").unwrap(),
        folder.join("mine.txt")
    );
}

#[test]
fn the_inventory_file_lists_every_slot_and_a_bags_slots_empty_ones_too() {
    let mut items = BTreeMap::new();
    items.insert(InventorySlot(0), item("Charm of Tests", 1001, 1, None));
    items.insert(InventorySlot(22), item("Large Bag", 17005, 1, Some(4)));
    // The bag's second slot holds a stack.
    items.insert(InventorySlot(252), item("Bone Chips", 13073, 12, None));
    items.insert(InventorySlot(2000), item("Backpack", 17001, 1, Some(2)));
    let text = inventory_text(&|slot| items.get(&slot).cloned(), &words);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines[0], "Location\tName\tID\tCount\tSlots");
    assert_eq!(lines[1], "Charm\tCharm of Tests\t1001\t1\t5");
    assert_eq!(lines[2], "Ear\tEmpty\t0\t0\t0");
    assert_eq!(lines[5], "Ear\tEmpty\t0\t0\t0");
    assert_eq!(lines[22], "Ammo\tEmpty\t0\t0\t0");
    assert_eq!(lines[23], "General1\tLarge Bag\t17005\t1\t4");
    assert_eq!(lines[24], "General1-Slot1\tEmpty\t0\t0\t0");
    assert_eq!(lines[25], "General1-Slot2\tBone Chips\t13073\t12\t5");
    assert_eq!(lines[27], "General1-Slot4\tEmpty\t0\t0\t0");
    assert_eq!(lines[28], "General2\tEmpty\t0\t0\t0");
    assert_eq!(lines[34], "General8\tEmpty\t0\t0\t0");
    assert_eq!(lines[35], "Held\tEmpty\t0\t0\t0");
    assert_eq!(lines[36], "Bank1\tBackpack\t17001\t1\t2");
    assert_eq!(lines[37], "Bank1-Slot1\tEmpty\t0\t0\t0");
    assert_eq!(lines[39], "Bank2\tEmpty\t0\t0\t0");
    assert_eq!(lines[53], "Bank16\tEmpty\t0\t0\t0");
    assert_eq!(lines[54], "SharedBank1\tEmpty\t0\t0\t0");
    assert_eq!(lines[55], "SharedBank2\tEmpty\t0\t0\t0");
    assert_eq!(lines.len(), 56);
    assert!(text.ends_with('\n'));
}

#[test]
fn the_inventory_file_takes_the_installations_words_for_its_places() {
    let installed = |id: u32, words: &str| match id {
        5776 => "Charme".to_owned(),
        3488 => "Sac1".to_owned(),
        3496 => "Banque".to_owned(),
        _ => words.to_owned(),
    };
    let text = inventory_text(&|_| None, &installed);
    assert!(text.contains("\nCharme\tEmpty\t0\t0\t0\n"));
    assert!(text.contains("\nSac1\tEmpty\t0\t0\t0\n"));
    assert!(text.contains("\nBanque16\tEmpty\t0\t0\t0\n"));
}

#[test]
fn the_spellbook_file_says_each_known_spells_level_for_the_class_in_book_order() {
    let mut levels = [Some(255); 16];
    levels[1] = Some(1); // Cleric
    let spell = |id: u32| match id {
        200 => Some((levels, "Minor Healing".to_owned())),
        // A spell the cleric can't cast says the file's byte.
        201 => Some(([Some(255); 16], "Flame Lick".to_owned())),
        _ => None,
    };
    let slots = [Some(201), None, Some(200), Some(999), Some(10_000)];
    assert_eq!(
        spellbook_text(&slots, Some(2), &spell),
        "255\tFlame Lick\n1\tMinor Healing\n"
    );
    // A class the file has no byte for reads the warrior's.
    assert_eq!(
        spellbook_text(&[Some(200)], Some(40), &spell),
        "255\tMinor Healing\n"
    );
}

fn member(
    name: &str,
    rank: GuildRank,
    banker: bool,
    last_on: u32,
    zone: Option<u16>,
) -> GuildMember {
    GuildMember {
        name: name.into(),
        level: 12,
        class: 2,
        rank,
        banker,
        alt: false,
        last_on,
        tribute: eq_client_core::guild::GuildTribute {
            on: false,
            total: 0,
            last: 0,
        },
        note: String::new(),
        zone_id: zone,
    }
}

#[test]
fn the_guild_file_writes_each_listed_member_with_the_programs_columns() {
    let leader = member("Aleader", GuildRank::Leader, false, 0, Some(54));
    let officer = member("Bofficer", GuildRank::Officer, true, 1_700_000_000, None);
    let hidden = member(
        "Chidden",
        GuildRank::Member,
        false,
        1_700_000_000,
        Some(u16::MAX),
    );
    let notes = |name: &str| Notes {
        public: format!("{name} public"),
        personal: if name == "Bofficer" {
            "mine".into()
        } else {
            String::new()
        },
    };
    let text = guild_text(
        &[&leader, &officer, &hidden],
        &notes,
        "ANON",
        &jiff::tz::TimeZone::UTC,
    );
    assert_eq!(
        text,
        "Aleader\t12\tCleric\tL\t\tThe Greater Faydark\tAleader public\t\n\
         Bofficer\t12\tCleric\tOB\t11/14/23\t\tBofficer public\tmine\n\
         Chidden\t12\tCleric\tM\t11/14/23\tANON\tChidden public\t\n"
    );
}

#[test]
fn the_raid_file_writes_the_grouped_members_by_group_then_the_rest_as_group_0() {
    use eq_client_core::raid::RaidMember;
    let raider = |name: &str, group: Option<u8>, group_leader: bool| RaidMember {
        name: name.into(),
        group,
        class: 1,
        level: 50,
        group_leader,
    };
    let raid = Raid {
        leader: Some("Lead".into()),
        members: vec![
            raider("Loose", None, false),
            raider("Second", Some(1), true),
            raider("Lead", Some(0), true),
        ],
        ..Raid::default()
    };
    let rank = |rank: RaidRank| format!("{rank:?}");
    assert_eq!(
        raid_text(&raid, &rank),
        "1\tLead\t50\tWarrior\tLeader\t\n\
         2\tSecond\t50\tWarrior\tGroupLeader\t\n\
         0\tLoose\t50\tWarrior\tMember\t\n"
    );
}

#[test]
fn a_default_name_from_the_server_stays_one_file_in_the_game_folder() {
    let folder = Path::new("game");
    for hostile in [
        "..\\..\\evil.txt",
        "../../etc/evil.txt",
        "C:\\evil.txt",
        "..",
    ] {
        let path = destination(folder, None, hostile).unwrap();
        assert_eq!(path, folder.join(bare_name(hostile)));
        assert_eq!(path.parent(), Some(folder), "{hostile}");
    }
    // Windows opens a device for these, in any folder.
    for (device, name) in [
        ("NUL.x-20261209-010203.txt", "_NUL.x-20261209-010203.txt"),
        ("com1.txt", "_com1.txt"),
        ("NULs-20261209-010203.txt", "NULs-20261209-010203.txt"),
    ] {
        assert_eq!(
            destination(folder, None, device).unwrap(),
            folder.join(name)
        );
    }
}

#[test]
fn refused_paths_explain_the_limit_instead_of_announcing_a_guild_report() {
    let root = ExportFolder::new("refusal");
    let game = root.0.join("game");
    std::fs::create_dir_all(game.join("reports")).unwrap();
    for name in [
        r"C:\list.txt",
        "c:list",
        r"\\server\list",
        r"\list",
        "/list",
        r"..\mine.txt",
        "reports/../../mine.txt",
        "reports/c:list",
        "file:stream",
        "NUL.txt",
        "reports",
        "missing/list.txt",
        "reports/..",
        "reports/",
        "./.. /outside",
    ] {
        let mut chat = ChatState::default();
        write(
            &mut chat,
            Some(&game),
            Some(name),
            "fallback",
            "sample",
            Some(Said::own("written")),
        );
        assert_eq!(chat.history.revision(), 1, "{name}");
        assert!(
            chat.history
                .line(1)
                .unwrap()
                .message
                .text
                .contains("EverQuest"),
            "{name}"
        );
    }
    assert_eq!(std::fs::read_dir(&game).unwrap().count(), 1);
    assert!(!root.0.join("mine.txt").exists());
}

#[test]
fn raid_dump_uses_received_notes_for_grouped_and_ungrouped_members_only() {
    use eq_client_core::raid::RaidMember;
    let member = |name: &str, group| RaidMember {
        name: name.into(),
        group,
        class: 1,
        level: 20,
        group_leader: false,
    };
    let raid = Raid {
        members: vec![
            member("Loose", None),
            member("Known", Some(0)),
            member("Unknown", Some(1)),
        ],
        notes: vec![
            ("Known".into(), "received group note".into()),
            ("Loose".into(), "received loose note".into()),
            ("Gone".into(), "old note".into()),
        ],
        ..Raid::default()
    };
    let text = raid_text(&raid, &|_| String::new());
    assert_eq!(
        text,
        "1\tKnown\t20\tWarrior\t\treceived group note\n2\tUnknown\t20\tWarrior\t\t\n0\tLoose\t20\tWarrior\t\treceived loose note\n"
    );
    assert!(!text.contains("old note"));
}
