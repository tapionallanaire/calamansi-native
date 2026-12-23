// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/kernel/errors.h. Copyright Citra / Azahar Emulator Project contributors.
//! Result codes the kernel returns.

use cal3ds_api::{ErrorDescription as D, ErrorLevel as L, ErrorModule as M, ErrorSummary as S, ResultCode};

/// 0xD8600413
pub const OUT_OF_HANDLES: ResultCode = ResultCode::new(19, M::Kernel, S::OutOfResource, L::Permanent);
/// 0xC920181A
pub const SESSION_CLOSED: ResultCode = ResultCode::new(26, M::OS, S::Canceled, L::Status);
/// 0xE0E0181E
pub const PORT_NAME_TOO_LONG: ResultCode = ResultCode::new(30, M::OS, S::InvalidArgument, L::Usage);
pub const WRONG_PERMISSION: ResultCode = ResultCode::new(46, M::OS, S::WrongArgument, L::Permanent);
pub const INVALID_BUFFER_DESCRIPTOR: ResultCode = ResultCode::new(48, M::OS, S::WrongArgument, L::Permanent);
/// 0xD0401834
pub const MAX_CONNECTIONS_REACHED: ResultCode = ResultCode::new(52, M::OS, S::WouldBlock, L::Temporary);
/// 0xD9001BEA
pub const NOT_AUTHORIZED: ResultCode = ResultCode::new(D::NotAuthorized as u32, M::OS, S::WrongArgument, L::Permanent);
/// 0xD8E007ED
pub const INVALID_ENUM_VALUE: ResultCode =
    ResultCode::new(D::InvalidEnumValue as u32, M::Kernel, S::InvalidArgument, L::Permanent);
/// 0xD8E093ED
pub const INVALID_ENUM_VALUE_FND: ResultCode =
    ResultCode::new(D::InvalidEnumValue as u32, M::FND, S::InvalidArgument, L::Permanent);
/// 0xE0E01BEE
pub const INVALID_COMBINATION: ResultCode =
    ResultCode::new(D::InvalidCombination as u32, M::OS, S::InvalidArgument, L::Usage);
/// 0xD90007EE
pub const INVALID_COMBINATION_KERNEL: ResultCode =
    ResultCode::new(D::InvalidCombination as u32, M::Kernel, S::WrongArgument, L::Permanent);
/// 0xE0E01BF1
pub const MISALIGNED_ADDRESS: ResultCode =
    ResultCode::new(D::MisalignedAddress as u32, M::OS, S::InvalidArgument, L::Usage);
/// 0xE0E01BF2
pub const MISALIGNED_SIZE: ResultCode = ResultCode::new(D::MisalignedSize as u32, M::OS, S::InvalidArgument, L::Usage);
/// 0xD86007F3
pub const OUT_OF_MEMORY: ResultCode = ResultCode::new(D::OutOfMemory as u32, M::Kernel, S::OutOfResource, L::Permanent);
/// 0xC860180A
pub const OUT_OF_HEAP_MEMORY: ResultCode = ResultCode::new(D::OutOfMemory as u32, M::OS, S::OutOfResource, L::Status);
/// 0xE0E01BF4
pub const NOT_IMPLEMENTED: ResultCode = ResultCode::new(D::NotImplemented as u32, M::OS, S::InvalidArgument, L::Usage);
/// 0xE0E01BF5
pub const INVALID_ADDRESS: ResultCode = ResultCode::new(D::InvalidAddress as u32, M::OS, S::InvalidArgument, L::Usage);
/// 0xE0A01BF5
pub const INVALID_ADDRESS_STATE: ResultCode =
    ResultCode::new(D::InvalidAddress as u32, M::OS, S::InvalidState, L::Usage);
/// 0xD8E007F6
pub const INVALID_POINTER: ResultCode =
    ResultCode::new(D::InvalidPointer as u32, M::Kernel, S::InvalidArgument, L::Permanent);
/// 0xD8E007F7
pub const INVALID_HANDLE: ResultCode =
    ResultCode::new(D::InvalidHandle as u32, M::Kernel, S::InvalidArgument, L::Permanent);
/// 0xD9001BF7
pub const INVALID_HANDLE_OS: ResultCode =
    ResultCode::new(D::InvalidHandle as u32, M::OS, S::WrongArgument, L::Permanent);
/// 0xD88007FA
pub const NOT_FOUND: ResultCode = ResultCode::new(D::NotFound as u32, M::Kernel, S::NotFound, L::Permanent);
/// 0xE0E01BFD
pub const OUT_OF_RANGE: ResultCode = ResultCode::new(D::OutOfRange as u32, M::OS, S::InvalidArgument, L::Usage);
/// 0xD8E007FD
pub const OUT_OF_RANGE_KERNEL: ResultCode =
    ResultCode::new(D::OutOfRange as u32, M::Kernel, S::InvalidArgument, L::Permanent);
/// A command that is longer than the buffer, or a handle descriptor that goes past the end of its command.
pub const COMMAND_TOO_LARGE: ResultCode = ResultCode::new(54, M::OS, S::InvalidState, L::Status);
pub const TIMEOUT: ResultCode = ResultCode::new(D::Timeout as u32, M::OS, S::StatusChanged, L::Info);
/// 0xD8401823
pub const NO_PENDING_SESSIONS: ResultCode = ResultCode::new(35, M::OS, S::WouldBlock, L::Permanent);
