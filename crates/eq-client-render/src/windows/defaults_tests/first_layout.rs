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
fn covered(directory: &std::path::Path, skin: &str, screen: UVec2) -> Vec<String> {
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

/// The installed skins at common screen sizes.
pub(super) fn check(directory: &std::path::Path) {
    let mut found = Vec::new();
    for skin in ["default", "velious"] {
        for (width, height) in [
            (800, 600),
            (1024, 768),
            (1280, 720),
            (1280, 960),
            (1600, 900),
            (1920, 1080),
        ] {
            found.extend(covered(directory, skin, UVec2::new(width, height)));
        }
    }
    assert!(found.is_empty(), "{}", found.join("\n"));
}

/// The default skin's sizes, as measured at 800 by 600: its spell bar opens
/// over the first hotbar there.
#[test]
fn no_window_of_a_first_login_covers_another() {
    let mut defaults = String::new();
    let windows = [
        ("EQUI_PlayerWindow.xml", "PlayerWindow", [516, 2, 144, 90]),
        ("EQUI_TargetWindow.xml", "TargetWindow", [516, 245, 140, 44]),
        ("EQUI_GroupWindow.xml", "GroupWindow", [516, 78, 147, 204]),
        ("EQUI_CastSpellWnd.xml", "CastSpellWnd", [0, 27, 45, 285]),
        ("EQUI_HotButtonWnd.xml", "HotButtonWnd", [0, 222, 94, 258]),
        ("EQUI_ChatWindow.xml", "ChatWindow", [98, 282, 418, 198]),
        ("EQUI_CompassWnd.xml", "CompassWindow", [0, 25, 98, 23]),
        ("EQUI_BuffWindow.xml", "BuffWindow", [430, 2, 133, 391]),
        (
            "EQUI_ActionsWindow.xml",
            "ActionsWindow",
            [516, 292, 124, 187],
        ),
    ];
    for (_, name, [x, y, ..]) in windows {
        let section = if name == "ChatWindow" {
            "MainChat"
        } else {
            name
        };
        let _ = std::fmt::Write::write_fmt(
            &mut defaults,
            format_args!("[{section}]\nXPos640x480={x}\nYPos640x480={y}\n"),
        );
    }
    let install = Install::new("first-layout", &defaults);
    for (file, name, [x, y, width, height]) in windows {
        std::fs::write(install.0.join("uifiles/default").join(file), format!(
            "<XML><Screen item=\"{name}\"><Location><X>{x}</X><Y>{y}</Y></Location><Size><CX>{width}</CX><CY>{height}</CY></Size></Screen></XML>"
        )).unwrap();
    }
    for (width, height) in [(800, 600), (1024, 768), (1280, 720), (1920, 1080)] {
        let covered = covered(&install.0, "default", UVec2::new(width, height));
        assert!(covered.is_empty(), "{}", covered.join("\n"));
    }
}
