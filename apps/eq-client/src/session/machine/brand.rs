//! x86 Linux: sysinfo trims the model name from /proc/cpuinfo. Read the
//! three brand leaves directly so spaces survive through the first NUL.

#[cfg(all(target_os = "linux", any(target_arch = "x86", target_arch = "x86_64")))]
pub(super) fn read() -> Option<String> {
    #[cfg(target_arch = "x86")]
    use std::arch::x86::__cpuid;
    #[cfg(target_arch = "x86_64")]
    use std::arch::x86_64::__cpuid;

    from_leaves(|leaf| {
        let regs = __cpuid(leaf);
        [regs.eax, regs.ebx, regs.ecx, regs.edx]
    })
}

fn from_leaves(read: impl Fn(u32) -> [u32; 4]) -> Option<String> {
    if read(0x8000_0000)[0] < 0x8000_0004 {
        return None;
    }
    let bytes: Vec<_> = (0x8000_0002..=0x8000_0004)
        .flat_map(read)
        .flat_map(u32::to_le_bytes)
        .take_while(|&byte| byte != 0)
        .collect();
    let name = String::from_utf8(bytes).ok()?;
    (!name.trim().is_empty()).then_some(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(bytes: [u8; 48]) -> Option<String> {
        let words = bytes.as_chunks::<4>().0;
        from_leaves(|leaf| {
            if leaf == 0x8000_0000 {
                return [0x8000_0004, 0, 0, 0];
            }
            let start = (leaf - 0x8000_0002) as usize * 4;
            std::array::from_fn(|index| u32::from_le_bytes(words[start + index]))
        })
    }

    #[test]
    fn the_brand_keeps_both_margins_until_the_first_nul() {
        let mut raw = [b' '; 48];
        raw[2..6].copy_from_slice(b"Test");
        raw[14..20].copy_from_slice(b"Sample");
        raw[32..35].copy_from_slice(b"CPU");
        assert_eq!(fixture(raw), Some(String::from_utf8(raw.to_vec()).unwrap()));
        raw[38] = 0;
        raw[39] = 0xff;
        assert_eq!(
            fixture(raw).as_deref(),
            Some("  Test        Sample            CPU   ")
        );
    }

    #[test]
    fn unsupported_or_empty_brand_uses_the_system_fallback() {
        assert_eq!(
            from_leaves(|leaf| {
                assert_eq!(leaf, 0x8000_0000);
                [0x8000_0003, 0, 0, 0]
            }),
            None
        );
        for bytes in [[0; 48], [b' '; 48], [0xff; 48]] {
            assert_eq!(fixture(bytes), None);
        }
    }
}
