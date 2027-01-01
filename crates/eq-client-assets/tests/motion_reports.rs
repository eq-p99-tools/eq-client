//! Keep direct reads of a spawn's last report visible in review.
//! Gameplay normally wants `state.position` or `Spawn::carried`.

#[path = "../test_support/sources.rs"]
mod sources;

use std::{collections::BTreeMap, path::Path};

// Include tests so a new production read in a file with tests still shows up.
const READS: &[(&str, usize)] = &[
    // a return to camp judges only what the server reported, and until when
    ("apps/ma-headless/src/run/camp/pull/retreat/bind.rs", 4),
    ("agent/src/actors.rs", 1),     // pace from the reported inputs
    ("agent/src/commands.rs", 1),   // test clock
    ("core/src/world.rs", 5),       // accessors, tick and carry origin
    ("core/src/world/actor.rs", 3), // motion writes and the debug agreement check
    ("core/src/world/zone.rs", 5),  // corpse placement
    ("core/src/world/tests.rs", 7),
    ("core/src/world/tests/own_actor.rs", 1), // movement receipt
    ("core/src/world/tests/banker.rs", 1),    // test clock
    ("core/src/world/tests/targeting.rs", 1), // test clock
    ("core/src/world/tests/target_end.rs", 2),
    ("movement/src/driver.rs", 1),  // test clock
    ("movement/src/pursuit.rs", 1), // script chase changes its clock on a new place
    ("render/src/entities.rs", 1),  // catch-up, carrier frame and diagnostics
    ("render/src/entities/tests/zero_speed.rs", 2),
    ("render/src/map/motion.rs", 1), // direction from the first step of a fresh report
    ("render/src/script/chase_route.rs", 1), // raw_target in the trace
    ("render/src/script/report/movement.rs", 1), // local LOS promises the reported origin
    ("state/src/event_log.rs", 1),   // before and after evidence
    ("world/src/character.rs", 1),   // distance between drawn root and report
    ("world/src/character/remote.rs", 1), // match animation speed to a report
];

#[test]
fn only_listed_readers_use_spawn_motion_reports() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut found = BTreeMap::new();
    sources::visit(&root, &["apps", "crates"], |file, source| {
        if !file.components().any(|part| part.as_os_str() == "src") {
            return;
        }
        let count = source
            .lines()
            .map(|line| {
                let code = line.split("//").next().unwrap_or_default();
                [
                    ".motion_report",
                    ".reported_position",
                    "::motion_report",
                    "::reported_position",
                ]
                .iter()
                .map(|name| code.matches(*name).count())
                .sum::<usize>()
            })
            .sum::<usize>();
        if count > 0 {
            found.insert(file.to_string_lossy().replace('\\', "/"), count);
        }
    })
    .unwrap();
    let allowed = READS
        .iter()
        .map(|(path, count)| {
            let root = if path.starts_with("apps/") {
                ""
            } else {
                "crates/eq-client-"
            };
            (format!("{root}{path}"), *count)
        })
        .collect();
    assert_eq!(found, allowed, "review each new report reader");
}
