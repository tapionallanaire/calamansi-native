// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/result.h. Copyright Citra / Azahar Emulator Project contributors.
//! Console result codes.

use bytemuck::{Pod, Zeroable};

/// `Result` of the C++: bits 0..10 description, 10..18 module, 21..27 summary, 27..32 level.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Default, Pod, Zeroable)]
#[repr(transparent)]
pub struct ResultCode(pub u32);

/// What a fallible guest-visible operation returns. The error is what the game sees.
pub type KResult<T = ()> = Result<T, ResultCode>;

impl ResultCode {
    pub const SUCCESS: Self = Self(0);
    pub const UNKNOWN: Self = Self(u32::MAX);

    /// `description` is an [`ErrorDescription`] or a module's own number below 1000.
    pub const fn new(description: u32, module: ErrorModule, summary: ErrorSummary, level: ErrorLevel) -> Self {
        Self((description & 0x3FF) | ((module as u32) << 10) | ((summary as u32) << 21) | ((level as u32) << 27))
    }
    /// For a call that is known to be missing.
    pub const fn unimplemented(module: ErrorModule) -> Self {
        Self::new(ErrorDescription::NotImplemented as u32, module, ErrorSummary::NotSupported, ErrorLevel::Permanent)
    }
    pub const fn is_error(self) -> bool {
        self.0 & 0x8000_0000 != 0
    }
    pub const fn description(self) -> u32 {
        self.0 & 0x3FF
    }
    pub const fn module(self) -> u32 {
        (self.0 >> 10) & 0xFF
    }
}

impl std::fmt::Debug for ResultCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ResultCode({:#010X})", self.0)
    }
}

/// The code to put in a reply.
pub fn code_of<T>(result: &KResult<T>) -> ResultCode {
    match result {
        Ok(_) => ResultCode::SUCCESS,
        Err(code) => *code,
    }
}

/// Descriptions shared by all modules. Modules add their own below 1000.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(non_camel_case_types, clippy::upper_case_acronyms)]
#[repr(u32)]
pub enum ErrorDescription {
    Success = 0,
    InvalidSection = 1000,
    TooLarge = 1001,
    NotAuthorized = 1002,
    AlreadyDone = 1003,
    InvalidSize = 1004,
    InvalidEnumValue = 1005,
    InvalidCombination = 1006,
    NoData = 1007,
    Busy = 1008,
    MisalignedAddress = 1009,
    MisalignedSize = 1010,
    OutOfMemory = 1011,
    NotImplemented = 1012,
    InvalidAddress = 1013,
    InvalidPointer = 1014,
    InvalidHandle = 1015,
    NotInitialized = 1016,
    AlreadyInitialized = 1017,
    NotFound = 1018,
    CancelRequested = 1019,
    AlreadyExists = 1020,
    OutOfRange = 1021,
    Timeout = 1022,
    InvalidResultValue = 1023,
}

/// Module that caused the error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(non_camel_case_types, clippy::upper_case_acronyms)]
#[repr(u32)]
pub enum ErrorModule {
    Common = 0,
    Kernel = 1,
    Util = 2,
    FileServer = 3,
    LoaderServer = 4,
    TCB = 5,
    OS = 6,
    DBG = 7,
    DMNT = 8,
    PDN = 9,
    GX = 10,
    I2C = 11,
    GPIO = 12,
    DD = 13,
    CODEC = 14,
    SPI = 15,
    PXI = 16,
    FS = 17,
    DI = 18,
    HID = 19,
    CAM = 20,
    PI = 21,
    PM = 22,
    PM_LOW = 23,
    FSI = 24,
    SRV = 25,
    NDM = 26,
    NWM = 27,
    SOC = 28,
    LDR = 29,
    ACC = 30,
    RomFS = 31,
    AM = 32,
    HIO = 33,
    Updater = 34,
    MIC = 35,
    FND = 36,
    MP = 37,
    MPWL = 38,
    AC = 39,
    HTTP = 40,
    DSP = 41,
    SND = 42,
    DLP = 43,
    HIO_LOW = 44,
    CSND = 45,
    SSL = 46,
    AM_LOW = 47,
    NEX = 48,
    Friends = 49,
    RDT = 50,
    Applet = 51,
    NIM = 52,
    PTM = 53,
    MIDI = 54,
    MC = 55,
    SWC = 56,
    FatFS = 57,
    NGC = 58,
    CARD = 59,
    CARDNOR = 60,
    SDMC = 61,
    BOSS = 62,
    DBM = 63,
    Config = 64,
    PS = 65,
    CEC = 66,
    IR = 67,
    UDS = 68,
    PL = 69,
    CUP = 70,
    Gyroscope = 71,
    MCU = 72,
    NS = 73,
    News = 74,
    RO = 75,
    GD = 76,
    CardSPI = 77,
    EC = 78,
    WebBrowser = 79,
    Test = 80,
    ENC = 81,
    PIA = 82,
    ACT = 83,
    VCTL = 84,
    OLV = 85,
    NEIA = 86,
    NPNS = 87,
    AVD = 90,
    L2B = 91,
    MVD = 92,
    NFC = 93,
    UART = 94,
    SPM = 95,
    QTM = 96,
    NFP = 97,
    Application = 254,
    InvalidResult = 255,
}

/// Coarse cause.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(non_camel_case_types, clippy::upper_case_acronyms)]
#[repr(u32)]
pub enum ErrorSummary {
    Success = 0,
    NothingHappened = 1,
    WouldBlock = 2,
    OutOfResource = 3,
    NotFound = 4,
    InvalidState = 5,
    NotSupported = 6,
    InvalidArgument = 7,
    WrongArgument = 8,
    Canceled = 9,
    StatusChanged = 10,
    Internal = 11,
    InvalidResult = 63,
}

/// Severity; the top bit makes the code an error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(non_camel_case_types, clippy::upper_case_acronyms)]
#[repr(u32)]
pub enum ErrorLevel {
    Success = 0,
    Info = 1,
    Status = 25,
    Temporary = 26,
    Permanent = 27,
    Usage = 28,
    Reinitialize = 29,
    Reset = 30,
    Fatal = 31,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_matches_known_codes() {
        // ResultOutOfHandles and ResultTimeout of the C++ kernel.
        assert_eq!(
            ResultCode::new(19, ErrorModule::Kernel, ErrorSummary::OutOfResource, ErrorLevel::Permanent).0,
            0xD860_0413
        );
        let not_found = ErrorDescription::NotFound as u32;
        assert_eq!(
            ResultCode::new(not_found, ErrorModule::Kernel, ErrorSummary::NotFound, ErrorLevel::Permanent).0,
            0xD880_07FA
        );
    }
}
