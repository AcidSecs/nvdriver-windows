//! Which chips the GA10x start path (FWSEC-FRTS, Booter Load, GSP-RM) brings up. Turing takes it too.

use crate::gpu::chip_arch::ArchFamily;

/// Whether the family boots through that path at all. GA100 (implementation 0) has its own Booters and no display.
pub const fn uses_ga10x_boot(family: ArchFamily, implementation: u32) -> bool {
    match family {
        ArchFamily::Ampere => implementation != 0,
        ArchFamily::Turing | ArchFamily::Ada => true,
        _ => false,
    }
}

/// Whether this build starts GSP-RM on the chip. Turing has not run on a card with this driver: only `ga10x-admit` test
/// builds touch it, the others refuse the board as before.
pub const fn starts_gsp(family: ArchFamily, implementation: u32, test_build: bool) -> bool {
    uses_ga10x_boot(family, implementation) && (test_build || !matches!(family, ArchFamily::Turing))
}

/// Whether the adapter goes on to WDDM after GSP-RM is up. GA106, GA107 and AD107 ran on cards with this driver; AD102 ran
/// with an equivalent local change (issue #105). The values of GA104 are known from an RTX 3060 Ti, but no card with that chip has
/// run yet: only `ga10x-admit` test builds start it.
pub const fn admitted(family: ArchFamily, implementation: u32) -> bool {
    match family {
        ArchFamily::Ampere => matches!(implementation, 6 | 7),
        ArchFamily::Ada => matches!(implementation, 2 | 7),
        _ => false,
    }
}

/// Whether Windows runs as a guest, from CPUID: leaf 1 ECX bit 31, the vendor of leaf `0x4000_0000` (EBX, ECX, EDX)
/// and EBX of leaf `0x4000_0003`. Hyper-V's root partition (bare metal with Hyper-V or VBS on) holds the
/// CreatePartitions privilege, bit 0 there; a guest does not.
pub fn is_guest(hypervisor_present: bool, vendor: [u32; 3], partition_flags: u32) -> bool {
    const MICROSOFT_HV: [u32; 3] = [
        u32::from_le_bytes(*b"Micr"),
        u32::from_le_bytes(*b"osof"),
        u32::from_le_bytes(*b"t Hv"),
    ];
    hypervisor_present && !(vendor == MICROSOFT_HV && partition_flags & 1 != 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn admits_the_chips_with_board_values_only() {
        for imp in 0..16 {
            assert_eq!(admitted(ArchFamily::Ampere, imp), imp == 6 || imp == 7);
            assert_eq!(admitted(ArchFamily::Ada, imp), imp == 2 || imp == 7);
            assert!(!admitted(ArchFamily::Blackwell2, imp));
            assert!(!uses_ga10x_boot(ArchFamily::Blackwell2, imp));
            assert!(uses_ga10x_boot(ArchFamily::Turing, imp));
            assert!(!admitted(ArchFamily::Turing, imp));
            assert!(starts_gsp(ArchFamily::Turing, imp, true));
            assert!(!starts_gsp(ArchFamily::Turing, imp, false));
            assert!(starts_gsp(ArchFamily::Ada, imp, false));
            assert!(!starts_gsp(ArchFamily::Blackwell2, imp, true));
        }
        assert!(!uses_ga10x_boot(ArchFamily::Ampere, 0));
    }

    #[test]
    fn hyper_v_root_partition_is_not_a_guest() {
        let hv = [0x7263_694d, 0x666f_736f, 0x7648_2074];
        assert!(!is_guest(false, [0; 3], 0));
        assert!(!is_guest(true, hv, 1));
        assert!(is_guest(true, hv, 0));
        assert!(is_guest(true, [0x4b4d_564b, 0x564b_4d56, 0x4d], 1));
    }
}
