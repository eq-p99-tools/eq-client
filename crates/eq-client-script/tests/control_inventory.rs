//! Controller coverage follows the typed inputs, including variants that do
//! not yet have a script spelling or an agent route.
use eq_client_core::ClientCommand;
use eq_client_script::{ClickTarget, Step};
use std::collections::BTreeSet;

const GUIDE: &str = include_str!("../../../apps/ma-agent/COVERAGE.md");

// The match is checked for exhaustiveness without constructing live commands
// or depending on the fields carried by individual variants.
macro_rules! variants {
    ($kind:ident, $($name:ident),+ $(,)?) => {{
        const _: fn(&$kind) -> &'static str = |item| match item {
            $($kind::$name { .. } => stringify!($name),)+
        };
        [$(stringify!($name)),+]
    }};
}

fn classified(title: &str) -> BTreeSet<&'static str> {
    let mut lines = GUIDE.lines();
    assert!(lines.any(|line| line.strip_prefix("## ") == Some(title)));
    let mut names = BTreeSet::new();
    for line in lines
        .skip_while(|line| !line.starts_with('|'))
        .skip(2)
        .take_while(|line| line.starts_with('|'))
    {
        let fields = line
            .trim_matches('|')
            .split('|')
            .map(str::trim)
            .collect::<Vec<_>>();
        let [entries, status, note] = fields.as_slice() else {
            panic!("{line}")
        };
        assert!(
            matches!(
                *status,
                "shared" | "graphical only" | "missing" | "unavailable" | "presentation only"
            ),
            "{line}"
        );
        assert!(!note.is_empty(), "{line}");
        for item in entries.split(',') {
            let name = item.trim().trim_matches('`');
            assert!(names.insert(name), "duplicate {name} in {title}");
        }
    }
    names
}

#[test]
fn command_families_are_classified() {
    let names = variants!(
        ClientCommand,
        SelectServer,
        ChooseServerFilters,
        CreateCharacter,
        DeleteCharacter,
        GenerateName,
        SelectCharacter,
        Chat,
        SendChat,
        Report,
        Target,
        Group,
        Combat,
        Leave,
        Posture,
        Motion,
        Step,
        Casting,
        Spellbook,
        ItemList,
        Inventory,
        Item,
        Container,
        Food,
        Poison,
        Buff,
        Bandolier,
        Looting,
        Merchant,
        Trade,
        Coins,
        Purchase,
        Bazaar,
        Boat,
        Zoning,
        Door,
        Social,
        Setting,
        Skill,
        Corpse,
        Pet,
        Answer,
        Consent,
        Duel,
        Inspect,
        Listing,
        Name,
        Advancement,
        Raid,
        Who,
        Guild,
        Task,
        Vitals,
        Hazard,
    );
    assert_eq!(classified("Command families"), BTreeSet::from(names));
}

#[test]
fn script_steps_are_classified() {
    let names = variants!(
        Step,
        Login,
        WaitServers,
        Server,
        WaitSelect,
        DeleteCharacter,
        Create,
        CreateRefused,
        WaitOnline,
        Quit,
        Select,
        Approach,
        WaitZone,
        CrossZone,
        Travel,
        WaitRelocation,
        WaitDead,
        AbortIf,
        RunbookMark,
        WaitText,
        ForgetText,
        Wait,
        Trace,
        Report,
        Slash,
        Social,
        Gm,
        Press,
        PressTarget,
        Hold,
        KeyDown,
        KeyUp,
        RightClick,
        ClickWith,
        HoldClick,
        FaceHeading,
        Move,
        Chat,
        Face,
        WithDrops,
        KeepAway,
        Chase,
        ApproachObject,
        Walk,
        WalkPlace,
        WalkObject,
        AlternateAdvancement,
        Task,
        Give,
        Interact,
        InspectPlayer,
        RaidText,
        InspectNote,
        InspectLink,
        ComposeLink,
        ComposeOwnedLink,
        Click,
        Drag,
        Resize,
        PressWindow,
        WorldWheel,
        PreviewWheel,
        WorldLook,
        Camera,
        Hover,
        Sound,
        Screenshot,
    );
    assert_eq!(classified("Script steps"), BTreeSet::from(names));
}

#[test]
fn graphical_controls_are_classified() {
    let names = variants!(
        ClickTarget,
        Spawn,
        World,
        Button,
        Slash,
        Health,
        Ability,
        Attack,
        GroupJoin,
        SpellGem,
        HotButton,
        Slot,
        Scribe,
        Store,
        Destroy,
        Drop,
        BookRow,
        MemorizeGem,
        Trade,
        Give,
        Coins,
        Pick,
        Combine,
        BookPlace,
        BookEdit,
        Training,
        TrackRow,
        SkillRow,
        TaskRow,
        Track,
        Raid,
        RaidRow,
        RaidNotesRow,
        Buff,
        Answer,
        Dialog,
        Sacrifice,
        MapEndFind,
        MapWalk,
        MapTravel,
        Object,
        Door,
        CharacterList,
        BugType,
        ReportBox,
        Tint,
        ChatTab,
        ActionsWindow,
        Toggle,
        TitleBox,
        Done,
        Scroll,
        Tab,
        Option,
        Filter,
        Slider,
        KeyFilter,
        Choice,
        Page,
        Map,
        MapVisibility,
        MapLabel,
        MapSpot,
        MapControl,
        BookPage,
    );
    assert_eq!(classified("Graphical controls"), BTreeSet::from(names));
}

// These registries are private to the graphical executable. Read their
// declarations here so the offline check needs no renderer dependency.
fn key_variants<'a>(source: &'a str, name: &str) -> impl Iterator<Item = &'a str> {
    let (_, body) = source.split_once(&format!("enum {name} {{")).unwrap();
    body.lines()
        .take_while(|line| !line.starts_with('}'))
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with("//"))
        .map(|line| line.split(['(', ',']).next().unwrap())
}

#[test]
fn player_key_actions_and_line_commands_are_classified() {
    let keys = include_str!("../../eq-client-render/src/keys.rs");
    let lines = include_str!("../../eq-client-render/src/keys/commands.rs");
    assert_eq!(
        classified("Player keys"),
        key_variants(keys, "Act").collect()
    );
    let commands = key_variants(lines, "KeyLine").chain(key_variants(lines, "ChatKey"));
    assert_eq!(classified("Key commands"), commands.collect());
}

#[test]
fn slash_handler_registrations_are_classified() {
    let registry = include_str!("../../eq-client-render/src/slash_commands.rs");
    let handlers = registry
        .split("&[")
        .skip(1)
        .flat_map(|list| list.split_once(']').unwrap().0.lines())
        .map(|line| line.split("//").next().unwrap())
        .flat_map(|line| line.split(','))
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(|name| name.strip_suffix("::command_line").unwrap_or(name))
        .collect();
    assert_eq!(classified("Slash handlers"), handlers);
}

#[test]
fn fallback_game_commands_are_classified() {
    let source = include_str!("../../eq-client-render/src/game_commands.rs");
    // Include aliases in the same match arm. Ignore guards and expressions.
    let commands = source
        .lines()
        .map(str::trim)
        .filter(|line| line.starts_with('"'))
        .map(|line| {
            line.split("=>")
                .next()
                .unwrap()
                .split(" if ")
                .next()
                .unwrap()
        })
        .flat_map(|pattern| pattern.split('|'))
        .map(|word| word.trim().trim_matches('"'))
        .collect();
    assert_eq!(classified("Game slash commands"), commands);
}

// Several player spellings can reach one handler. Checking the registered
// functions alone would miss a new alias or local command in the resolver.
#[test]
fn player_slash_words_and_aliases_are_classified() {
    let source = include_str!("../../eq-client-render/src/commands.rs");
    let table = |prefix: &str| {
        let (_, declaration) = source.split_once(prefix).unwrap();
        let (_, entries) = declaration.split_once("= &[").unwrap();
        entries.split_once("];").unwrap().0
    };
    let mut words = BTreeSet::new();
    for row in table("const NAMES:").lines().map(str::trim) {
        if row.is_empty() || row.starts_with("//") {
            continue;
        }
        let (name, kind) = row.strip_prefix("(\"").unwrap().split_once("\", ").unwrap();
        if kind.starts_with("Gm,") {
            continue;
        }
        assert!(
            kind.starts_with("Own,") || kind.starts_with("Same("),
            "{row}"
        );
        assert!(words.insert(name), "duplicate slash word {name}");
    }
    for row in table("const OURS:")
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let name = row.strip_prefix('"').unwrap().strip_suffix('"').unwrap();
        assert!(words.insert(name), "duplicate local word {name}");
    }
    assert_eq!(classified("Player slash words"), words);
}
