//! Default editable chat colors from the Titanium client.
//!
//! The initializer at eqgame.exe 0x438d55/0x438dc2 loads `User_1` through
//! `User_86`. Its default reader at 0x438bd4 takes the first three bytes of
//! each four-byte row at 0x698848 as red, green and blue respectively.

const FIRST: u16 = 0x100;
const COLORS: [u32; eq_client_core::options::USER_COLOR_KINDS - 1] = [
    // Raw chat types 0x100 through 0x107.
    0xff_ff_ff, 0xbe_28_be, 0x00_ff_ff, 0x28_f0_28, 0x00_80_00, 0x00_80_00, 0xff_00_00, 0x5a_5a_ff,
    // Raw chat types 0x108 through 0x10f.
    0x5a_5a_ff, 0xff_ff_ff, 0xff_00_00, 0xff_ff_ff, 0xff_ff_ff, 0xff_ff_00, 0x5a_5a_ff, 0xff_ff_ff,
    // Raw chat types 0x110 through 0x117.
    0xff_ff_ff, 0xff_ff_ff, 0xff_ff_ff, 0xf0_f0_00, 0xf0_f0_00, 0xff_ff_ff, 0xff_ff_ff, 0xff_ff_ff,
    // Raw chat types 0x118 through 0x11f.
    0xff_ff_ff, 0x80_00_80, 0xff_ff_ff, 0x5a_5a_ff, 0xf0_f0_00, 0x00_8c_00, 0x5a_5a_ff, 0xff_00_00,
    // Raw chat types 0x120 through 0x127.
    0x5a_5a_ff, 0xff_00_00, 0xd7_9a_42, 0x6e_8f_b0, 0x6e_8f_b0, 0x6e_8f_b0, 0x6e_8f_b0, 0x6e_8f_b0,
    // Raw chat types 0x128 through 0x12f.
    0x6e_8f_b0, 0x6e_8f_b0, 0x6e_8f_b0, 0x6e_8f_b0, 0x6e_8f_b0, 0xff_ff_ff, 0xff_ff_ff, 0xff_00_00,
    // Raw chat types 0x130 through 0x137.
    0xff_00_00, 0xff_00_00, 0xff_00_00, 0xff_ff_ff, 0xff_ff_ff, 0xff_ff_ff, 0xff_ff_ff, 0xff_ff_ff,
    // Raw chat types 0x138 through 0x13f.
    0xff_ff_ff, 0xff_ff_ff, 0xff_ff_ff, 0xd7_9a_42, 0xd7_9a_42, 0xd7_9a_42, 0xd7_9a_42, 0xd7_9a_42,
    // Raw chat types 0x140 through 0x147.
    0xd7_9a_42, 0xd7_9a_42, 0xd7_9a_42, 0xd7_9a_42, 0xd7_9a_42, 0xff_ff_00, 0xff_00_ff, 0x00_c8_c8,
    // Raw chat types 0x148 through 0x14f.
    0xff_ff_ff, 0xff_ff_ff, 0x00_ff_ff, 0xff_00_00, 0xff_ff_ff, 0x5a_5a_ff, 0xff_ff_00, 0xff_ff_00,
    // Raw chat types 0x150 through 0x155.
    0xff_ff_ff, 0xff_ff_ff, 0xff_ff_ff, 0xff_ff_ff, 0xff_ff_ff, 0xff_9b_9b,
];

/// A chat message carries the raw type; the Colors tab numbers slots from 1.
/// At 0x4f2bc4/0x438ba7 positive types above the table select the first slot.
pub(super) fn user_type(raw: u32) -> Option<u16> {
    let index = raw.checked_sub(u32::from(FIRST))?;
    i32::try_from(raw).ok()?;
    let offset = u16::try_from(index)
        .ok()
        .filter(|i| usize::from(*i) < COLORS.len())
        .unwrap_or(0);
    Some(FIRST + offset)
}

pub(super) fn rgb(raw: u16) -> Option<[u8; 3]> {
    let index = usize::from(raw.checked_sub(FIRST)?);
    let [_, red, green, blue] = COLORS.get(index)?.to_be_bytes();
    Some([red, green, blue])
}
