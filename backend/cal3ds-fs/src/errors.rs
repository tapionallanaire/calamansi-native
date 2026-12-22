// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/file_sys/errors.h. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `fs-archive-base`: Archive, file and directory traits, guest paths, error codes, delay model, host-disk files, save-data archive semantics.
//!
//! Results of the file system.

use cal3ds_api::{ErrorDescription, ErrorLevel, ErrorModule, ErrorSummary, ResultCode};

macro_rules! results {
    ($($(#[$meta:meta])* $name:ident = $description:expr, $summary:ident, $level:ident;)*) => {
        $($(#[$meta])*
        pub const $name: ResultCode =
            ResultCode::new($description as u32, ErrorModule::FS, ErrorSummary::$summary, ErrorLevel::$level);)*
        const ALL: &[ResultCode] = &[$($name),*];
    };
}
results! {
    /// 0xE0E046BE
    INVALID_PATH = 702, InvalidArgument, Usage;
    /// 0xE0C046F8
    UNSUPPORTED_OPEN_FLAGS = 760, NotSupported, Usage;
    /// 0xC92044E6
    INVALID_OPEN_FLAGS = 230, Canceled, Status;
    /// 0xE0E046BC
    INVALID_READ_FLAG = 700, InvalidArgument, Usage;
    /// 0xC8804470
    FILE_NOT_FOUND = 112, NotFound, Status;
    /// 0xC8804471
    PATH_NOT_FOUND = 113, NotFound, Status;
    /// 0xC8804478
    NOT_FOUND = 120, NotFound, Status;
    /// 0xE0C04702
    UNEXPECTED_FILE_OR_DIRECTORY = 770, NotSupported, Usage;
    /// 0xC92044FA
    UNEXPECTED_FILE_OR_DIRECTORY_SDMC = 250, Canceled, Status;
    /// 0xC82044B9
    DIRECTORY_ALREADY_EXISTS = 185, NothingHappened, Status;
    /// 0xC82044B4
    FILE_ALREADY_EXISTS = 180, NothingHappened, Status;
    /// 0xC82044BE
    ALREADY_EXISTS = 190, NothingHappened, Status;
    /// 0xC92044F0
    DIRECTORY_NOT_EMPTY = 240, Canceled, Status;
    /// 0xC880448D
    GAMECARD_NOT_INSERTED = 141, NotFound, Status;
    /// 0xE0C046F9
    INCORRECT_EXEFS_READ_SIZE = 761, NotSupported, Usage;
    /// 0xC8804464
    ROMFS_NOT_FOUND = 100, NotFound, Status;
    /// 0xD9004676
    COMMAND_NOT_ALLOWED = 630, WrongArgument, Permanent;
    /// 0xC8804637
    EXEFS_SECTION_NOT_FOUND = 567, NotFound, Status;
    /// 0xC86044D2
    INSUFFICIENT_SPACE = 210, OutOfResource, Status;
    /// 0xC8804465, for an archive handle that is not open.
    INVALID_ARCHIVE_HANDLE = 101, NotFound, Status;
    /// 0xE0E046C1
    WRITE_BEYOND_END = 705, InvalidArgument, Usage;
    /// 0xC8A04478, instead of [`NOT_FOUND`] in some places. Whether the console does so is not known.
    NOT_FOUND_INVALID_STATE = 120, InvalidState, Status;
    /// 0xC8A04554, for save data that was never formatted.
    NOT_FORMATTED = 340, InvalidState, Status;

    // Written out at each use in the C++.
    /// 0x086047E9. Without the top bit, so a game that only looks at the sign takes it for success.
    TOO_LARGE = ErrorDescription::TooLarge, OutOfResource, Info;
    /// 0xC82047EF, for a rename that the host refused. Not checked on a console.
    RENAME_FAILED = ErrorDescription::NoData, NothingHappened, Status;
    /// 0xC92047EF
    CREATE_DIRECTORY_FAILED = ErrorDescription::NoData, Canceled, Status;
}

/// The first of the results above with this description. Prefer the constants: some descriptions have two results.
pub fn result(description: u32) -> ResultCode {
    let known = ALL.iter().find(|result| result.description() == description);
    known.copied().unwrap_or(ResultCode::new(
        description,
        ErrorModule::FS,
        ErrorSummary::Internal,
        ErrorLevel::Permanent,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Computed from the C++ headers by a script.
    #[test]
    fn values_are_those_of_the_cpp() {
        let expected = [
            0xE0E046BE, 0xE0C046F8, 0xC92044E6, 0xE0E046BC, 0xC8804470, 0xC8804471, 0xC8804478, 0xE0C04702, 0xC92044FA,
            0xC82044B9, 0xC82044B4, 0xC82044BE, 0xC92044F0, 0xC880448D, 0xE0C046F9, 0xC8804464, 0xD9004676, 0xC8804637,
            0xC86044D2, 0xC8804465, 0xE0E046C1, 0xC8A04478, 0xC8A04554, 0x086047E9, 0xC82047EF, 0xC92047EF,
        ];
        assert_eq!(ALL, expected.map(ResultCode));
        assert!(!TOO_LARGE.is_error());
        assert_eq!(result(120), NOT_FOUND);
        assert_eq!(result(340), NOT_FORMATTED);
    }
}
