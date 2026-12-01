//! Cross-checks against the descriptor hashes recorded in the porting specs.

use super::{
    SPI_S1, SPI_SERIES1, SPI_SERIES2, SPI_SERIES3_13, SPI_SERIES3_15, UM_MT2, WELLSPRING3,
    WELLSPRING5, WELLSPRING6, WELLSPRING7A, WELLSPRING8, to_legacy_c_spi, to_legacy_um,
};
use amtptp_core::hid::descriptor::{TlcUsage, report_descriptor_spi};
use amtptp_core::hid::feature::HQA_BLOB;
use amtptp_usb_bt::ptp::descriptor::report_descriptor_u32_id;

#[path = "../../../../amtptp-core/tests/support/sha256.rs"]
mod sha256;

use sha256::sha256;

#[test]
fn legacy_projected_builders_match_spec_sha256() {
    // usbum.md 5.1, spikm.md 5.1, crosscut A7.1.
    let cases: [(&str, Vec<u8>); 15] = [
        (
            "a94733137748c90e10982b8e472b2f82f4e1fac862b32b83ee67e7629aed214c",
            to_legacy_um(&report_descriptor_u32_id(WELLSPRING3)),
        ),
        (
            "3b57036a6f16393ef1be451395fc4eec774f0630d798288a762b5e38133285ca",
            to_legacy_um(&report_descriptor_u32_id(WELLSPRING5)),
        ),
        (
            "83e1b906e55b42957a3a504d36219004ffcb83065ed2fd2d6d035bb14485d007",
            to_legacy_um(&report_descriptor_u32_id(WELLSPRING6)),
        ),
        (
            "9a509e4407b52d68371a8e49b999cc7c55e268c5e4e5d75437c8ba4c34e21703",
            to_legacy_um(&report_descriptor_u32_id(WELLSPRING7A)),
        ),
        (
            "13d94c5f486b201ef4d7919d2f955415560799cc78b12524b874bce6dee7724a",
            to_legacy_um(&report_descriptor_u32_id(WELLSPRING8)),
        ),
        (
            "c803f5c305a07a33d24e518be786ade6338bad844105657e64c582ba7fa13f25",
            to_legacy_um(&UM_MT2),
        ),
        (
            "21a4d11df641c918bbe5b9718c7b054f6d399b21d4296b81bd3e9f85cc617cd3",
            to_legacy_c_spi(&SPI_S1),
        ),
        (
            "868c9d50ac9ca620a578e717daf8dfb215086e83e8bf175851b712a6f809b1aa",
            to_legacy_c_spi(&report_descriptor_spi(TlcUsage::TouchScreen, SPI_SERIES1)),
        ),
        (
            "5dab7a973382bbada6cedb4c47e0f1d7bc2d72d263ed5fd86545f96f2f8c9a3f",
            to_legacy_c_spi(&report_descriptor_spi(TlcUsage::TouchPad, SPI_SERIES2)),
        ),
        (
            "d4d5f0b8146fa01c0421653fff153cee5ff73679576546a1e8378f44cf479bbe",
            to_legacy_c_spi(&report_descriptor_spi(TlcUsage::TouchScreen, SPI_SERIES2)),
        ),
        (
            "fb0db27b1cdf967200ffd68b01005a15ffcebfd0e2786f8dba7bd163b324fcf9",
            to_legacy_c_spi(&report_descriptor_spi(TlcUsage::TouchPad, SPI_SERIES3_13)),
        ),
        (
            "28d6043da39c1cc339b20f49f20059f5bf91c32573ca74c25b9fa865e01582bf",
            to_legacy_c_spi(&report_descriptor_spi(
                TlcUsage::TouchScreen,
                SPI_SERIES3_13,
            )),
        ),
        (
            "31cd97cce4b5bfafc67bb490a1b3d2f2cf0d573c03e811181e2e7b424490361b",
            to_legacy_c_spi(&report_descriptor_spi(TlcUsage::TouchPad, SPI_SERIES3_15)),
        ),
        (
            "976e5046059319cf83acb73000237753a9d2e74e52f5f73da65b5f74b16359d7",
            to_legacy_c_spi(&report_descriptor_spi(
                TlcUsage::TouchScreen,
                SPI_SERIES3_15,
            )),
        ),
        (
            "b57b851d567808906f61a0122273da05c972140f1007355390aaf5dda8a072af",
            HQA_BLOB.to_vec(),
        ),
    ];
    for (expected, bytes) in &cases {
        assert_eq!(&sha256(bytes), expected);
    }
}
