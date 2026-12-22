// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `core-root-cheats-movie-y2r`: tests of the converter. The C++ has none.

use super::*;
use cal3ds_api::PAddr;
use cal3ds_api::regions::FCRAM_PADDR;
use cal3ds_mem::memory::{PageTable, WriteLog};
use parking_lot::Mutex;
use std::sync::Arc;

struct Random(u64);
impl Random {
    fn next(&mut self) -> u32 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        (self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 32) as u32
    }
    fn below(&mut self, end: u32) -> u32 {
        self.next() % end
    }
}

const SIZE: u32 = 0x8_0000;

/// Memory at address 0.
fn space() -> AddressSpace {
    let memory = GuestMemory::new(false).unwrap();
    let table = PageTable::new();
    memory.register_table(&table);
    let space = memory.space(&table);
    space.map(VAddr(0), SIZE, PAddr(FCRAM_PADDR));
    space
}
fn contents(space: &AddressSpace) -> Vec<u8> {
    let mut all = vec![0; SIZE as usize];
    space.read_block(VAddr(0), &mut all);
    all
}
fn buffer(address: u32, transfer_unit: u32, gap: u32) -> ConversionBuffer {
    ConversionBuffer { address, image_size: 0, transfer_unit: transfer_unit as u16, gap: gap as u16 }
}

const BT_601: [i16; 8] = [0x100, 0x166, 0xB6, 0x58, 0x1C5, -0x166F, 0x10EE, -0x1C5B];

/// 8 lines of a grey ramp, to RGBA8.
fn ramp(space: &AddressSpace, width: u32, lines: u32) -> ConversionConfig {
    let luma: Vec<u8> = (0..width * lines).map(|i| i as u8).collect();
    space.write_block(VAddr(0x1_0000), &luma);
    space.write_block(VAddr(0x2_0000), &[0x80; 0x1_0000]);
    ConversionConfig {
        input_format: InputFormat::Yuv422Indiv8,
        output_format: OutputFormat::Rgba8,
        rotation: Rotation::None,
        alignment: BlockAlignment::Linear,
        input_line_width: width as u16,
        input_lines: lines as u16,
        coefficients: BT_601,
        alpha: 0xFF,
        source_y: buffer(0x1_0000, width, 0),
        source_u: buffer(0x2_0000, width / 2, 0),
        source_v: buffer(0x2_0000, width / 2, 0),
        source_yuyv: buffer(0, 0, 0),
        destination: buffer(0x5_0000, width * 4, 0),
    }
}
/// The red channel of `count` pixels, which for grey is the luma.
fn reds(space: &AddressSpace, count: usize) -> Vec<u8> {
    contents(space)[0x5_0000..].chunks(4).map(|pixel| pixel[3]).take(count).collect()
}

/// The memory after each of 160 random conversions is the one `y2r.cpp` leaves. The hashes come from that file, built for
/// the PC with clang and the same generator; it zeroed its buffer at the start, which the original leaves as it finds it.
/// The cases have every combination of formats, rotation and layout, gaps, short last strips with transfers of all 8 lines,
/// and transfers that end inside of a pixel.
#[test]
fn memory_is_as_the_cpp_leaves_it() {
    let space = space();
    for (i, &expected) in HASHES.iter().enumerate() {
        let mut random = Random(i as u64 + 1);
        (0..8).for_each(|_| _ = random.next());
        let filling: Vec<u32> = (0..SIZE / 4).map(|_| random.next()).collect();
        space.write_block(VAddr(0), bytemuck::cast_slice(&filling));

        let input_format = [
            InputFormat::Yuv422Indiv8,
            InputFormat::Yuv420Indiv8,
            InputFormat::Yuv422Indiv16,
            InputFormat::Yuv420Indiv16,
            InputFormat::Yuyv422Interleaved,
        ][i % 5];
        let output_format =
            [OutputFormat::Rgba8, OutputFormat::Rgb8, OutputFormat::Rgb5A1, OutputFormat::Rgb565][i / 5 % 4];
        let rotation =
            [Rotation::None, Rotation::Clockwise90, Rotation::Clockwise180, Rotation::Clockwise270][i / 20 % 4];
        let alignment = [BlockAlignment::Linear, BlockAlignment::Block8x8][i / 80];
        let width = 8 * (1 + random.below(16));
        let lines = if i / 80 == 1 { 8 * (1 + random.below(5)) } else { 1 + random.below(40) };
        let mut coefficients = std::array::from_fn(|k| {
            let value = random.next();
            if k < 5 { (value & 0x3FF) as i16 } else { value as i16 }
        });
        if i % 3 == 0 {
            coefficients = BT_601;
        }
        let alpha = random.next() as u16;
        let sample = if matches!(i % 5, 2 | 3) { 2 } else { 1 };
        let sources: [ConversionBuffer; 4] = std::array::from_fn(|k| {
            let address = 0x1_0000 * (k as u32 + 1) + random.below(64);
            random.next();
            let mut unit = [width, width / 4, width / 4, width * 2][k] * sample;
            if matches!(k, 1 | 2) && !matches!(i % 5, 1 | 3) && random.below(2) != 0 {
                unit *= 2;
            }
            buffer(address, unit, random.below(20))
        });
        let address = 0x5_0000 + random.below(64);
        random.next();
        let gap = random.below(20);
        let size = [4, 3, 2, 2][i / 5 % 4];
        let unit = match [1, 2, 4, 8, 16, 0][random.below(6) as usize] {
            0 => width * size - 1,
            parts => width * 8 / parts * size,
        };
        let [source_y, source_u, source_v, source_yuyv] = sources;
        let config = ConversionConfig {
            input_format,
            output_format,
            rotation,
            alignment,
            input_line_width: width as u16,
            input_lines: lines as u16,
            coefficients,
            alpha,
            source_y,
            source_u,
            source_v,
            source_yuyv,
            destination: buffer(address, unit, gap),
        };
        convert(&space.mem, &space, config);
        let hash = contents(&space)
            .iter()
            .fold(0xCBF2_9CE4_8422_2325u64, |hash, &byte| (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01B3));
        assert_eq!(hash, expected, "case {i}: {config:?}");
    }
}

/// A turn is one of each strip, not of the picture.
#[test]
fn strips_turn_by_themselves() {
    let space = space();
    let mut config = ramp(&space, 16, 16);
    config.rotation = Rotation::Clockwise180;
    convert(&space.mem, &space, config);
    let got = reds(&space, 256);
    let expected: Vec<u8> = (0..=127).rev().chain((128..=255).rev()).collect();
    assert_eq!(got, expected);

    config.rotation = Rotation::Clockwise90;
    config.destination.transfer_unit = 32;
    convert(&space.mem, &space, config);
    assert_eq!(reds(&space, 8), [112, 96, 80, 64, 48, 32, 16, 0]);
}

#[test]
fn a_picture_with_settings_that_cannot_be_changes_nothing() {
    let space = space();
    let good = ramp(&space, 16, 8);
    let before = contents(&space);
    let changes: [fn(&mut ConversionConfig); 8] = [
        |config| config.input_line_width = 0,
        |config| config.input_line_width = 12,
        |config| config.input_line_width = 1032,
        |config| (config.alignment, config.input_lines) = (BlockAlignment::Block8x8, 12),
        |config| config.source_y.transfer_unit = 0,
        |config| config.source_u.transfer_unit = 7,
        |config| config.destination.transfer_unit = 0,
        |config| {
            config.input_format = InputFormat::Yuv422Indiv16;
            config.source_y.transfer_unit = 1;
        },
    ];
    for change in changes {
        let mut config = good;
        change(&mut config);
        convert(&space.mem, &space, config);
        assert!(contents(&space) == before, "{config:?}");
    }
    convert(&space.mem, &space, good);
    assert!(contents(&space) != before);
}

#[test]
fn unmapped_buffers_do_no_harm() {
    let space = space();
    let mut config = ramp(&space, 16, 8);
    config.source_v.address = SIZE;
    config.destination.address = SIZE - 64;
    convert(&space.mem, &space, config);
    // V is 0 there: green is (-0x58 * 0x80 / 8 + 0x10EE + 0x18) / 32.
    assert_eq!(contents(&space)[SIZE as usize - 64..][..4], [0xFF, 0, 92, 0]);
}

/// The page log of Run-Ahead has to hear of every byte, or a rollback keeps the picture of a frame that did not happen.
#[test]
fn run_ahead_hears_of_the_output() {
    #[derive(Default)]
    struct Log(Mutex<Vec<(u32, u32)>>);
    impl WriteLog for Log {
        fn before_write(&self, addr: PAddr, len: u32) {
            self.0.lock().push((addr.0 - FCRAM_PADDR, len));
        }
        fn view_made_writable(&self, _: *const u8, _: *mut u8, _: usize, _: usize) {}
    }
    let space = space();
    let mut config = ramp(&space, 16, 8);
    config.destination.gap = 4;
    let log = Arc::new(Log::default());
    space.mem.set_write_log(Some(log.clone()));
    convert(&space.mem, &space, config);
    space.mem.set_write_log(None);
    assert_eq!(*log.0.lock(), (0..8).map(|line| (0x5_0000 + line * 68, 64)).collect::<Vec<_>>());
}

#[rustfmt::skip]
const HASHES: [u64; 160] = [
    0x2A77_AB93_CC8C_7E55, 0xDEAD_E5C7_0BBE_EB99, 0x7C11_E4F1_E5B0_63DF, 0x2956_EF2D_86E8_591E,
    0x2A6E_D91F_6FCC_C051, 0x63E0_4842_DE78_959F, 0x7929_2132_BF47_D10E, 0x5932_7B05_581F_C6E4,
    0xD674_CD54_D41A_3122, 0x137E_D86E_BEC4_A64B, 0xCD3B_65AD_EB5B_2710, 0x28C3_4B3A_1133_C0A9,
    0x9715_0CE4_D87C_4C75, 0xDB13_C526_4BBE_E315, 0x3F69_A0CC_FBBC_20C2, 0xE302_7C3A_4B8A_2909,
    0x5D18_0BA3_F35D_1EF2, 0x72E6_786B_7909_F4D3, 0xA4D6_0D89_D8FF_F845, 0xEB18_7CAA_7E84_F783,
    0xA15A_F52B_8FE9_2B69, 0x1BF7_A99D_EF72_B2A5, 0xA3DC_DD85_84FF_FA5C, 0x1638_D8B0_F53A_FB30,
    0xE189_57CF_D1D9_A135, 0xEE93_048B_880F_5DB2, 0x26B7_930F_BF83_A958, 0x047D_B736_978B_32BB,
    0x1926_8ABC_038C_4015, 0x31A9_F1C5_A2EA_253F, 0x4A8E_0545_C8A0_5A7B, 0x771D_2005_5EB9_5554,
    0x017D_3AA1_B230_4513, 0x1D27_DB38_1920_E63E, 0x02F6_C928_00A2_E8EC, 0x2CDE_3A8C_E3AA_E39F,
    0x56A9_9B65_43E0_5919, 0xDA92_FCE8_5592_7623, 0xD4C0_A8B2_2830_3079, 0xBBEF_AF1A_79EF_C931,
    0x884F_0C32_21F7_3C57, 0xD172_3219_A798_5B27, 0xF0EC_9133_0942_2FF9, 0xC44A_EFF6_D707_8F42,
    0x5724_175E_334C_575F, 0xB61E_F297_0F0E_A044, 0x1189_205C_0842_21ED, 0xF951_EB9B_BE2B_1BD7,
    0x8A18_C1BE_4C9E_6259, 0x2545_E31F_F813_6B11, 0x80D3_513A_1CD5_B40A, 0x0743_2DCD_B718_D7D0,
    0x2928_636C_7F31_1210, 0xF83E_C793_0697_C619, 0xE53A_52B1_B9FD_84AB, 0x88C3_BF2C_7BF8_0884,
    0xF6DD_EC03_B6CD_01F0, 0x10E3_5620_D523_64A5, 0xC4BF_BBF4_8BE3_085E, 0x6C2C_36CF_D23B_ABAC,
    0x6622_7EBB_8855_3C03, 0x5B61_6CDD_B062_2D9C, 0x2F41_B93E_1EF2_1A98, 0x32D4_6DF7_9FE5_F47D,
    0x41C7_567B_921D_6741, 0x1B9B_D194_3258_A264, 0x1BE1_468C_92AD_6228, 0x633E_F759_7D64_DD0C,
    0xAFD9_8907_62F0_E912, 0x92C7_0D7A_84EC_D892, 0xD0E4_16A4_3217_5140, 0x6496_AC11_048E_DB84,
    0x3BCA_E6A9_9341_1364, 0xAF70_E3E8_F4CD_9CE1, 0x9CDE_271C_7D31_E2E2, 0x2D52_0A9A_692D_7BF1,
    0x4DBB_9FAB_A869_F891, 0x6B7D_B255_50A0_55CA, 0x27EE_E8D7_4263_B903, 0x4AC3_0AAC_41D2_0274,
    0x23B4_2654_4B6F_6A95, 0x515D_9A43_3ED9_610F, 0xCEB5_4AB5_2CEA_1265, 0x58C4_540E_736C_D5C3,
    0xB15E_FAA2_DB33_8FEC, 0xAF34_ABED_2F8C_099A, 0x0BA2_F5CC_1166_0AFF, 0x290E_260C_8EEA_B053,
    0x0798_8C5F_A03B_F885, 0x0EBA_FAAE_B4E6_94E2, 0x8727_E36F_3817_4CE8, 0xA582_E5C6_D935_7149,
    0x9D78_C8D5_5BA1_199E, 0x6B4C_FF06_ABB5_E936, 0x5934_66CD_6929_D48A, 0x0D31_CB5F_0E6F_FA15,
    0x75B4_2CC1_A263_64CB, 0xC202_28CE_98CB_E1E1, 0x4094_878B_C50F_A5A9, 0x23ED_5640_7E25_FAA6,
    0xE4BD_2426_7392_4778, 0xC3F8_FFCB_A79E_155E, 0xF6CA_0942_CF03_4E9D, 0x940E_60FE_026E_4978,
    0x94C8_D229_977A_BCBB, 0x09C4_0B66_07E3_BAC4, 0x748F_88A9_9ABF_CECD, 0x042A_871E_7F1A_85A4,
    0x1633_6F4F_014A_D3B4, 0x87C2_B7BC_EB99_D63A, 0x5207_B912_D2A4_E4AB, 0x443E_81F1_9C6A_5453,
    0x7F1F_6C2B_4231_0569, 0x9C7F_64C9_0D1B_22EF, 0x0C5F_C5ED_EB82_440C, 0xE646_6B87_E4FF_6A37,
    0x7A8B_597C_9083_AA55, 0x92EC_A0CA_1F07_9A2A, 0x8ED3_A792_F99B_15EA, 0x7C77_7EAF_8F9E_B3E8,
    0x6310_9B7E_A730_73F8, 0x30F5_8753_2EDE_E0C8, 0x30C7_DD67_A628_60AD, 0xC55C_39A9_0D69_4991,
    0x42FB_A0BA_7F08_86E8, 0x9A5A_80F8_5DBA_B8F6, 0x825A_9163_59ED_C64C, 0x25A6_758D_6A6B_243F,
    0x06A8_342A_CA6E_2D8B, 0xA44E_0963_3E2F_E6B7, 0xED38_CA5D_FFBC_4384, 0x633D_BEB3_E0CE_0059,
    0xD0EE_4878_5747_5727, 0x7072_0734_1421_7DA3, 0x0313_A39F_8A2F_CFD2, 0x8526_7EBA_AAEB_E936,
    0x6C9C_DCB9_C94B_F832, 0xAFD8_E8A2_7C9E_4CBF, 0x0AB5_D634_0103_A056, 0xD72E_8343_1DC9_50CC,
    0x189E_D000_0C92_B882, 0x54EB_5767_718F_D296, 0xB47D_D53F_3A3B_418C, 0x3029_2DAA_E5F9_21B3,
    0xD32C_6E88_ED11_1C18, 0x801F_B781_BE67_06FC, 0x4EE0_59D7_EAB5_69F8, 0xAEA5_3B94_12F3_EB2B,
    0x0AA1_E613_10F5_35EF, 0xC089_FF30_A0F5_3250, 0x79C8_BC5B_0686_7FA4, 0xF9D6_E302_8A7F_3ADD,
    0x6661_90B5_6E1D_A359, 0xB8BF_693B_A2E7_40DE, 0x5B0B_1D18_EEEE_6C28, 0x57C6_075C_9081_3C3E,
    0xDFCC_45B0_5106_F0F7, 0x49FE_C111_3EA9_898C, 0x041C_DDCB_F9DA_4F4C, 0x09A2_11A7_B8C7_C31E,
];
