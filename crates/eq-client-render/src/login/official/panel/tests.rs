use super::testing::{GOLD, LETTER, MOON, picture, tiles};
use super::*;
use eq_client_assets::{sidl::Piece, ui::Area};

/// The picture as the login screen's pieces give it, each texture `scale`
/// times as fine.
fn read(picture: &RgbaImage, scale: u32) -> Option<Picture> {
    let tiles = tiles(picture);
    let pieces: Vec<_> = tiles
        .iter()
        .enumerate()
        .map(|(number, ([x, y, width, height], _))| {
            let element = Element::Image {
                id: None,
                area: Area {
                    x: as_f32(*x),
                    y: as_f32(*y),
                    width: as_f32(*width),
                    height: as_f32(*height),
                },
                piece: Some(Piece {
                    texture: number.to_string(),
                    x: 0,
                    y: 0,
                    width: width * scale,
                    height: height * scale,
                }),
            };
            (String::new(), element)
        })
        .collect();
    Picture::of(&pieces, (640.0, 480.0), |file| {
        let tile = &tiles[file.parse::<usize>().unwrap()].1;
        let size = 256 * scale;
        Some(image::imageops::resize(
            tile,
            size,
            size,
            image::imageops::FilterType::Nearest,
        ))
    })
}

fn form(picture: &RgbaImage) -> Option<Form> {
    read(picture, 1).unwrap().form()
}

/// The form's pixel at this place on the login screen.
fn at(form: &Form, x: u32, y: u32) -> Rgba<u8> {
    *form.image.get_pixel(x - LEFT, y)
}

#[test]
fn tiles_make_the_picture_they_were_cut_from() {
    let picture = picture();
    assert_eq!(read(&picture, 1).unwrap().pixels, picture);
    let fine = read(&picture, 2).unwrap();
    assert_eq!((fine.scale, fine.pixels.dimensions()), (2, (1280, 960)));
    assert_eq!(fine.pixels.get_pixel(601, 121), picture.get_pixel(300, 60));
}

#[test]
fn the_form_is_framed_all_round_with_nothing_drawn_outside_it() {
    let form = form(&picture()).unwrap();
    assert_eq!(form.edge, [GOLD[0], GOLD[1], GOLD[2]]);
    for y in [100, 240, 400] {
        // A line of gold down each side, the same way in from each edge.
        for x in [262, 263, 264, 634, 635, 636] {
            assert_eq!(at(&form, x, y), GOLD, "{x},{y}");
        }
        for x in [260, 261, 637] {
            assert_eq!(at(&form, x, y)[3], 0, "{x},{y}");
        }
    }
    for x in [270, 350, 449, 630] {
        for (y, clear) in [(12, false), (472, false), (2, true), (478, true)] {
            assert_eq!(at(&form, x, y)[3] == 0, clear, "{x},{y}");
        }
    }
    // The crest stands over the frame, with nothing beside it.
    assert_eq!(at(&form, 449, 6), GOLD);
    assert_eq!(at(&form, 400, 6)[3], 0);
}

#[test]
fn the_moon_goes_and_the_logo_beside_it_stays() {
    let form = form(&picture()).unwrap();
    for y in 60..428 {
        for x in LEFT + 6..RIGHT - 6 {
            let pixel = at(&form, x, y);
            assert_eq!(pixel[3], 255, "{x},{y}");
            if x < 296 || (warmth(&pixel) <= 0 && x < 310) {
                assert!(light(&pixel) <= 60, "{x},{y}: {pixel:?}");
            }
        }
    }
    let [left, top, right, bottom] = LETTER;
    for y in top..bottom {
        for x in left..right {
            assert_eq!(at(&form, x, y), GOLD, "{x},{y}");
        }
    }
    // The trademark sign stays on its own side.
    assert_eq!(at(&form, 613, 100), GOLD);
    assert!(warmth(&at(&form, AXIS * 2 - 613, 100)) <= 0);
}

#[test]
fn a_finer_pack_gives_a_finer_form() {
    let form = read(&picture(), 2).unwrap().form().unwrap();
    assert_eq!(form.image.dimensions(), ((RIGHT - LEFT) * 2, 960));
    for x in [262, 635] {
        assert_eq!(*form.image.get_pixel((x - LEFT) * 2, 400), GOLD);
    }
}

#[test]
fn a_picture_laid_out_otherwise_is_not_cut() {
    let fill = |left, top, right, bottom, with| {
        let mut picture = picture();
        for y in top..bottom {
            for x in left..right {
                picture.put_pixel(x, y, with);
            }
        }
        picture
    };
    let black = Rgba([0, 0, 0, 255]);
    // No gold line at the right, no ornate corners, or a frame with a hole.
    assert!(form(&fill(630, 0, 640, 480, black)).is_none());
    assert!(form(&fill(280, 15, 620, 56, black)).is_none());
    assert!(form(&fill(420, 0, 440, 480, black)).is_none());
    assert!(form(&fill(0, 0, 640, 480, MOON)).is_none());
}

#[test]
fn a_screen_of_another_size_or_with_a_picture_missing_is_not_cut() {
    let piece = |file: &str| {
        let area = Area {
            x: 0.0,
            y: 0.0,
            width: 640.0,
            height: 480.0,
        };
        let piece = Piece {
            texture: file.into(),
            x: 0,
            y: 0,
            width: 640,
            height: 480,
        };
        (
            String::new(),
            Element::Image {
                id: None,
                area,
                piece: Some(piece),
            },
        )
    };
    let here = |file: &str| (file == "here").then(picture);
    assert!(Picture::of(&[piece("here")], (640.0, 480.0), here).is_some());
    assert!(Picture::of(&[piece("here")], (800.0, 600.0), here).is_none());
    assert!(Picture::of(&[piece("here"), piece("gone")], (640.0, 480.0), here).is_none());
    assert!(Picture::of(&[], (640.0, 480.0), here).is_none());
}

#[test]
fn a_framed_picture_loses_only_what_lies_outside_its_frame() {
    let framed = read(&picture(), 1).unwrap().framed().unwrap();
    assert_eq!(framed.get_pixel(3, 200)[3], 0);
    assert_eq!(*framed.get_pixel(20, 200), MOON);
    assert_eq!(*framed.get_pixel(11, 200), GOLD);
    let black = RgbaImage::from_pixel(640, 480, Rgba([0, 0, 0, 255]));
    assert!(read(&black, 1).unwrap().framed().is_none());
}
