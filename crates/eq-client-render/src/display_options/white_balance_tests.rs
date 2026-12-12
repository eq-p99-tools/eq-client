//! The curve-free HDR path must retain the same view white balance as normal rendering.
use super::*;
use eq_client_core::clock::{Fog, ZoneSky};

#[test]
fn curve_free_hdr_preserves_temperature_and_tint_with_other_grading_held_equal() {
    let mut neutral = ColorGrading::default();
    neutral.global.exposure = -2.0;
    neutral.global.post_saturation = 0.6;
    let before = DisplayGrade::for_view(100, true, Some(&Tonemapping::None), Some(&neutral));
    for (temperature, tint) in [(-0.12, 0.0), (0.15, 0.0), (0.0, 0.05)] {
        let mut changed = neutral.clone();
        changed.global.temperature = temperature;
        changed.global.tint = tint;
        assert_ne!(
            DisplayGrade::for_view(100, true, Some(&Tonemapping::None), Some(&changed)),
            before,
            "white balance {temperature}/{tint} was discarded"
        );
        for (hdr, tone) in [
            (false, Tonemapping::None),
            (true, Tonemapping::ReinhardLuminance),
        ] {
            assert_eq!(
                DisplayGrade::for_view(100, hdr, Some(&tone), Some(&changed)),
                DisplayGrade::NEUTRAL,
                "the existing material/tone path already applies white balance"
            );
        }
    }
}

#[test]
fn noon_dusk_and_night_keep_the_production_daylight_white_balance() {
    let sky = ZoneSky {
        sky: 1,
        time_type: 1,
        fog: [Fog {
            color: [0; 3],
            near: 0.0,
            far: 0.0,
        }; 4],
    };
    let look = crate::daylight::day_night(eq_client_assets::clock::TITANIUM);
    let dusk = u16::midpoint(look.dusk.0, look.dusk.1);
    for minute in [12 * 60, dusk, 0] {
        let lit = crate::daylight::lighting(&sky, Some(minute), &look);
        let mut grade = ColorGrading::default();
        grade.global.exposure = lit.exposure;
        grade.global.post_saturation = lit.saturation;
        grade.global.temperature = lit.temperature;
        let actual = DisplayGrade::for_view(100, true, Some(&Tonemapping::None), Some(&grade));
        grade.global.temperature = 0.0;
        let without_balance =
            DisplayGrade::for_view(100, true, Some(&Tonemapping::None), Some(&grade));
        if minute == 12 * 60 {
            assert_eq!(actual, DisplayGrade::NEUTRAL);
        } else {
            assert_ne!(
                actual, without_balance,
                "time {minute} lost its temperature"
            );
        }
    }
}

#[test]
fn curve_free_hdr_uses_the_engine_balance_matrix_and_keeps_noon_exactly_neutral() {
    assert_eq!(
        DisplayGrade::for_view(100, true, Some(&Tonemapping::None), None),
        DisplayGrade::NEUTRAL
    );
    let mut grade = ColorGrading::default();
    for (temperature, tint) in [(-0.12, 0.0), (0.15, 0.0), (0.0, 0.05), (0.0, 0.0)] {
        grade.global.temperature = temperature;
        grade.global.tint = tint;
        let actual = DisplayGrade::for_view(100, true, Some(&Tonemapping::None), Some(&grade));
        let expected = if temperature == 0.0 && tint == 0.0 {
            Mat3::IDENTITY
        } else {
            ColorGradingUniform::from(grade.clone()).balance
        };
        assert_eq!(actual.balance, expected);
        assert!(actual.balance.is_finite());
    }
}
