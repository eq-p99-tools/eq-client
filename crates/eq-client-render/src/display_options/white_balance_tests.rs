//! Curve-free HDR restores the grading features used by ordinary LDR materials.
use super::*;
use eq_client_core::clock::{Fog, ZoneSky};

#[test]
fn curve_free_hdr_matches_the_ldr_material_grading_feature_subset() {
    let mut neutral = ColorGrading::default();
    neutral.global.exposure = -2.0;
    neutral.global.post_saturation = 0.6;
    let before = DisplayGrade::for_view(100, true, Some(&Tonemapping::None), Some(&neutral));
    for (temperature, tint) in [(-0.12, 0.0), (0.15, 0.0), (0.0, 0.05)] {
        let mut changed = neutral.clone();
        changed.global.temperature = temperature;
        changed.global.tint = tint;
        assert_eq!(
            DisplayGrade::for_view(100, true, Some(&Tonemapping::None), Some(&changed)),
            before,
            "LDR material specialization does not enable white balance"
        );
        for (hdr, tone) in [
            (false, Tonemapping::None),
            (true, Tonemapping::ReinhardLuminance),
        ] {
            assert_eq!(
                DisplayGrade::for_view(100, hdr, Some(&tone), Some(&changed)),
                DisplayGrade::NEUTRAL,
                "leave material grading and the separate HDR tone pass alone"
            );
        }
    }
}

pub(super) fn daylight_grade(minute: u16) -> ColorGrading {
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
    let lit = crate::daylight::lighting(&sky, Some(minute), &look);
    let mut grade = ColorGrading::default();
    grade.global.exposure = lit.exposure;
    grade.global.post_saturation = lit.saturation;
    grade.global.temperature = lit.temperature;
    grade
}

#[test]
fn noon_dusk_and_night_retain_exposure_and_saturation_without_an_extra_color_cast() {
    let look = crate::daylight::day_night(eq_client_assets::clock::TITANIUM);
    let dusk = u16::midpoint(look.dusk.0, look.dusk.1);
    for minute in [12 * 60, dusk, 0] {
        let mut grade = daylight_grade(minute);
        let actual = DisplayGrade::for_view(100, true, Some(&Tonemapping::None), Some(&grade));
        assert_eq!(actual.exposure, grade.global.exposure.exp2());
        assert_eq!(actual.saturation, grade.global.post_saturation);
        grade.global.temperature = 0.0;
        assert_eq!(
            actual,
            DisplayGrade::for_view(100, true, Some(&Tonemapping::None), Some(&grade)),
            "time {minute} must use the same grading subset as LDR"
        );
        if minute == 12 * 60 {
            assert_eq!(actual, DisplayGrade::NEUTRAL);
        } else {
            assert!(actual.exposure < 1.0, "night exposure repair must remain");
        }
    }
}
