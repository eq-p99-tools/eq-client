//! Every window a first login shows, from its official first-run place.
use super::*;

const OPEN: [WindowId; 9] = [
    WindowId::Player,
    WindowId::Target,
    WindowId::Group,
    WindowId::Spells,
    WindowId::Actions,
    WindowId::Chat,
    WindowId::Compass,
    WindowId::Effects,
    WindowId::ActionsWindow,
];

/// The windows of a first login that still cover another, once settled.
fn covered_at(directory: &std::path::Path, skin: &str, screen: UVec2) -> Vec<String> {
    let mut scene = Scene::new(directory, skin, screen, 100, 1.0);
    // Neither short effects nor the client's own Status panel show yet.
    let [group, effects, songs, status] = scene.neighbors;
    for closed in [songs, status] {
        scene.app.world_mut().despawn(closed);
    }
    let windows = OPEN.map(|id| {
        let entity = match id {
            WindowId::Group => group,
            WindowId::Effects => effects,
            WindowId::ActionsWindow => scene.actions,
            _ => protected::add(&mut scene, id),
        };
        (id, entity)
    });
    scene.settle();
    for (id, entity) in windows {
        let drawn = scene.app.world().get::<crate::skinned::Drawn>(entity);
        assert!(drawn.is_some(), "{skin} {screen:?} {id:?} is not drawn");
    }
    scene.enable();
    // One window moves at a time, once the last move is measured.
    for _ in 0..4 {
        scene.settle();
    }
    let mut places: Vec<_> = windows
        .iter()
        .map(|&(id, entity)| (format!("{id:?}"), scene.rect(entity)))
        .collect();
    places.push(("EQ button".into(), scene.rect(scene.launcher)));
    let settled = places.clone();
    scene.settle();
    for ((id, entity), (_, place)) in windows.iter().zip(&settled) {
        assert_eq!(scene.rect(*entity), *place, "{skin} {screen:?} {id:?}");
    }
    let mut covered = Vec::new();
    for (index, (id, place)) in places.iter().enumerate() {
        assert!(place.size().min_element() > 0., "{skin} {screen:?} {id}");
        for (other, theirs) in &places[index + 1..] {
            if overlaps(*place, *theirs) {
                covered.push(format!(
                    "{skin} {screen:?}: {id} {place:?} and {other} {theirs:?}"
                ));
            }
        }
    }
    covered
}

/// The same at common screen sizes.
fn covered(directory: &std::path::Path, skin: &str) -> Vec<String> {
    [
        (800, 600),
        (1024, 768),
        (1280, 720),
        (1280, 960),
        (1600, 900),
        (1920, 1080),
    ]
    .into_iter()
    .flat_map(|(width, height)| covered_at(directory, skin, UVec2::new(width, height)))
    .collect()
}

/// The installed skins.
pub(super) fn check(directory: &std::path::Path) {
    let found = ["default", "velious"].map(|skin| covered(directory, skin));
    assert!(found.concat().is_empty(), "{}", found.concat().join("\n"));
}

/// A window's file, its screen, and where the skins place it on the screen of
/// 640 by 480 they were made for.
const PLACED: [(&str, &str, [i32; 2]); 9] = [
    ("EQUI_PlayerWindow.xml", "PlayerWindow", [516, 0]),
    ("EQUI_TargetWindow.xml", "TargetWindow", [516, 242]),
    ("EQUI_GroupWindow.xml", "GroupWindow", [516, 78]),
    ("EQUI_ActionsWindow.xml", "ActionsWindow", [516, 292]),
    ("EQUI_HotButtonWnd.xml", "HotButtonWnd", [0, 230]),
    ("EQUI_CastSpellWnd.xml", "CastSpellWnd", [0, 27]),
    ("EQUI_ChatWindow.xml", "ChatWindow", [98, 282]),
    ("EQUI_CompassWnd.xml", "CompassWindow", [0, 25]),
    ("EQUI_BuffWindow.xml", "BuffWindow", [430, 2]),
];

/// The sizes of three skins' windows, in the order of [`PLACED`].
const SIZES: [(&str, [[i32; 2]; 9]); 3] = [
    (
        "small-group",
        [
            [130, 88],
            [144, 50],
            [144, 150],
            [124, 187],
            [96, 260],
            [45, 285],
            [418, 198],
            [98, 23],
            [133, 391],
        ],
    ),
    (
        "tall-group",
        [
            [147, 92],
            [147, 50],
            [147, 204],
            [124, 187],
            [96, 260],
            [45, 285],
            [418, 198],
            [98, 23],
            [133, 391],
        ],
    ),
    (
        "wide-windows",
        [
            [270, 65],
            [270, 65],
            [256, 215],
            [144, 175],
            [215, 215],
            [45, 285],
            [418, 198],
            [98, 23],
            [133, 391],
        ],
    ),
];

/// A screen's size, and places on it.
type OnScreen = ((u32, u32), [[i32; 2]; 5]);

/// First-run places some installations give the first five of [`PLACED`] for
/// one screen: the group window in the corner, over the player window.
const CORNER: [OnScreen; 4] = [
    (
        (800, 600),
        [[676, 0], [674, 382], [672, 432], [549, 411], [0, 310]],
    ),
    (
        (1024, 768),
        [[898, 527], [898, 476], [899, 602], [897, 289], [0, 478]],
    ),
    (
        (1280, 720),
        [[1154, 479], [1155, 429], [1155, 554], [94, 525], [0, 430]],
    ),
    (
        (1600, 900),
        [[1474, 659], [1475, 609], [1475, 734], [-1, 461], [0, 610]],
    ),
];

/// Every first-run section, with or without places for one screen.
fn defaults(corner: bool) -> String {
    let section = |(index, (_, name, _)): (usize, (&str, &str, [i32; 2]))| {
        let name = if name == "ChatWindow" {
            "MainChat"
        } else {
            name
        };
        let places = CORNER.into_iter().filter(|_| corner);
        let places = places.filter_map(|((width, height), places)| {
            let [x, y] = places.get(index)?;
            Some(format!(
                "XPos{width}x{height}={x}\nYPos{width}x{height}={y}\n"
            ))
        });
        // A place for a screen no test uses still makes a section.
        format!("[{name}]\nXPos2560x1600=0\n{}", places.collect::<String>())
    };
    PLACED.into_iter().enumerate().map(section).collect()
}

#[test]
fn no_window_of_a_first_login_covers_another() {
    let mut found = Vec::new();
    for (name, sizes) in SIZES {
        for corner in [false, true] {
            let install = Install::new(&format!("{name}-{corner}"), &defaults(corner));
            for ((file, screen, [x, y]), [width, height]) in PLACED.into_iter().zip(sizes) {
                std::fs::write(install.0.join("uifiles/default").join(file), format!(
                    "<XML><Screen item=\"{screen}\"><Location><X>{x}</X><Y>{y}</Y></Location><Size><CX>{width}</CX><CY>{height}</CY></Size></Screen></XML>"
                )).unwrap();
            }
            found.extend(
                covered(&install.0, "default")
                    .into_iter()
                    .map(|pair| format!("{name}, corner places {corner}, {pair}")),
            );
        }
    }
    assert!(found.is_empty(), "{}", found.join("\n"));
}
